//! 网络日志里写什么。内核的输出里有用户访问的网站，只在这里认出是哪一类问题，原文不留。

use std::{
    cell::Cell,
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Instant,
};

use ioswitch_log::{Category, Event, Id, Level, Log, Outcome, Safety, Value};

use super::{Error, config, error_class, reason::Reason};
use ioswitch_terminal::{
    fence::{Checked, End, Problem},
    process::Refused,
    protocol::Unfenced,
};

#[track_caller]
pub(crate) fn event(
    level: Level,
    component: &'static str,
    name: &'static str,
    message: &'static str,
) -> Event {
    Event::new(Category::Network, level, component, name, message)
}

/// 软件自己的运行情况
#[track_caller]
pub(crate) fn runtime(
    level: Level,
    component: &'static str,
    name: &'static str,
    message: &'static str,
) -> Event {
    Event::new(Category::Runtime, level, component, name, message)
}

/// 打开一个受管的程序。平常的没打开只记一条，程序自己没做成的连同前后的细节一起存
pub(super) fn opened(
    log: &Log,
    kind: &'static str,
    account: Option<&str>,
    began: Instant,
    error: Option<&Error>,
) {
    let about = |event: Event| {
        let event = event.duration(began.elapsed()).detail("kind", kind);
        match account {
            Some(account) => event.detail("account", Id::parse(account)),
            None => event,
        }
    };
    let Some(error) = error else {
        let opened = runtime(Level::Info, "app", "app_opened", "A managed app was opened");
        return log.record(about(opened).outcome(Outcome::Success));
    };
    let reason = Reason::of(&error.to_string());
    let level = if reason.odd {
        Level::Error
    } else {
        Level::Warn
    };
    let failed = runtime(
        level,
        "app",
        "app_open_failed",
        "A managed app was not opened",
    );
    let failed = reason.describe(about(failed)).outcome(Outcome::Failed);
    match reason.odd {
        true => {
            log.incident(failed);
        }
        false => log.record(failed),
    }
}

/// 带上档案编号。编号不像编号时不写
pub(super) fn of(event: Event, profile: &str) -> Event {
    match Id::parse(profile) {
        Some(id) => event.profile(&id),
        None => event,
    }
}

/// 一次激活走到了哪一步。每一步平时只留在内存里，失败时写明停在哪
pub(super) struct Steps<'a> {
    log: &'a Log,
    operation: Id,
    profile: &'a str,
    began: Instant,
    stage: Cell<&'static str>,
    cause: Cell<Option<&'static str>>,
}

impl<'a> Steps<'a> {
    pub fn new(log: &'a Log, profile: &'a str) -> Self {
        let steps = Self {
            log,
            operation: Id::random(),
            profile,
            began: Instant::now(),
            stage: Cell::new("stop_previous"),
            cause: Cell::new(None),
        };
        steps.record(event(
            Level::Info,
            "profile",
            "profile_activation_started",
            "Profile activation started",
        ));
        steps
    }

    pub fn record(&self, event: Event) {
        let event = of(event, self.profile).operation(&self.operation);
        self.log.record(event);
    }

    pub fn enter(&self, stage: &'static str) {
        self.stage.set(stage);
        self.cause.set(None);
        let step = event(
            Level::Debug,
            "profile",
            "profile_activation_stage",
            "Profile activation entered a stage",
        );
        self.record(
            step.detail("stage", stage)
                .detail("elapsed_ms", self.began.elapsed().as_millis()),
        );
    }

    /// 这一步为什么没成。报错里的文字不能写进日志
    pub fn because(&self, cause: &'static str) {
        self.cause.set(Some(cause));
    }

    /// 内核没起来，可能还会换端口再试
    pub fn core_failed(&self, attempt: usize) {
        let failed = event(
            Level::Warn,
            "core",
            "core_start_failed",
            "Mihomo did not start",
        );
        self.record(
            failed
                .outcome(Outcome::Failed)
                .code(self.cause.get().unwrap_or("core_error"))
                .detail("stage", self.stage.get())
                .detail("attempt", attempt + 1),
        );
    }

    pub fn finish(&self, result: Result<(), &Error>) {
        let Err(error) = result else {
            self.record(
                event(
                    Level::Info,
                    "profile",
                    "profile_activated",
                    "Profile activated",
                )
                .outcome(Outcome::Success)
                .duration(self.began.elapsed()),
            );
            return;
        };
        let cancelled = matches!(error, Error::Command(_));
        let (level, outcome) = match cancelled {
            true => (Level::Info, Outcome::Cancelled),
            false => (Level::Error, Outcome::Failed),
        };
        let failed = event(
            level,
            "profile",
            "profile_activation_failed",
            "Profile activation failed",
        );
        let failed = of(failed, self.profile)
            .operation(&self.operation)
            .outcome(outcome)
            .duration(self.began.elapsed())
            .code(self.cause.get().unwrap_or_else(|| kind(error)))
            .detail("stage", self.stage.get());
        match cancelled {
            true => self.log.record(failed),
            false => {
                self.log.incident(failed);
            }
        }
    }
}

/// 报错属于哪一类
pub(super) fn kind(error: &Error) -> &'static str {
    match error {
        Error::Config(_) => "config_invalid",
        Error::Core(_) => "core_error",
        Error::Exit(_) => "exit_check_failed",
        Error::Leftover(_) => "processes_left",
        Error::App(_) => "app_start_failed",
        Error::Command(_) => "refused",
    }
}

/// 连续失败几次才算出了故障，偶尔一次不算
const STREAK: u32 = 3;

/// 同一件事连续失败了几次。刚够 [`STREAK`] 次时当成故障，连同前后的细节一起存
#[derive(Clone, Default)]
pub(crate) struct Streaks(Arc<Mutex<HashMap<String, u32>>>);

impl Streaks {
    pub fn success(&self, key: &str) {
        super::lock(&self.0).remove(key);
    }

    /// 这次失败已经记进故障的返回真，不用再记
    pub fn failed(&self, log: &Log, key: &str, event: &Event) -> bool {
        let count = {
            let mut all = super::lock(&self.0);
            let count = all.entry(key.into()).or_default();
            *count = count.saturating_add(1);
            *count
        };
        if count == STREAK {
            log.incident(event.clone().detail("failures_in_a_row", count));
        }
        count == STREAK
    }
}

/// 防护真的不管用了，不是还没装，也不是没查完
pub(super) fn broken(stage: &str, checked: &Checked<'_>) -> bool {
    match checked {
        Checked::Lost(problem) => stage == WHILE_OPEN && !matches!(problem, Problem::Unfinished),
        Checked::Back => false,
        Checked::Probed(probe) => matches!(probe.result, Err(Problem::Open)),
    }
}

/// 安全防护
#[track_caller]
pub(crate) fn security(
    level: Level,
    component: &'static str,
    name: &'static str,
    message: &'static str,
) -> Event {
    Event::new(Category::Security, level, component, name, message)
}

fn problem_code(problem: &Problem) -> &'static str {
    match problem {
        Problem::Missing => "rules_missing",
        Problem::Open => "direct_connection_possible",
        Problem::Failed(_) => "rules_unreadable",
        Problem::Unfinished => "probe_unfinished",
    }
}

/// 请用户确认后改防护，做成没有
pub(crate) fn confirmed<T>(event: Event, result: &Result<T, Refused>) -> Event {
    match result {
        Ok(_) => event.outcome(Outcome::Success),
        Err(Refused::Cancelled) => event.outcome(Outcome::Cancelled),
        Err(Refused::Failed(error)) => event.outcome(Outcome::Failed).error(error),
    }
}

/// 断网保护失效了，受管的程序马上全部关掉
pub(super) fn fence_lost(problem: &Problem) -> Event {
    security(
        Level::Critical,
        "fence",
        "fence_lost",
        "Network fence is no longer effective",
    )
    .safety(Safety::ProtectionError)
    .code(problem_code(problem))
}

/// `ioswitch -c` 那边发现断网保护不管用
pub(crate) fn unfenced(why: Unfenced, opened: bool) -> Event {
    let code = match why {
        Unfenced::Missing => problem_code(&Problem::Missing),
        Unfenced::Open => problem_code(&Problem::Open),
        Unfenced::Failed => "rules_unreadable",
        Unfenced::Unfinished => problem_code(&Problem::Unfinished),
    };
    let event = match opened {
        true => security(
            Level::Critical,
            "cli",
            "proxied_shell_closed",
            "ioswitch closed its shell because the network fence was lost",
        ),
        false => security(
            Level::Warn,
            "cli",
            "proxied_shell_refused",
            "ioswitch did not open a shell because the network fence was not effective",
        ),
    };
    event
        .safety(safety_of(why == Unfenced::Unfinished))
        .code(code)
}

/// 没做完的自检说明不了什么
fn safety_of(unfinished: bool) -> Safety {
    match unfinished {
        true => Safety::Unknown,
        false => Safety::ProtectionError,
    }
}

/// 断网保护自检的结果。开着的时候每几分钟就有一次，和上次一样的平时只留在内存里
#[derive(Default)]
pub(super) struct Checkups {
    ends: Option<[End; 2]>,
    failures: u32,
}

impl Checkups {
    /// `stage` 是什么时候做的自检
    pub fn event(&mut self, stage: &'static str, checked: Checked<'_>) -> Event {
        let probe = match checked {
            Checked::Lost(problem) => {
                let lost = security(
                    Level::Warn,
                    "fence",
                    "fence_rules_lost",
                    "The rules of the network fence are not in place",
                );
                let lost = lost
                    .safety(Safety::ProtectionError)
                    .code(problem_code(problem))
                    .detail("stage", stage);
                return match problem {
                    Problem::Failed(error) => lost.detail("os_error", error.raw_os_error()),
                    _ => lost,
                };
            }
            Checked::Back => {
                return security(
                    Level::Info,
                    "fence",
                    "fence_rules_back",
                    "The rules of the network fence are in place again",
                )
                .detail("stage", stage);
            }
            Checked::Probed(probe) => probe,
        };
        let changed = self.ends != probe.ends || self.failures > 0;
        self.ends = probe.ends;
        self.failures = match probe.result {
            Ok(()) => 0,
            Err(_) => self.failures + 1,
        };
        let level = match &probe.result {
            Err(_) => Level::Warn,
            Ok(()) if changed || stage == BEFORE_OPEN => Level::Info,
            Ok(()) => Level::Debug,
        };
        let mut event = security(
            level,
            "fence",
            "fence_self_test",
            "IOSwitch tried to connect directly to test the network fence",
        )
        .self_test(Some(true))
        .duration(probe.took)
        .detail("stage", stage);
        event = match &probe.result {
            Ok(()) => event.outcome(Outcome::Success),
            Err(problem) => {
                let unfinished = matches!(problem, Problem::Unfinished);
                event
                    .outcome(match unfinished {
                        true => Outcome::Unknown,
                        false => Outcome::Failed,
                    })
                    .safety(safety_of(unfinished))
                    .code(problem_code(problem))
                    .detail("failures_in_a_row", self.failures)
            }
        };
        if let Some([v4, v6]) = probe.ends {
            let number = |end| match end {
                End::Refused(code) => Some(code),
                _ => None,
            };
            return event
                .detail("ipv4", v4.class())
                .detail("ipv4_error", number(v4))
                .detail("ipv6", v6.class())
                .detail("ipv6_error", number(v6));
        }
        if let Some(code) = probe.exit {
            event = event.detail("exit_code", Value::hex(code.into()));
        }
        match &probe.error {
            Some(error) => event.detail("os_error", error.raw_os_error()),
            None => event,
        }
    }
}

pub(super) const BEFORE_OPEN: &str = "before_open";
pub(super) const WHILE_OPEN: &str = "while_open";

/// 经档案发请求没成功的原因
pub(super) fn fetch_class(error: &ureq::Error) -> &'static str {
    use std::io::ErrorKind::*;
    use ureq::Error::*;
    match error {
        StatusCode(_) => "http_status",
        ureq::Error::Timeout(_) => "timeout",
        HostNotFound => "dns",
        ConnectProxyFailed(_) => "proxy_refused",
        ConnectionFailed => "connection_failed",
        Tls(_) | Rustls(_) => "tls",
        Protocol(_) => "protocol",
        Io(error) => match error.kind() {
            TimedOut | WouldBlock => "timeout",
            ConnectionRefused => "refused",
            ConnectionReset | ConnectionAborted => "reset",
            UnexpectedEof => "incomplete",
            // rustls 的错误有时包在里面
            InvalidData => "tls",
            _ => "io",
        },
        _ => "other",
    }
}

/// 内核的这一行说了什么问题。转发成功、被规则拒绝的都不算，里面的网站和 IP 一律不取
pub(super) fn trouble(line: &str) -> Option<Event> {
    let (_, rest) = line.split_once("level=")?;
    let (level, rest) = rest.split_once(' ')?;
    let fatal = match level {
        "warning" => false,
        "error" | "fatal" | "panic" => true,
        _ => return None,
    };
    let message = rest.trim_start().trim_start_matches("msg=");
    let message = message.trim_start_matches('"');
    let cause = message.split_once(" error: ").map_or(message, |(_, e)| e);
    let level = match fatal {
        true => Level::Error,
        false => Level::Warn,
    };
    let tag = message
        .strip_prefix('[')
        .and_then(|rest| Some(rest.split_once(']')?.0));
    let found = match tag {
        Some(tag @ ("TCP" | "UDP")) => {
            let protocol = if tag == "TCP" { "tcp" } else { "udp" };
            let name = message
                .split_once(" dial ")
                .and_then(|(_, rest)| rest.split(' ').next());
            event(
                level,
                "core",
                "connection_failed",
                "Connections through Mihomo failed",
            )
            .detail("protocol", protocol)
            .detail("route", route(name.unwrap_or_default()))
        }
        Some("DNS") => event(
            level,
            "core",
            "dns_failed",
            "Mihomo could not resolve names",
        ),
        // 下载失败由订阅那边记
        Some("Provider") => event(
            level,
            "core",
            "provider_problem",
            "Mihomo reported a provider problem",
        ),
        _ => event(level, "core", "core_problem", "Mihomo reported a problem"),
    };
    Some(found.code(core_class(cause)))
}

/// 走的是哪一段。节点的名字可能是用户自己起的，不写
fn route(name: &str) -> &'static str {
    match name {
        name if name.starts_with(config::RELAY_PREFIX) => "relay",
        name if name == config::hop_name(0) => "profile",
        "DIRECT" => "direct",
        _ => "unknown",
    }
}

fn core_class(message: &str) -> &'static str {
    match error_class(message) {
        "unknown" => {}
        known => return known,
    }
    // Windows 自己的说法和 Go 的不一样
    let known = [
        ("actively refused", "refused"),
        ("unreachable", "unreachable"),
        ("did not properly respond", "connect_timeout"),
        ("aborted", "reset"),
        ("timeout", "timeout"),
        ("EOF", "incomplete"),
        ("authentication", "authentication"),
        ("reject", "rejected"),
    ];
    let found = known.iter().find(|(text, _)| message.contains(text));
    found.map_or("unknown", |(_, class)| class)
}

/// 记在事件里的第几跳。0 是出口
pub(super) fn hop(index: usize) -> Value {
    index.into()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use ioswitch_terminal::fence::Probe;

    use super::*;

    /// 偶尔失败一次不算故障；连续三次才存细节，之后不再重复，成功后重新计
    #[test]
    fn only_a_streak_of_failures_is_an_incident() {
        let (streaks, log) = (Streaks::default(), Log::off());
        let failed = event(Level::Warn, "subscription", "failed", "Failed");
        let mut fail = |key| streaks.failed(&log, key, &failed);
        assert_eq!([(); 2].map(|()| fail("a")), [false; 2]);
        // 各算各的
        assert!(!fail("b"));
        assert_eq!([(); 3].map(|()| fail("a")), [true, false, false]);
        streaks.success("a");
        assert_eq!([(); 3].map(|()| fail("a")), [false, false, true]);
    }

    /// 还没装、没查完的不算故障
    #[test]
    fn only_a_broken_fence_is_an_incident() {
        let probe = |result| Probe {
            result,
            ends: None,
            exit: None,
            error: None,
            took: Duration::ZERO,
        };
        let missing = Problem::Missing;
        assert!(!broken(BEFORE_OPEN, &Checked::Lost(&missing)));
        assert!(broken(WHILE_OPEN, &Checked::Lost(&missing)));
        assert!(!broken(WHILE_OPEN, &Checked::Back));
        for (result, expected) in [
            (Ok(()), false),
            (Err(Problem::Unfinished), false),
            (Err(Problem::Open), true),
        ] {
            let probe = probe(result);
            assert_eq!(broken(BEFORE_OPEN, &Checked::Probed(&probe)), expected);
        }
    }

    /// IPv4 和 IPv6 分开写，连上、超时和被拒绝分得开。和上次一样的不占日志文件
    #[test]
    fn self_tests_tell_both_families_apart() {
        let probe = |result, ends, exit| Probe {
            result,
            ends,
            exit,
            error: None,
            took: Duration::from_millis(5),
        };
        let blocked = || {
            probe(
                Ok(()),
                Some([End::Refused(10013), End::Refused(10051)]),
                None,
            )
        };
        let mut checkups = Checkups::default();
        let mut see = |probe: Probe| {
            let event = checkups.event(WHILE_OPEN, Checked::Probed(&probe));
            format!("{event:?}")
        };
        let has = |shown: &str, parts: &[&str]| {
            for part in parts {
                assert!(shown.contains(part), "{part}：{shown}");
            }
        };
        let (denied, none) = ("Code(\"access_denied\")", "Code(\"unreachable\")");
        let numbers = ["Number(10013)", "Number(10051)"];
        has(
            &see(blocked()),
            &["level: Info", denied, none, numbers[0], numbers[1]],
        );
        has(&see(blocked()), &["level: Debug"]);
        let open = probe(
            Err(Problem::Open),
            Some([End::TimedOut, End::Connected]),
            None,
        );
        has(
            &see(open),
            &[
                "level: Warn",
                "timeout",
                "connected",
                "ProtectionError",
                "Failed",
            ],
        );
        let killed = probe(Err(Problem::Unfinished), None, Some(1));
        has(
            &see(killed),
            &[
                "level: Warn",
                "0x00000001",
                "probe_unfinished",
                "safety: Some(Unknown)",
                "Number(2)",
            ],
        );
        has(&see(blocked()), &["level: Info"]);
        has(&see(blocked()), &["level: Debug"]);
    }

    /// 只看得到类别，看不到访问了哪里
    #[test]
    fn core_output_becomes_classes_without_targets() {
        let cases = [
            (
                r#"time="x" level=warning msg="[TCP] dial profile-proxy (match Match/) 127.0.0.1:51111 --> private.test:443 error: connect failed: dial tcp 203.0.113.9:443: i/o timeout""#,
                Some(("connection_failed", "connect_timeout", Some("profile"))),
            ),
            (
                r#"time="x" level=warning msg="[TCP] dial profile-relay-1 (match Match/) 127.0.0.1:51111 --> private.test:443 error: 203.0.113.9:443 connect error: connectex: No connection could be made because the target machine actively refused it.""#,
                Some(("connection_failed", "refused", Some("relay"))),
            ),
            (
                r#"time="x" level=warning msg="[UDP] dial 我的节点 (match Match/) 127.0.0.1:5 --> private.test:443 error: something private.test""#,
                Some(("connection_failed", "unknown", Some("unknown"))),
            ),
            (
                r#"time="x" level=warning msg="[DNS] resolve private.test failed: all DNS requests failed, first error: EOF""#,
                Some(("dns_failed", "incomplete", None)),
            ),
            (
                r#"time="x" level=fatal msg="Parse config error: private.test""#,
                Some(("core_problem", "unknown", None)),
            ),
            (
                r#"time="x" level=info msg="[TCP] 127.0.0.1:51111 --> private.test:443 match Match using profile-proxy""#,
                None,
            ),
            (
                r#"time="x" level=info msg="[TCP] 127.0.0.1:51111 --> private.test:443 match DomainSuffix(private.test) using REJECT""#,
                None,
            ),
            ("private.test", None),
        ];
        for (line, expected) in cases {
            let found = trouble(line);
            let shown = format!("{found:?}");
            for secret in ["private.test", "203.0.113.9", "51111", "我的节点"] {
                assert!(!shown.contains(secret), "{shown}");
            }
            let Some((name, class, route)) = expected else {
                assert!(found.is_none(), "{shown}");
                continue;
            };
            assert!(shown.contains(&format!("{name:?}")), "{shown}");
            assert!(shown.contains(&format!("{class:?}")), "{shown}");
            if let Some(route) = route {
                assert!(shown.contains(&format!("{route:?}")), "{shown}");
            }
        }
    }
}
