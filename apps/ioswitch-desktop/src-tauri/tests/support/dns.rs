//! 有没有在本机查域名。断网保护只拦直连，程序请 Windows 代查域名是拦不住的，域名会被本地网络看到。

use std::{
    collections::BTreeSet,
    io::{BufRead, BufReader},
    net::ToSocketAddrs,
    os::windows::process::CommandExt,
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::Duration,
};

use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

use super::{Json, wait};

/// 每轮列出缓存里的全部域名，再写一行 `.`。查不到的域名只在缓存里留几秒，要一直看着
const LIST: &str = "while ($true) { Get-DnsClientCache | ForEach-Object Entry; '.'; Start-Sleep -Milliseconds 500 }";

/// 从现在起，电脑上有没有查过这些域名。查的是整台电脑的缓存，分不出是哪个程序
pub struct Watch {
    child: Child,
    seen: Arc<Mutex<BTreeSet<String>>>,
    hosts: &'static [&'static str],
}

impl Watch {
    /// `hosts` 包括它们的子域名
    pub fn new(hosts: &'static [&'static str]) -> Self {
        let mut child = Command::new("powershell.exe")
            .args(["-NoProfile", "-Command", LIST])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        let seen = Arc::new(Mutex::new(BTreeSet::new()));
        let all = seen.clone();
        std::thread::spawn(move || {
            for line in output.lines().map_while(Result::ok) {
                all.lock().unwrap().insert(line.trim().to_lowercase());
            }
        });
        let watch = Self { child, seen, hosts };
        assert!(wait(|| watch.has(".")), "读不了 Windows 的 DNS 缓存");
        let found = watch.found();
        assert!(
            found.is_empty(),
            "开始前就有 {found:?}，先关掉用到它们的程序，再运行 ipconfig /flushdns"
        );
        watch
    }

    fn has(&self, name: &str) -> bool {
        self.seen.lock().unwrap().contains(name)
    }

    fn found(&self) -> Vec<String> {
        let seen = self.seen.lock().unwrap();
        let ours = |name: &&String| self.hosts.iter().any(|host| within(name, host));
        seen.iter().filter(ours).cloned().collect()
    }

    /// 先自己查一个域名作对照，看得到它才算数
    pub fn assert_none(self) {
        let control =
            format!("{}.example.com", ioswitch_terminal::protocol::ticket()).to_lowercase();
        let _ = (control.as_str(), 443).to_socket_addrs();
        assert!(wait(|| self.has(&control)), "对照的域名没有出现，查不了");
        // 对照出现后再等一轮，前面查过的都已经列出来了
        std::thread::sleep(Duration::from_secs(1));
        let found = self.found();
        assert!(found.is_empty(), "在本机查了域名：{found:?}");
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn within(name: &str, host: &str) -> bool {
    name.strip_suffix(host)
        .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
}

/// 浏览器网络日志里真正在本机查过的域名，包括请 Windows 代查的。经代理访问时它也会记
/// `HOST_RESOLVER_MANAGER_REQUEST`，那只是看一眼自己的缓存，没有去查
pub fn browser_lookups(log: &str) -> Vec<String> {
    let (head, events) = log.split_once("\"events\":").expect("网络日志不完整");
    let head = format!("{}}}", head.trim_end().trim_end_matches(','));
    let head: Json = serde_json::from_str(&head).unwrap();
    let types = [
        "HOST_RESOLVER_MANAGER_JOB",
        "HOST_RESOLVER_SYSTEM_TASK",
        "DNS_TRANSACTION",
    ]
    .map(|name| {
        head["constants"]["logEventTypes"][name]
            .as_u64()
            .expect(name)
    });
    let events = events.lines().filter_map(|line| {
        serde_json::from_str::<Json>(line.trim().trim_start_matches('[').trim_end_matches(',')).ok()
    });
    events
        .filter(|event| {
            event["type"]
                .as_u64()
                .is_some_and(|kind| types.contains(&kind))
        })
        .map(|event| event["params"].to_string())
        .collect()
}

#[test]
fn only_real_lookups_count() {
    let types = serde_json::json!({ "logEventTypes": {
        "HOST_RESOLVER_MANAGER_REQUEST": 1, "HOST_RESOLVER_MANAGER_JOB": 2,
        "HOST_RESOLVER_SYSTEM_TASK": 3, "DNS_TRANSACTION": 4,
    } });
    let log = |events: &str| format!("{{\"constants\":{types},\n\"events\": [\n{events}");
    let request = r#"{"params":{"host":"https://a.test"},"type":1},"#;
    assert!(browser_lookups(&log(request)).is_empty());
    for kind in 2..=4 {
        let event = format!("{request}\n{{\"params\":{{\"host\":\"b.test\"}},\"type\":{kind}}},\n");
        let found = browser_lookups(&log(&event));
        assert!(found.len() == 1 && found[0].contains("b.test"), "{found:?}");
    }
    assert!(within("api.openai.com", "openai.com") && within("openai.com", "openai.com"));
    assert!(!within("notopenai.com", "openai.com"));
}
