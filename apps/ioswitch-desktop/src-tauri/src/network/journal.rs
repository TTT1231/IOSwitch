//! 网络日志里写什么。内核的输出里有用户访问的网站，只在这里认出是哪一类问题，原文不留。

use std::{cell::Cell, time::Instant};

use ioswitch_log::{Category, Event, Id, Level, Log, Outcome, Value};

use super::{Error, config, error_class, reason::Reason};
use ioswitch_terminal::fence::Problem;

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

/// 断网保护失效了
pub(super) fn fence_lost(problem: &Problem) -> Event {
    let code = match problem {
        Problem::Missing => "rules_missing",
        Problem::Open => "direct_connection_possible",
        Problem::Failed(_) => "rules_unreadable",
        Problem::Unfinished => "probe_unfinished",
    };
    Event::new(
        Category::Security,
        Level::Critical,
        "fence",
        "fence_lost",
        "Network fence is no longer effective",
    )
    .safety(ioswitch_log::Safety::ProtectionError)
    .code(code)
}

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
    use super::*;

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
