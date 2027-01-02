//! 网络日志里写什么。内核的输出里有用户访问的网站，只在这里认出是哪一类问题，原文不留。

use std::{
    cell::Cell,
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Instant,
};

use ioswitch_log::{Category, Entered, Event, Id, Level, Log, Operation, Outcome, Safety, Value};

use super::{Error, Profile, config, error_class, ipcheck, rules};
use crate::accounts::Platform;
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

/// 带上档案编号。编号不像编号时不写
pub(crate) fn of(event: Event, profile: &str) -> Event {
    match Id::parse(profile) {
        Some(id) => event.profile(&id),
        None => event,
    }
}

/// 节点在日志里的编号。名字可能是用户自己起的，不写
pub(crate) fn node_id(proxy: &str, name: &str) -> Id {
    Id::of(&[proxy, name])
}

/// 档案用的线路在日志里怎么说：哪个代理，出口和中转是哪几个节点
#[derive(Clone, Default)]
pub(super) struct Route {
    profile: String,
    proxy: Option<Id>,
    /// 第一个是出口
    nodes: Vec<Id>,
}

impl Route {
    pub fn of(profile: &Profile) -> Self {
        let proxy = profile.proxy.as_deref();
        let node = |hop: &super::clash::Hop| node_id(proxy.unwrap_or_default(), hop.name());
        Self {
            profile: profile.id.clone(),
            proxy: proxy.and_then(Id::parse),
            nodes: profile.chain.iter().map(node).collect(),
        }
    }

    pub fn about(&self, event: Event) -> Event {
        let mut event = self.hop(event, 0);
        if self.nodes.len() > 1 {
            let relays = self.nodes[1..].iter().cloned().map(Value::from);
            event = event.detail("relays", Value::list(relays));
        }
        event
    }

    /// 说的是第几跳。0 是出口
    pub fn at(&self, event: Event, index: usize) -> Event {
        self.hop(event, index).detail("hop", index)
    }

    fn hop(&self, event: Event, index: usize) -> Event {
        let event = of(event, &self.profile);
        let event = match &self.proxy {
            Some(proxy) => event.detail("proxy", proxy.clone()),
            None => event,
        };
        event.detail("node", self.nodes.get(index).cloned())
    }
}

/// 还没恢复的故障
#[derive(Clone)]
pub(super) struct Fault {
    pub incident: Id,
    pub since: Instant,
}

impl Fault {
    pub fn new(incident: Id) -> Self {
        Self {
            incident,
            since: Instant::now(),
        }
    }

    /// 用故障的编号说它恢复了，断了多久
    pub fn recovered(&self, event: Event) -> Event {
        event
            .incident(&self.incident)
            .detail("recovered", true)
            .detail("down_ms", self.since.elapsed().as_millis())
    }
}

/// 一次激活走到了哪一步。每一步平时只留在内存里，失败时写明停在哪
pub(super) struct Steps<'a> {
    log: &'a Log,
    /// 激活期间记的都算这一次操作的
    _operation: Entered,
    route: Route,
    began: Instant,
    stage: Cell<&'static str>,
    cause: Cell<Option<&'static str>>,
}

impl<'a> Steps<'a> {
    /// `previous` 是原来开着的档案
    pub fn new(log: &'a Log, profile: &Profile, previous: Option<&str>) -> Self {
        let steps = Self {
            log,
            _operation: Operation::join("background").enter(),
            route: Route::of(profile),
            began: Instant::now(),
            stage: Cell::new("stop_previous"),
            cause: Cell::new(None),
        };
        let started = event(
            Level::Info,
            "profile",
            "profile_activation_started",
            "Profile activation started",
        );
        let recorded = profile.exit_ip.map(|ip| Value::ip(ip.into()));
        steps.record(
            started
                .detail("previous_profile", previous.and_then(Id::parse))
                .detail("recorded_ip", recorded),
        );
        steps
    }

    pub fn record(&self, event: Event) {
        self.log.record(self.route.about(event));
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

    /// `fault` 是这个档案上次因为什么停下的。返回这次的故障编号
    pub fn finish(&self, result: Result<(), &Error>, fault: Option<&Fault>) -> Option<Id> {
        let Err(error) = result else {
            let done = event(
                Level::Info,
                "profile",
                "profile_activated",
                "Profile activated",
            )
            .outcome(Outcome::Success)
            .duration(self.began.elapsed());
            self.record(match fault {
                Some(fault) => fault.recovered(done),
                None => done,
            });
            return None;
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
        let failed = self
            .route
            .about(failed)
            .outcome(outcome)
            .duration(self.began.elapsed())
            .code(self.cause.get().unwrap_or_else(|| kind(error)))
            .detail("stage", self.stage.get());
        match cancelled {
            true => {
                self.log.record(failed);
                None
            }
            false => Some(self.log.incident(failed)),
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
pub(crate) struct Streaks(Arc<Mutex<HashMap<String, Streak>>>);

#[derive(Default)]
struct Streak {
    count: u32,
    fault: Option<Fault>,
}

impl Streaks {
    /// 做成了。之前一直失败的写明恢复了
    pub fn success(&self, key: &str, event: Event) -> Event {
        let Some(streak) = super::lock(&self.0).remove(key) else {
            return event;
        };
        let event = event.detail("failures_before", streak.count);
        match &streak.fault {
            Some(fault) => fault.recovered(event),
            None => event.detail("recovered", true),
        }
    }

    /// 这次失败已经记进故障的返回真，不用再记
    pub fn failed(&self, log: &Log, key: &str, event: &Event) -> bool {
        let count = {
            let mut all = super::lock(&self.0);
            let streak = all.entry(key.into()).or_default();
            streak.count = streak.count.saturating_add(1);
            streak.count
        };
        if count == STREAK {
            let incident = log.incident(event.clone().detail("failures_in_a_row", count));
            if let Some(streak) = super::lock(&self.0).get_mut(key) {
                streak.fault = Some(Fault::new(incident));
            }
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

/// 一次节点检查查到了什么。位置只写国家或地区代码，不写是哪个网站看到的
fn findings(event: Event, check: &ipcheck::IpCheck) -> Event {
    let regions = |index: usize| {
        let item = check.items.get(index)?;
        let codes = item.regions.iter().map(|code| Value::region(code));
        Some(Value::list(codes))
    };
    let asn = check.registration.asn_country.value.as_deref();
    let mut event = event
        .detail("exit_ip", Value::ip(check.exit.into()))
        .detail("exit_regions", regions(0))
        .detail("claude_sees_regions", regions(1))
        .detail("dns_regions", regions(2))
        .detail("asn_region", asn.map(Value::region))
        .detail("ippure_score", check.quality.as_ref().map(|it| it.score))
        .detail("ippure_limit", rules::SCORE_LIMIT);
    if let Some(marks) = &check.security {
        let marks = [
            ("vpn", marks.vpn),
            ("proxy", marks.proxy),
            ("tor", marks.tor),
            ("crawler", marks.crawler),
            ("abuser", marks.abuser),
        ];
        let set = marks.into_iter().filter(|(_, on)| *on);
        event = event.detail("ipapi_marks", Value::list(set.map(|(name, _)| name.into())));
    }
    event
}

/// 检查完了，各个平台能不能用、差在哪几项
pub(super) fn node_checked(check: &ipcheck::IpCheck) -> Event {
    let all = [Platform::Claude, Platform::Gpt, Platform::Gemini];
    let verdicts = all.map(|platform| {
        let why = rules::reasons(platform, check);
        let why = why.into_iter().map(Value::from);
        (platform.name(), Value::list(why))
    });
    let checked = event(
        Level::Info,
        "node",
        "node_checked",
        "The node was checked against the conditions of each platform",
    );
    findings(checked, check).detail("unmet_conditions", Value::object(verdicts))
}

/// 节点不符合条件，应用没有打开
pub(super) fn node_refused(platform: Platform, check: &ipcheck::IpCheck) -> Event {
    let refused = event(
        Level::Warn,
        "node",
        "node_refused",
        "An app was not opened because the node does not meet the conditions",
    );
    let why = rules::reasons(platform, check);
    findings(refused, check)
        .outcome(Outcome::Cancelled)
        .detail("platform", platform.name())
        .detail("unmet", Value::list(why.into_iter().map(Value::from)))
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
        let fail = |key| streaks.failed(&log, key, &failed);
        assert_eq!([(); 2].map(|()| fail("a")), [false; 2]);
        // 各算各的
        assert!(!fail("b"));
        assert_eq!([(); 3].map(|()| fail("a")), [true, false, false]);
        // 成功时说清楚之前失败了几次，一直没事的不说
        let done = || event(Level::Info, "subscription", "done", "Done");
        let shown = format!("{:?}", streaks.success("a", done()));
        assert!(shown.contains("recovered") && shown.contains("down_ms"));
        let shown = format!("{:?}", streaks.success("a", done()));
        assert!(!shown.contains("recovered"), "{shown}");
        let fail = |key| streaks.failed(&log, key, &failed);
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
