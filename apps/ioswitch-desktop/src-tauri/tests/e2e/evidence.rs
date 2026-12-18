//! 受管终端的请求证据，以及 IP 和 DNS 检测的解析和判定。UDP 端点只作辅助观测。

use crate::verdict::Verdict::{self, *};
use ioswitch_desktop_lib::network::{Connection, Endpoint, UdpEndpoint};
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
// 这里只解析和判定，所有请求都由受管 PowerShell 经档案线路发出。

/// 照 Anthropic 支持地区（https://www.anthropic.com/legal/supported-regions）抄写，
/// 官网更新后手动改。乌克兰只支持部分地区，`loc` 分不出来，单独处理。
pub const REGIONS_EFFECTIVE: &str = "2026-11-12";
const SUPPORTED: &[&str] = &[
    "AL", "DZ", "AD", "AO", "AG", "AR", "AM", "AU", "AT", "AZ", "BS", "BH", "BD", "BB", "BE", "BZ",
    "BJ", "BT", "BO", "BA", "BW", "BR", "BN", "BG", "BF", "BI", "CV", "KH", "CM", "CA", "CF", "TD",
    "CL", "CO", "KM", "CG", "CD", "CR", "CI", "HR", "CY", "CZ", "DK", "DJ", "DM", "DO", "EC", "EG",
    "SV", "GQ", "ER", "EE", "SZ", "ET", "FJ", "FI", "FR", "GA", "GM", "GE", "DE", "GH", "GR", "GD",
    "GT", "GN", "GW", "GY", "HT", "HN", "HU", "IS", "IN", "ID", "IQ", "IE", "IL", "IT", "JM", "JP",
    "JO", "KZ", "KE", "KI", "KW", "KG", "LA", "LV", "LB", "LS", "LR", "LY", "LI", "LT", "LU", "MG",
    "MW", "MY", "MV", "ML", "MT", "MH", "MR", "MU", "MX", "FM", "MD", "MC", "MN", "ME", "MA", "MZ",
    "NA", "NR", "NP", "NL", "NZ", "NI", "NE", "NG", "MK", "NO", "OM", "PK", "PW", "PS", "PA", "PG",
    "PY", "PE", "PH", "PL", "PT", "QA", "RO", "RW", "KN", "LC", "VC", "WS", "SM", "ST", "SA", "SN",
    "RS", "SC", "SL", "SG", "SK", "SI", "SO", "SB", "ZA", "KR", "SS", "ES", "LK", "SD", "SR", "SE",
    "CH", "TW", "TJ", "TZ", "TH", "TL", "TG", "TO", "TT", "TN", "TR", "TM", "TV", "UG", "AE", "GB",
    "US", "UY", "UZ", "VU", "VA", "VN", "ZM", "ZW",
];
/// 已列国家的属地和附属地也算支持，按所属国家算。
const TERRITORIES: &[(&str, &str)] = &[
    ("PR", "US"),
    ("GU", "US"),
    ("VI", "US"),
    ("AS", "US"),
    ("MP", "US"),
    ("UM", "US"),
    ("GI", "GB"),
    ("BM", "GB"),
    ("KY", "GB"),
    ("VG", "GB"),
    ("AI", "GB"),
    ("MS", "GB"),
    ("TC", "GB"),
    ("FK", "GB"),
    ("SH", "GB"),
    ("IO", "GB"),
    ("GS", "GB"),
    ("PN", "GB"),
    ("GG", "GB"),
    ("JE", "GB"),
    ("IM", "GB"),
    ("GF", "FR"),
    ("GP", "FR"),
    ("MQ", "FR"),
    ("RE", "FR"),
    ("YT", "FR"),
    ("PM", "FR"),
    ("BL", "FR"),
    ("MF", "FR"),
    ("WF", "FR"),
    ("PF", "FR"),
    ("NC", "FR"),
    ("TF", "FR"),
    ("AW", "NL"),
    ("CW", "NL"),
    ("SX", "NL"),
    ("BQ", "NL"),
    ("GL", "DK"),
    ("FO", "DK"),
    ("SJ", "NO"),
    ("BV", "NO"),
    ("AX", "FI"),
    ("CX", "AU"),
    ("CC", "AU"),
    ("NF", "AU"),
    ("HM", "AU"),
    ("CK", "NZ"),
    ("NU", "NZ"),
    ("TK", "NZ"),
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Region {
    /// 支持，值为所属国家。
    Supported(String),
    Unsupported(String),
    /// 查不到，或分不出是否支持。
    Unknown,
}

fn country_code(code: &str) -> Option<String> {
    let code = code.trim().to_ascii_uppercase();
    (code.len() == 2 && code.bytes().all(|b| b.is_ascii_uppercase()) && code != "XX")
        .then_some(code)
}

pub fn region(code: &str) -> Region {
    let Some(code) = country_code(code) else {
        return Region::Unknown;
    };
    if code == "UA" {
        return Region::Unknown;
    }
    let home = TERRITORIES
        .iter()
        .find(|(t, _)| *t == code)
        .map_or(code.as_str(), |(_, home)| home);
    if SUPPORTED.contains(&home) {
        Region::Supported(home.into())
    } else {
        Region::Unsupported(code)
    }
}

/// 受管 PowerShell 里 curl 或 Node 的一次访问。收到响应头就记下状态码，
/// 之后传输中断再记下错误，所以 429 后正文中断仍算限流。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Attempt {
    pub status: u16,
    pub ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// 一个地址的全部尝试。PowerShell 每个地址只请求一次，要不要重试由 Rust 按返回内容决定。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Fetched {
    pub url: String,
    pub attempts: Vec<Attempt>,
    /// 最后一次尝试的正文。空正文可能被序列化成 null。
    #[serde(default, skip_serializing)]
    pub body: Option<String>,
}

impl Fetched {
    pub fn missing(url: &str) -> Self {
        Self {
            url: url.into(),
            attempts: vec![],
            body: None,
        }
    }
    /// 最后一次尝试的状态码。传输没有完成时算 0，正文不能用。
    pub fn status(&self) -> u16 {
        self.attempts
            .last()
            .filter(|a| a.error.is_none())
            .map_or(0, |a| a.status)
    }
    pub fn body(&self) -> &str {
        self.body.as_deref().unwrap_or_default()
    }
    pub fn limited(&self) -> bool {
        self.attempts.iter().any(|a| a.status == 429)
    }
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
            Some(serde_json::from_value(row).unwrap_or_else(|_| Fetched::missing(url)))
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Trace {
    pub ip: IpAddr,
    pub loc: String,
}

/// 只认 HTTP 200 且同时有有效 `ip` 和 `loc` 的结果。人机验证页、错误页、`loc=XX` 都算没返回。
pub fn parse_trace(status: u16, body: &str) -> Option<Trace> {
    if status != 200 {
        return None;
    }
    let field = |key: &str| {
        body.lines()
            .find_map(|line| line.trim().strip_prefix(key)?.strip_prefix('='))
            .map(str::trim)
    };
    Some(Trace {
        ip: field("ip")?.parse().ok()?,
        loc: country_code(field("loc")?)?,
    })
}

/// 一次 `dnsdetection` 请求看到的服务器。有问题时仍保留能判定的地址。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct DnsReply {
    pub servers: Vec<IpAddr>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

impl DnsReply {
    fn failed(problem: impl Into<String>) -> Self {
        Self {
            servers: vec![],
            problem: Some(problem.into()),
        }
    }
}

/// IPLeak `dnsdetection` 的返回。会话必须和本次一致，否则一个地址都不用。
/// 列表里有无效条目时，其余地址照常判定，无效条目算缺证据。
pub fn parse_dns_reply(status: u16, body: &str, session: &str) -> DnsReply {
    if status != 200 {
        return DnsReply::failed(if status == 0 {
            "传输没有完成".into()
        } else {
            format!("HTTP {status}")
        });
    }
    let Ok(value) = serde_json::from_str::<serde_json::Value>(body) else {
        return DnsReply::failed("返回内容不是 JSON");
    };
    if value["session"].as_str() != Some(session) {
        return DnsReply::failed("返回的会话与本次不符");
    }
    let keys: Vec<Option<&str>> = match &value["ip"] {
        serde_json::Value::Object(map) => map.keys().map(|k| Some(k.as_str())).collect(),
        serde_json::Value::Array(items) => items.iter().map(|v| v.as_str()).collect(),
        serde_json::Value::Null => vec![],
        _ => return DnsReply::failed("服务器列表格式不对"),
    };
    let mut reply = DnsReply::default();
    let mut bad = 0;
    for key in keys {
        match key.and_then(|k| k.parse::<IpAddr>().ok()) {
            Some(ip) if !reply.servers.contains(&ip) => reply.servers.push(ip),
            Some(_) => {}
            None => bad += 1,
        }
    }
    if bad > 0 {
        reply.problem = Some(format!("有 {bad} 个服务器地址无效"));
    }
    reply
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Geo {
    pub country: String,
    pub isp: Option<String>,
}

/// IPLeak `json/<IP>` 的返回。地址必须和查询的一致，且有有效的国家代码。
pub fn parse_geo(status: u16, body: &str, ip: IpAddr) -> Option<Geo> {
    if status != 200 {
        return None;
    }
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    if value["ip"].as_str()?.parse::<IpAddr>().ok()? != ip {
        return None;
    }
    Some(Geo {
        country: country_code(value["country_code"].as_str()?)?,
        isp: ["isp_name", "isp", "org"]
            .iter()
            .find_map(|key| value[*key].as_str())
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned),
    })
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
    match (&value["max_ttl"], value["ttl_error"].is_null()) {
        (_, false) => problems.push("读不到 MaxCacheTtl"),
        (serde_json::Value::Null, true) => {}
        (ttl, true) if ttl.as_u64().is_some_and(|ttl| ttl >= 60) => {}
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
    pub limited: bool,
    /// 实际请求了几次。
    pub attempts: usize,
}

pub type Judged = (Verdict, String);

/// 8 个结果按客户端和网站分别判定，任一无效就不能算通过。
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

/// 看到档案基准出口的网站给的 `loc` 都一致时直接用，否则要查 IPLeak。
pub fn baseline_loc(exit: IpAddr, sites: &[Site]) -> Option<String> {
    let mut locs = sites
        .iter()
        .filter_map(|s| s.trace.as_ref())
        .filter(|t| t.ip == exit)
        .map(|t| t.loc.clone());
    let first = locs.next()?;
    locs.all(|loc| loc == first).then_some(first)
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
    notes.push("ECS 未检测；DNS 只有 IPLeak 一个来源；只代表 curl 和 Node 这一次的结果".into());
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
            isp: Some("Example".into()),
        })
    }

    #[test]
    fn regions_follow_the_published_list() {
        assert_eq!(SUPPORTED.len(), 184, "官网 185 项，乌克兰单独处理");
        let mut unique = SUPPORTED.to_vec();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), SUPPORTED.len());
        assert_eq!(region("TW"), Region::Supported("TW".into()));
        assert_eq!(region("jp"), Region::Supported("JP".into()));
        assert_eq!(
            region("PR"),
            Region::Supported("US".into()),
            "属地按所属国家算"
        );
        assert_eq!(region("GL"), Region::Supported("DK".into()));
        assert_eq!(region("HK"), Region::Unsupported("HK".into()));
        assert_eq!(region("CN"), Region::Unsupported("CN".into()));
        assert_eq!(region("UA"), Region::Unknown, "分不出克里米亚等地区");
        for bad in ["XX", "", "T", "TWN", "1A"] {
            assert_eq!(region(bad), Region::Unknown, "{bad}");
        }
        assert!(
            TERRITORIES
                .iter()
                .all(|(t, home)| !SUPPORTED.contains(t) && SUPPORTED.contains(home))
        );
    }

    #[test]
    fn trace_needs_status_ip_and_loc() {
        let body = "fl=1\nh=claude.ai\nip=203.0.113.7\nts=1\nloc=TW\ncolo=TPE\n";
        assert_eq!(
            parse_trace(200, body),
            Some(Trace {
                ip: "203.0.113.7".parse().unwrap(),
                loc: "TW".into()
            })
        );
        let v6 = parse_trace(200, &body.replace("203.0.113.7", "2001:db8::7")).unwrap();
        assert!(v6.ip.is_ipv6());
        assert_eq!(parse_trace(403, body), None);
        assert_eq!(
            parse_trace(200, &body.replace("ip=203.0.113.7\n", "")),
            None
        );
        assert_eq!(parse_trace(200, &body.replace("loc=TW\n", "")), None);
        assert_eq!(parse_trace(200, &body.replace("loc=TW", "loc=XX")), None);
        assert_eq!(
            parse_trace(200, &body.replace("203.0.113.7", "not-an-ip")),
            None
        );
        assert_eq!(
            parse_trace(200, "<html><title>Just a moment...</title></html>"),
            None
        );
    }

    #[test]
    fn profile_region_uses_sites_only_when_they_agree() {
        let exit: IpAddr = "203.0.113.7".parse().unwrap();
        let same = [
            site("curl", "claude.ai", Some(("203.0.113.7", "TW"))),
            site("Node", "claude.ai", Some(("203.0.113.7", "TW"))),
            site("Node", "chatgpt.com", Some(("2001:db8::7", "JP"))),
        ];
        assert_eq!(baseline_loc(exit, &same), Some("TW".into()));
        let differ = [
            site("curl", "claude.ai", Some(("203.0.113.7", "TW"))),
            site("Node", "claude.ai", Some(("203.0.113.7", "JP"))),
        ];
        assert_eq!(baseline_loc(exit, &differ), None);
        let unseen = [site("curl", "claude.ai", Some(("2001:db8::7", "TW")))];
        assert_eq!(baseline_loc(exit, &unseen), None);

        let body = r#"{"ip":"203.0.113.7","country_code":"TW","isp_name":"Example"}"#;
        assert_eq!(parse_geo(200, body, exit), geo("TW"));
        assert_eq!(
            parse_geo(200, body, "203.0.113.8".parse().unwrap()),
            None,
            "地址不符"
        );
        assert_eq!(parse_geo(200, &body.replace("TW", "XX"), exit), None);
        assert_eq!(parse_geo(429, body, exit), None);
        assert_eq!(judge_profile(Some("TW"), "IPLeak").0, Passed);
        assert_eq!(judge_profile(Some("HK"), "IPLeak").0, Failed);
        assert_eq!(judge_profile(Some("UA"), "IPLeak").0, Unexecuted);
        assert_eq!(judge_profile(None, "IPLeak").0, Unexecuted);
    }

    #[test]
    fn ipleak_replies_must_match_the_session() {
        let reply = |ips: &str| format!(r#"{{"ip":{{{ips}}},"session":"{SESSION}"}}"#);
        let parse = |body: &str| parse_dns_reply(200, body, SESSION);
        let v4 = reply(r#""172.70.32.18":1"#);
        assert_eq!(parse(&v4).servers.len(), 1);
        let mixed = reply(r#""172.70.32.18":1,"2001:db8::53":2"#);
        assert_eq!(
            parse(&mixed),
            ok(&[
                "172.70.32.18".parse().unwrap(),
                "2001:db8::53".parse().unwrap()
            ])
        );
        assert!(parse(&reply(r#""2001:db8::53":1"#)).servers[0].is_ipv6());
        assert_eq!(parse(&reply("")), ok(&[]));
        assert!(
            parse_dns_reply(200, &v4, "other").servers.is_empty(),
            "会话不符时一个地址都不用"
        );
        assert!(parse_dns_reply(200, &v4, "other").problem.is_some());
        assert!(parse_dns_reply(503, &v4, SESSION).problem.is_some());
        assert!(
            parse_dns_reply(0, &v4, SESSION).problem.is_some(),
            "传输没有完成"
        );
        assert!(parse("<html>").problem.is_some());
        // 有无效条目时保留能判定的地址，无效条目算缺证据。
        let partly = parse(&reply(r#""172.70.32.18":1,"bad":1"#));
        assert_eq!(partly.servers.len(), 1);
        assert!(partly.problem.is_some());
        let array = format!(r#"{{"ip":["172.70.32.18",{{"x":1}},7],"session":"{SESSION}"}}"#);
        let partly = parse(&array);
        assert_eq!(partly.servers.len(), 1, "数组里的非字符串不能被静默丢掉");
        assert_eq!(partly.problem.as_deref(), Some("有 2 个服务器地址无效"));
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
            site("curl", "chatgpt.com", None),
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
        let hosts = [
            "claude.ai",
            "api.anthropic.com",
            "chatgpt.com",
            "api.openai.com",
        ];
        let all = |loc: &'static str| {
            ["curl", "Node"]
                .into_iter()
                .flat_map(|c| hosts.map(|h| site(c, h, Some(("203.0.113.7", loc)))))
                .collect::<Vec<_>>()
        };
        assert_eq!(judge_sites(&all("TW")).0, Passed);
        let mut node_missing = all("TW");
        node_missing[4].trace = None;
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
        assert_eq!(judge_sites(&all("UA")).0, Unexecuted);
        assert_eq!(judge_sites(&[]).0, Unexecuted);
    }

    #[test]
    fn cross_region_and_ipv6_only_add_notes() {
        let exit: IpAddr = "203.0.113.7".parse().unwrap();
        let sites = [
            site("curl", "claude.ai", Some(("203.0.113.7", "TW"))),
            site("Node", "chatgpt.com", Some(("2001:db8::7", "JP"))),
        ];
        assert_eq!(judge_sites(&sites).0, Passed);
        let dns: IpAddr = "172.70.32.18".parse().unwrap();
        let notes = ip_notes(exit, Some("TW"), &sites, &[(dns, geo("US"))], &[dns]);
        assert!(notes.iter().any(|n| n.contains("跨地区（TW、JP、US）")));
        assert!(
            notes
                .iter()
                .any(|n| n.contains("出口地址不一致") && n.contains("Node chatgpt.com"))
        );
        assert!(notes.iter().any(|n| n.contains("IPv6：Node chatgpt.com")));
        assert!(notes.last().unwrap().contains("ECS 未检测"));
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
