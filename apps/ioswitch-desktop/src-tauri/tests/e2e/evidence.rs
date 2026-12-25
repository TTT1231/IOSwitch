//! 受管终端的请求证据，以及 IP 和 DNS 检测的解析和判定。UDP 端点只作辅助观测。

use crate::verdict::Verdict::{self, *};
pub use ioswitch_desktop_lib::network::ipcheck::{
    DnsReply, Geo, Trace, parse_dns_reply, parse_geo, parse_trace,
};
pub use ioswitch_desktop_lib::network::rules::{REGIONS_EFFECTIVE, Region, region};
use ioswitch_desktop_lib::network::{Connection, Endpoint, UdpEndpoint, ipcheck};
use serde::{Deserialize, Serialize};
use std::net::{IpAddr, Ipv4Addr};

/// 把一次命令进程树的 UDP 本地端点整理成证据文本。UDP 无连接，
/// 这里没有远端目标；非回环/通配本地端点只作提示，不改变用例判定。
pub fn udp_evidence(udp: &Result<Vec<UdpEndpoint>, String>) -> String {
    match udp {
        Err(error) => format!("观测失败（{error}）"),
        Ok(rows) if rows.is_empty() => "未观察到进程树中的本地 UDP 端点（不含远端目标）".into(),
        Ok(rows) => {
            let endpoints = rows
                .iter()
                .map(|row| format!("PID {} → {}", row.pid, row.local))
                .collect::<Vec<_>>()
                .join("；");
            let outside: Vec<String> = rows
                .iter()
                .filter(|row| !row.local.ip().is_loopback())
                .map(|row| format!("PID {} → {}", row.pid, row.local))
                .collect();
            let mut lines = vec![format!("本地 UDP 端点（不含远端目标）：{endpoints}")];
            if !outside.is_empty() {
                lines.push(format!(
                    "提示：出现非回环/通配本地 UDP 端点（{}）；UDP 端点没有远端目标，不能据此判断线路或泄露。",
                    outside.join("；")
                ));
            }
            lines.join("\n")
        }
    }
}

/// 这些固定用例只发起外部 HTTPS 请求。出现额外 TCP 对端就不能证明只使用了 Listener。
pub fn check_listener(
    rows: Vec<Connection>,
    endpoint: Option<Endpoint>,
) -> Result<Vec<Connection>, String> {
    let at = endpoint.ok_or("档案已停止")?;
    if rows.is_empty() {
        return Err("没有采集到测试进程的 TCP 连接，无法核对线路".into());
    }
    for row in &rows {
        if row.peer != (Ipv4Addr::LOCALHOST, at.proxy_port).into() {
            let kind = if row.peer.ip().is_loopback() {
                "其他本机端口"
            } else {
                "非回环地址"
            };
            return Err(format!(
                "PID {} 连接了{kind}（端口 {}），请检查工具的代理设置",
                row.pid,
                row.peer.port()
            ));
        }
    }
    Ok(rows)
}

// ---------- IP 和 DNS 检测 ----------
//
// 出口地区来自 Cloudflare 的 `/cdn-cgi/trace`，DNS 服务器和它们的地区来自 IPLeak。
// 支持名单和返回内容的解析与桌面端共用，见 `network::ipcheck`。这里只解析受管 PowerShell
// 的输出并判定，所有请求都由受管 PowerShell 经档案线路发出。

/// 受管 PowerShell 里 curl 或 Node 的一次访问。收到响应头就记下状态码，
/// 之后传输中断再记下错误，所以 429 后正文中断仍算限流。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Attempt {
    pub status: u16,
    pub ms: u64,
    /// curl 每个地址单独启动，按本次连接的源端口核对同一域名的多次查询。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// 这次的正文，不写进报告。每次各留一份，重试后仍能用第一次看到的内容
    #[serde(skip)]
    pub body: String,
}

impl Attempt {
    /// 传输没有完成时算 0，正文不能用。
    pub fn status(&self) -> u16 {
        if self.error.is_none() { self.status } else { 0 }
    }
}

/// 一个地址的全部尝试。PowerShell 每个地址只请求一次，要不要重试由 Rust 按返回内容决定。
#[derive(Clone, Debug, Serialize)]
pub struct Fetched {
    pub url: String,
    pub attempts: Vec<Attempt>,
}

impl Fetched {
    pub fn missing(url: &str) -> Self {
        Self {
            url: url.into(),
            attempts: vec![],
        }
    }
    /// 最后一次尝试的状态码。传输没有完成时算 0，正文不能用。
    pub fn status(&self) -> u16 {
        self.attempts.last().map_or(0, Attempt::status)
    }
    /// 最后一次尝试的正文。
    pub fn body(&self) -> &str {
        self.attempts.last().map_or("", |a| a.body.as_str())
    }
    pub fn limited(&self) -> bool {
        self.attempts.iter().any(|a| a.status == 429)
    }
}

/// 受管 PowerShell 输出的一条。正文在尝试外面，空正文可能被序列化成 null。
#[derive(Deserialize)]
struct Row {
    url: String,
    attempts: Vec<Attempt>,
    #[serde(default)]
    body: Option<String>,
}

/// 逐条解析，一条坏了不影响其他地址。条数或顺序对不上才算整批没有结果。
pub fn parse_fetched(stdout: &str, urls: &[String]) -> Option<Vec<Fetched>> {
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(stdout.trim().trim_start_matches('\u{feff}')).ok()?;
    if rows.len() != urls.len() {
        return None;
    }
    rows.into_iter()
        .zip(urls)
        .map(|(row, url)| {
            if row["url"].as_str() != Some(url.as_str()) {
                return None;
            }
            let Ok(row) = serde_json::from_value::<Row>(row) else {
                return Some(Fetched::missing(url));
            };
            let mut fetched = Fetched {
                url: row.url,
                attempts: row.attempts,
            };
            if let Some(last) = fetched.attempts.last_mut() {
                last.body = row.body.unwrap_or_default();
            }
            Some(fetched)
        })
        .collect()
}

/// 一个地址的全部尝试合在一起：每次传输完整、会话一致的返回里的服务器都算，问题只看最后一次。
/// 重试不能丢掉第一次已经看到的服务器。
pub fn dns_reply(row: &Fetched, session: &str) -> DnsReply {
    DnsReply::merge(
        row.attempts
            .iter()
            .map(|a| parse_dns_reply(a.status(), &a.body, session)),
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cache {
    /// 本机缓存里有这些随机域名。
    Hit(Vec<String>),
    Clean,
    Unusable(String),
}

/// 只读 `Dnscache` 状态、`MaxCacheTtl` 和 CIM 定向查询的结果。
pub fn parse_cache(stdout: &str, domains: &[String]) -> Cache {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(stdout.trim()) else {
        return Cache::Unusable("缓存查询返回内容不对".into());
    };
    let mut hits = vec![];
    let mut problems = vec![];
    for domain in domains {
        let entry = value["entries"]
            .as_array()
            .and_then(|rows| rows.iter().find(|row| row["domain"] == domain.as_str()));
        match entry.map(|row| (row["count"].as_u64(), row["error"].as_str())) {
            Some((Some(0), None)) => {}
            Some((Some(_), None)) => hits.push(domain.clone()),
            _ => problems.push("缓存查询出错"),
        }
    }
    if !hits.is_empty() {
        return Cache::Hit(hits);
    }
    if value["service"].as_str() != Some("Running") {
        problems.push("Dnscache 服务没在运行");
    }
    match (value.get("max_ttl"), value["ttl_error"].is_null()) {
        (_, false) | (None, _) => problems.push("读不到 MaxCacheTtl"),
        (Some(serde_json::Value::Null), true) => {}
        (Some(ttl), true) if ttl.as_u64().is_some_and(|ttl| ttl >= 60) => {}
        _ => problems.push("MaxCacheTtl 小于 60 秒"),
    }
    problems.dedup();
    if problems.is_empty() {
        Cache::Clean
    } else {
        Cache::Unusable(problems.join("，"))
    }
}

/// 一个客户端访问一个网站得到的出口。
#[derive(Clone, Debug)]
pub struct Site {
    pub client: &'static str,
    pub host: String,
    pub trace: Option<Trace>,
    pub route_verified: bool,
    pub limited: bool,
    /// 实际请求了几次。
    pub attempts: usize,
}

pub type Judged = (Verdict, String);

/// 按客户端和网站分别判定，任一无效就不能算通过。
pub fn judge_sites(sites: &[Site]) -> Judged {
    let mut failed = vec![];
    let mut missing = vec![];
    let mut seen = vec![];
    for site in sites {
        let name = format!("{} {}", site.client, site.host);
        match site.trace.as_ref().map(|t| (t, region(&t.loc))) {
            Some((t, Region::Unsupported(_))) => failed.push(format!("{name}（{}）", t.loc)),
            Some((t, Region::Unknown)) => {
                missing.push(format!("{name}（{} 分不出是否支持）", t.loc))
            }
            Some((t, Region::Supported(_))) => {
                if !seen.contains(&t.loc) {
                    seen.push(t.loc.clone());
                }
            }
            None if site.limited => missing.push(format!("{name}（被限流）")),
            None if site.attempts > 1 => missing.push(format!("{name}（重试后仍无效）")),
            None if site.attempts == 1 => missing.push(format!("{name}（无效）")),
            None => missing.push(format!("{name}（没有请求结果）")),
        }
    }
    if !failed.is_empty() {
        (
            Failed,
            format!("不在支持地区：{}，数据来自 Cloudflare", failed.join("，")),
        )
    } else if !missing.is_empty() || sites.is_empty() {
        (
            Unexecuted,
            format!("没拿到有效结果：{}", missing.join("，")),
        )
    } else {
        (
            Passed,
            format!(
                "{} 个结果都在支持地区（{}），数据来自 Cloudflare",
                sites.len(),
                seen.join("、")
            ),
        )
    }
}

/// 看到基准出口的网站要有线路证据，且地区一致，否则单独经档案查询 IPLeak。
pub fn baseline_loc(exit: IpAddr, sites: &[Site]) -> Option<String> {
    if sites
        .iter()
        .any(|s| !s.route_verified && s.trace.as_ref().is_some_and(|t| t.ip == exit))
    {
        return None;
    }
    ipcheck::baseline_loc(exit, sites.iter().filter_map(|s| s.trace.as_ref()))
}

pub fn judge_profile(code: Option<&str>, source: &str) -> Judged {
    match code.map(|c| (c, region(c))) {
        Some((c, Region::Supported(_))) => (
            Passed,
            format!("档案出口在支持地区（{c}），数据来自 {source}"),
        ),
        Some((c, Region::Unsupported(_))) => (
            Failed,
            format!("档案出口不在支持地区（{c}），数据来自 {source}"),
        ),
        Some((c, Region::Unknown)) => (
            Unexecuted,
            format!("档案出口地区查不到（{c} 分不出是否支持）"),
        ),
        None => (Unexecuted, "档案出口地区查不到".into()),
    }
}

/// 一个客户端两次 `dnsdetection` 请求的结果。
#[derive(Clone, Debug)]
pub struct DnsSeen {
    pub client: &'static str,
    pub session: String,
    pub replies: Vec<DnsReply>,
}

impl DnsSeen {
    pub fn servers(&self) -> Vec<IpAddr> {
        let mut all = vec![];
        for ip in self.replies.iter().flat_map(|r| &r.servers) {
            if !all.contains(ip) {
                all.push(*ip);
            }
        }
        all
    }
}

/// 观测到的 DNS 服务器，两个客户端合并，每个地址只查一次。
pub fn dns_servers(seen: &[DnsSeen]) -> Vec<IpAddr> {
    let mut all = vec![];
    for ip in seen.iter().flat_map(DnsSeen::servers) {
        if !all.contains(&ip) {
            all.push(ip);
        }
    }
    all
}

pub fn judge_dns(seen: &[DnsSeen], geo: &[(IpAddr, Option<Geo>)]) -> Judged {
    let mut failed = vec![];
    let mut missing = vec![];
    for client in seen {
        for (i, reply) in client.replies.iter().enumerate() {
            if let Some(reason) = &reply.problem {
                missing.push(format!("{} 第 {} 次：{reason}", client.client, i + 1));
            }
        }
        if client.servers().is_empty() {
            missing.push(format!("{} 没有拿到本次会话的服务器", client.client));
        }
    }
    let servers = dns_servers(seen);
    let mut regions = vec![];
    for ip in &servers {
        let who: Vec<_> = seen
            .iter()
            .filter(|c| c.servers().contains(ip))
            .map(|c| c.client)
            .collect();
        let geo = geo
            .iter()
            .find(|(g, _)| g == ip)
            .and_then(|(_, g)| g.as_ref());
        let isp = geo.and_then(|g| g.isp.as_deref()).unwrap_or("运营商不明");
        match geo.map(|g| (g, region(&g.country))) {
            Some((g, Region::Unsupported(_))) => failed.push(format!(
                "{ip}（{}，{isp}，{} 看到）",
                g.country,
                who.join("、")
            )),
            Some((g, Region::Supported(_))) => {
                if !regions.contains(&g.country) {
                    regions.push(g.country.clone());
                }
            }
            Some((g, Region::Unknown)) => {
                missing.push(format!("{ip} 地区 {} 分不出是否支持", g.country))
            }
            None => missing.push(format!("{ip} 地区查不到")),
        }
    }
    if !failed.is_empty() {
        (
            Failed,
            format!(
                "有 DNS 服务器在不支持的地区，可能来自节点，也可能是本机解析了域名：{}，数据来自 IPLeak",
                failed.join("；")
            ),
        )
    } else if !missing.is_empty() || seen.is_empty() {
        (Unexecuted, missing.join("；"))
    } else {
        let v4 = servers.iter().filter(|ip| ip.is_ipv4()).count();
        (
            Passed,
            format!(
                "观测到的 DNS 服务器 {} 个（IPv4 {v4}，IPv6 {}）都在支持地区（{}），数据来自 IPLeak",
                servers.len(),
                servers.len() - v4,
                regions.join("、")
            ),
        )
    }
}

/// 缓存命中优先判失败，即使别的证据缺失。
pub fn judge_local(caches: &[(&'static str, Cache)], missing_logs: &[String]) -> Judged {
    let hits: Vec<_> = caches
        .iter()
        .filter_map(|(client, cache)| match cache {
            Cache::Hit(domains) => Some(format!("{client} {}", domains.join("、"))),
            _ => None,
        })
        .collect();
    if !hits.is_empty() {
        return (
            Failed,
            format!(
                "本机 DNS 缓存里出现了本次的随机域名，说明本机解析过它：{}",
                hits.join("；")
            ),
        );
    }
    let mut missing: Vec<String> = caches
        .iter()
        .filter_map(|(client, cache)| match cache {
            Cache::Unusable(reason) => Some(format!("{client} {reason}")),
            _ => None,
        })
        .collect();
    missing.extend(missing_logs.iter().cloned());
    if caches.is_empty() {
        missing.push("没有缓存证据".into());
    }
    if missing.is_empty() {
        (Passed, "未观察到本机解析记录".into())
    } else {
        (Unexecuted, missing.join("；"))
    }
}

/// 只提醒，不影响结果。
pub fn ip_notes(
    exit: IpAddr,
    profile: Option<&str>,
    sites: &[Site],
    geo: &[(IpAddr, Option<Geo>)],
    servers: &[IpAddr],
) -> Vec<String> {
    let mut notes = vec![];
    let mut homes = vec![];
    let mut add = |code: &str| {
        if let Region::Supported(home) = region(code)
            && !homes.contains(&home)
        {
            homes.push(home);
        }
    };
    profile.into_iter().for_each(&mut add);
    sites
        .iter()
        .filter_map(|s| s.trace.as_ref())
        .for_each(|t| add(&t.loc));
    geo.iter()
        .filter(|(ip, _)| servers.contains(ip))
        .filter_map(|(_, g)| g.as_ref())
        .for_each(|g| add(&g.country));
    if homes.len() > 1 {
        notes.push(format!(
            "跨地区（{}），建议用同一线路打开 IPPure、CleanIP 复测",
            homes.join("、")
        ));
    }
    let other: Vec<_> = sites
        .iter()
        .filter(|s| s.trace.as_ref().is_some_and(|t| t.ip != exit))
        .map(|s| format!("{} {}", s.client, s.host))
        .collect();
    if !other.is_empty() {
        notes.push(format!(
            "出口地址不一致，和基准出口不同：{}",
            other.join("、")
        ));
    }
    let v6: Vec<_> = sites
        .iter()
        .filter(|s| s.trace.as_ref().is_some_and(|t| t.ip.is_ipv6()))
        .map(|s| format!("{} {}", s.client, s.host))
        .collect();
    if !v6.is_empty() {
        notes.push(format!("这些网站看到的是 IPv6：{}", v6.join("、")));
    }
    notes.push("DNS 只有 IPLeak 一个来源；只代表 curl 和 Node 这一次的结果".into());
    notes
}

#[cfg(test)]
mod attribution {
    use super::*;

    fn connection(peer: &str) -> Connection {
        Connection {
            pid: 42,
            local_port: 51111,
            peer: peer.parse().unwrap(),
        }
    }

    #[test]
    fn empty_samples_and_extra_peers_cannot_pass() {
        let at = Some(Endpoint {
            proxy_port: 52001,
            controller_port: 52002,
            core_pid: 7,
        });
        let listener = connection("127.0.0.1:52001");
        assert!(check_listener(vec![listener], at).is_ok());
        assert!(check_listener(vec![], at).is_err());
        for other in [
            "127.0.0.1:52002",
            "127.0.0.1:7897",
            "192.0.2.1:443",
            "[2001:db8::1]:443",
        ] {
            assert!(check_listener(vec![listener, connection(other)], at).is_err());
        }
    }
}

#[cfg(test)]
mod observations {
    use super::*;

    #[test]
    fn udp_evidence_lists_local_endpoints_and_hints_non_loopback() {
        let empty: Result<Vec<UdpEndpoint>, String> = Ok(vec![]);
        assert!(udp_evidence(&empty).contains("未观察到"));

        let rows: Result<Vec<UdpEndpoint>, String> = Ok(vec![
            UdpEndpoint {
                pid: 7,
                local: "127.0.0.1:5353".parse().unwrap(),
            },
            UdpEndpoint {
                pid: 8,
                local: "0.0.0.0:5354".parse().unwrap(),
            },
        ]);
        let text = udp_evidence(&rows);
        assert!(text.contains(
            "本地 UDP 端点（不含远端目标）：PID 7 → 127.0.0.1:5353；PID 8 → 0.0.0.0:5354"
        ));
        assert!(text.contains("提示：出现非回环/通配本地 UDP 端点"));

        let failed: Result<Vec<UdpEndpoint>, String> = Err("GetExtendedUdpTable 失败".into());
        assert_eq!(
            udp_evidence(&failed),
            "观测失败（GetExtendedUdpTable 失败）"
        );
    }
}

#[cfg(test)]
mod ip_dns {
    use super::*;

    const SESSION: &str = "abcdefghijklmnopqrstuvwxyz0123456789abcd";

    fn site(client: &'static str, host: &str, trace: Option<(&str, &str)>) -> Site {
        Site {
            client,
            host: host.into(),
            route_verified: true,
            trace: trace.map(|(ip, loc)| Trace {
                ip: ip.parse().unwrap(),
                loc: loc.into(),
            }),
            limited: false,
            attempts: 1,
        }
    }

    fn ok(servers: &[IpAddr]) -> DnsReply {
        DnsReply {
            servers: servers.to_vec(),
            problem: None,
        }
    }

    fn bad(problem: &str) -> DnsReply {
        DnsReply::failed(problem)
    }

    fn geo(country: &str) -> Option<Geo> {
        Some(Geo {
            country: country.into(),
            place: None,
            isp: Some("Example".into()),
            asn: None,
            timezone: None,
        })
    }

    #[test]
    fn profile_region_uses_sites_only_when_they_agree() {
        let exit: IpAddr = "203.0.113.7".parse().unwrap();
        let mut same = [
            site("curl", "claude.ai", Some(("203.0.113.7", "TW"))),
            site("Node", "claude.ai", Some(("203.0.113.7", "TW"))),
            site("Node", "claude.com", Some(("2001:db8::7", "JP"))),
        ];
        assert_eq!(baseline_loc(exit, &same), Some("TW".into()));
        same[2].route_verified = false;
        assert_eq!(
            baseline_loc(exit, &same),
            Some("TW".into()),
            "不同出口不参与判断"
        );
        same[0].route_verified = false;
        assert_eq!(
            baseline_loc(exit, &same),
            None,
            "缺日志时不能直接认定出口地区"
        );
        let differ = [
            site("curl", "claude.ai", Some(("203.0.113.7", "TW"))),
            site("Node", "claude.ai", Some(("203.0.113.7", "JP"))),
        ];
        assert_eq!(baseline_loc(exit, &differ), None);
        let unseen = [site("curl", "claude.ai", Some(("2001:db8::7", "TW")))];
        assert_eq!(baseline_loc(exit, &unseen), None);

        assert_eq!(judge_profile(Some("TW"), "IPLeak").0, Passed);
        assert_eq!(judge_profile(Some("HK"), "IPLeak").0, Failed);
        assert_eq!(judge_profile(Some("UA"), "IPLeak").0, Failed);
        assert_eq!(judge_profile(None, "IPLeak").0, Unexecuted);
    }

    #[test]
    fn dns_region_merges_both_replies_and_keeps_failures() {
        let a: IpAddr = "172.70.32.18".parse().unwrap();
        let b: IpAddr = "2001:db8::53".parse().unwrap();
        let seen = |replies| DnsSeen {
            client: "curl",
            session: SESSION.into(),
            replies,
        };
        let both_ok = [seen(vec![ok(&[a]), ok(&[a, b])])];
        assert_eq!(dns_servers(&both_ok), vec![a, b]);
        let judged = judge_dns(&both_ok, &[(a, geo("TW")), (b, geo("JP"))]);
        assert_eq!(judged.0, Passed, "{}", judged.1);
        assert!(judged.1.contains("IPv4 1，IPv6 1"));
        // 不支持地区只出现在第二次返回里，也要判失败。
        let judged = judge_dns(&both_ok, &[(a, geo("TW")), (b, geo("HK"))]);
        assert_eq!(judged.0, Failed);
        assert!(judged.1.contains("不支持的地区"));
        assert!(!judged.1.contains("泄露"));
        assert_eq!(
            judge_dns(&both_ok, &[(a, geo("TW")), (b, None)]).0,
            Unexecuted
        );
        assert_eq!(
            judge_dns(&[seen(vec![ok(&[]), ok(&[])])], &[]).0,
            Unexecuted,
            "空结果"
        );
        let one_failed = [seen(vec![bad("返回的会话与本次不符"), ok(&[a])])];
        assert_eq!(judge_dns(&one_failed, &[(a, geo("TW"))]).0, Unexecuted);
        // 有失败时，即使别的证据缺失也判失败。
        let failed = [seen(vec![bad("HTTP 503"), ok(&[a])])];
        assert_eq!(judge_dns(&failed, &[(a, geo("HK"))]).0, Failed);
        // 合法地址和异常条目混在一起：都在支持地区时未执行，有不支持地区时仍失败。
        let partly = DnsReply {
            servers: vec![a],
            problem: Some("有 1 个服务器地址无效".into()),
        };
        let mixed = [seen(vec![partly.clone(), ok(&[a])])];
        assert_eq!(judge_dns(&mixed, &[(a, geo("TW"))]).0, Unexecuted);
        assert_eq!(judge_dns(&mixed, &[(a, geo("HK"))]).0, Failed);
    }

    #[test]
    fn transport_errors_and_empty_bodies_are_handled_per_request() {
        let urls: Vec<String> = ["https://a.test/", "https://b.test/", "https://c.test/"]
            .map(String::from)
            .to_vec();
        let out = r#"[
            {"url":"https://a.test/","attempts":[{"status":200,"ms":5,"error":"curl 18"}],"body":"ip=203.0.113.7\nloc=TW"},
            {"url":"https://b.test/","attempts":[{"status":302,"ms":6}],"body":null},
            {"url":"https://c.test/","attempts":[{"status":429,"ms":7,"error":"UND_ERR_SOCKET"}],"body":""}
        ]"#;
        let rows = parse_fetched(out, &urls).expect("空正文不能让整批解析失败");
        assert_eq!(rows[0].status(), 0, "传输中断的 200 不能用");
        assert_eq!(parse_trace(rows[0].status(), rows[0].body()), None);
        assert_eq!(rows[1].status(), 302);
        assert_eq!(rows[1].body(), "");
        assert!(rows[2].limited(), "收到 429 响应头后正文中断仍算限流");
        // 一条格式坏了，其余照常。
        let broken = out.replace(
            r#""attempts":[{"status":302,"ms":6}]"#,
            r#""attempts":"oops""#,
        );
        let rows = parse_fetched(&broken, &urls).unwrap();
        assert!(rows[1].attempts.is_empty());
        assert!(rows[2].limited());
    }

    #[test]
    fn invalid_sites_report_the_real_number_of_attempts() {
        let mut once = site("curl", "claude.ai", None);
        assert!(judge_sites(&[once.clone()]).1.contains("claude.ai（无效）"));
        once.attempts = 2;
        assert!(judge_sites(&[once.clone()]).1.contains("重试后仍无效"));
        once.attempts = 0;
        assert!(judge_sites(&[once]).1.contains("没有请求结果"));
        // 一个网站明确不支持，另一个没有结果：保留失败。
        let sites = [
            site("curl", "claude.ai", Some(("203.0.113.7", "HK"))),
            site("curl", "claude.com", None),
        ];
        assert_eq!(judge_sites(&sites).0, Failed);
    }

    #[test]
    fn local_cache_hit_fails_even_when_other_evidence_is_missing() {
        let domains = ["s-a.ipleak.net".to_string(), "s-b.ipleak.net".to_string()];
        let reply = |a: &str, b: &str, service: &str, ttl: &str| {
            format!(
                r#"{{"service":"{service}","max_ttl":{ttl},"entries":[{{"domain":"s-a.ipleak.net",{a}}},{{"domain":"s-b.ipleak.net",{b}}}]}}"#
            )
        };
        let clean = reply(r#""count":0"#, r#""count":0"#, "Running", "null");
        assert_eq!(parse_cache(&clean, &domains), Cache::Clean);
        assert_eq!(
            parse_cache(&clean.replace("null", "86400"), &domains),
            Cache::Clean
        );
        let hit = reply(r#""count":1"#, r#""count":0"#, "Running", "null");
        assert_eq!(
            parse_cache(&hit, &domains),
            Cache::Hit(vec![domains[0].clone()])
        );
        // 命中不管服务状态和其他域名的查询结果。
        let hit_broken = reply(r#""count":2"#, r#""error":"x""#, "Stopped", "1");
        assert!(matches!(parse_cache(&hit_broken, &domains), Cache::Hit(_)));
        for broken in [
            reply(r#""count":0"#, r#""error":"x""#, "Running", "null"),
            reply(r#""count":0"#, r#""count":0"#, "Stopped", "null"),
            reply(r#""count":0"#, r#""count":0"#, "Running", "30"),
            clean.replace(r#""max_ttl":null"#, r#""ttl_error":"denied""#),
            clean.replace("s-b.ipleak.net", "other"),
            clean.replace(r#""max_ttl":null,"#, ""),
            "not json".into(),
        ] {
            assert!(
                matches!(parse_cache(&broken, &domains), Cache::Unusable(_)),
                "{broken}"
            );
        }

        let hit = Cache::Hit(vec![domains[0].clone()]);
        let unusable = Cache::Unusable("缓存查询出错".into());
        assert_eq!(
            judge_local(
                &[("curl", hit.clone()), ("Node", unusable.clone())],
                &["日志缺失".into()]
            )
            .0,
            Failed
        );
        assert_eq!(
            judge_local(&[("curl", Cache::Clean), ("Node", Cache::Clean)], &[]).0,
            Passed
        );
        assert_eq!(
            judge_local(&[("curl", Cache::Clean), ("Node", unusable)], &[]).0,
            Unexecuted
        );
        assert_eq!(
            judge_local(&[("curl", Cache::Clean)], &["日志缺失".into()]).0,
            Unexecuted
        );
        let passed = judge_local(&[("curl", Cache::Clean)], &[]).1;
        assert_eq!(passed, "未观察到本机解析记录");
    }

    #[test]
    fn sites_are_judged_per_client_and_site() {
        let hosts = ["claude.ai", "claude.com", "api.anthropic.com"];
        let all = |loc: &'static str| {
            ["curl", "Node"]
                .into_iter()
                .flat_map(|c| hosts.map(|h| site(c, h, Some(("203.0.113.7", loc)))))
                .collect::<Vec<_>>()
        };
        assert_eq!(judge_sites(&all("TW")).0, Passed);
        let mut node_missing = all("TW");
        node_missing
            .iter_mut()
            .find(|s| s.client == "Node" && s.host == "claude.com")
            .unwrap()
            .trace = None;
        assert_eq!(
            judge_sites(&node_missing).0,
            Unexecuted,
            "curl 正常、Node 有一个网站无效"
        );
        let mut limited = all("TW");
        limited[0].trace = None;
        limited[0].limited = true;
        assert!(judge_sites(&limited).1.contains("限流"));
        let mut failed = node_missing.clone();
        failed[1].trace = Some(Trace {
            ip: "203.0.113.7".parse().unwrap(),
            loc: "HK".into(),
        });
        assert_eq!(judge_sites(&failed).0, Failed, "失败优先");
        assert_eq!(judge_sites(&all("UA")).0, Failed);
        assert_eq!(judge_sites(&[]).0, Unexecuted);
    }

    #[test]
    fn cross_region_and_ipv6_only_add_notes() {
        let exit: IpAddr = "203.0.113.7".parse().unwrap();
        let sites = [
            site("curl", "claude.ai", Some(("203.0.113.7", "TW"))),
            site("Node", "claude.com", Some(("2001:db8::7", "JP"))),
        ];
        assert_eq!(judge_sites(&sites).0, Passed);
        let dns: IpAddr = "172.70.32.18".parse().unwrap();
        let notes = ip_notes(exit, Some("TW"), &sites, &[(dns, geo("US"))], &[dns]);
        assert!(notes.iter().any(|n| n.contains("跨地区（TW、JP、US）")));
        assert!(
            notes
                .iter()
                .any(|n| n.contains("出口地址不一致") && n.contains("Node claude.com"))
        );
        assert!(notes.iter().any(|n| n.contains("IPv6：Node claude.com")));
        assert!(notes.last().unwrap().contains("DNS 只有 IPLeak 一个来源"));
        let quiet = ip_notes(exit, Some("TW"), &sites[..1], &[], &[]);
        assert_eq!(quiet.len(), 1);
    }

    #[test]
    fn fetched_rows_must_match_the_requested_urls() {
        let urls = ["https://a.test/".to_string(), "https://b.test/".to_string()];
        let out = r#"[{"url":"https://a.test/","attempts":[{"status":503,"ms":5},{"status":200,"ms":6}],"body":"x"},{"url":"https://b.test/","attempts":[{"status":429,"ms":7}],"body":""}]"#;
        let rows = parse_fetched(out, &urls).unwrap();
        assert_eq!(rows[0].status(), 200);
        assert!(rows[1].limited());
        assert!(parse_fetched(out, &urls[..1]).is_none());
        assert!(parse_fetched("", &urls).is_none());
        assert!(
            !serde_json::to_string(&rows[0])
                .unwrap()
                .contains("\"body\""),
            "报告不存返回内容"
        );
    }
}
