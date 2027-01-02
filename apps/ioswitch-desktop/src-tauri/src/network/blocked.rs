//! 没走代理、被 Windows 按我们的规则拦下的连接。由[采集组件](collector)报过来，写进安全日志。
//! 组件没装、起不来都只影响日志，不影响防护。

use std::{
    fs, io,
    net::IpAddr,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use ioswitch_log::{Event, Level, Log, Outcome, Safety, Value};
use ioswitch_terminal::{
    collector::{self, Blocked, Feed, Guard, History, Message, Problem},
    lan,
};

use super::{journal, refused::Targets};

const COMPONENT: &str = "wfp_collector";
/// 组件没装时隔多久再看一次
const LOOK_EVERY: Duration = Duration::from_secs(30);
/// 断开后隔多久再连，一直连不上时越隔越久
const RETRY: Duration = Duration::from_secs(5);
const RETRY_MOST: Duration = Duration::from_secs(10 * 60);
/// 连上这么久才算正常，反复崩溃的不算
const STEADY: Duration = Duration::from_secs(60);

/// 在后台一直收，返回的设成真就不再记。`mark` 记着收到了什么时候，下次打开时从那里接着补
pub(crate) fn watch(log: Log, mark: PathBuf) -> Arc<AtomicBool> {
    let stop = Arc::new(AtomicBool::new(false));
    let mut journal = Journal::new(log, mark, stop.clone());
    let _ = thread::Builder::new()
        .name("blocked-connections".into())
        .spawn(move || {
            let mut retry = RETRY;
            while !journal.stop.load(Ordering::Relaxed) {
                if !collector::installed() {
                    journal.absent();
                    thread::sleep(LOOK_EVERY);
                    continue;
                }
                let began = Instant::now();
                match Feed::open(journal.since()) {
                    Ok(feed) => journal.follow(|| feed.next()),
                    Err(problem) => {
                        journal.unavailable(problem_code(&problem), problem_os(&problem));
                    }
                }
                retry = match began.elapsed() >= STEADY {
                    true => RETRY,
                    false => (retry * 2).min(RETRY_MOST),
                };
                thread::sleep(retry);
            }
        });
    stop
}

fn problem_code(problem: &Problem) -> &'static str {
    match problem {
        Problem::Start => "start_failed",
        Problem::Connect(_) => "no_answer",
        Problem::Stranger => "not_the_collector",
    }
}

fn problem_os(problem: &Problem) -> Option<i32> {
    match problem {
        Problem::Connect(error) => error.raw_os_error(),
        _ => None,
    }
}

struct Journal {
    log: Log,
    mark: PathBuf,
    stop: Arc<AtomicBool>,
    targets: Targets,
    /// 上次说的为什么采集不了，一样的不重复说
    told: Option<&'static str>,
}

impl Journal {
    fn new(log: Log, mark: PathBuf, stop: Arc<AtomicBool>) -> Self {
        Self {
            log,
            mark,
            stop,
            targets: Targets::new(),
            told: None,
        }
    }

    fn since(&self) -> Option<u64> {
        read_mark(&self.mark)
    }

    /// 没装组件。这期间的以后也不补：用户可能是不想装
    fn absent(&mut self) {
        let _ = fs::remove_file(&self.mark);
        self.unavailable("not_installed", None);
    }

    fn unavailable(&mut self, code: &'static str, os: Option<i32>) {
        if self.told.replace(code) == Some(code) {
            return;
        }
        let level = match code {
            "not_installed" => Level::Info,
            _ => Level::Warn,
        };
        let event = journal::security(
            level,
            COMPONENT,
            "wfp_collection_unavailable",
            "Blocked direct connections are not being recorded",
        );
        self.log.record(event.code(code).detail("os_error", os));
    }

    /// 一直收到断开或者要退出为止
    fn follow(&mut self, mut next: impl FnMut() -> io::Result<Message>) {
        loop {
            let message = next();
            // 日志马上要关，写不进去了。没记下的下次打开时再补
            if self.stop.load(Ordering::Relaxed) {
                return;
            }
            match message {
                Ok(Message::Ready { until, history }) => {
                    self.told = None;
                    self.start(history);
                    write_mark(&self.mark, until);
                }
                Ok(Message::Blocked(found)) => {
                    for blocked in &found {
                        self.log.repeat(event(blocked, &mut self.targets));
                    }
                    let last = found.iter().map(|blocked| blocked.at).max();
                    if let Some(last) = last.filter(|last| Some(*last) > self.since()) {
                        write_mark(&self.mark, last);
                    }
                }
                Ok(Message::Lost(count)) => {
                    let lost = journal::security(
                        Level::Warn,
                        COMPONENT,
                        "wfp_events_lost",
                        "Some blocked connections came too fast to be recorded",
                    );
                    self.log.repeat(lost.count(count));
                }
                Ok(Message::Alive) => {}
                Ok(Message::Off) => return self.unavailable("windows_recording_off", None),
                Ok(Message::Failed(code)) => return self.unavailable("read_failed", Some(code)),
                Err(error) => return self.unavailable("disconnected", error.raw_os_error()),
            }
        }
    }

    fn start(&self, history: History) {
        let (outcome, history) = match history {
            History::None => (Outcome::Success, "not_requested"),
            History::Complete => (Outcome::Success, "complete"),
            History::Partial => (Outcome::Partial, "partial"),
            History::Failed => (Outcome::Partial, "unavailable"),
        };
        let started = journal::security(
            Level::Info,
            COMPONENT,
            "wfp_collection_started",
            "Blocked direct connections are being recorded",
        );
        let started = started.outcome(outcome).detail("history", history);
        self.log.record(started);
    }
}

fn read_mark(path: &Path) -> Option<u64> {
    fs::read_to_string(path).ok()?.trim().parse().ok()
}

fn write_mark(path: &Path, at: u64) {
    let _ = fs::write(path, at.to_string());
}

/// 为什么拦。名字和内核拦下的一样，两边能一起看
fn reason(blocked: &Blocked) -> &'static str {
    let ssh = blocked.program.as_deref() == Some("ssh.exe");
    match blocked.guard {
        Guard::LanDns => "lan_dns",
        Guard::AppSsh if ssh => "app_ssh",
        Guard::Direct | Guard::AppSsh => match blocked.address {
            IpAddr::V4(ip) if ip.is_multicast() || ip.is_broadcast() => "reserved_address",
            IpAddr::V6(ip) if ip.is_multicast() => "reserved_address",
            IpAddr::V4(ip) if lan::is_lan(ip) => "lan",
            IpAddr::V6(ip) if ip.is_unique_local() || ip.is_unicast_link_local() => "lan",
            _ => "direct_connection",
        },
        Guard::ClaudeAddress => "claude_address",
        Guard::ClaudeProgram => "claude_program",
        Guard::Cowork => "cowork_service",
    }
}

/// Windows 不说是哪个进程，所以也说不出是哪个档案的
fn event(blocked: &Blocked, targets: &mut Targets) -> Event {
    let protocol = match blocked.protocol {
        Some(6) => "tcp".into(),
        Some(17) => "udp".into(),
        Some(1 | 58) => "icmp".into(),
        Some(other) => other.into(),
        None => Value::UNKNOWN,
    };
    let program = blocked.program.as_deref();
    let program = program.map_or(Value::UNKNOWN, |name| Value::program(Path::new(name)));
    let mut event = journal::security(
        Level::Info,
        COMPONENT,
        "direct_connection_blocked",
        "Windows blocked a direct connection because of a protection rule",
    )
    .at(collector::time(blocked.at))
    .safety(Safety::Blocked)
    .detail("reason", reason(blocked))
    .detail("protocol", protocol)
    .detail("program", program);
    if blocked.count > 1 {
        event = event.count(blocked.count);
    }
    if !targets.room(&blocked.address.to_string()) {
        return event.detail("target_omitted", true);
    }
    event
        .detail("target", Value::ip(blocked.address))
        .detail("port", blocked.port)
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use ioswitch_log::Options;
    use serde_json::Value as Json;

    use super::*;

    fn blocked(guard: Guard, program: &str, address: &str, at: u64) -> Blocked {
        Blocked {
            at,
            guard,
            program: Some(program.into()),
            address: address.parse().unwrap(),
            port: Some(443),
            protocol: Some(6),
            count: 1,
        }
    }

    #[test]
    fn the_reason_says_what_was_reached() {
        let cases = [
            (Guard::Direct, "curl.exe", "192.0.2.9", "direct_connection"),
            (
                Guard::Direct,
                "curl.exe",
                "2001:db8::9",
                "direct_connection",
            ),
            (Guard::Direct, "curl.exe", "192.168.77.1", "lan"),
            (Guard::Direct, "curl.exe", "fe80::1", "lan"),
            (
                Guard::Direct,
                "msedge.exe",
                "224.0.0.251",
                "reserved_address",
            ),
            (Guard::Direct, "msedge.exe", "ff02::fb", "reserved_address"),
            (Guard::LanDns, "curl.exe", "192.168.77.1", "lan_dns"),
            (Guard::AppSsh, "ssh.exe", "192.168.77.1", "app_ssh"),
            // 同一条规则也拦应用的主程序
            (
                Guard::AppSsh,
                "chatgpt.exe",
                "192.0.2.9",
                "direct_connection",
            ),
            (
                Guard::ClaudeProgram,
                "claude.exe",
                "127.0.0.1",
                "claude_program",
            ),
        ];
        for (guard, program, address, expected) in cases {
            assert_eq!(reason(&blocked(guard, program, address, 1)), expected);
        }
    }

    /// 扫描端口的程序不会把日志撑大，次数照样算
    #[test]
    fn a_scan_does_not_fill_the_log() {
        let mut targets = Targets::new();
        let kinds: std::collections::HashSet<_> = (0..1000)
            .map(|at| {
                let address = format!("198.51.{}.{}", at / 256, at % 256);
                let own = blocked(Guard::Direct, "scan.exe", &address, 1);
                let shown = format!("{:?}", event(&own, &mut targets));
                shown.split_once("details").unwrap().1.to_string()
            })
            .collect();
        assert_eq!(kinds.len(), 101);
    }

    /// 收到的写进安全日志，记着收到了哪里。断开、没装都只说一次，退出时没写下的不算收到
    #[test]
    fn what_arrives_is_recorded_once() {
        let dir = std::env::temp_dir().join(format!("ioswitch-blocked-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let (logs, mark) = (dir.join("logs"), dir.join("mark"));
        let log = Log::start(Options::new(&logs));
        let stop = Arc::new(AtomicBool::new(false));
        let mut journal = Journal::new(log.clone(), mark.clone(), stop.clone());
        // 2027-01-02T00:00:00Z
        let day = 134_433_216_000_000_000;
        let gone = || Err(io::ErrorKind::BrokenPipe.into());
        let many = Blocked {
            count: 5,
            ..blocked(Guard::Direct, "curl.exe", "192.0.2.9", day + 50)
        };
        let mut messages = VecDeque::from([
            Ok(Message::Ready {
                until: day,
                history: History::Partial,
            }),
            // 从历史里补的更早
            Ok(Message::Blocked(vec![blocked(
                Guard::Direct,
                "old.exe",
                "192.0.2.9",
                day - 50,
            )])),
            Ok(Message::Alive),
            Ok(Message::Blocked(vec![many])),
            Ok(Message::Lost(3)),
            gone(),
            gone(),
        ]);
        journal.follow(|| messages.pop_front().unwrap());
        assert_eq!(journal.since(), Some(day + 50));
        journal.follow(|| messages.pop_front().unwrap());
        assert!(messages.is_empty());
        journal.follow(|| Ok(Message::Off));
        stop.store(true, Ordering::Relaxed);
        let late = || {
            let late = blocked(Guard::Direct, "late.exe", "192.0.2.9", day + 90);
            Ok(Message::Blocked(vec![late]))
        };
        journal.follow(late);
        assert_eq!(journal.since(), Some(day + 50));
        journal.absent();
        journal.absent();
        assert_eq!(journal.since(), None);
        assert!(log.close(Duration::from_secs(10)));

        let files = fs::read_dir(logs.join("security")).unwrap();
        let text: String = files
            .map(|file| fs::read_to_string(file.unwrap().path()).unwrap())
            .collect();
        let lines: Vec<Json> = text
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let names: Vec<_> = lines.iter().map(|line| &line["event"]).collect();
        let expected = [
            "wfp_collection_started",
            "direct_connection_blocked",
            "direct_connection_blocked",
            "wfp_events_lost",
            "wfp_collection_unavailable",
            "wfp_collection_unavailable",
            "wfp_collection_unavailable",
        ];
        assert_eq!(names, expected, "{text}");
        assert_eq!(lines[0]["details"]["history"], "partial");
        let many = &lines[2];
        assert_eq!(many["observed_count"], 5, "{many}");
        assert_eq!(many["security_status"], "blocked", "{many}");
        assert!(
            many["timestamp"]
                .as_str()
                .unwrap()
                .starts_with("2027-01-02T00:00:00"),
            "{many}"
        );
        let details = &many["details"];
        assert_eq!(details["program"], "curl.exe");
        assert_eq!(details["target"], "192.0.2.9");
        assert_eq!(details["reason"], "direct_connection");
        let codes: Vec<_> = lines[4..].iter().map(|line| &line["error_code"]).collect();
        assert_eq!(
            codes,
            ["disconnected", "windows_recording_off", "not_installed"]
        );
        fs::remove_dir_all(&dir).unwrap();
    }
}
