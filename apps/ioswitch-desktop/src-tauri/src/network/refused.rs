//! 内核按规则拒绝的请求。只有命中安全规则的才写目标，其余的只写类别：
//! 暂停转发、节点没了时被拒绝的，就是用户平常访问的网站。

use std::{
    collections::HashSet,
    path::Path,
    time::{Duration, Instant},
};

use ioswitch_log::{Category, Event, Level, Safety, Value};
use ioswitch_terminal::lan;

use super::{config, journal, process, trackers};

/// 隔这么久重新计下面两个数
const WINDOW: Duration = Duration::from_secs(5 * 60);
/// 写出来的目标最多这么多个，扫描局域网的程序会一次连几万个
const TARGETS: usize = 100;
/// 最多查这么多次是哪个程序。每次要读一遍系统的连接表，不能拖住内核的输出
const LOOKUPS: usize = 500;

/// 被哪一类规则拒绝的
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reason {
    Ipv6,
    /// 连 IOSwitch 自己或者其他本机代理的端口
    LocalProxy,
    Lan,
    /// 局域网里的 DNS
    LanDns,
    /// 组播这些没有用处的地址
    Reserved,
    Tracker,
    Telemetry,
    /// 出口还没核对过
    Paused,
    /// 节点不在订阅里了
    NoNode,
}

#[derive(Debug, PartialEq, Eq)]
struct Refused<'a> {
    reason: Reason,
    protocol: &'static str,
    /// 程序用的本机端口
    source: Option<u16>,
    host: &'a str,
    port: Option<u16>,
    /// 规则括号里的内容
    rule: &'a str,
}

/// 认出内核输出里被规则拒绝的一行，例如
/// `[TCP] 127.0.0.1:51716 --> 192.168.1.2:22 match AND(((Network,tcp) && (IPCIDR,192.168.0.0/16))) using REJECT`
fn read(line: &str) -> Option<Refused<'_>> {
    let (head, rest) = line.split_once(" --> ")?;
    let (protocol, source) = match head.rsplit_once("[TCP] ") {
        Some((_, source)) => ("tcp", source),
        None => ("udp", head.rsplit_once("[UDP] ")?.1),
    };
    let (target, rest) = rest.split_once(" match ")?;
    let (rule, route) = rest
        .trim_end()
        .trim_end_matches('"')
        .rsplit_once(" using ")?;
    let (host, port) = target.rsplit_once(':')?;
    let (kind, inside) = rule.split_once('(').unwrap_or((rule, ""));
    let inside = inside.strip_suffix(')').unwrap_or(inside);
    let reason = match route {
        "REJECT" => reason(kind, inside)?,
        route if route.ends_with("[REJECT]") => Reason::NoNode,
        _ => return None,
    };
    Some(Refused {
        reason,
        protocol,
        source: source
            .rsplit_once(':')
            .and_then(|(_, port)| port.parse().ok()),
        host: host.trim_matches(['[', ']']),
        port: port.parse().ok(),
        rule: inside,
    })
}

/// 规则写在 `base.yaml` 和 `config.rs` 里，认不出的不记
fn reason(kind: &str, inside: &str) -> Option<Reason> {
    let lan = |inside: &str| {
        let mut nets = lan::RANGES.iter();
        nets.any(|net| inside.contains(&format!("{}/{}", net.ip, net.prefix)))
    };
    Some(match kind {
        "IPCIDR" if inside == "::/0" => Reason::Ipv6,
        "IPCIDR" if lan(inside) => Reason::Lan,
        "IPCIDR" => Reason::Reserved,
        "RuleSet" if inside == config::TRACKERS => Reason::Tracker,
        "DomainSuffix" if matches!(inside, "local" | "home.arpa") => Reason::Lan,
        "DomainSuffix" | "DomainRegex" => Reason::Telemetry,
        "AND" if inside.contains(config::GATE) => Reason::Paused,
        "AND" if inside.contains("(Network,tcp)") && lan(inside) => Reason::Lan,
        "AND" if inside.contains("(DstPort,") && lan(inside) => Reason::LanDns,
        "AND" if inside.contains("(DstPort,") => Reason::LocalProxy,
        _ => return None,
    })
}

/// 统计和遥测的目标只写规则里的名字，完整的域名可能看得出在用哪个网站
fn collector(refused: &Refused<'_>) -> Value {
    match refused.reason {
        Reason::Tracker => trackers::listed(refused.host).into(),
        _ if refused.rule.contains("sentry") => "sentry.io".into(),
        _ if refused.rule.contains("datadog") => "datadoghq.com".into(),
        _ => Value::domain(refused.rule),
    }
}

/// 一个内核的
pub(super) struct Refusals {
    profile: String,
    proxy_port: u16,
    since: Instant,
    targets: HashSet<String>,
    lookups: usize,
}

impl Refusals {
    pub fn new(profile: &str, proxy_port: u16) -> Self {
        Self {
            profile: profile.into(),
            proxy_port,
            since: Instant::now(),
            targets: HashSet::new(),
            lookups: 0,
        }
    }

    /// 这一行说的是被规则拒绝的，就写成一条日志
    pub fn see(&mut self, line: &str) -> Option<Event> {
        let refused = read(line)?;
        if self.since.elapsed() >= WINDOW {
            self.since = Instant::now();
            self.targets.clear();
            self.lookups = 0;
        }
        Some(journal::of(self.event(&refused), &self.profile))
    }

    fn event(&mut self, refused: &Refused<'_>) -> Event {
        let refusal = |code| {
            let event = journal::event(
                Level::Info,
                "core",
                "request_refused",
                "A request was refused because there was no usable route",
            );
            event.code(code)
        };
        let reason = match refused.reason {
            Reason::Paused => return refusal("forwarding_paused"),
            Reason::NoNode => return refusal("node_missing"),
            Reason::Ipv6 => "ipv6",
            Reason::LocalProxy => "local_proxy",
            Reason::Lan => "lan",
            Reason::LanDns => "lan_dns",
            Reason::Reserved => "reserved_address",
            Reason::Tracker => "tracker",
            Reason::Telemetry => "telemetry",
        };
        let blocked = Event::new(
            Category::Security,
            Level::Info,
            "core",
            "request_blocked",
            "A request was blocked by a protection rule",
        )
        .safety(Safety::Blocked)
        .detail("reason", reason);
        if matches!(refused.reason, Reason::Tracker | Reason::Telemetry) {
            return blocked.detail("target", collector(refused));
        }
        let blocked = blocked
            .detail("protocol", refused.protocol)
            .detail("program", self.program(refused));
        if !self.targets.contains(refused.host) {
            if self.targets.len() >= TARGETS {
                return blocked.detail("target_omitted", true);
            }
            self.targets.insert(refused.host.into());
        }
        let target = match refused.host.parse() {
            Ok(ip) => Value::ip(ip),
            Err(_) => Value::domain(refused.host),
        };
        blocked
            .detail("target", target)
            .detail("port", refused.port)
    }

    /// 内核刚拒绝，程序那头多半还没关，能从系统的连接表里查到。来不及的就不知道
    fn program(&mut self, refused: &Refused<'_>) -> Value {
        if self.lookups >= LOOKUPS {
            return Value::UNKNOWN;
        }
        self.lookups += 1;
        refused
            .source
            .and_then(|port| process::client_of(port, self.proxy_port))
            .and_then(process::process_name)
            .map_or(Value::UNKNOWN, |name| Value::program(Path::new(&name)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(target: &str, rule: &str, route: &str) -> String {
        format!(
            r#"time="2027-01-02T12:10:48+08:00" level=info msg="[TCP] 127.0.0.1:9 --> {target} match {rule} using {route}""#
        )
    }

    /// 左边是内核 v1.19.36 真的写出来的
    #[test]
    fn only_protection_rules_name_the_target() {
        let gate = "AND(((NOT,(!(RuleSet,ioswitch-gate))) && (NOT,(!(Domain,api.ipify.org)))))";
        let blocked = [
            ("[2001:db8::1]:443", "IPCIDR(::/0)", "ipv6", "2001:db8::1"),
            (
                "localhost:47812",
                "AND(((DstPort,47811/47812) && (Domain,localhost)))",
                "local_proxy",
                "localhost",
            ),
            (
                "127.0.0.1:47812",
                "AND(((DstPort,47811/47812) && (IPCIDR,127.0.0.0/8)))",
                "local_proxy",
                "127.0.0.1",
            ),
            ("nas.local:80", "DomainSuffix(local)", "lan", "nas.local"),
            (
                "192.168.77.1:53",
                "AND(((DstPort,53/853) && (IPCIDR,192.168.0.0/16)))",
                "lan_dns",
                "192.168.77.1",
            ),
            (
                "192.168.77.1:22",
                "AND(((Network,tcp) && (IPCIDR,192.168.0.0/16)))",
                "lan",
                "192.168.77.1",
            ),
            // 网页版的
            (
                "192.168.77.1:80",
                "IPCIDR(192.168.0.0/16)",
                "lan",
                "192.168.77.1",
            ),
            (
                "224.0.0.1:80",
                "IPCIDR(224.0.0.0/4)",
                "reserved_address",
                "224.0.0.1",
            ),
            (
                "private.google-analytics.com:443",
                "RuleSet(ioswitch-trackers)",
                "tracker",
                "google-analytics.com",
            ),
            (
                "private.statsigapi.net:80",
                "DomainSuffix(statsigapi.net)",
                "telemetry",
                "statsigapi.net",
            ),
            (
                "o12.ingest.sentry.io:80",
                r"DomainRegex(^o[0-9]+\\.ingest\\.([a-z][a-z]\\.)?sentry\\.io$)",
                "telemetry",
                "sentry.io",
            ),
        ];
        let mut refusals = Refusals::new("p1", 1);
        for (target, rule, reason, named) in blocked {
            let event = refusals.see(&line(target, rule, "REJECT")).unwrap();
            let shown = format!("{event:?}");
            for part in ["request_blocked", reason, named] {
                assert!(shown.contains(&format!("{part:?}")), "{part}：{shown}");
            }
            assert!(!shown.contains("private"), "{shown}");
        }
        let refused = [
            (gate, "REJECT", "forwarding_paused"),
            ("Match", "profile-proxy[REJECT]", "node_missing"),
        ];
        for (rule, route, code) in refused {
            let event = refusals
                .see(&line("private.test:443", rule, route))
                .unwrap();
            let shown = format!("{event:?}");
            assert!(shown.contains(&format!("{code:?}")), "{shown}");
            assert!(!shown.contains("private"), "{shown}");
        }
        for (rule, route) in [
            ("Match", "profile-proxy"),
            ("Match", "profile-proxy[我的节点]"),
            ("RuleSet(ioswitch-trusted)", "DIRECT"),
            // 认不出为什么拒绝的不记
            ("Match", "REJECT"),
        ] {
            let found = refusals.see(&line("private.test:443", rule, route));
            assert!(found.is_none(), "{found:?}");
        }
    }

    /// 模板里的每条拒绝规则都认得出，新加的不会漏
    #[test]
    fn every_rule_in_the_template_is_known() {
        let rules = include_str!("base.yaml").lines();
        let rules = rules.filter_map(|line| line.trim().strip_prefix("- "));
        let mut count = 0;
        for rule in rules {
            let rule = rule.trim_matches(['\'', '"']);
            let Some(rest) = rule
                .strip_suffix(",no-resolve")
                .unwrap_or(rule)
                .strip_suffix(",REJECT")
            else {
                continue;
            };
            let Some((kind, inside)) = rest.split_once(',') else {
                assert_eq!(rest, "MATCH");
                continue;
            };
            let kind = match kind {
                "IP-CIDR" | "IP-CIDR6" => "IPCIDR",
                "DOMAIN-SUFFIX" => "DomainSuffix",
                "DOMAIN-REGEX" => "DomainRegex",
                other => panic!("没见过的规则 {other}"),
            };
            assert!(reason(kind, inside).is_some(), "{rule}");
            count += 1;
        }
        assert!(count > 20, "只读到 {count} 条");
    }

    /// 扫描局域网的程序不会把日志撑大
    #[test]
    fn a_scan_does_not_fill_the_log() {
        let mut refusals = Refusals::new("p1", 1);
        let kinds: HashSet<_> = (0..1000)
            .map(|at| {
                let target = format!("10.0.{}.{}:22", at / 256, at % 256);
                let rule = "AND(((Network,tcp) && (IPCIDR,10.0.0.0/8)))";
                let event = refusals.see(&line(&target, rule, "REJECT")).unwrap();
                let shown = format!("{event:?}");
                shown.split_once("details").unwrap().1.to_string()
            })
            .collect();
        assert_eq!(kinds.len(), TARGETS + 1);
    }
}
