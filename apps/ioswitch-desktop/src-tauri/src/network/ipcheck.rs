//! IP 和 DNS 检查：Claude、ChatGPT 看到的出口，以及实际查询 DNS 的服务器，在不在 Claude 支持的地区。
//!
//! 档案激活后由 ioswitch 经档案线路跑一次，结果显示在档案页。验收脚本用同一份名单和解析。
//! 出口地区来自 Cloudflare 的 `/cdn-cgi/trace`，DNS 服务器和它们的地区来自 IPLeak。

use serde::Serialize;
use std::{
    net::{IpAddr, Ipv4Addr},
    thread,
    time::Duration,
};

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

/// 看到档案基准出口的网站给的 `loc` 都一致时直接用，否则要查 IPLeak。
pub fn baseline_loc<'a>(
    exit: IpAddr,
    traces: impl IntoIterator<Item = &'a Trace>,
) -> Option<String> {
    let mut locs = traces
        .into_iter()
        .filter(|t| t.ip == exit)
        .map(|t| t.loc.clone());
    let first = locs.next()?;
    locs.all(|loc| loc == first).then_some(first)
}

/// 一次 `dnsdetection` 请求看到的服务器。有问题时仍保留能判定的地址。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct DnsReply {
    pub servers: Vec<IpAddr>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

impl DnsReply {
    pub fn failed(problem: impl Into<String>) -> Self {
        Self {
            servers: vec![],
            problem: Some(problem.into()),
        }
    }

    /// 同一个地址的几次尝试合在一起。每次返回里能判定的服务器都算，重试不会丢掉第一次看到的；
    /// 问题只看最后一次，重试有效就不再缺证据。
    pub fn merge(replies: impl IntoIterator<Item = DnsReply>) -> Self {
        let mut merged = Self::failed("没有返回");
        for reply in replies {
            for ip in reply.servers {
                if !merged.servers.contains(&ip) {
                    merged.servers.push(ip);
                }
            }
            merged.problem = reply.problem;
        }
        merged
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

// ---------- 激活后的检查 ----------

/// 检查访问的地址。测试时换成本机模拟服务
#[derive(Clone, Debug)]
pub struct Plan {
    /// Claude 两个网站的 `/cdn-cgi/trace`
    pub claude: Vec<String>,
    pub chatgpt: Vec<String>,
    /// `{name}` 换成“会话-随机标签”
    pub dns: String,
    /// `{ip}` 换成要查的地址
    pub geo: String,
    /// 两次 IPLeak 请求之间的间隔
    pub gap: Duration,
}

impl Default for Plan {
    fn default() -> Self {
        let trace = |host: &str| format!("https://{host}/cdn-cgi/trace");
        Self {
            claude: vec![trace("claude.ai"), trace("api.anthropic.com")],
            chatgpt: vec![trace("chatgpt.com"), trace("api.openai.com")],
            dns: "https://{name}.ipleak.net/dnsdetection/".into(),
            geo: "https://ipleak.net/json/{ip}".into(),
            gap: Duration::from_secs(1),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Checking,
    Passed,
    Failed,
    /// 没查完，例如检测网站限流或打不开
    Unexecuted,
}

impl Status {
    /// 失败优先，其次没查完
    fn worse(self, other: Self) -> Self {
        let rank = |status| match status {
            Self::Passed => 0,
            Self::Checking => 1,
            Self::Unexecuted => 2,
            Self::Failed => 3,
        };
        if rank(other) > rank(self) {
            other
        } else {
            self
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct IpCheck {
    pub status: Status,
    /// 检查的是哪个出口
    pub exit: Ipv4Addr,
    /// 出口、Claude、ChatGPT、DNS 四项
    pub items: Vec<Item>,
}

impl IpCheck {
    pub fn checking(exit: Ipv4Addr) -> Self {
        Self {
            status: Status::Checking,
            exit,
            items: vec![],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Item {
    pub name: &'static str,
    pub status: Status,
    /// 看到的国家或地区代码，不在支持地区的排在前面
    pub regions: Vec<String>,
    /// 出口 IP；网站看到的地址；观测到的 DNS 服务器
    pub ips: Vec<IpAddr>,
    /// 没查完的原因
    pub problem: Option<String>,
}

/// 一次请求的结果。传输没有完成时 `status` 为 0，正文不能用
#[derive(Clone, Debug, Default)]
pub struct Reply {
    pub status: u16,
    pub body: String,
}

impl Reply {
    fn limited(&self) -> bool {
        self.status == 429
    }
}

pub type Get<'a> = dyn Fn(&str) -> Reply + Sync + 'a;

const LIMITED: &str = "检测网站限流了";
const NO_RESULT: &str = "没拿到结果";
const NO_REGION: &str = "查不到地区";

/// 无效的结果重试一次，限流不重试
fn fetch(get: &Get<'_>, url: &str, valid: impl Fn(&Reply) -> bool) -> Vec<Reply> {
    let first = get(url);
    if valid(&first) || first.limited() {
        return vec![first];
    }
    vec![first, get(url)]
}

/// 最后一次有效就用它，否则说明原因：被限流，或者没拿到
fn last<T>(
    replies: &[Reply],
    parse: impl Fn(&Reply) -> Option<T>,
    missing: &'static str,
) -> Result<T, &'static str> {
    match replies.last().and_then(parse) {
        Some(found) => Ok(found),
        None if replies.iter().any(Reply::limited) => Err(LIMITED),
        None => Err(missing),
    }
}

fn trace(get: &Get<'_>, url: &str) -> Result<Trace, &'static str> {
    let parse = |r: &Reply| parse_trace(r.status, &r.body);
    last(&fetch(get, url, |r| parse(r).is_some()), parse, NO_RESULT)
}

/// 用同一个会话先后请求两个随机域名，第二次是为了收到晚到的查询。
/// 每个域名返回合并后的结果，以及有没有被限流
fn dns(plan: &Plan, get: &Get<'_>, stop: &(dyn Fn() -> bool + Sync)) -> Vec<(DnsReply, bool)> {
    let session = token(40);
    let mut replies = vec![];
    for (index, label) in [token(10), token(10)].iter().enumerate() {
        if index > 0 {
            if stop() {
                break;
            }
            thread::sleep(plan.gap);
        }
        let url = plan.dns.replace("{name}", &format!("{session}-{label}"));
        let parse = |r: &Reply| parse_dns_reply(r.status, &r.body, &session);
        let attempts = fetch(get, &url, |r| parse(r).problem.is_none());
        let limited = attempts.iter().any(Reply::limited);
        replies.push((DnsReply::merge(attempts.iter().map(parse)), limited));
    }
    replies
}

fn locate(plan: &Plan, get: &Get<'_>, ip: IpAddr) -> Result<Geo, &'static str> {
    let url = plan.geo.replace("{ip}", &ip.to_string());
    let parse = |r: &Reply| parse_geo(r.status, &r.body, ip);
    last(&fetch(get, &url, |r| parse(r).is_some()), parse, NO_REGION)
}

/// 地区和查不到的原因合成一项。有不在支持地区的就算失败，其次没查完
fn item(name: &'static str, ips: Vec<IpAddr>, seen: Vec<Result<String, &'static str>>) -> Item {
    let mut status = if seen.is_empty() {
        Status::Unexecuted
    } else {
        Status::Passed
    };
    let mut regions: Vec<String> = vec![];
    let mut problem = None;
    for found in seen {
        match found {
            Ok(code) => {
                match region(&code) {
                    Region::Unsupported(_) => status = status.worse(Status::Failed),
                    Region::Unknown => {
                        status = status.worse(Status::Unexecuted);
                        problem.get_or_insert("分不出是否支持");
                    }
                    Region::Supported(_) => {}
                }
                if !regions.contains(&code) {
                    regions.push(code);
                }
            }
            Err(reason) => {
                status = status.worse(Status::Unexecuted);
                problem.get_or_insert(reason);
            }
        }
    }
    regions.sort_by_key(|code| !matches!(region(code), Region::Unsupported(_)));
    Item {
        name,
        status,
        regions,
        ips,
        problem: (status == Status::Unexecuted).then(|| problem.unwrap_or(NO_RESULT).into()),
    }
}

/// 跑一次检查。`get` 经档案线路发请求；`stop` 返回 true 时结果已经没用，尽快结束
pub fn run(
    plan: &Plan,
    exit: Ipv4Addr,
    get: &Get<'_>,
    stop: &(dyn Fn() -> bool + Sync),
) -> IpCheck {
    let exit_ip = IpAddr::V4(exit);
    // 网站和 DNS 互不依赖，同时查。几个网站不在同一家，也同时查
    let (sites, replies) = thread::scope(|scope| {
        let sites: Vec<_> = plan
            .claude
            .iter()
            .chain(&plan.chatgpt)
            .map(|url| scope.spawn(move || trace(get, url)))
            .collect();
        let replies = dns(plan, get, stop);
        let sites: Vec<_> = sites
            .into_iter()
            .map(|handle| handle.join().unwrap_or(Err(NO_RESULT)))
            .collect();
        (sites, replies)
    });

    let loc = baseline_loc(exit_ip, sites.iter().filter_map(|s| s.as_ref().ok()));
    let mut servers: Vec<IpAddr> = vec![];
    for ip in replies.iter().flat_map(|(reply, _)| &reply.servers) {
        if !servers.contains(ip) {
            servers.push(*ip);
        }
    }
    // 地区都在 IPLeak 查，一个一个来，免得被限流
    let mut ips = servers.clone();
    if loc.is_none() && !ips.contains(&exit_ip) {
        ips.push(exit_ip);
    }
    let mut geo = vec![];
    for ip in ips {
        if stop() {
            break;
        }
        thread::sleep(plan.gap);
        geo.push((ip, locate(plan, get, ip)));
    }
    let country = |ip: IpAddr| match geo.iter().find(|(found, _)| *found == ip) {
        Some((_, found)) => found.as_ref().map(|g| g.country.clone()).map_err(|e| *e),
        None => Err(NO_REGION),
    };

    let exit_region = loc.ok_or(()).or_else(|()| country(exit_ip));
    let site = |range: std::ops::Range<usize>| {
        let mut seen = vec![];
        let mut ips = vec![];
        for found in &sites[range] {
            if let Ok(trace) = found
                && !ips.contains(&trace.ip)
            {
                ips.push(trace.ip);
            }
            seen.push(found.as_ref().map(|t| t.loc.clone()).map_err(|e| *e));
        }
        (ips, seen)
    };
    let (claude_ips, claude) = site(0..plan.claude.len());
    let (chatgpt_ips, chatgpt) = site(plan.claude.len()..sites.len());
    let mut dns_seen: Vec<_> = servers.iter().map(|ip| country(*ip)).collect();
    for (reply, limited) in &replies {
        if reply.problem.is_some() {
            dns_seen.push(Err(if *limited { LIMITED } else { NO_RESULT }));
        }
    }
    if replies.len() < 2 {
        dns_seen.push(Err(NO_RESULT));
    }
    if servers.is_empty() {
        dns_seen.push(Err("没拿到 DNS 服务器"));
    }

    let items = vec![
        item("出口", vec![exit_ip], vec![exit_region]),
        item("Claude", claude_ips, claude),
        item("ChatGPT", chatgpt_ips, chatgpt),
        item("DNS", servers, dns_seen),
    ];
    IpCheck {
        status: items
            .iter()
            .fold(Status::Passed, |status, item| status.worse(item.status)),
        exit,
        items,
    }
}

fn token(len: usize) -> String {
    const CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    (0..len)
        .map(|_| {
            CHARS[(getrandom::u64().unwrap_or_default() % CHARS.len() as u64) as usize] as char
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    const SESSION: &str = "abcdefghijklmnopqrstuvwxyz0123456789abcd";
    const EXIT: &str = "203.0.113.7";
    const JP: &str = "198.51.100.53";
    const HK: &str = "198.51.100.99";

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
                ip: EXIT.parse().unwrap(),
                loc: "TW".into()
            })
        );
        let v6 = parse_trace(200, &body.replace(EXIT, "2001:db8::7")).unwrap();
        assert!(v6.ip.is_ipv6());
        assert_eq!(parse_trace(403, body), None);
        assert_eq!(
            parse_trace(200, &body.replace("ip=203.0.113.7\n", "")),
            None
        );
        assert_eq!(parse_trace(200, &body.replace("loc=TW\n", "")), None);
        assert_eq!(parse_trace(200, &body.replace("loc=TW", "loc=XX")), None);
        assert_eq!(parse_trace(200, &body.replace(EXIT, "not-an-ip")), None);
        assert_eq!(
            parse_trace(200, "<html><title>Just a moment...</title></html>"),
            None
        );
    }

    #[test]
    fn baseline_uses_sites_only_when_they_agree() {
        let exit: IpAddr = EXIT.parse().unwrap();
        let trace = |ip: &str, loc: &str| Trace {
            ip: ip.parse().unwrap(),
            loc: loc.into(),
        };
        let same = [
            trace(EXIT, "TW"),
            trace(EXIT, "TW"),
            trace("2001:db8::7", "JP"),
        ];
        assert_eq!(baseline_loc(exit, &same), Some("TW".into()));
        assert_eq!(
            baseline_loc(exit, &[trace(EXIT, "TW"), trace(EXIT, "JP")]),
            None
        );
        assert_eq!(baseline_loc(exit, &[trace("2001:db8::7", "TW")]), None);

        let body = r#"{"ip":"203.0.113.7","country_code":"TW","isp_name":"Example"}"#;
        assert_eq!(
            parse_geo(200, body, exit),
            Some(Geo {
                country: "TW".into(),
                isp: Some("Example".into())
            })
        );
        assert_eq!(
            parse_geo(200, body, "203.0.113.8".parse().unwrap()),
            None,
            "地址不符"
        );
        assert_eq!(parse_geo(200, &body.replace("TW", "XX"), exit), None);
        assert_eq!(parse_geo(429, body, exit), None);
    }

    #[test]
    fn ipleak_replies_must_match_the_session() {
        let reply = |ips: &str| format!(r#"{{"ip":{{{ips}}},"session":"{SESSION}"}}"#);
        let parse = |body: &str| parse_dns_reply(200, body, SESSION);
        let ok = |servers: &[&str]| DnsReply {
            servers: servers.iter().map(|s| s.parse().unwrap()).collect(),
            problem: None,
        };
        let v4 = reply(r#""172.70.32.18":1"#);
        assert_eq!(parse(&v4).servers.len(), 1);
        let mixed = reply(r#""172.70.32.18":1,"2001:db8::53":2"#);
        assert_eq!(parse(&mixed), ok(&["172.70.32.18", "2001:db8::53"]));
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
    fn merged_replies_keep_every_server_and_the_last_problem() {
        let partly = DnsReply {
            servers: vec![HK.parse().unwrap()],
            problem: Some("有 1 个服务器地址无效".into()),
        };
        let retried = DnsReply {
            servers: vec![JP.parse().unwrap()],
            problem: None,
        };
        let merged = DnsReply::merge([partly.clone(), retried]);
        assert_eq!(
            merged.servers,
            [HK.parse::<IpAddr>().unwrap(), JP.parse().unwrap()]
        );
        assert_eq!(merged.problem, None, "重试有效就不再缺证据");
        let timeout = DnsReply::merge([partly, DnsReply::failed("传输没有完成")]);
        assert_eq!(
            timeout.servers,
            [HK.parse::<IpAddr>().unwrap()],
            "重试超时也不丢第一次的地址"
        );
        assert!(timeout.problem.is_some());
        assert!(DnsReply::merge([]).problem.is_some());
    }

    // ---------- 激活后的检查 ----------

    fn plan() -> Plan {
        Plan {
            claude: vec!["trace/claude.ai".into(), "trace/api.anthropic.com".into()],
            chatgpt: vec!["trace/chatgpt.com".into(), "trace/api.openai.com".into()],
            dns: "dns/{name}".into(),
            geo: "geo/{ip}".into(),
            gap: Duration::ZERO,
        }
    }

    fn ok(body: String) -> Reply {
        Reply { status: 200, body }
    }

    fn trace(ip: &str, loc: &str) -> Reply {
        ok(format!("fl=1\nip={ip}\nloc={loc}\n"))
    }

    /// 返回本次会话的服务器
    fn servers(url: &str, list: &str) -> Reply {
        let name = url.rsplit('/').next().unwrap();
        let session = name.split('-').next().unwrap();
        ok(format!(r#"{{"session":"{session}","ip":[{list}]}}"#))
    }

    fn geo(url: &str, country: &str) -> Reply {
        let ip = url.rsplit('/').next().unwrap();
        ok(format!(r#"{{"ip":"{ip}","country_code":"{country}"}}"#))
    }

    /// 记下每次请求；`answer` 拿到地址和它是第几次被请求（从 0 开始）
    fn check(answer: impl Fn(&str, usize) -> Reply + Sync) -> (IpCheck, Vec<String>) {
        let calls = Mutex::new(vec![]);
        let get = |url: &str| {
            let seen = {
                let mut calls = calls.lock().unwrap();
                let seen = calls.iter().filter(|u: &&String| *u == url).count();
                calls.push(url.to_string());
                seen
            };
            answer(url, seen)
        };
        let result = run(&plan(), EXIT.parse().unwrap(), &get, &|| false);
        (result, calls.into_inner().unwrap())
    }

    /// 所有网站看到出口在日本，DNS 服务器也在日本
    fn normal(url: &str, _: usize) -> Reply {
        match url.split('/').next().unwrap() {
            "trace" => trace(EXIT, "JP"),
            "dns" => servers(url, &format!(r#""{JP}""#)),
            _ => geo(url, "JP"),
        }
    }

    fn named<'a>(result: &'a IpCheck, name: &str) -> &'a Item {
        result.items.iter().find(|item| item.name == name).unwrap()
    }

    #[test]
    fn supported_line_passes_and_reports_four_items() {
        let (result, calls) = check(normal);
        assert_eq!(result.status, Status::Passed, "{result:?}");
        let names: Vec<_> = result.items.iter().map(|item| item.name).collect();
        assert_eq!(names, ["出口", "Claude", "ChatGPT", "DNS"]);
        assert!(result.items.iter().all(|item| item.regions == ["JP"]));
        assert_eq!(
            named(&result, "出口").ips,
            [EXIT.parse::<IpAddr>().unwrap()]
        );
        assert_eq!(named(&result, "DNS").ips, [JP.parse::<IpAddr>().unwrap()]);
        assert!(
            !calls.contains(&format!("geo/{EXIT}")),
            "网站看到的出口地区一致时不用再查"
        );
        assert_eq!(calls.iter().filter(|u| u.starts_with("dns/")).count(), 2);
        let json = serde_json::to_value(&result).unwrap();
        assert_eq!(json["status"], "passed");
        assert_eq!(json["items"][0]["problem"], serde_json::Value::Null);
    }

    #[test]
    fn exit_region_comes_from_ipleak_when_no_site_saw_the_exit() {
        let (result, calls) = check(|url, n| match url {
            u if u.starts_with("trace/") => trace("2001:db8::7", "JP"),
            u if u == format!("geo/{EXIT}") => geo(u, "TW"),
            _ => normal(url, n),
        });
        assert!(calls.contains(&format!("geo/{EXIT}")));
        assert_eq!(named(&result, "出口").regions, ["TW"]);
        assert_eq!(result.status, Status::Passed);
        assert_eq!(
            named(&result, "Claude").ips,
            ["2001:db8::7".parse::<IpAddr>().unwrap()]
        );
    }

    #[test]
    fn unsupported_dns_seen_before_a_retry_still_fails() {
        // 第一个随机域名先返回香港和一条坏数据，重试只返回日本。重试成功或超时都不能丢掉香港。
        for retry in ["ok", "timeout"] {
            let first = Mutex::new(None::<String>);
            let (result, calls) = check(|url, n| {
                if url.starts_with("dns/") {
                    let mut first = first.lock().unwrap();
                    let is_first = first.get_or_insert_with(|| url.to_string()) == url;
                    return match (is_first, n) {
                        (true, 0) => servers(url, &format!(r#""{HK}",{{}}"#)),
                        (true, _) if retry == "timeout" => Reply::default(),
                        _ => servers(url, &format!(r#""{JP}""#)),
                    };
                }
                if url == format!("geo/{HK}") {
                    return geo(url, "HK");
                }
                normal(url, n)
            });
            let dns = named(&result, "DNS");
            assert_eq!(dns.status, Status::Failed, "{retry}: {result:?}");
            assert_eq!(dns.regions, ["HK", "JP"], "{retry}: 不在支持地区的排前面");
            assert!(
                calls.contains(&format!("geo/{HK}")),
                "{retry}: 香港要查地区"
            );
            assert_eq!(result.status, Status::Failed);
        }
    }

    #[test]
    fn rate_limits_are_not_retried_and_invalid_results_are() {
        let (result, calls) = check(|url, n| match url {
            "trace/claude.ai" => Reply {
                status: 429,
                body: String::new(),
            },
            "trace/chatgpt.com" if n == 0 => ok("<html>Just a moment...</html>".into()),
            _ => normal(url, n),
        });
        let count = |u: &str| calls.iter().filter(|c| *c == u).count();
        assert_eq!(count("trace/claude.ai"), 1, "限流不重试");
        assert_eq!(count("trace/chatgpt.com"), 2, "人机验证页重试一次");
        let claude = named(&result, "Claude");
        assert_eq!(claude.status, Status::Unexecuted);
        assert_eq!(claude.problem.as_deref(), Some(LIMITED));
        assert_eq!(claude.regions, ["JP"], "另一个网站的结果照常显示");
        assert_eq!(named(&result, "ChatGPT").status, Status::Passed);
        assert_eq!(result.status, Status::Unexecuted);
    }

    #[test]
    fn unsupported_site_fails_even_when_another_site_is_missing() {
        let (result, _) = check(|url, n| match url {
            "trace/claude.ai" => trace(EXIT, "HK"),
            "trace/api.anthropic.com" => Reply::default(),
            _ => normal(url, n),
        });
        let claude = named(&result, "Claude");
        assert_eq!(claude.status, Status::Failed);
        assert_eq!(claude.problem, None);
        assert_eq!(result.status, Status::Failed);
    }

    #[test]
    fn missing_evidence_is_never_a_pass() {
        // 会话不符：一个服务器都不算
        let (result, _) = check(|url, n| match url {
            u if u.starts_with("dns/") => ok(format!(r#"{{"session":"other","ip":["{HK}"]}}"#)),
            _ => normal(url, n),
        });
        let dns = named(&result, "DNS");
        assert_eq!(dns.status, Status::Unexecuted);
        assert!(dns.ips.is_empty());
        assert_eq!(dns.problem.as_deref(), Some(NO_RESULT));

        // 服务器地区查不到
        let (result, _) = check(|url, n| match url {
            u if u.starts_with("geo/") => Reply::default(),
            _ => normal(url, n),
        });
        assert_eq!(named(&result, "DNS").problem.as_deref(), Some(NO_REGION));
        assert_eq!(result.status, Status::Unexecuted);

        // 乌克兰分不出是否支持
        let (result, _) = check(|url, n| match url {
            u if u.starts_with("trace/") => trace(EXIT, "UA"),
            _ => normal(url, n),
        });
        assert_eq!(named(&result, "出口").status, Status::Unexecuted);
        assert_eq!(
            named(&result, "出口").problem.as_deref(),
            Some("分不出是否支持")
        );

        // 检测网站都打不开
        let (result, _) = check(|_, _| Reply::default());
        assert_eq!(result.status, Status::Unexecuted);
        assert!(result.items.iter().all(|item| item.problem.is_some()));
    }
}
