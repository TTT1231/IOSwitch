//! IP 和 DNS 检查：Claude 看到的出口，以及实际查询 DNS 的服务器，在不在 Claude 支持的地区。
//!
//! 档案激活后由 ioswitch 经档案线路跑一次，结果显示在档案页。验收脚本用同一份名单和解析。
//! 出口地区来自 Cloudflare 的 `/cdn-cgi/trace`。DNS 服务器来自 IPLeak、browserleaks 和 surfshark，
//! 后两家自带位置，其余的在 IPLeak 查。出口的质量系数和住宅、广播属性来自 IPPure，
//! VPN、代理、Tor、爬虫、滥用标记来自 ipapi.is（要用户的密钥），Google 认成的地区读它自己的页面，
//! 地址的登记信息来自登记机构的 RDAP，ASN 注册地来自 RIPEstat，都只给人看。

use crate::browser::locale;
use serde::Serialize;
use std::{
    cell::Cell,
    net::{IpAddr, Ipv4Addr},
    sync::{Mutex, PoisonError, mpsc},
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

    /// 同一个地址的几次尝试合在一起：看到过的服务器都算，问题只看最后一次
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

/// 一个地址的位置和网络服务商
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Geo {
    pub country: String,
    /// 城市或省份，照检测网站的写法
    pub place: Option<String>,
    pub isp: Option<String>,
    pub asn: Option<u32>,
    /// 例如 Asia/Taipei
    pub timezone: Option<String>,
}

impl Geo {
    fn new(country: &str) -> Option<Self> {
        Some(Self {
            country: country_code(country)?,
            place: None,
            isp: None,
            asn: None,
            timezone: None,
        })
    }
}

/// 去掉首尾空白，空的算没有
fn text(value: &serde_json::Value) -> Option<String> {
    let text = value.as_str()?.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

fn first_text(value: &serde_json::Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| text(&value[*key]))
}

/// 时区名。网站没给或写法不对时为空
fn zone(value: &serde_json::Value) -> Option<String> {
    first_text(value, &["time_zone", "timezone"]).filter(|name| locale::valid_timezone(name))
}

/// 数字或 `AS15169` 这样的写法都认
fn asn(value: &serde_json::Value) -> Option<u32> {
    match value {
        serde_json::Value::Number(n) => n.as_u64(),
        serde_json::Value::String(s) => s.trim().trim_start_matches("AS").parse().ok(),
        _ => None,
    }
    .and_then(|n| u32::try_from(n).ok())
    .filter(|n| *n > 0)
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
        place: first_text(&value, &["city_name", "region_name"]),
        isp: first_text(&value, &["isp_name", "isp", "org"]),
        asn: asn(&value["as_number"]),
        timezone: zone(&value),
    })
}

/// IPPure 对它看到的地址的评估。只给人看，不参与判定
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Quality {
    /// IPPure 看到的地址
    pub ip: IpAddr,
    /// IPPure 系数，0 到 100，越低越干净
    pub score: u8,
    /// 住宅 IP，否则是机房
    pub residential: bool,
    /// 广播 IP，否则是原生
    pub broadcast: bool,
}

/// IPPure `v1/info` 的返回。地址、系数和两个属性缺一个都不用，位置可以没有
pub fn parse_quality(status: u16, body: &str) -> Option<(Quality, Option<Geo>)> {
    if status != 200 {
        return None;
    }
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    let quality = Quality {
        ip: value["ip"].as_str()?.trim().parse().ok()?,
        score: u8::try_from(value["fraudScore"].as_u64()?)
            .ok()
            .filter(|score| *score <= 100)?,
        residential: value["isResidential"].as_bool()?,
        broadcast: value["isBroadcast"].as_bool()?,
    };
    let geo = value["countryCode"]
        .as_str()
        .and_then(Geo::new)
        .map(|geo| Geo {
            place: first_text(&value, &["city", "region"]),
            isp: text(&value["asOrganization"]),
            asn: asn(&value["asn"]),
            timezone: zone(&value),
            ..geo
        });
    Some((quality, geo))
}

/// ipapi.is 对出口的安全检测。只给人看，不参与判定
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Security {
    pub vpn: bool,
    /// VPN 服务商，例如 NordVPN，查到时才有
    pub vpn_service: Option<String>,
    pub proxy: bool,
    pub tor: bool,
    pub crawler: bool,
    pub abuser: bool,
    /// 命中的恶意情报源数量，有滥用记录时才有
    pub abuse_hits: Option<u32>,
    /// 查过的情报源总数，有滥用记录时才有
    pub abuse_sources: Option<u32>,
    /// 所属组织的滥用评分，例如 "0.0098 (Elevated)"
    pub company_abuse: Option<String>,
}

const KEY_INVALID: &str = "密钥无效";
/// 试了几次都没连上 ipapi.is，界面给重试
const UNREACHABLE: &str = "暂时连不上 ipapi.is";
const QUOTA_USED: &str = "今天的查询额度用完了";

/// ipapi.is `?q=<IP>&key=<密钥>` 的返回。地址必须和查询的一致，五项标记缺一个都不用。
/// 密钥不对、额度用完、限流分别给出原因
pub fn parse_security(status: u16, body: &str, ip: IpAddr) -> Result<Security, &'static str> {
    let value: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
    let code = value["error_code"].as_str().unwrap_or_default();
    match status {
        200 => {}
        429 => return Err(LIMITED),
        _ if code.contains("QUOTA") || code.contains("LIMIT") => return Err(QUOTA_USED),
        401 | 403 => return Err(KEY_INVALID),
        _ => return Err(NO_RESULT),
    }
    let same = value["ip"]
        .as_str()
        .and_then(|found| found.trim().parse::<IpAddr>().ok())
        == Some(ip);
    let flag = |key: &str| value[key].as_bool();
    let count = |value: &serde_json::Value| value.as_u64().and_then(|n| u32::try_from(n).ok());
    match (
        same,
        flag("is_vpn"),
        flag("is_proxy"),
        flag("is_tor"),
        flag("is_crawler"),
        flag("is_abuser"),
    ) {
        (true, Some(vpn), Some(proxy), Some(tor), Some(crawler), Some(abuser)) => Ok(Security {
            vpn,
            vpn_service: text(&value["vpn"]["service"]),
            proxy,
            tor,
            crawler,
            abuser,
            abuse_hits: count(&value["abuser"]["source_count"]),
            abuse_sources: count(&value["abuser"]["total_sources"]),
            company_abuse: text(&value["company"]["abuser_score"]),
        }),
        _ => Err(NO_RESULT),
    }
}

/// 服务条款页写的是英文国名。没列的认不出来，当作没查到
const COUNTRY_NAMES: &[(&str, &str)] = &[
    ("AE", "United Arab Emirates"),
    ("AL", "Albania"),
    ("AM", "Armenia"),
    ("AR", "Argentina"),
    ("AT", "Austria"),
    ("AU", "Australia"),
    ("AZ", "Azerbaijan"),
    ("BA", "Bosnia and Herzegovina"),
    ("BA", "Bosnia & Herzegovina"),
    ("BD", "Bangladesh"),
    ("BE", "Belgium"),
    ("BG", "Bulgaria"),
    ("BH", "Bahrain"),
    ("BO", "Bolivia"),
    ("BR", "Brazil"),
    ("BY", "Belarus"),
    ("CA", "Canada"),
    ("CH", "Switzerland"),
    ("CL", "Chile"),
    ("CN", "China"),
    ("CO", "Colombia"),
    ("CR", "Costa Rica"),
    ("CY", "Cyprus"),
    ("CZ", "Czechia"),
    ("CZ", "Czech Republic"),
    ("DE", "Germany"),
    ("DK", "Denmark"),
    ("DO", "Dominican Republic"),
    ("DZ", "Algeria"),
    ("EC", "Ecuador"),
    ("EE", "Estonia"),
    ("EG", "Egypt"),
    ("ES", "Spain"),
    ("FI", "Finland"),
    ("FR", "France"),
    ("GB", "United Kingdom"),
    ("GE", "Georgia"),
    ("GH", "Ghana"),
    ("GR", "Greece"),
    ("GT", "Guatemala"),
    ("HK", "Hong Kong"),
    ("HR", "Croatia"),
    ("HU", "Hungary"),
    ("ID", "Indonesia"),
    ("IE", "Ireland"),
    ("IL", "Israel"),
    ("IN", "India"),
    ("IQ", "Iraq"),
    ("IR", "Iran"),
    ("IS", "Iceland"),
    ("IT", "Italy"),
    ("JO", "Jordan"),
    ("JP", "Japan"),
    ("KE", "Kenya"),
    ("KG", "Kyrgyzstan"),
    ("KH", "Cambodia"),
    ("KR", "South Korea"),
    ("KW", "Kuwait"),
    ("KZ", "Kazakhstan"),
    ("LA", "Laos"),
    ("LB", "Lebanon"),
    ("LK", "Sri Lanka"),
    ("LT", "Lithuania"),
    ("LU", "Luxembourg"),
    ("LV", "Latvia"),
    ("MA", "Morocco"),
    ("MD", "Moldova"),
    ("ME", "Montenegro"),
    ("MK", "North Macedonia"),
    ("MM", "Myanmar (Burma)"),
    ("MN", "Mongolia"),
    ("MO", "Macao"),
    ("MO", "Macau"),
    ("MT", "Malta"),
    ("MX", "Mexico"),
    ("MY", "Malaysia"),
    ("NG", "Nigeria"),
    ("NL", "Netherlands"),
    ("NO", "Norway"),
    ("NP", "Nepal"),
    ("NZ", "New Zealand"),
    ("OM", "Oman"),
    ("PA", "Panama"),
    ("PE", "Peru"),
    ("PH", "Philippines"),
    ("PK", "Pakistan"),
    ("PL", "Poland"),
    ("PR", "Puerto Rico"),
    ("PT", "Portugal"),
    ("PY", "Paraguay"),
    ("QA", "Qatar"),
    ("RO", "Romania"),
    ("RS", "Serbia"),
    ("RU", "Russia"),
    ("SA", "Saudi Arabia"),
    ("SE", "Sweden"),
    ("SG", "Singapore"),
    ("SI", "Slovenia"),
    ("SK", "Slovakia"),
    ("TH", "Thailand"),
    ("TN", "Tunisia"),
    ("TR", "Turkey"),
    ("TR", "Türkiye"),
    ("TW", "Taiwan"),
    ("UA", "Ukraine"),
    ("US", "United States"),
    ("UY", "Uruguay"),
    ("UZ", "Uzbekistan"),
    ("VE", "Venezuela"),
    ("VN", "Vietnam"),
    ("ZA", "South Africa"),
];

/// 登记机构（RDAP）里一段地址的记录
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Network {
    /// 分配状态，例如 `ASSIGNED PA`、`DIRECT ALLOCATION`
    pub status: Option<String>,
    /// 登记单位的地址，一行写完
    pub address: Option<String>,
}

fn country_name(code: &str) -> Option<&'static str> {
    COUNTRY_NAMES
        .iter()
        .find(|(found, _)| *found == code)
        .map(|(_, name)| *name)
}

/// 联系人 vCard 里的地址，一行一项。多数机构只在 `label` 里写，少数只写分好的各项
fn card_address(entity: &serde_json::Value) -> Option<Vec<String>> {
    let adr = entity["vcardArray"][1]
        .as_array()?
        .iter()
        .find(|field| field[0] == "adr")?;
    let lines = match adr[1]["label"].as_str() {
        Some(label) => label.lines().map(str::to_owned).collect(),
        None => adr[3]
            .as_array()?
            .iter()
            .filter_map(|part| part.as_str().map(str::to_owned))
            .collect(),
    };
    clean_address(lines)
}

/// 去掉空行、占位的横线和行尾的逗号
fn clean_address(lines: Vec<String>) -> Option<Vec<String>> {
    let lines: Vec<_> = lines
        .iter()
        .map(|line| line.trim().trim_end_matches(',').trim_end())
        .filter(|line| line.chars().any(char::is_alphanumeric))
        .map(str::to_owned)
        .collect();
    (!lines.is_empty()).then_some(lines)
}

/// 先用登记单位的地址，再用管理和技术联系人的。不用投诉联系人的：韩国写的是登记机构自己。
/// 台湾的登记单位写在说明里，联系人的常常过时或写错，所以说明在联系人前面
fn registered_address(value: &serde_json::Value) -> Option<Vec<String>> {
    let entities = value["entities"].as_array().map_or(&[][..], Vec::as_slice);
    let card = |role: &str| {
        entities
            .iter()
            .filter(|entity| {
                entity["roles"]
                    .as_array()
                    .is_some_and(|roles| roles.iter().any(|found| found == role))
            })
            .find_map(card_address)
    };
    let described = || described_address(value);
    let contact = || card("administrative").or_else(|| card("technical"));
    card("registrant").or_else(|| {
        if value["country"] == "TW" {
            described().or_else(contact)
        } else {
            contact().or_else(described)
        }
    })
}

/// 说明里的地址：第一行是单位，后面是门牌和城市
fn described_address(value: &serde_json::Value) -> Option<Vec<String>> {
    let lines: Vec<String> = value["remarks"]
        .as_array()?
        .iter()
        .find(|remark| remark["title"] == "description")?["description"]
        .as_array()?
        .iter()
        .filter_map(|line| line.as_str().map(str::to_owned))
        .collect();
    let contact = |line: &String| line.contains('@') || line.contains("://");
    let numbered = |line: &String| line.contains(|c: char| c.is_ascii_digit());
    if lines.iter().any(contact) || !lines.iter().skip(1).any(numbered) {
        return None;
    }
    clean_address(lines)
}

/// 登记机构对一个地址的回答。地址不在返回的段里就不用
pub fn parse_network(body: &str, ip: IpAddr) -> Option<Network> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    let edge = |key: &str| value[key].as_str()?.parse::<IpAddr>().ok();
    if !(edge("startAddress")? <= ip && ip <= edge("endAddress")?) {
        return None;
    }
    // `status` 都是 active，分配状态写在 `type`
    let status = text(&value["type"]).or_else(|| text(&value["status"][0]));
    let address = registered_address(&value).map(|mut lines| {
        // 南美和非洲最后一行只写国家代码；亚太和欧洲常常不写国家，补上才好在地图上找
        let last = lines.last().and_then(|line| country_name(line));
        if let Some(name) = last {
            lines.pop();
            lines.push(name.into());
        }
        let mut address = lines.join(", ");
        if let Some(code) = value["country"].as_str() {
            // 地址写在另一个国家时也不补，例如在英国用的地址段登记在美国的公司名下。
            // Georgia 也是美国的州名，不算
            let written = COUNTRY_NAMES.iter().any(|(found, name)| {
                (*found == code && address.to_lowercase().contains(&name.to_lowercase()))
                    || lines
                        .last()
                        .is_some_and(|last| *found != "GE" && last.eq_ignore_ascii_case(name))
            });
            if let Some(name) = country_name(code).filter(|_| !written) {
                address = format!("{address}, {name}");
            }
        }
        address
    });
    Some(Network {
        status: status.map(|status| status.to_uppercase()),
        address,
    })
}

/// RIPEstat 汇总的五大登记机构数据里，ASN 注册在哪个国家或地区。
/// 外层为空是返回的不是这个 ASN，里层为空是没有登记
pub fn parse_asn_country(status: u16, body: &str, asn: u32) -> Option<Option<String>> {
    if status != 200 {
        return None;
    }
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    let data = &value["data"];
    if data["parameters"]["resource"].as_str()? != asn.to_string() {
        return None;
    }
    let found = &data["located_resources"].as_array()?.first();
    Some(found.and_then(|found| country_code(found["location"].as_str()?)))
}

/// 地图上找什么。`exact` 为假时 Google 认不出门牌，只显示所在的路、区或城市
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Spot {
    pub query: String,
    pub exact: bool,
}

/// 一个威妥玛拼音的音节可能对应的汉语拼音，常见的在前。登记资料里不写送气符号，
/// `Chung` 分不出是 `Zhong` 还是 `Chong`，都给出来。不是威妥玛拼音时为空
fn pinyin(syllable: &str) -> Vec<String> {
    let s = syllable.to_ascii_lowercase();
    // 不按规则来的：邮政式拼音、零声母和整体认读的音节
    let whole: &[&str] = match s.as_str() {
        "king" => &["jing"],
        "hwa" => &["hua"],
        "tzu" | "tze" => &["zi", "ci"],
        "ssu" | "sze" | "szu" => &["si"],
        "chih" => &["zhi", "chi"],
        "shih" => &["shi"],
        "jih" => &["ri"],
        "i" => &["yi"],
        "yen" => &["yan"],
        "yeh" => &["ye"],
        "yu" => &["yu", "you"],
        "yung" => &["yong"],
        "erh" => &["er"],
        "an" | "ai" | "ao" | "ya" | "yao" | "yi" | "yin" | "ying" | "yang" | "yuan" | "yun"
        | "wa" | "wai" | "wan" | "wang" | "wei" | "wen" | "wu" => &[""],
        _ => &[],
    };
    if whole == [""] {
        return vec![s];
    }
    if !whole.is_empty() {
        return whole.iter().map(|&found| found.to_owned()).collect();
    }
    let (initials, rest): (&[&str], &str) = if let Some(rest) = s.strip_prefix("ch") {
        let palatal = rest.starts_with('i') || ["ueh", "un", "uan", "u"].contains(&rest);
        let flat = !rest.starts_with('i') && rest != "ueh";
        match (flat, palatal) {
            (true, true) => (&["zh", "ch", "j", "q"], rest),
            (true, false) => (&["zh", "ch"], rest),
            _ => (&["j", "q"], rest),
        }
    } else if let Some(rest) = s.strip_prefix("hs") {
        (&["x"], rest)
    } else if let Some(rest) = s.strip_prefix("sh") {
        (&["sh"], rest)
    } else if let Some(rest) = s.strip_prefix("ts") {
        (&["z", "c"], rest)
    } else {
        let initials: &[&str] = match s.chars().next() {
            Some('p') => &["b", "p"],
            Some('t') => &["d", "t"],
            Some('k') => &["g", "k"],
            Some('j') => &["r"],
            Some('m') => &["m"],
            Some('f') => &["f"],
            Some('n') => &["n"],
            Some('l') => &["l"],
            Some('h') => &["h"],
            Some('s') => &["s"],
            _ => return vec![],
        };
        (initials, &s[1..])
    };
    let finals = match rest {
        // 汉语拼音里没有 ring、rin 这些音
        _ if initials == ["r"] && rest.starts_with('i') => return vec![],
        "a" | "ai" | "an" | "ang" | "ao" | "ei" | "en" | "eng" | "i" | "ia" | "iang" | "iao"
        | "in" | "ing" | "iu" | "ou" | "u" | "ua" | "uai" | "uan" | "uang" | "ui" | "un" => rest,
        "ieh" => "ie",
        "ien" => "ian",
        "iung" => "iong",
        "ueh" => "ue",
        "uei" => "ui",
        "ung" => "ong",
        "eh" | "e" => "e",
        "uo" => "uo",
        "o" => match initials[0] {
            "g" | "h" => "e",
            "b" | "m" | "f" => "o",
            _ => "uo",
        },
        _ => return vec![],
    };
    initials
        .iter()
        .map(|initial| format!("{initial}{finals}"))
        .collect()
}

/// 一个路名最多试几种拼法
const SPELLINGS: usize = 8;

/// 把威妥玛拼音的路名换成汉语拼音，例如 `Hsin-Yi`、`Hsin Yi`、`Hsinyi` 都换成 `Xinyi`。
/// 有一个字换不了就为空
fn respell(name: &str) -> Vec<String> {
    /// 没有分开写的按音节切开
    fn split(word: &str) -> Vec<Vec<String>> {
        if word.is_empty() {
            return vec![vec![]];
        }
        let mut ways = vec![];
        for end in (1..=word.len().min(6)).rev() {
            let found = pinyin(&word[..end]);
            if found.is_empty() {
                continue;
            }
            for tail in split(&word[end..]) {
                for syllable in &found {
                    ways.push([vec![syllable.clone()], tail.clone()].concat());
                }
            }
        }
        ways
    }
    let words: Vec<_> = name.split([' ', '-']).filter(|w| !w.is_empty()).collect();
    if words.is_empty()
        || words.len() > 4
        || words
            .iter()
            .any(|w| w.len() > 12 || !w.bytes().all(|b| b.is_ascii_alphabetic()))
    {
        return vec![];
    }
    let mut ways: Vec<Vec<String>> = vec![vec![]];
    for word in &words {
        // 分开写的每一段就是一个字，整段认得就不再切
        let whole: Vec<_> = pinyin(word).into_iter().map(|s| vec![s]).collect();
        let found = if whole.is_empty() || words.len() == 1 {
            split(&word.to_ascii_lowercase())
        } else {
            whole
        };
        ways = ways
            .iter()
            .flat_map(|way| found.iter().map(|next| [&way[..], &next[..]].concat()))
            .collect();
    }
    let mut names: Vec<String> = vec![];
    // 切得最少的最像
    ways.sort_by_key(Vec::len);
    for way in ways {
        let mut name = String::new();
        for syllable in way {
            if !name.is_empty() && syllable.starts_with(['a', 'e', 'o']) {
                name.push('\'');
            }
            name.push_str(&syllable);
        }
        name[..1].make_ascii_uppercase();
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names.truncate(SPELLINGS);
    names
}

/// 去掉楼层，例如 15F、22/F.、3F-1、12th Floor
fn without_floors(parts: &[&str]) -> Vec<String> {
    let Ok(floor) = regex::Regex::new(
        r"(?i)(?:^|\s)(?:\d+\s*/?\s*(?:F|FL)\b\.?(?:-\d+)?|\d+(?:st|nd|rd|th)\s+floor\b)",
    ) else {
        return parts.iter().map(|&part| part.to_owned()).collect();
    };
    parts
        .iter()
        .map(|part| floor.replace_all(part, "").trim().to_owned())
        .filter(|part| part.contains(char::is_alphanumeric))
        .collect()
}

/// 台湾地址拆开的各部分，好按 Google 认得的顺序和拼写重写：门牌、段、路、区、市
struct TaiwanAddress {
    house: String,
    /// `Section 5, `，没有段时为空
    section: String,
    /// 路名可能的几种拼法
    roads: Vec<String>,
    area: Vec<String>,
    /// 区以外的部分
    city: Vec<String>,
}

/// 没有门牌或路名时为空
fn taiwan_address(address: &str) -> Option<TaiwanAddress> {
    let regex = |pattern: &str| regex::Regex::new(pattern).ok();
    let build = || {
        let parts: Vec<_> = address.split(',').map(str::trim).collect();
        let parts = without_floors(&parts);
        let section = regex(r"(?i)\bsec(?:tion|t)?\.?\s*(\d+)\b\.?")?;
        // 楼层去掉后会剩下单独的数字，写了 No. 的才是门牌
        let written = regex(r"(?i)\bNo\.?\s*(\d+(?:-\d+)?)")?;
        let number = if written.is_match(address) {
            written
        } else {
            regex(r"^(\d+(?:-\d+)?)(?:\s|$)")?
        };
        let road = regex(
            r"(?i)^(.*?[a-z])[\s.-]*(?:\b([NSEW]|North|South|East|West)\b\.?)?\s*\b(Rd|Road|St|Street)\b\.?$",
        )?;
        let noise = regex(r"(?i)\(?\bR\.?O\.?C\b\.?\)?|\bTaiwan\b|\bTW\b|\bN/A\b|\d+|[().]")?;

        let at = parts.iter().position(|part| number.is_match(part))?;
        let house = number.captures(&parts[at])?[1].to_owned();
        let part = section.captures(address).map(|c| c[1].to_owned());
        let (mut name, mut side, mut kind) = (None, "", "Road");
        let mut rest: Vec<String> = vec![];
        for text in &parts[at..] {
            let text = section.replace(text, "");
            let text = number.replace(text.trim(), "");
            let text = text.trim();
            if let Some(found) = road.captures(text).filter(|_| name.is_none()) {
                name = Some(found[1].trim().to_owned());
                side = match found.get(2).map(|s| s.as_str().as_bytes()[0]) {
                    Some(b'N' | b'n') => " North",
                    Some(b'S' | b's') => " South",
                    Some(b'E' | b'e') => " East",
                    Some(_) => " West",
                    None => "",
                };
                if found[3].to_ascii_lowercase().starts_with('s') {
                    kind = "Street";
                }
                continue;
            }
            let text = noise.replace_all(text, " ");
            let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
            if !text.is_empty() && !rest.contains(&text) {
                rest.push(text);
            }
        }
        let name = name?;
        let mut names = respell(&name);
        if names.is_empty() {
            names.push(name.clone());
            if name.contains('-') {
                names.push(name.replace('-', ""));
            }
        }
        let district = regex(r"(?i)\bDist(?:rict)?$")?;
        let city = rest
            .iter()
            .filter(|part| !district.is_match(part))
            .cloned()
            .collect();
        let section = part.map_or_else(String::new, |n| format!("Section {n}, "));
        Some(TaiwanAddress {
            house,
            section,
            roads: names
                .iter()
                .map(|name| format!("{name}{side} {kind}"))
                .collect(),
            area: rest,
            city,
        })
    };
    build()
}

impl TaiwanAddress {
    /// `front` 后面接上区和市。区写得不规范时会认不出，所以再给一个只有市的
    fn write(&self, front: impl Fn(&str) -> String) -> Vec<String> {
        let mut areas = vec![&self.area];
        if self.city != self.area {
            areas.push(&self.city);
        }
        areas
            .into_iter()
            .flat_map(|area| {
                let area = [&area[..], &["Taiwan".to_owned()]].concat().join(", ");
                self.roads
                    .iter()
                    .map(|road| format!("{}, {area}", front(road)))
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    fn houses(&self) -> Vec<String> {
        self.write(|road| format!("No. {}, {}{road}", self.house, self.section))
    }

    /// 从小到大：段、路、区、市
    fn areas(&self) -> Vec<String> {
        let mut queries = self.write(|road| format!("{}{road}", self.section));
        if !self.section.is_empty() {
            queries.extend(self.write(str::to_owned));
        }
        for area in [&self.area, &self.city] {
            if !area.is_empty() {
                queries.push(format!("{}, Taiwan", area.join(", ")));
            }
        }
        queries
    }
}

/// 依次试的写法：原样；去掉楼层；再去掉开头的单位名；只留门牌和路，台湾的换成现在的拼写和顺序
fn map_queries(address: &str) -> Vec<String> {
    let parts: Vec<_> = address.split(", ").collect();
    let plain = without_floors(&parts);
    let street: Vec<_> = plain
        .iter()
        .skip_while(|part| !part.contains(|c: char| c.is_ascii_digit()))
        .cloned()
        .collect();
    let mut queries = vec![address.to_owned(), plain.join(", "), street.join(", ")];
    if in_taiwan(address) {
        queries.extend(taiwan_address(address).map_or_else(Vec::new, |parts| parts.houses()));
    } else if let Some(Street {
        house: Some(house),
        areas,
        ..
    }) = find_street(address)
    {
        queries.extend(areas.iter().map(|area| format!("{house}, {area}")));
    }
    let mut seen = vec![];
    queries.retain(|query| {
        let fresh = !query.is_empty() && !seen.contains(query);
        seen.push(query.clone());
        fresh
    });
    queries
}

/// 路名最后的一个词
const ROAD: &str = r"(?:Road|Rd|Street|St|Avenue|Ave|Lane|Drive|Boulevard|Blvd|Highway|Crescent|Terrace|Quay|Parkway|Pkwy)\b\.?(?:\s+(?:North|South|East|West|Central)\b)?";

/// 从写成一串的地址里拆出的大厦、门牌和路，例如
/// `Rm. 1801 Easey Comm Bldg 253-261 Hennessy Road, HK, Wanchai, HONG KONG`
struct Street {
    building: Option<String>,
    /// 门牌和路，例如 `253-261 Hennessy Road`
    house: Option<String>,
    road: Option<String>,
    /// 路后面的区、市和国家，从小到大几种写法
    areas: Vec<String>,
}

fn find_street(address: &str) -> Option<Street> {
    let regex = |pattern: &str| regex::Regex::new(pattern).ok();
    let word = r"[A-Za-z][A-Za-z'’.-]*\s+";
    let numbered = regex(&format!(
        r"(?i)\b(\d+[A-Z]?(?:\s*[-/&]\s*\d+[A-Z]?)?)[\s,]+((?:{word}){{1,4}}?{ROAD})"
    ))?;
    let named = regex(&format!(r"(?i)\b(?:{word}){{1,3}}?{ROAD}"))?;
    let tower = regex(&format!(
        r"(?i)\b(?:{word}){{1,4}}?(?:Building|Bldg|Tower|Plaza|Centre|Center|House|Mansion)\b"
    ))?;

    // 房间号不是门牌，隔着逗号的只认写了 No. 的
    let room = regex(r"(?i)(?:\b(?:room|rm|flat|unit|suite|shop|floor)[\s.-]*|-)$")?;
    let house = numbered.captures_iter(address).find(|found| {
        let before = &address[..found.get(0).map_or(0, |all| all.start())];
        let gap =
            &address[found.get(1).map_or(0, |n| n.end())..found.get(2).map_or(0, |n| n.start())];
        let named = before.trim_end().to_lowercase().ends_with("no.");
        !room.is_match(before) && (named || !gap.contains(','))
    });
    let (house, road, end) = if let Some(found) = house {
        let road = found[2].to_owned();
        let house = format!("{} {road}", &found[1]);
        (Some(house), Some(road), found.get(0)?.end())
    } else if let Some(found) = named.find(address) {
        (None, Some(found.as_str().to_owned()), found.end())
    } else {
        // 没有这些词时把第一个带数字的一项当成路，例如 `24 Toegye-ro`
        let digit = address.find(|c: char| c.is_ascii_digit())?;
        let start = address[..digit].rfind(',').map_or(0, |n| n + 1);
        let end = address[digit..]
            .find(',')
            .map_or(address.len(), |n| digit + n);
        let words: Vec<_> = address[start..end]
            .split_whitespace()
            .filter(|word| !word.contains(|c: char| c.is_ascii_digit()) && *word != "No.")
            .collect();
        (None, (!words.is_empty()).then(|| words.join(" ")), end)
    };
    let rest: Vec<_> = address[end..]
        .split(',')
        .map(str::trim)
        .filter(|part| part.contains(char::is_alphabetic) && *part != "HK")
        .collect();
    let mut areas: Vec<_> = (0..rest.len())
        .map(|from| rest[from..].join(", "))
        .collect();
    // 只剩国家时同名的路太多，只有城市国家才用
    let small = |area: &String| {
        ["hong kong", "singapore", "macao", "macau"]
            .iter()
            .any(|city| area.to_lowercase().contains(city))
    };
    if areas.last().is_some_and(|last| !small(last)) {
        areas.pop();
    }
    Some(Street {
        building: tower.find(address).map(|found| found.as_str().to_owned()),
        house,
        road,
        areas,
    })
}

fn in_taiwan(address: &str) -> bool {
    address.contains("Taiwan") || address.contains("R.O.C")
}

/// 门牌找不到时先按大厦名找
fn building_queries(address: &str) -> Vec<String> {
    match find_street(address) {
        Some(Street {
            building: Some(building),
            areas,
            ..
        }) if !in_taiwan(address) => areas
            .iter()
            .map(|area| format!("{building}, {area}"))
            .collect(),
        _ => vec![],
    }
}

/// 门牌找不到时依次试的范围，从小到大：先是路，再是区和市
fn area_queries(address: &str) -> (Vec<String>, Vec<String>) {
    if in_taiwan(address)
        && let Some(parts) = taiwan_address(address)
    {
        return (parts.areas(), vec![]);
    }
    let Some(Street { road, areas, .. }) = find_street(address) else {
        return (vec![], vec![]);
    };
    let roads = areas
        .iter()
        .filter_map(|area| Some(format!("{}, {area}", road.as_ref()?)))
        .collect();
    (roads, areas)
}

/// 找到的是一条路或一个行政区，不是店或机构。同名的路有好几条时不给出地点，也不算
fn is_area(page: &str) -> bool {
    let kind = regex::Regex::new(r#"gcid:(\w+)"#)
        .ok()
        .and_then(|kind| Some(kind.captures(page)?[1].to_owned()));
    kind.is_some_and(|kind| match kind.as_str() {
        "route" => map_place(page).is_some(),
        "locality" | "neighborhood" | "colloquial_city" | "postal_code" => true,
        // 后一项是各国自己的行政区，例如 jp_ward
        kind => {
            kind.starts_with("sublocality")
                || kind.starts_with("administrative_area")
                || kind.as_bytes().get(2) == Some(&b'_')
        }
    })
}

/// 台湾各市路名重复，找到的市要和登记的一样。登记的市不在表里就不比
fn same_city(place: &str, address: &str) -> bool {
    let place = place.replace('臺', "台");
    let address = address.to_lowercase();
    [
        ("new taipei", "新北"),
        ("taipei hsien", "新北"),
        ("taipei county", "新北"),
        ("taipei", "台北"),
        ("taichung", "台中"),
        ("tainan", "台南"),
        ("kaohsiung", "高雄"),
        ("taoyuan", "桃"),
        ("hsinchu", "新竹"),
    ]
    .iter()
    .find(|(name, _)| address.contains(name))
    .is_none_or(|(_, city)| place.contains(city))
}

/// 地图页给出的地点，名字和地址写在一起，后面跟着坐标
fn map_place(page: &str) -> Option<String> {
    let place = regex::Regex::new(r#""([^"]{4,})",\[-?\d+\.\d+,-?\d+\.\d+\]"#).ok()?;
    Some(place.captures(page)?[1].to_owned())
}

/// 台湾的地点是不是登记的门牌，例如 `21號`。`21-3號` 也算 21 号
fn same_house(place: &str, address: &str) -> bool {
    let build = || {
        let house = taiwan_address(address)?.house;
        regex::Regex::new(&format!(r"(?:^|[^\d-]){house}(?:-\d+)?[號号]")).ok()
    };
    build().is_some_and(|house| house.is_match(place))
}

fn url_encode(text: &str) -> String {
    use std::fmt::Write as _;
    text.bytes().fold(String::new(), |mut out, byte| {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            out.push(byte.into());
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
        out
    })
}

/// 从哪个 Google 页面读地区
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GoogleFormat {
    /// 登录页底部的条款链接：`…/TOS?loc=TW&…`
    Login,
    /// 服务条款页的 `Country version: Taiwan`
    Terms,
    /// YouTube `sw.js_data` 的 `)]}'` 后面是 JSON，里面有语言、地区和看到的地址
    YouTube,
}

/// Google 把来源地址认成哪个国家或地区。这些都不是公开接口，读不出来就算没查到
pub fn parse_google(format: GoogleFormat, status: u16, body: &str) -> Option<String> {
    if status != 200 {
        return None;
    }
    match format {
        GoogleFormat::Login => country_code(body.split_once("TOS?loc=")?.1.get(..2)?),
        GoogleFormat::Terms => {
            let mut rest = body.split_once("Country version:")?.1.trim_start();
            while let Some(tag) = rest.strip_prefix('<') {
                rest = tag.split_once('>')?.1.trim_start();
            }
            let name = rest.split('<').next()?.trim();
            COUNTRY_NAMES
                .iter()
                .find(|(_, found)| *found == name)
                .map(|(code, _)| (*code).into())
        }
        GoogleFormat::YouTube => {
            let json = body.trim_start().trim_start_matches(")]}'");
            let value: serde_json::Value = serde_json::from_str(json).ok()?;
            country_code(value[0][2][0][0][1].as_str()?)
        }
    }
}

/// 问地区的一个 Google 页面
#[derive(Clone, Debug)]
pub struct GooglePage {
    /// 是哪一页，例如登录页
    pub name: &'static str,
    pub url: String,
    pub format: GoogleFormat,
}

impl GooglePage {
    fn site(&self) -> &str {
        let rest = self
            .url
            .split_once("://")
            .map_or(&*self.url, |(_, rest)| rest);
        rest.split('/').next().unwrap_or(rest)
    }
}

/// 补充 DNS 检测网站的返回格式
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DnsFormat {
    /// `{"<IP>": ["<国家代码>", "<国家>, <城市>", "<服务商>"]}`
    Browserleaks,
    /// `{"<IP>": {"CountryCode": …, "City": …, "ISP": …}}`
    Surfshark,
}

/// 补充 DNS 检测网站一次请求看到的服务器。正文不是对象算没拿到；
/// 地址无效的条目跳过，位置认不出的只记地址
pub fn parse_more_dns(
    format: DnsFormat,
    status: u16,
    body: &str,
) -> Option<Vec<(IpAddr, Option<Geo>)>> {
    if status != 200 {
        return None;
    }
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    let found = value
        .as_object()?
        .iter()
        .filter_map(|(key, info)| {
            let ip = key.trim().parse().ok()?;
            let geo = match format {
                DnsFormat::Browserleaks => info[0].as_str().and_then(Geo::new).map(|geo| Geo {
                    // 第二项是“国家, 城市”，只留城市
                    place: info[1]
                        .as_str()
                        .and_then(|place| place.rsplit_once(','))
                        .map(|(_, city)| city.trim().to_owned())
                        .filter(|city| !city.is_empty()),
                    isp: text(&info[2]),
                    ..geo
                }),
                DnsFormat::Surfshark => {
                    info["CountryCode"]
                        .as_str()
                        .and_then(Geo::new)
                        .map(|geo| Geo {
                            place: text(&info["City"]),
                            isp: text(&info["ISP"]),
                            ..geo
                        })
                }
            };
            Some((ip, geo))
        })
        .collect();
    Some(found)
}

/// 补充的 DNS 检测网站
#[derive(Clone, Debug)]
pub struct MoreDns {
    /// 结果里显示的名字
    pub name: &'static str,
    /// `{label}` 换成随机标签
    pub url: String,
    /// 请求几次，每次换一个标签
    pub times: usize,
    pub format: DnsFormat,
}

/// 桌面端和受管终端验收分别访问每个域名的 `/cdn-cgi/trace`。
pub const CLAUDE_SITES: [&str; 3] = ["claude.ai", "claude.com", "api.anthropic.com"];

/// 检查访问的地址。测试时换成本机模拟服务
#[derive(Clone, Debug)]
pub struct Plan {
    /// Claude 各网站的 `/cdn-cgi/trace`
    pub claude: Vec<String>,
    /// `{name}` 换成“会话-随机标签”
    pub dns: String,
    /// `{ip}` 换成要查的地址
    pub geo: String,
    /// IPPure `v1/info`。经档案线路请求，它看到的就是出口
    pub quality: String,
    /// ipapi.is 的几个机房，`{ip}` 换成出口，`{key}` 换成密钥。连不上前一个就换下一个
    pub security: Vec<String>,
    /// ipapi.is 的密钥。没有就不查，界面请用户填
    pub ipapi_key: Option<String>,
    /// 补充的 DNS 检测网站，排在前面的位置优先。看到的服务器一起判定，没拿到结果不算缺证据
    pub more_dns: Vec<MoreDns>,
    /// 问 Google 把出口认成哪里，按票数定。只给人看，不参与判定
    pub google: Vec<GooglePage>,
    /// 登记机构的 RDAP，`{ip}` 换成出口。只给人看，不参与判定
    pub rdap: String,
    /// RIPEstat 的 ASN 注册地，`{asn}` 换成编号
    pub asn: String,
    /// 嵌入的 Google 地图，`{query}` 换成地址。用来看它认不认得这个地址
    pub map: String,
    /// 两次 IPLeak 请求之间的间隔
    pub gap: Duration,
}

impl Default for Plan {
    fn default() -> Self {
        let trace = |host: &str| format!("https://{host}/cdn-cgi/trace");
        let more = |name, url: &str, times, format| MoreDns {
            name,
            url: url.into(),
            times,
            format,
        };
        let page = |name, url: &str, format| GooglePage {
            name,
            url: url.into(),
            format,
        };
        Self {
            claude: CLAUDE_SITES.map(trace).into(),
            dns: "https://{name}.ipleak.net/dnsdetection/".into(),
            geo: "https://ipleak.net/json/{ip}".into(),
            quality: "https://my.ippure.com/v1/info".into(),
            // 先美国，再新加坡、德国。日本没有单独的地址，最后用 api，它按延迟自动分机房
            security: ["us", "sg", "de", "api"]
                .map(|host| format!("https://{host}.ipapi.is/?q={{ip}}&key={{key}}"))
                .to_vec(),
            ipapi_key: None,
            more_dns: vec![
                more(
                    "browserleaks",
                    "https://{label}.dns4.browserleaks.net/",
                    3,
                    DnsFormat::Browserleaks,
                ),
                more(
                    "browserleaks",
                    "https://{label}.dns6.browserleaks.net/",
                    3,
                    DnsFormat::Browserleaks,
                ),
                more(
                    "surfshark",
                    "https://{label}.ipv4.surfsharkdns.com/",
                    5,
                    DnsFormat::Surfshark,
                ),
            ],
            google: vec![
                page(
                    "登录页",
                    // 直接到最后一步，省一次跳转
                    "https://accounts.google.com/v3/signin/identifier?flowName=GlifWebSignIn&flowEntry=ServiceLogin",
                    GoogleFormat::Login,
                ),
                page(
                    "服务条款",
                    "https://policies.google.com/terms?hl=en",
                    GoogleFormat::Terms,
                ),
                page(
                    "首页",
                    "https://www.youtube.com/sw.js_data",
                    GoogleFormat::YouTube,
                ),
            ],
            // ARIN 会把不归它管的转给对应的机构。rdap.org 按来源限流，共用出口的节点常被拒绝
            rdap: "https://rdap.arin.net/registry/ip/{ip}".into(),
            asn: "https://stat.ripe.net/data/rir-stats-country/data.json?resource=AS{asn}".into(),
            map: "https://www.google.com/maps?q={query}&hl=zh-CN&output=embed".into(),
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

const NAMES: [&str; 3] = ["出口", "Claude", "DNS"];

/// 一个 Google 页面投的票。两项都空是还在查
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Vote {
    /// 例如 accounts.google.com
    pub site: String,
    /// 问的是哪一页
    pub page: &'static str,
    /// 国家或地区代码
    pub country: Option<String>,
    /// 没查到的原因
    pub problem: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Poll {
    Checking,
    /// 有了结果，写在 `country`
    Decided,
    /// 票数一样多，定不下来
    Split,
    /// 一票都没有，也没有 ASN 注册地可以推测
    Unknown,
}

/// Google 把出口认成哪里
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Google {
    pub status: Poll,
    pub country: Option<String>,
    /// 页面都查不到，`country` 是按 ASN 注册地推测的
    pub guessed: bool,
    pub votes: Vec<Vote>,
}

impl Google {
    /// 票数过半就定，不等剩下的；都查完时票多的赢。一样多时 ASN 注册地是其中一个就用它，
    /// 一票都没有时按注册地推测。注册地不改变多数页面的结果
    fn count(
        pages: &[GooglePage],
        found: &[Option<Result<String, &'static str>>],
        asn_country: Option<&Result<Option<String>, &'static str>>,
    ) -> Self {
        let votes: Vec<Vote> = pages
            .iter()
            .zip(found)
            .map(|(page, found)| Vote {
                site: page.site().into(),
                page: page.name,
                country: found.clone().and_then(Result::ok),
                problem: match found {
                    Some(Err(reason)) => Some((*reason).into()),
                    _ => None,
                },
            })
            .collect();
        let mut tally: Vec<(&String, usize)> = vec![];
        for code in votes.iter().filter_map(|vote| vote.country.as_ref()) {
            match tally.iter_mut().find(|(known, _)| *known == code) {
                Some((_, count)) => *count += 1,
                None => tally.push((code, 1)),
            }
        }
        tally.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
        let done = found.iter().all(Option::is_some);
        // 有的 ASN 只登记到欧洲或亚太，不是具体的国家或地区
        let registered = asn_country
            .and_then(|found| found.as_ref().ok()?.as_ref())
            .filter(|code| !["EU", "AP"].contains(&code.as_str()));
        let (status, country) = match tally[..] {
            [(code, count), ..] if count * 2 > votes.len() => (Poll::Decided, Some(code)),
            _ if !done => (Poll::Checking, None),
            [(code, first), ref rest @ ..] if rest.iter().all(|(_, count)| *count < first) => {
                (Poll::Decided, Some(code))
            }
            // 要靠注册地定，等它查完
            _ if asn_country.is_none() => (Poll::Checking, None),
            [] => match registered {
                Some(code) => (Poll::Decided, Some(code)),
                None => (Poll::Unknown, None),
            },
            [(_, first), ..] => match registered.filter(|code| {
                tally
                    .iter()
                    .any(|(voted, count)| voted == code && *count == first)
            }) {
                Some(code) => (Poll::Decided, Some(code)),
                None => (Poll::Split, None),
            },
        };
        let (country, guessed) = (country.cloned(), tally.is_empty() && country.is_some());
        Self {
            status,
            country,
            guessed,
            votes,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct IpCheck {
    /// 三项都查完之前是 `Checking`，查完一项就先显示一项
    pub status: Status,
    /// 检查的是哪个出口
    pub exit: Ipv4Addr,
    /// 出口、Claude、DNS 三项
    pub items: Vec<Item>,
    /// IPPure 的评估，不参与判定
    pub quality: Option<Quality>,
    /// IPPure 没查到的原因
    pub quality_problem: Option<String>,
    /// ipapi.is 的安全检测，不参与判定
    pub security: Option<Security>,
    /// ipapi.is 没查到的原因
    pub security_problem: Option<String>,
    /// 密钥有问题时界面请用户重新填：`missing` 没填，`invalid` 无效
    pub security_key: Option<&'static str>,
    /// Google 认成的地区，不参与判定，也不影响 `status` 什么时候查完
    pub google: Google,
    /// 登记机构里的记录，和 Google 一样不参与判定
    pub registration: Registration,
}

/// 查到的内容或没查到的原因。两项都空是还在查
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Field {
    pub value: Option<String>,
    pub problem: Option<String>,
}

impl Field {
    fn new(found: Result<Option<String>, &str>, missing: &str) -> Self {
        match found {
            Ok(Some(value)) => Self {
                value: Some(value),
                problem: None,
            },
            Ok(None) => Self {
                value: None,
                problem: Some(missing.into()),
            },
            Err(reason) => Self {
                value: None,
                problem: Some(reason.into()),
            },
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Registration {
    /// 地址段的分配状态
    pub status: Field,
    /// 登记单位的地址
    pub address: Field,
    /// 在地图上找什么，比地址晚一点有
    pub map: Option<Spot>,
    /// ASN 注册地的国家或地区代码
    pub asn_country: Field,
}

impl Registration {
    fn new(
        network: Option<&Result<Network, &'static str>>,
        map: Option<&Spot>,
        asn_country: Option<&Result<Option<String>, &'static str>>,
    ) -> Self {
        let part = |take: fn(&Network) -> &Option<String>, missing| {
            network.map_or_else(Field::default, |found| {
                Field::new(
                    found.as_ref().map(|n| take(n).clone()).map_err(|e| *e),
                    missing,
                )
            })
        };
        Self {
            status: part(|network| &network.status, "登记机构没有写状态"),
            address: part(|network| &network.address, "登记机构没有公开地址"),
            map: map.cloned(),
            asn_country: asn_country.map_or_else(Field::default, |found| {
                Field::new(found.clone(), "登记机构没有写国家")
            }),
        }
    }
}

/// 结果里 ipapi.is 的三项。填好或删掉密钥后只换这三项，别的结果不动
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecurityPart {
    security: Option<Security>,
    problem: Option<String>,
    key: Option<&'static str>,
}

impl SecurityPart {
    /// `found` 为空且 `finished` 为假时还在查，三项都留空，界面显示“正在查”
    fn new(has_key: bool, found: Option<&Result<Security, &'static str>>, finished: bool) -> Self {
        if !has_key {
            return Self::missing();
        }
        match found {
            Some(Ok(found)) => Self {
                security: Some(found.clone()),
                problem: None,
                key: None,
            },
            Some(Err(reason)) => Self {
                security: None,
                problem: Some((*reason).into()),
                key: (*reason == KEY_INVALID).then_some("invalid"),
            },
            None => Self {
                security: None,
                problem: finished.then(|| NO_RESULT.into()),
                key: None,
            },
        }
    }

    pub fn missing() -> Self {
        Self {
            security: None,
            problem: None,
            key: Some("missing"),
        }
    }

    /// 有密钥、还没查完
    pub fn checking() -> Self {
        Self::new(true, None, false)
    }
}

/// 填好密钥后只查 ipapi.is，不重跑整个检查
pub fn check_security(plan: &Plan, exit: Ipv4Addr, get: &Get<'_>) -> SecurityPart {
    match &plan.ipapi_key {
        Some(key) => {
            let found = security(plan, get, IpAddr::V4(exit), key);
            SecurityPart::new(true, Some(&found), true)
        }
        None => SecurityPart::missing(),
    }
}

impl IpCheck {
    #[must_use]
    pub fn with_security(mut self, part: &SecurityPart) -> Self {
        self.security.clone_from(&part.security);
        self.security_problem.clone_from(&part.problem);
        self.security_key = part.key;
        self
    }

    pub fn checking(plan: &Plan, exit: Ipv4Addr) -> Self {
        let items = NAMES
            .map(|name| Item {
                name,
                status: Status::Checking,
                regions: vec![],
                hosts: if name == "出口" {
                    vec![Host::new(IpAddr::V4(exit))]
                } else {
                    vec![]
                },
                problem: None,
            })
            .into();
        Self {
            status: Status::Checking,
            exit,
            items,
            quality: None,
            quality_problem: None,
            security: None,
            security_problem: None,
            security_key: plan.ipapi_key.is_none().then_some("missing"),
            google: Google::count(&plan.google, &vec![None; plan.google.len()], None),
            registration: Registration::default(),
        }
    }
}

/// 一个地址在哪、属于谁、被哪些网站看到
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Host {
    pub ip: IpAddr,
    /// 国家或地区代码，还没查到时为空
    pub country: Option<String>,
    pub place: Option<String>,
    pub isp: Option<String>,
    pub asn: Option<u32>,
    /// 只在后端用来核对网页版的时区
    #[serde(skip)]
    pub timezone: Option<String>,
    /// 看到它的网站，例如 claude.ai、browserleaks
    pub seen_by: Vec<String>,
    /// 在不在 Claude 支持的地区，查不到或分不出时为空
    pub supported: Option<bool>,
}

impl Host {
    fn new(ip: IpAddr) -> Self {
        Self {
            ip,
            country: None,
            place: None,
            isp: None,
            asn: None,
            timezone: None,
            seen_by: vec![],
            supported: None,
        }
    }

    /// 国家以先给的为准，城市只从同一国家的来源补；服务商和 ASN 和位置无关，缺了就补
    fn locate(&mut self, geo: &Geo) {
        let country = self.country.get_or_insert_with(|| geo.country.clone());
        if *country == geo.country && self.place.is_none() {
            self.place.clone_from(&geo.place);
        }
        if *country == geo.country && self.timezone.is_none() {
            self.timezone.clone_from(&geo.timezone);
        }
        if self.isp.is_none() {
            self.isp.clone_from(&geo.isp);
        }
        self.asn = self.asn.or(geo.asn);
    }

    fn seen(&mut self, by: &str) {
        if !self.seen_by.iter().any(|name| name == by) {
            self.seen_by.push(by.into());
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Item {
    pub name: &'static str,
    pub status: Status,
    /// 看到的国家或地区代码，不在支持地区的排在前面
    pub regions: Vec<String>,
    /// 出口；网站看到的地址；观测到的 DNS 服务器
    pub hosts: Vec<Host>,
    /// 没查完的原因
    pub problem: Option<String>,
}

/// 一次请求的结果。传输没有完成时 `status` 为 0，正文不能用
#[derive(Clone, Debug, Default)]
pub struct Reply {
    pub status: u16,
    pub body: String,
    /// 跳转的目标。检查都不自动跟随跳转
    pub location: Option<String>,
}

impl Reply {
    fn limited(&self) -> bool {
        self.status == 429
    }
}

pub type Get<'a> = dyn Fn(&str) -> Reply + Sync + 'a;

const RDAP_LIMITED: &str = "登记机构限流了";
const RDAP_UNREACHABLE: &str = "暂时连不上登记机构";
const RDAP_INVALID: &str = "登记机构没有给出结果";
const RDAP_ABSENT: &str = "登记机构没有这条记录";
const LIMITED: &str = "检测网站限流了";
const NO_RESULT: &str = "检测网站没有给出结果";
const NO_REGION: &str = "查不到地区";
/// IPLeak 看到的 DNS 服务器在结果里的名字
const IPLEAK: &str = "ipleak";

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

/// 密钥不对、额度用完、限流都不重试。连不上就换下一个机房：实测有节点一直连不上
/// ipapi.is 的新加坡机房，别的机房却正常。其余无效结果重试一次
fn security(plan: &Plan, get: &Get<'_>, ip: IpAddr, key: &str) -> Result<Security, &'static str> {
    let mut urls = plan
        .security
        .iter()
        .map(|url| url.replace("{ip}", &ip.to_string()).replace("{key}", key));
    let Some(mut url) = urls.next() else {
        return Err(NO_RESULT);
    };
    let mut retried = false;
    loop {
        let reply = get(&url);
        let found = parse_security(reply.status, &reply.body, ip);
        if found != Err(NO_RESULT) {
            return found;
        }
        if reply.status == 0 {
            match urls.next() {
                Some(next) => url = next,
                None => return Err(UNREACHABLE),
            }
        } else if retried {
            return found;
        } else {
            retried = true;
        }
    }
}

fn quality(get: &Get<'_>, url: &str) -> Result<(Quality, Option<Geo>), &'static str> {
    let parse = |r: &Reply| parse_quality(r.status, &r.body);
    last(&fetch(get, url, |r| parse(r).is_some()), parse, NO_RESULT)
}

fn google(get: &Get<'_>, page: &GooglePage) -> Result<String, &'static str> {
    let parse = |r: &Reply| parse_google(page.format, r.status, &r.body);
    last(
        &fetch(get, &page.url, |r| parse(r).is_some()),
        parse,
        NO_RESULT,
    )
}

/// 从 ARIN 转到真正的登记机构最多经过几次，实测台湾、日本、韩国和巴西是两次
const HOPS: usize = 5;

/// 跟着跳转拿到最后的结果，只跟到 https
fn follow(get: &Get<'_>, url: &str) -> Reply {
    let mut reply = get(url);
    for _ in 0..HOPS {
        match &reply.location {
            Some(next)
                if matches!(reply.status, 301 | 302 | 303 | 307 | 308)
                    && next.starts_with("https://") =>
            {
                reply = get(next);
            }
            _ => break,
        }
    }
    reply
}

/// 出口在登记机构里的记录。限流和没有这条记录时不重试，其余重试一次
fn network(plan: &Plan, get: &Get<'_>, ip: IpAddr) -> Result<Network, &'static str> {
    let url = plan.rdap.replace("{ip}", &ip.to_string());
    let once = || {
        let reply = follow(get, &url);
        match reply.status {
            0 => Err(RDAP_UNREACHABLE),
            200 => parse_network(&reply.body, ip).ok_or(RDAP_INVALID),
            404 => Err(RDAP_ABSENT),
            429 => Err(RDAP_LIMITED),
            _ => Err(RDAP_INVALID),
        }
    };
    match once() {
        Err(RDAP_UNREACHABLE | RDAP_INVALID) => once(),
        found => found,
    }
}

fn asn_country(plan: &Plan, get: &Get<'_>, asn: u32) -> Result<Option<String>, &'static str> {
    let url = plan.asn.replace("{asn}", &asn.to_string());
    let parse = |r: &Reply| parse_asn_country(r.status, &r.body, asn);
    last(
        &fetch(get, &url, |r| parse(r).is_some()),
        parse,
        RDAP_INVALID,
    )
}

/// 问 Google 地图认不认得这个地址。认不出时它会改搜附近的店，标记会落到不相干的地方，
/// 所以改写过的和按单位名找到的都要核对门牌，都不对就退到路、区、市，
/// 再不行只用地址最后一段
fn spot(plan: &Plan, get: &Get<'_>, address: &str) -> Spot {
    // 要试的写法多，线路不通或限流时不再往下试
    let blocked = Cell::new(false);
    let ask = |query: &str| {
        if blocked.get() {
            return None;
        }
        let url = plan.map.replace("{query}", &url_encode(query));
        let mut page = follow(get, &url);
        if page.status == 0 {
            page = follow(get, &url);
        }
        blocked.set(page.status == 0 || page.limited());
        (page.status == 200).then_some(page.body)
    };
    let same = |page: &str| map_place(page).is_some_and(|place| same_house(&place, address));
    // 原样问只认出路或区时先记下，找不到更准的再用
    let mut whole = None;
    for query in map_queries(address) {
        let Some(page) = ask(&query) else { continue };
        let found = if in_taiwan(address) {
            // 台湾的认不出门牌时会给出整个区或者别的公司，认出时又不一定有 spotlit，只看门牌
            same(&page)
        } else {
            // 认出一个地方时是 spotlit，变成搜索时是 categorical-search。两个都没有说明页面改版了，照常显示。
            // 只认出路或区的留到后面，那里不放大
            (page.contains("\"spotlit\"") || !page.contains("\"categorical-search"))
                && !is_area(&page)
        };
        if found {
            return Spot { query, exact: true };
        }
        if !in_taiwan(address) && page.contains("\"spotlit\"") && is_area(&page) {
            whole.get_or_insert(query);
        }
    }
    for query in building_queries(address) {
        let name = query.split(' ').next().unwrap_or_default().to_lowercase();
        let found = ask(&query).is_some_and(|page| {
            !is_area(&page)
                && map_place(&page).is_some_and(|place| place.to_lowercase().contains(&name))
        });
        if found {
            return Spot { query, exact: true };
        }
    }
    let find = |queries: Vec<String>| {
        queries.into_iter().find(|query| {
            ask(query).is_some_and(|page| {
                is_area(&page)
                    && map_place(&page)
                        .is_none_or(|place| !in_taiwan(address) || same_city(&place, address))
            })
        })
    };
    let (roads, areas) = area_queries(address);
    if let Some(query) = find(roads).or(whole).or_else(|| find(areas)) {
        return Spot {
            query,
            exact: false,
        };
    }
    let area = address.rsplit(", ").next().unwrap_or(address);
    Spot {
        query: area.to_owned(),
        exact: false,
    }
}

/// 用同一个会话先后请求两个随机域名，第二次是为了收到晚到的查询。
/// 每个域名的结果先交给 `seen`，最后返回合并后的结果，以及有没有被限流
fn dns(
    plan: &Plan,
    get: &Get<'_>,
    stop: &(dyn Fn() -> bool + Sync),
    seen: &dyn Fn(&DnsReply),
) -> Vec<(DnsReply, bool)> {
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
        let reply = DnsReply::merge(attempts.iter().map(parse));
        seen(&reply);
        replies.push((reply, limited));
    }
    replies
}

fn locate(plan: &Plan, get: &Get<'_>, ip: IpAddr) -> Result<Geo, &'static str> {
    let url = plan.geo.replace("{ip}", &ip.to_string());
    let parse = |r: &Reply| parse_geo(r.status, &r.body, ip);
    last(&fetch(get, &url, |r| parse(r).is_some()), parse, NO_REGION)
}

/// 地区和查不到的原因合成一项。有不在支持地区的就算失败，其次没查完。
/// `pending` 时还在查，先列出已经看到的；已经看到不支持的不用等
fn item(
    name: &'static str,
    mut hosts: Vec<Host>,
    seen: Vec<Result<String, &'static str>>,
    pending: bool,
) -> Item {
    for host in &mut hosts {
        host.supported = host.country.as_deref().and_then(|code| match region(code) {
            Region::Supported(_) => Some(true),
            Region::Unsupported(_) => Some(false),
            Region::Unknown => None,
        });
    }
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
    // 已经看到不支持的就定了，其余的还在查
    if pending && status != Status::Failed {
        status = Status::Checking;
    }
    Item {
        name,
        status,
        regions,
        hosts,
        problem: (status == Status::Unexecuted).then(|| problem.unwrap_or(NO_RESULT).into()),
    }
}

/// 网站地址里的域名，例如 `https://claude.ai/cdn-cgi/trace` 是 claude.ai
fn site_name(url: &str) -> &str {
    url.trim_end_matches("/cdn-cgi/trace")
        .rsplit('/')
        .next()
        .unwrap_or(url)
}

/// 一个 DNS 检测网站看到的一台服务器
struct Seen {
    ip: IpAddr,
    /// 越小位置越优先：补充网站按 Plan 里的顺序，IPLeak 最后
    rank: usize,
    name: &'static str,
    geo: Option<Geo>,
}

/// 各路请求到目前为止的结果。`None` 是还没查完
#[derive(Default)]
struct Progress {
    sites: Vec<Option<Result<Trace, &'static str>>>,
    quality: Option<Result<(Quality, Option<Geo>), &'static str>>,
    security: Option<Result<Security, &'static str>>,
    seen: Vec<Seen>,
    /// IPLeak 两次 `dnsdetection` 合并后的结果，以及有没有被限流
    ipleak: Option<Vec<(DnsReply, bool)>>,
    /// 在 IPLeak 查的地区
    geo: Vec<(IpAddr, Result<Geo, &'static str>)>,
    /// Google 各页面认成的地区
    google: Vec<Option<Result<String, &'static str>>>,
    /// 出口在登记机构里的记录
    network: Option<Result<Network, &'static str>>,
    map: Option<Spot>,
    asn_country: Option<Result<Option<String>, &'static str>>,
    finished: bool,
}

impl Progress {
    fn add(&mut self, ip: IpAddr, rank: usize, name: &'static str, geo: Option<Geo>) {
        if !self.seen.iter().any(|s| s.ip == ip && s.rank == rank) {
            self.seen.push(Seen {
                ip,
                rank,
                name,
                geo,
            });
        }
    }

    fn lookup(&self, ip: IpAddr) -> Option<&Result<Geo, &'static str>> {
        self.geo
            .iter()
            .find(|(found, _)| *found == ip)
            .map(|(_, found)| found)
    }
}

/// 由目前的结果算出界面看到的样子。没查完的项是 `Checking`，已经看到的地址照常列出
fn snapshot(plan: &Plan, exit: Ipv4Addr, p: &Progress) -> IpCheck {
    let exit_ip = IpAddr::V4(exit);
    let sites_done = p.sites.iter().all(Option::is_some);
    let traces = p.sites.iter().flatten().filter_map(|s| s.as_ref().ok());
    let loc = sites_done.then(|| baseline_loc(exit_ip, traces)).flatten();
    let (quality, ippure_geo) = match &p.quality {
        Some(Ok((quality, geo))) => (Some(quality), geo.as_ref()),
        _ => (None, None),
    };
    let exit_geo = ippure_geo
        .filter(|_| quality.is_some_and(|q| q.ip == exit_ip))
        .or_else(|| p.lookup(exit_ip).and_then(|found| found.as_ref().ok()));

    // 出口地区：网站看到的一致就用，否则看 IPPure，再不行查 IPLeak
    let exit_seen = if !sites_done {
        None
    } else if let Some(loc) = loc {
        Some(Ok(loc))
    } else if let Some(geo) = exit_geo {
        Some(Ok(geo.country.clone()))
    } else if let Some(Err(reason)) = p.lookup(exit_ip) {
        Some(Err(*reason))
    } else {
        p.finished.then_some(Err(NO_REGION))
    };
    let mut exit_host = Host::new(exit_ip);
    if let Some(Ok(code)) = &exit_seen {
        exit_host.country = Some(code.clone());
    }
    if let Some(geo) = exit_geo {
        exit_host.locate(geo);
    }
    let mut exit_hosts = vec![exit_host];
    // IPPure 看到的不是档案出口时也列出来，它的评估说的是那个地址
    if let Some(quality) = quality.filter(|q| q.ip != exit_ip) {
        let mut host = Host::new(quality.ip);
        if let Some(geo) = ippure_geo {
            host.locate(geo);
        }
        exit_hosts.push(host);
    }

    let claude = {
        let mut hosts: Vec<Host> = vec![];
        let mut seen = vec![];
        let mut errors = vec![];
        let mut pending = false;
        for (url, found) in plan.claude.iter().zip(&p.sites) {
            let Some(found) = found else {
                pending = true;
                continue;
            };
            let domain = site_name(url);
            match found {
                Ok(trace) => {
                    seen.push(Ok(trace.loc.clone()));
                    // 同一地址也可能报出不同地区，不能把不支持的地区藏到另一行里。
                    if let Some(host) = hosts
                        .iter_mut()
                        .find(|h| h.ip == trace.ip && h.country.as_ref() == Some(&trace.loc))
                    {
                        host.seen(domain);
                        continue;
                    }
                    let mut host = Host::new(trace.ip);
                    host.country = Some(trace.loc.clone());
                    host.seen(domain);
                    if let Some(geo) = exit_geo.filter(|_| trace.ip == exit_ip) {
                        host.locate(geo);
                    }
                    hosts.push(host);
                }
                Err(reason) => {
                    seen.push(Err(*reason));
                    let message = if *reason == LIMITED {
                        "限流了"
                    } else {
                        "没有给出结果"
                    };
                    errors.push(format!("{domain} {message}"));
                }
            }
        }
        let mut result = item(NAMES[1], hosts, seen, pending && !p.finished);
        if !errors.is_empty() {
            result.problem = Some(errors.join("，"));
        }
        result
    };

    // DNS 服务器按先看到的排，位置按来源的先后
    let mut servers: Vec<Host> = vec![];
    for seen in &p.seen {
        if !servers.iter().any(|h| h.ip == seen.ip) {
            servers.push(Host::new(seen.ip));
        }
    }
    let mut ranked: Vec<&Seen> = p.seen.iter().collect();
    ranked.sort_by_key(|seen| seen.rank);
    for seen in ranked {
        if let Some(host) = servers.iter_mut().find(|h| h.ip == seen.ip) {
            host.seen(seen.name);
            if let Some(geo) = &seen.geo {
                host.locate(geo);
            }
        }
    }
    for host in &mut servers {
        if let Some(Ok(geo)) = p.lookup(host.ip) {
            host.locate(geo);
        }
    }
    let mut dns_seen: Vec<_> = servers
        .iter()
        .filter_map(|host| match (&host.country, p.lookup(host.ip)) {
            (Some(code), _) => Some(Ok(code.clone())),
            (None, Some(Err(reason))) => Some(Err(*reason)),
            (None, _) if p.finished => Some(Err(NO_REGION)),
            _ => None,
        })
        .collect();
    // 只有 IPLeak 缺证据算没查完，补充网站没拿到结果不算
    if let Some(replies) = &p.ipleak {
        for (reply, limited) in replies {
            if reply.problem.is_some() {
                dns_seen.push(Err(if *limited { LIMITED } else { NO_RESULT }));
            }
        }
        if replies.len() < 2 {
            dns_seen.push(Err(NO_RESULT));
        }
    } else if p.finished {
        dns_seen.push(Err(NO_RESULT));
    }
    if p.finished && servers.is_empty() {
        dns_seen.push(Err("没有找到 DNS 服务器"));
    }

    let exit_pending = exit_seen.is_none();
    let items = vec![
        item(
            NAMES[0],
            exit_hosts,
            exit_seen.into_iter().collect(),
            exit_pending,
        ),
        claude,
        item(NAMES[2], servers, dns_seen, !p.finished),
    ];
    IpCheck {
        status: if p.finished {
            items
                .iter()
                .fold(Status::Passed, |status, item| status.worse(item.status))
        } else {
            Status::Checking
        },
        exit,
        items,
        quality: quality.cloned(),
        quality_problem: match &p.quality {
            Some(Err(reason)) => Some((*reason).into()),
            None if p.finished => Some(NO_RESULT.into()),
            _ => None,
        },
        security: None,
        security_problem: None,
        security_key: None,
        google: Google::count(&plan.google, &p.google, p.asn_country.as_ref()),
        registration: Registration::new(p.network.as_ref(), p.map.as_ref(), p.asn_country.as_ref()),
    }
    .with_security(&SecurityPart::new(
        plan.ipapi_key.is_some(),
        p.security.as_ref(),
        p.finished,
    ))
}

/// 收集各路结果，每有变化就把算好的结果交出去
struct Board<'a> {
    plan: &'a Plan,
    exit: Ipv4Addr,
    progress: Mutex<Progress>,
    report: &'a (dyn Fn(&IpCheck) + Sync),
}

impl Board<'_> {
    fn update(&self, change: impl FnOnce(&mut Progress)) -> IpCheck {
        let mut progress = self.progress.lock().unwrap_or_else(PoisonError::into_inner);
        change(&mut progress);
        let check = snapshot(self.plan, self.exit, &progress);
        // 拿着锁交出去，后算出的结果不会被先算出的盖掉
        (self.report)(&check);
        check
    }
}

/// 跑一次检查。`get` 经档案线路发请求；`stop` 返回 true 时结果已经没用，尽快结束。
/// 每查完一部分就把目前的结果交给 `report`，最后返回查完的结果
pub fn run(
    plan: &Plan,
    exit: Ipv4Addr,
    get: &Get<'_>,
    stop: &(dyn Fn() -> bool + Sync),
    report: &(dyn Fn(&IpCheck) + Sync),
) -> IpCheck {
    let board = Board {
        plan,
        exit,
        progress: Mutex::new(Progress {
            sites: vec![None; plan.claude.len()],
            google: vec![None; plan.google.len()],
            ..Progress::default()
        }),
        report,
    };
    board.update(|_| {});
    let board = &board;
    // Google 和登记信息只给人看，和其他检查一起开始，但不让它们等
    thread::scope(|scope| {
        let (asn, wait_asn) = mpsc::channel();
        scope.spawn(move || {
            let found = network(plan, get, IpAddr::V4(exit));
            let address = found.as_ref().ok().and_then(|n| n.address.clone());
            board.update(|p| p.network = Some(found));
            if let Some(address) = address {
                let spot = spot(plan, get, &address);
                board.update(|p| p.map = Some(spot));
            }
        });
        scope.spawn(move || {
            // ASN 由 IPPure 给出，它查完才知道问哪一个
            let found = match wait_asn.recv() {
                Ok(Some(asn)) => asn_country(plan, get, asn),
                _ => Err("没有查到 ASN"),
            };
            board.update(|p| p.asn_country = Some(found));
        });
        for (index, page) in plan.google.iter().enumerate() {
            scope.spawn(move || {
                let found = google(get, page);
                board.update(|p| p.google[index] = Some(found));
            });
        }
        judge(board, get, stop, asn);
    });
    board.update(|_| {})
}

/// 出口、Claude、DNS 三项，以及 IPPure 和 ipapi.is。IPPure 给的 ASN 交给 `asn`
fn judge(
    board: &Board<'_>,
    get: &Get<'_>,
    stop: &(dyn Fn() -> bool + Sync),
    asn: mpsc::Sender<Option<u32>>,
) {
    let (plan, exit) = (board.plan, board.exit);
    // 网站、IPPure、各家 DNS 检测互不依赖，同时查。IPLeak 的两次请求按顺序来
    thread::scope(|scope| {
        let mut waits = vec![];
        for (index, url) in plan.claude.iter().enumerate() {
            waits.push(scope.spawn(move || {
                let found = trace(get, url);
                board.update(|p| p.sites[index] = Some(found));
            }));
        }
        waits.push(scope.spawn(move || {
            let found = quality(get, &plan.quality);
            let _ = asn.send(found.as_ref().ok().and_then(|(_, geo)| geo.as_ref()?.asn));
            board.update(|p| p.quality = Some(found));
        }));
        if let Some(key) = &plan.ipapi_key {
            waits.push(scope.spawn(move || {
                let found = security(plan, get, IpAddr::V4(exit), key);
                board.update(|p| p.security = Some(found));
            }));
        }
        for (rank, site) in plan.more_dns.iter().enumerate() {
            for _ in 0..site.times {
                waits.push(scope.spawn(move || {
                    if stop() {
                        return;
                    }
                    let reply = get(&site.url.replace("{label}", &token(10)));
                    if let Some(found) = parse_more_dns(site.format, reply.status, &reply.body) {
                        board.update(|p| {
                            for (ip, geo) in found {
                                p.add(ip, rank, site.name, geo);
                            }
                        });
                    }
                }));
            }
        }
        let rank = plan.more_dns.len();
        let replies = dns(plan, get, stop, &|reply| {
            board.update(|p| {
                for ip in &reply.servers {
                    p.add(*ip, rank, IPLEAK, None);
                }
            });
        });
        board.update(|p| p.ipleak = Some(replies));
        for wait in waits {
            let _ = wait.join();
        }
    });

    // 别处没给位置的 DNS 服务器，以及还定不下地区的出口，在 IPLeak 一个一个查，免得被限流
    let now = board.update(|_| {});
    let mut ips: Vec<IpAddr> = now.items[2]
        .hosts
        .iter()
        .filter(|host| host.country.is_none())
        .map(|host| host.ip)
        .collect();
    let exit_ip = IpAddr::V4(exit);
    if now.items[0].status == Status::Checking && !ips.contains(&exit_ip) {
        ips.push(exit_ip);
    }
    for ip in ips {
        if stop() {
            break;
        }
        thread::sleep(plan.gap);
        let found = locate(plan, get, ip);
        board.update(|p| p.geo.push((ip, found)));
    }
    board.update(|p| p.finished = true);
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

        let body = r#"{"ip":"203.0.113.7","country_code":"TW","isp_name":"Example","as_number":64500,"city_name":"Taipei"}"#;
        assert_eq!(
            parse_geo(200, body, exit),
            Some(Geo {
                country: "TW".into(),
                place: Some("Taipei".into()),
                isp: Some("Example".into()),
                asn: Some(64500),
                timezone: None,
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
            claude: CLAUDE_SITES.map(|site| format!("trace/{site}")).into(),
            dns: "dns/{name}".into(),
            geo: "geo/{ip}".into(),
            quality: "quality".into(),
            security: vec!["security/{ip}/{key}".into(), "security2/{ip}/{key}".into()],
            ipapi_key: None,
            more_dns: vec![],
            google: vec![],
            rdap: "rdap/{ip}".into(),
            asn: "asn/{asn}".into(),
            map: "map/{query}".into(),
            gap: Duration::ZERO,
        }
    }

    fn ips(item: &Item) -> Vec<IpAddr> {
        item.hosts.iter().map(|host| host.ip).collect()
    }

    /// ipapi.is 的返回。`risky` 时有 VPN、滥用记录和情报源数量
    fn ipapi(ip: &str, risky: bool) -> Reply {
        let extra = if risky {
            r#","vpn":{"service":"NordVPN"},"abuser":{"source_count":7,"total_sources":54}"#
        } else {
            ""
        };
        ok(format!(
            r#"{{"ip":"{ip}","is_vpn":{risky},"is_proxy":{risky},"is_tor":false,"is_crawler":false,"is_abuser":{risky},"company":{{"abuser_score":"0.0098 (Elevated)"}}{extra}}}"#
        ))
    }

    fn ippure(ip: &str, country: &str) -> Reply {
        ok(format!(
            r#"{{"ip":"{ip}","asn":64500,"asOrganization":"Example","countryCode":"{country}","city":"Tokyo","fraudScore":6,"isResidential":false,"isBroadcast":true}}"#
        ))
    }

    fn ok(body: String) -> Reply {
        Reply {
            status: 200,
            body,
            ..Reply::default()
        }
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
        let (result, mut calls, _) = check_with(&plan(), answer);
        // 登记信息和判定无关，单独测
        calls.retain(|url| !url.starts_with("rdap/") && !url.starts_with("asn/"));
        (result, calls)
    }

    /// 同上，另外返回每次交给界面的结果
    fn check_with(
        plan: &Plan,
        answer: impl Fn(&str, usize) -> Reply + Sync,
    ) -> (IpCheck, Vec<String>, Vec<IpCheck>) {
        let reports = Mutex::new(vec![]);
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
        let report = |check: &IpCheck| reports.lock().unwrap().push(check.clone());
        let result = run(plan, EXIT.parse().unwrap(), &get, &|| false, &report);
        let reports = reports.into_inner().unwrap();
        assert_eq!(reports.last(), Some(&result), "最后交出去的就是查完的结果");
        (result, calls.into_inner().unwrap(), reports)
    }

    /// 所有网站看到出口在日本，DNS 服务器也在日本
    fn normal(url: &str, _: usize) -> Reply {
        match url.split('/').next().unwrap() {
            "trace" => trace(EXIT, "JP"),
            "quality" => ippure(EXIT, "JP"),
            "security" | "security2" => ipapi(EXIT, false),
            "dns" => servers(url, &format!(r#""{JP}""#)),
            _ => geo(url, "JP"),
        }
    }

    fn named<'a>(result: &'a IpCheck, name: &str) -> &'a Item {
        result.items.iter().find(|item| item.name == name).unwrap()
    }

    #[test]
    fn supported_line_passes_and_reports_three_items() {
        let (result, calls) = check(normal);
        assert_eq!(result.status, Status::Passed, "{result:?}");
        let names: Vec<_> = result.items.iter().map(|item| item.name).collect();
        assert_eq!(names, ["出口", "Claude", "DNS"]);
        assert!(result.items.iter().all(|item| item.regions == ["JP"]));
        assert_eq!(
            ips(named(&result, "出口")),
            [EXIT.parse::<IpAddr>().unwrap()]
        );
        assert_eq!(ips(named(&result, "DNS")), [JP.parse::<IpAddr>().unwrap()]);
        assert_eq!(named(&result, "DNS").hosts[0].seen_by, [IPLEAK]);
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
    fn exit_region_comes_from_ippure_then_ipleak_when_no_site_saw_the_exit() {
        let missed = |url: &str, n| match url {
            u if u.starts_with("trace/") => trace("2001:db8::7", "JP"),
            u if u == format!("geo/{EXIT}") => geo(u, "TW"),
            _ => normal(url, n),
        };
        let (result, calls) = check(|url, n| match url {
            "quality" => ippure(EXIT, "KR"),
            _ => missed(url, n),
        });
        assert!(
            !calls.contains(&format!("geo/{EXIT}")),
            "IPPure 看到了出口就不再查 IPLeak"
        );
        let exit = &named(&result, "出口").hosts[0];
        assert_eq!(exit.country.as_deref(), Some("KR"));
        assert_eq!(exit.isp.as_deref(), Some("Example"));
        assert_eq!(exit.asn, Some(64500));
        assert_eq!(
            result.quality,
            Some(Quality {
                ip: EXIT.parse().unwrap(),
                score: 6,
                residential: false,
                broadcast: true,
            })
        );

        let (result, calls) = check(|url, n| match url {
            "quality" => Reply::default(),
            _ => missed(url, n),
        });
        assert!(calls.contains(&format!("geo/{EXIT}")));
        assert_eq!(named(&result, "出口").regions, ["TW"]);
        assert_eq!(result.status, Status::Passed, "IPPure 没查到不影响判定");
        assert_eq!(result.quality, None);
        assert_eq!(result.quality_problem.as_deref(), Some(NO_RESULT));
        assert_eq!(
            ips(named(&result, "Claude")),
            ["2001:db8::7".parse::<IpAddr>().unwrap()]
        );
        assert_eq!(
            named(&result, "Claude").hosts[0].seen_by,
            ["claude.ai", "claude.com", "api.anthropic.com"]
        );
    }

    #[test]
    fn ippure_seeing_another_address_is_listed_apart() {
        let (result, _) = check(|url, n| match url {
            "quality" => ippure("2001:db8::9", "JP"),
            _ => normal(url, n),
        });
        let exit = named(&result, "出口");
        assert_eq!(
            ips(exit),
            [
                EXIT.parse::<IpAddr>().unwrap(),
                "2001:db8::9".parse().unwrap()
            ]
        );
        assert_eq!(exit.hosts[0].isp, None, "别的地址的服务商不算到出口上");
        assert_eq!(result.status, Status::Passed);
    }

    #[test]
    fn each_part_shows_up_as_soon_as_it_is_done() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Instant;
        let claude_done = AtomicBool::new(false);
        let reports = Mutex::new(vec![]);
        let get = |url: &str| {
            if url.starts_with("dns/") {
                // DNS 等 Claude 先出结果
                let until = Instant::now() + Duration::from_secs(5);
                while !claude_done.load(Ordering::SeqCst) && Instant::now() < until {
                    thread::sleep(Duration::from_millis(10));
                }
            }
            normal(url, 0)
        };
        let report = |check: &IpCheck| {
            if named(check, "Claude").status != Status::Checking {
                claude_done.store(true, Ordering::SeqCst);
            }
            reports.lock().unwrap().push(check.clone());
        };
        let exit = EXIT.parse().unwrap();
        let result = run(&plan(), exit, &get, &|| false, &report);
        let reports = reports.into_inner().unwrap();
        assert_eq!(
            reports[0],
            IpCheck::checking(&plan(), exit),
            "一开始三项都在查"
        );
        assert!(
            reports.iter().any(|c| c.status == Status::Checking
                && named(c, "Claude").status == Status::Passed
                && named(c, "DNS").status == Status::Checking),
            "Claude 查完就先显示"
        );
        assert!(
            reports
                .iter()
                .any(|c| c.status == Status::Checking && !named(c, "DNS").hosts.is_empty()),
            "DNS 服务器边查边列"
        );
        assert_eq!(result.status, Status::Passed);
    }

    #[test]
    fn unsupported_shows_before_the_check_finishes() {
        let (result, _, reports) = check_with(&plan(), |url, n| match url {
            u if u.starts_with("dns/") => servers(u, &format!(r#""{HK}""#)),
            u if u == format!("geo/{HK}") => geo(u, "HK"),
            _ => normal(url, n),
        });
        assert!(
            reports
                .iter()
                .any(|c| c.status == Status::Checking && named(c, "DNS").status == Status::Failed),
            "看到不支持的就先报，不等其余的"
        );
        assert_eq!(result.status, Status::Failed);
        assert_eq!(named(&result, "DNS").hosts[0].supported, Some(false));
    }

    #[test]
    fn ipapi_replies_are_parsed() {
        let exit: IpAddr = EXIT.parse().unwrap();
        let clean = ipapi(EXIT, false);
        let found = parse_security(200, &clean.body, exit).unwrap();
        assert!(!found.vpn && !found.abuser);
        assert_eq!(found.abuse_hits, None, "没有滥用记录时不返回情报源数量");
        assert_eq!(found.company_abuse.as_deref(), Some("0.0098 (Elevated)"));

        let risky = parse_security(200, &ipapi(EXIT, true).body, exit).unwrap();
        assert_eq!(risky.vpn_service.as_deref(), Some("NordVPN"));
        assert_eq!((risky.abuse_hits, risky.abuse_sources), (Some(7), Some(54)));

        let invalid = r#"{"error":"Invalid API key","error_code":"ERR_FORBIDDEN_INVALID_API_KEY"}"#;
        assert_eq!(parse_security(403, invalid, exit), Err(KEY_INVALID));
        let quota = r#"{"error":"quota","error_code":"ERR_QUOTA_EXCEEDED"}"#;
        assert_eq!(parse_security(403, quota, exit), Err(QUOTA_USED));
        assert_eq!(parse_security(429, "", exit), Err(LIMITED));
        assert_eq!(
            parse_security(200, &ipapi("203.0.113.8", false).body, exit),
            Err(NO_RESULT),
            "地址不符"
        );
        assert_eq!(
            parse_security(200, &clean.body.replace("is_tor", "x"), exit),
            Err(NO_RESULT),
            "标记缺一个都不用"
        );
    }

    #[test]
    fn ipapi_runs_only_with_a_key_and_never_decides_the_result() {
        // 没有密钥：不请求，界面请用户填
        let (result, calls) = check(normal);
        assert!(!calls.iter().any(|c| c.starts_with("security/")));
        assert_eq!(result.security_key, Some("missing"));
        assert_eq!(
            (result.security.as_ref(), result.security_problem.as_ref()),
            (None, None)
        );

        // 有密钥：经同一个 get 请求，带上出口和密钥
        let keyed = Plan {
            ipapi_key: Some("k1".into()),
            ..plan()
        };
        let (result, calls, _) = check_with(&keyed, |url, n| match url {
            u if u.starts_with("security/") => ipapi(EXIT, true),
            _ => normal(url, n),
        });
        assert!(calls.contains(&format!("security/{EXIT}/k1")));
        assert_eq!(result.security_key, None);
        assert!(result.security.as_ref().is_some_and(|s| s.vpn && s.abuser));
        assert_eq!(result.status, Status::Passed, "有风险标记也不影响判定");

        // 密钥无效：不重试，界面请用户重填
        let (result, calls, _) = check_with(&keyed, |url, n| match url {
            u if u.starts_with("security/") => Reply {
                status: 403,
                body: r#"{"error_code":"ERR_FORBIDDEN_INVALID_API_KEY"}"#.into(),
                ..Reply::default()
            },
            _ => normal(url, n),
        });
        assert_eq!(
            calls.iter().filter(|c| c.starts_with("security/")).count(),
            1
        );
        assert_eq!(result.security_key, Some("invalid"));
        assert_eq!(result.security_problem.as_deref(), Some(KEY_INVALID));
        assert_eq!(result.status, Status::Passed);

        // 第一个机房连不上，换下一个就查到了，不算失败
        let (result, calls, _) = check_with(&keyed, |url, n| match url {
            u if u.starts_with("security/") => Reply::default(),
            _ => normal(url, n),
        });
        let asked: Vec<_> = calls.iter().filter(|c| c.starts_with("security")).collect();
        assert_eq!(
            asked,
            [
                &format!("security/{EXIT}/k1"),
                &format!("security2/{EXIT}/k1")
            ]
        );
        assert!(result.security.is_some(), "{result:?}");
        assert_eq!(result.security_problem, None);

        // 每个机房都连不上才说明
        let (result, calls, _) = check_with(&keyed, |url, n| match url {
            u if u.starts_with("security") => Reply::default(),
            _ => normal(url, n),
        });
        assert_eq!(
            calls.iter().filter(|c| c.starts_with("security")).count(),
            2
        );
        assert_eq!(result.security_problem.as_deref(), Some(UNREACHABLE));
        assert_eq!(result.security_key, None);

        // 连上了但内容不对，同一个机房重试一次后仍是没拿到结果，不换机房
        let (result, calls, _) = check_with(&keyed, |url, n| match url {
            u if u.starts_with("security/") => Reply {
                status: 200,
                body: "{}".into(),
                ..Reply::default()
            },
            _ => normal(url, n),
        });
        assert_eq!(
            calls.iter().filter(|c| c.starts_with("security")).count(),
            2
        );
        assert!(!calls.iter().any(|c| c.starts_with("security2")));
        assert_eq!(result.security_problem.as_deref(), Some(NO_RESULT));
    }

    /// 联系人，地址写在 `label` 里
    fn contact(role: &str, label: &str) -> serde_json::Value {
        serde_json::json!({
            "roles": [role],
            "vcardArray": ["vcard", [
                ["fn", {}, "text", "Example"],
                ["adr", { "label": label }, "text", ["", "", "", "", "", "", ""]],
            ]],
        })
    }

    /// 203.0.113.0/24 的登记记录
    fn network(status: &str, country: Option<&str>, entities: serde_json::Value) -> String {
        serde_json::json!({
            "startAddress": "203.0.113.0", "endAddress": "203.0.113.255",
            "type": status, "status": ["active"], "country": country, "entities": entities,
        })
        .to_string()
    }

    fn address(body: &str) -> Option<String> {
        parse_network(body, "203.0.113.9".parse().unwrap())
            .unwrap()
            .address
    }

    #[test]
    fn registered_networks_are_parsed() {
        let us = "1800 Bishops Gate Blvd\nMt Laurel\nNJ\n08054\nUnited States";
        let body = network(
            "Assigned PA",
            None,
            serde_json::json!([contact("abuse", "Elsewhere"), contact("registrant", us)]),
        );
        let found = parse_network(&body, "203.0.113.9".parse().unwrap()).unwrap();
        assert_eq!(found.status.as_deref(), Some("ASSIGNED PA"));
        assert_eq!(
            found.address.as_deref(),
            Some("1800 Bishops Gate Blvd, Mt Laurel, NJ, 08054, United States")
        );
        assert_eq!(
            parse_network(&body, "198.51.100.1".parse().unwrap()),
            None,
            "不在这一段里"
        );
        assert_eq!(
            parse_network("<html>", "203.0.113.9".parse().unwrap()),
            None
        );
    }

    #[test]
    fn registered_addresses_end_with_the_country() {
        let one = |country, role: &str, label: &str| {
            address(&network(
                "ALLOCATED",
                country,
                serde_json::json!([contact(role, label)]),
            ))
        };
        assert_eq!(
            one(Some("SG"), "technical", "67 Ubi Avenue 1,\n\nStarHub Green").as_deref(),
            Some("67 Ubi Avenue 1, StarHub Green, Singapore"),
            "亚太不写国家时补上"
        );
        assert_eq!(
            one(Some("HK"), "administrative", "PO Box 9896 GPO\nHong Kong").as_deref(),
            Some("PO Box 9896 GPO, Hong Kong"),
            "写了就不重复"
        );
        assert_eq!(
            one(None, "registrant", "-\nFigueroa\nBuenos Aires\nAR").as_deref(),
            Some("Figueroa, Buenos Aires, Argentina"),
            "南美只写代码"
        );
        assert_eq!(
            one(Some("KR"), "abuse", "Seocho-ro 398, Seoul"),
            None,
            "投诉联系人是登记机构自己"
        );
    }

    #[test]
    fn address_falls_back_to_the_description() {
        let described = |lines: &[&str]| {
            address(
                &serde_json::json!({
                    "startAddress": "203.0.113.0", "endAddress": "203.0.113.255",
                    "country": "TW", "remarks": [{ "title": "description", "description": lines }],
                })
                .to_string(),
            )
        };
        assert_eq!(
            described(&[
                "Chunghwa Telecom",
                "No.21, Hsin-Yi Rd., sec. 1",
                "Taipei Taiwan"
            ])
            .as_deref(),
            Some("Chunghwa Telecom, No.21, Hsin-Yi Rd., sec. 1, Taipei Taiwan")
        );
        assert_eq!(described(&["Mass Internet"]), None);
        assert_eq!(described(&["Example", "abuse: 1@example.com"]), None);
    }

    /// 地址写在别的国家时不补登记的国家
    #[test]
    fn country_is_not_added_to_an_address_abroad() {
        let read = |country: &str| {
            let body = serde_json::json!({
                "startAddress": EXIT, "endAddress": EXIT, "country": "GB",
                "entities": [{"roles": ["registrant"], "vcardArray": ["vcard", [
                    ["adr", {"label": format!("1 Arch Street\n{country}")}, "text", []],
                ]]}],
            });
            parse_network(&body.to_string(), EXIT.parse().unwrap())
                .unwrap()
                .address
                .unwrap()
        };
        assert_eq!(read("UNITED STATES"), "1 Arch Street, UNITED STATES");
        assert_eq!(read("London"), "1 Arch Street, London, United Kingdom");
    }

    /// 旧拼写按规则换，不靠路名表
    #[test]
    fn old_spellings_become_pinyin() {
        for (old, new) in [
            ("Chang-An", "Chang'an"),
            ("Cheng-Te", "Chengde"),
            ("Cheng-Teh", "Chengde"),
            ("Chien-Kuo", "Jianguo"),
            ("Chung-Cheng", "Zhongzheng"),
            ("Chung-Hsiao", "Zhongxiao"),
            ("Chung-Hsing", "Zhongxing"),
            ("Chung-Hua", "Zhonghua"),
            ("Chung-Shan", "Zhongshan"),
            ("Chung-Yang", "Zhongyang"),
            ("Fu-Hsing", "Fuxing"),
            ("Ho-Ping", "Heping"),
            ("Hsin-Hai", "Xinhai"),
            ("Hsin-Sheng", "Xinsheng"),
            ("Hsin-Yi", "Xinyi"),
            ("Hsin Yi", "Xinyi"),
            ("Hsinyi", "Xinyi"),
            ("Jen-Ai", "Ren'ai"),
            ("Jui-Kuang", "Ruiguang"),
            ("Kuang-Fu", "Guangfu"),
            ("Li-Te", "Lide"),
            ("Min-Chuan", "Minquan"),
            ("Min-Sheng", "Minsheng"),
            ("Min-Tsu", "Minzu"),
            ("Nan-King", "Nanjing"),
            ("Pa-Te", "Bade"),
            ("Pa-Teh", "Bade"),
            ("Tun-Hua", "Dunhua"),
            ("Tun-Hwa", "Dunhua"),
            ("Wen-Hsin", "Wenxin"),
            ("Chunghsiao", "Zhongxiao"),
        ] {
            let found = respell(old);
            assert!(found.iter().any(|name| name == new), "{old}: {found:?}");
            assert!(found.len() <= SPELLINGS);
        }
        for name in [
            "Roosevelt",
            "Jingshan",
            "Zhongxiao",
            "Xinyi",
            "Ruiguang",
            "Bade",
            "1st",
            "",
        ] {
            assert!(respell(name).is_empty(), "{name} 不是旧拼写");
        }
    }

    #[test]
    fn addresses_are_rewritten_until_google_can_find_them() {
        let has = |address: &str, query: &str| {
            let queries = map_queries(address);
            assert!(queries.iter().any(|q| q == query), "{queries:#?}");
        };
        has(
            "Example Network, 15F, No.100, Sec 5, Chung-Hsiao E. Rd., Taipei Taiwan",
            "No. 100, Section 5, Zhongxiao East Road, Taipei, Taiwan",
        );
        has(
            "Chunghwa Telecom, No.21, Hsin-Yi Rd., sec. 1, Taipei Taiwan",
            "No. 21, Section 1, Xinyi Road, Taipei, Taiwan",
        );
        has(
            "15,Li-Te Rd., Peitou, Taipei 112, Taiwan, Taipei, 112, R.O.C",
            "No. 15, Lide Road, Peitou, Taipei, Taiwan",
        );
        has(
            "No. 196, Sec 1, West Dist., Taiyuan Rd., Taichung City 403023, Taiwan (R.O.C)",
            "No. 196, Section 1, Taiyuan Road, Taichung City, Taiwan",
        );
        has(
            "Example, 2F. 5, No. 10, Sanmin Rd., Zhubei City, Hsinchu County, Taiwan",
            "No. 10, Sanmin Road, Zhubei City, Hsinchu County, Taiwan",
        );
        has(
            "Tokyo Portcity Takeshiba Office Tower 22F, 1-7-1, Kaigan, Japan",
            "1-7-1, Kaigan, Japan",
        );
        assert_eq!(
            map_queries("101 Townsend Street, San Francisco, United States").len(),
            1,
            "没什么可去掉的只问一次"
        );
        for (part, rest) in [
            ("22/F.", ""),
            ("3F-1", ""),
            ("12th Floor", ""),
            ("Tower 22F", "Tower"),
            ("5th Street", "5th Street"),
        ] {
            assert_eq!(without_floors(&[part]).join(""), rest, "{part}");
        }
        assert_eq!(url_encode("a b,é"), "a%20b%2C%C3%A9");
    }

    #[test]
    fn asn_country_must_be_for_the_same_asn() {
        let reply = |places: &str| {
            format!(
                r#"{{"data":{{"located_resources":[{places}],"parameters":{{"resource":"64500"}}}}}}"#
            )
        };
        let us = reply(r#"{"resource":"64500","location":"US"}"#);
        assert_eq!(parse_asn_country(200, &us, 64500), Some(Some("US".into())));
        assert_eq!(parse_asn_country(200, &us, 1), None, "不是这个 ASN");
        assert_eq!(parse_asn_country(200, &reply(""), 64500), Some(None));
        assert_eq!(parse_asn_country(500, &us, 64500), None);
    }

    /// 地图页的样子：`known` 是要找的内容，`place` 是认出的地点
    fn map_page(url: &str, known: &str, place: &str) -> Reply {
        ok(if url.ends_with(&format!("/{}", url_encode(known))) {
            format!(r#"["spotlit",["0x1","{place}",[25.03,121.52],"1"]]"#)
        } else {
            r#"["categorical-search-results-injection"]"#.into()
        })
    }

    /// Google 认出哪种写法就用哪种；都认不出时只给城市，不放标记
    #[test]
    fn map_uses_the_first_spelling_google_recognizes() {
        let address = "Unit, 1 Example Rd, Taipei Taiwan";
        let asked = Mutex::new(vec![]);
        let find = |known: &str, place: &str| {
            asked.lock().unwrap().clear();
            let get = |url: &str| {
                asked.lock().unwrap().push(url.to_owned());
                if url.starts_with("map/") {
                    return Reply {
                        status: 302,
                        location: Some(format!("https://embed.test/{url}")),
                        ..Reply::default()
                    };
                }
                map_page(url, known, place)
            };
            spot(&plan(), &get, address)
        };
        let exact = |query: &str| Spot {
            query: query.into(),
            exact: true,
        };
        let area = Spot {
            query: "Taipei Taiwan".into(),
            exact: false,
        };
        assert_eq!(find(address, "範例路1號"), exact(address));
        assert_eq!(asked.lock().unwrap().len(), 2, "跟一次跳转就停");
        let rewritten = "No. 1, Example Road, Taipei, Taiwan";
        assert_eq!(find(rewritten, "範例路1號"), exact(rewritten));
        assert_eq!(find(address, "台北市內湖區"), area, "只认出区");
        assert_eq!(find("nowhere", ""), area);
    }

    /// 门牌找不到就退到路，再退到区；店和别的市的同名路不算
    #[test]
    fn map_narrows_to_a_road_or_district_without_the_house() {
        let find = |address: &str, known: &str, place: &str, kind: &str| {
            let get = |url: &str| {
                ok(if url.ends_with(&format!("/{}", url_encode(known))) {
                    format!(
                        r#"["categorical-search","gcid:{kind}",["0x1","{place}",[25.03,121.52],"1"]]"#
                    )
                } else {
                    r#"["categorical-search"]"#.into()
                })
            };
            let found = spot(&plan(), &get, address);
            assert!(!found.exact);
            found.query
        };
        let address = "Example, No. 21, Sec. 1, Hsin-Yi Rd., Da-an Dist., Taipei Taiwan";
        let road = "Section 1, Xinyi Road, Da-an Dist, Taipei, Taiwan";
        let area = "Da-an Dist, Taipei, Taiwan";
        assert_eq!(find(address, road, "台北市信义路一段", "route"), road);
        assert_eq!(
            find(address, road, "台北市信义路", "hotel"),
            "Taipei Taiwan"
        );
        assert_eq!(
            find(address, road, "新北市信義路", "route"),
            "Taipei Taiwan"
        );
        assert_eq!(
            find(address, area, "臺北市大安區", "administrative_area2"),
            area
        );

        let address = "22/F., 3 Lockhart Road, Wanchai, Hong Kong";
        let road = "Lockhart Road, Wanchai, Hong Kong";
        let area = "Wanchai, Hong Kong";
        assert_eq!(find(address, road, "香港駱克道", "route"), road);
        assert_eq!(find(address, area, "香港湾仔", "neighborhood"), area);
        assert_eq!(find(address, area, "香港湾仔", "restaurant"), "Hong Kong");
    }

    #[test]
    fn map_stops_asking_when_the_line_is_down() {
        for (status, times) in [(0, 2), (429, 1)] {
            let asked = Mutex::new(0);
            let get = |_: &str| {
                *asked.lock().unwrap() += 1;
                Reply {
                    status,
                    ..Reply::default()
                }
            };
            let address = "Example, No. 21, Sec. 1, Hsin-Yi Rd., Taipei Taiwan";
            assert_eq!(spot(&plan(), &get, address).query, "Taipei Taiwan");
            assert_eq!(*asked.lock().unwrap(), times, "{status}");
        }
    }

    /// 台湾的登记单位写在说明里，联系人的地址有写错的
    #[test]
    fn taiwan_descriptions_come_before_contacts() {
        let read = |country: &str| {
            let body = serde_json::json!({
                "startAddress": EXIT, "endAddress": EXIT, "country": country,
                "remarks": [{"title": "description", "description":
                    ["Example", "No.21, Hsin-Yi Rd., sec. 1", "Taipei Taiwan"]}],
                "entities": [{"roles": ["administrative"], "vcardArray": ["vcard", [
                    ["adr", {"label": "Example\nNo. 21, Sec. 21, Hsin-Yi Rd.\nTaipei Taiwan"}, "text", []],
                ]]}],
            });
            parse_network(&body.to_string(), EXIT.parse().unwrap())
                .unwrap()
                .address
                .unwrap()
        };
        assert!(read("TW").contains("sec. 1,"));
        assert!(
            read("HK").contains("Sec. 21,"),
            "其他地区的说明常常不是地址"
        );
    }

    /// 房间号、大厦、门牌和路挤在一起时也能拆开
    #[test]
    fn streets_are_found_inside_a_long_line() {
        let read = |address: &str| {
            let found = find_street(address).unwrap();
            (
                found.building.unwrap_or_default(),
                found.house.unwrap_or_default(),
                found.road.unwrap_or_default(),
                found.areas,
            )
        };
        let area = |areas: &[&str]| areas.iter().map(|&a| a.to_owned()).collect::<Vec<_>>();
        assert_eq!(
            read("Rm. 1801 Easey Comm Bldg 253-261 Hennessy Road, HK, Wanchai, HONG KONG"),
            (
                "Easey Comm Bldg".into(),
                "253-261 Hennessy Road".into(),
                "Hennessy Road".into(),
                area(&["Wanchai, HONG KONG", "HONG KONG"])
            )
        );
        assert_eq!(
            read(
                "20th Floor, Yidi Port, No. 20 Jiuxianqiao Road, Chaoyang District, Beijing, China"
            ),
            (
                String::new(),
                "20 Jiuxianqiao Road".into(),
                "Jiuxianqiao Road".into(),
                area(&["Chaoyang District, Beijing, China", "Beijing, China"])
            )
        );
        assert_eq!(
            read("Building A2,No.1,Disheng West Road, Beijing, China").1,
            "1 Disheng West Road"
        );
        assert_eq!(
            read("No.56, ROOM-104, KABARAYE PAGODA ROAD,YANGON, Myanmar").1,
            "",
            "房间号不是门牌"
        );
        assert_eq!(
            read("24 Toegye-ro, Jung-gu, Seoul, South Korea").2,
            "Toegye-ro"
        );
        assert_eq!(
            read("22/F., 3 Lockhart Road, Hong Kong Wanchai").3,
            area(&["Hong Kong Wanchai"])
        );
        assert_eq!(read("PO Box 9896 GPO, Hong Kong").3, area(&["Hong Kong"]));
        assert!(find_street("Example, Vietnam").is_none());
    }

    #[test]
    fn map_prefers_the_house_then_the_building_then_the_road() {
        let address = "Rm. 1801 Easey Comm Bldg 253-261 Hennessy Road, HK, Wanchai, HONG KONG";
        let find = |known: &str, place: &str, kind: &str| {
            let get = |url: &str| {
                ok(if url.ends_with(&format!("/{}", url_encode(known))) {
                    format!(r#"["spotlit","gcid:{kind}",["0x1","{place}",[22.27,114.17],"1"]]"#)
                } else {
                    r#"["categorical-search"]"#.into()
                })
            };
            let found = spot(&plan(), &get, address);
            (found.query, found.exact)
        };
        let house = "253-261 Hennessy Road, Wanchai, HONG KONG";
        let tower = "Easey Comm Bldg, Wanchai, HONG KONG";
        let road = "Hennessy Road, Wanchai, HONG KONG";
        let nothing = ("HONG KONG".to_owned(), false);
        assert_eq!(
            find(house, "Easey", "compound_building"),
            (house.into(), true)
        );
        assert_eq!(
            find(house, "軒尼詩道", "route"),
            (house.into(), false),
            "认出的只是路，不放大"
        );
        assert_eq!(
            find(tower, "Easey Comm.Bldg", "building"),
            (tower.into(), true)
        );
        assert_eq!(find(tower, "Other Bldg", "building"), nothing, "别的大厦");
        assert_eq!(
            find(road, "香港香港島軒尼詩道", "route"),
            (road.into(), false)
        );
        for kind in ["neighborhood", "postal_code"] {
            assert_eq!(find(address, "香港灣仔", kind), (address.into(), false));
        }
    }

    /// ARIN 转给别的机构时跟过去；登记信息查不到不影响检查通过
    #[test]
    fn registration_follows_the_registries_and_never_decides_the_result() {
        let moved = |to: &str| Reply {
            status: 303,
            location: Some(to.into()),
            ..Reply::default()
        };
        let exit_network = network("ASSIGNED", Some("JP"), serde_json::json!([]))
            .replace("203.0.113.0", EXIT)
            .replace("203.0.113.255", EXIT);
        let (result, calls, _) = check_with(&plan(), |url, n| {
            match url {
            "https://apnic.test/ip" => ok(exit_network.clone()),
            "asn/64500" => ok(
                r#"{"data":{"located_resources":[{"location":"JP"}],"parameters":{"resource":"64500"}}}"#
                    .into(),
            ),
            url if url.starts_with("rdap/") => moved("https://apnic.test/ip"),
            _ => normal(url, n),
        }
        });
        assert_eq!(result.status, Status::Passed);
        let found = &result.registration;
        assert_eq!(found.status.value.as_deref(), Some("ASSIGNED"));
        assert_eq!(found.address.value, None);
        assert_eq!(
            found.address.problem.as_deref(),
            Some("登记机构没有公开地址")
        );
        assert_eq!(found.asn_country.value.as_deref(), Some("JP"));
        assert!(calls.contains(&format!("rdap/{EXIT}")));

        let failing = |status: u16, to: Option<&str>| {
            let (result, calls, _) = check_with(&plan(), |url, n| {
                if url.starts_with("rdap/") {
                    Reply {
                        status,
                        location: to.map(str::to_owned),
                        ..Reply::default()
                    }
                } else {
                    normal(url, n)
                }
            });
            assert_eq!(result.status, Status::Passed, "只给人看");
            let asked = calls.iter().filter(|url| url.starts_with("rdap/"));
            (result.registration.status.problem.unwrap(), asked.count())
        };
        assert_eq!(failing(0, None), (RDAP_UNREACHABLE.into(), 2));
        assert_eq!(failing(429, None), (RDAP_LIMITED.into(), 1));
        assert_eq!(failing(404, None), (RDAP_ABSENT.into(), 1));
        assert_eq!(
            failing(302, Some("http://plain.test/")),
            (RDAP_INVALID.into(), 2),
            "不跟到没加密的地址"
        );
    }

    #[test]
    fn asn_is_not_asked_when_ippure_did_not_give_it() {
        let (result, calls, _) = check_with(&plan(), |url, n| match url {
            "quality" => Reply::default(),
            _ => normal(url, n),
        });
        assert!(!calls.iter().any(|url| url.starts_with("asn/")));
        assert_eq!(
            result.registration.asn_country.problem.as_deref(),
            Some("没有查到 ASN")
        );
    }

    #[test]
    fn google_region_is_read_from_its_pages() {
        let read = |format, body: &str| parse_google(format, 200, body);
        let login =
            r#"<a href="https://accounts.google.com/TOS?loc=US&amp;hl=en-US&amp;privacy=true""#;
        assert_eq!(read(GoogleFormat::Login, login).as_deref(), Some("US"));
        let terms =
            r#"role="button">Country version:</a> United States</p><h2 id="whats-covered">"#;
        assert_eq!(read(GoogleFormat::Terms, terms).as_deref(), Some("US"));
        let youtube = ")]}'\n[[\"yt.sw.adr\",null,[[[\"en\",\"TW\",null,\"203.0.113.7\"]]]]]";
        assert_eq!(read(GoogleFormat::YouTube, youtube).as_deref(), Some("TW"));
        // 改版、认不出的国名、验证页和错误状态都算没查到
        for (format, body) in [
            (GoogleFormat::Login, "<a href=\"/TOS\">"),
            (GoogleFormat::Login, "TOS?loc="),
            (GoogleFormat::Terms, "Country version:</a> Nowhere</p>"),
            (GoogleFormat::Terms, "Country version:<a"),
            (GoogleFormat::YouTube, ")]}'\n[]"),
            (GoogleFormat::YouTube, "<html>unusual traffic</html>"),
        ] {
            assert_eq!(read(format, body), None, "{body}");
        }
        assert_eq!(parse_google(GoogleFormat::Login, 429, login), None);
        assert!(
            COUNTRY_NAMES
                .iter()
                .all(|(code, _)| country_code(code).as_deref() == Some(code))
        );
    }

    #[test]
    fn google_result_goes_to_the_majority() {
        let pages = Plan::default().google;
        let count_with = |votes: [&str; 3], asn: Option<Result<Option<String>, &'static str>>| {
            let found = votes.map(|vote| match vote {
                "" => None,
                "-" => Some(Err(NO_RESULT)),
                code => Some(Ok(code.to_string())),
            });
            let result = Google::count(&pages, &found, asn.as_ref());
            assert_eq!(
                result.guessed,
                result.country.is_some() && result.votes.iter().all(|v| v.country.is_none())
            );
            (result.status, result.country)
        };
        let count = |votes| count_with(votes, Some(Err(NO_RESULT)));
        let registered = |votes, code: &str| count_with(votes, Some(Ok(Some(code.into()))));
        let decided = |code: &str| (Poll::Decided, Some(code.to_string()));
        assert_eq!(count(["", "", ""]), (Poll::Checking, None));
        assert_eq!(count(["TW", "", ""]), (Poll::Checking, None));
        assert_eq!(count(["TW", "", "TW"]), decided("TW"), "过半就不等了");
        assert_eq!(count(["CN", "CN", "US"]), decided("CN"));
        assert_eq!(count(["TW", "US", ""]), (Poll::Checking, None));
        assert_eq!(count(["TW", "US", "JP"]), (Poll::Split, None));
        assert_eq!(count(["-", "US", "JP"]), (Poll::Split, None));
        assert_eq!(count(["-", "US", "-"]), decided("US"));
        assert_eq!(count(["-", "-", "-"]), (Poll::Unknown, None));

        // 注册地不改变多数页面的结果，只在一样多和都查不到时用
        assert_eq!(registered(["CN", "CN", "US"], "US"), decided("CN"));
        assert_eq!(registered(["-", "JP", "-"], "US"), decided("JP"));
        assert_eq!(registered(["TW", "US", "JP"], "US"), decided("US"));
        assert_eq!(registered(["-", "US", "JP"], "JP"), decided("JP"));
        assert_eq!(registered(["-", "US", "JP"], "TW"), (Poll::Split, None));
        assert_eq!(registered(["-", "-", "-"], "US"), decided("US"));
        assert_eq!(registered(["-", "-", "-"], "EU"), (Poll::Unknown, None));
        assert_eq!(registered(["-", "-", ""], "US"), (Poll::Checking, None));
        for votes in [["-", "US", "JP"], ["-", "-", "-"]] {
            assert_eq!(count_with(votes, None), (Poll::Checking, None), "等注册地");
        }
        assert_eq!(count_with(["TW", "TW", "-"], None), decided("TW"));
        assert_eq!(count_with(["-", "US", "-"], None), decided("US"));
        let sites: Vec<_> = pages.iter().map(GooglePage::site).collect();
        assert_eq!(
            sites,
            [
                "accounts.google.com",
                "policies.google.com",
                "www.youtube.com"
            ]
        );
    }

    #[test]
    fn slow_google_does_not_hold_back_the_check() {
        let plan = Plan {
            google: Plan::default().google,
            ..plan()
        };
        let (result, _, reports) = check_with(&plan, |url, n| {
            if url.contains("google") || url.contains("youtube") {
                thread::sleep(Duration::from_millis(300));
                return Reply::default();
            }
            normal(url, n)
        });
        assert!(
            reports.iter().any(
                |check| check.status == Status::Passed && check.google.status == Poll::Checking
            )
        );
        assert_eq!(result.google.status, Poll::Unknown);
        assert_eq!(result.status, Status::Passed, "没查到也不影响判定");
    }

    fn more_plan() -> Plan {
        let more = |name, url: &str, times, format| MoreDns {
            name,
            url: url.into(),
            times,
            format,
        };
        Plan {
            more_dns: vec![
                more("browserleaks", "bl/{label}", 2, DnsFormat::Browserleaks),
                more("surfshark", "ss/{label}", 1, DnsFormat::Surfshark),
            ],
            ..plan()
        }
    }

    #[test]
    fn more_dns_sites_add_servers_with_their_location() {
        const OTHER: &str = "198.51.100.77";
        let (result, calls, _) = check_with(&more_plan(), |url, n| {
            match url.split('/').next().unwrap() {
                "bl" => ok(format!(
                    r#"{{"{HK}":["HK","Hong Kong, Hong Kong","Google LLC"],"{JP}":["JP","Japan, Tokyo","Cloudflare"]}}"#
                )),
                "ss" => ok(format!(
                    r#"{{"{JP}":{{"CountryCode":"JP","City":"Osaka","ISP":"Cloudflare"}},"{OTHER}":{{"CountryCode":"","City":"","ISP":""}}}}"#
                )),
                _ => normal(url, n),
            }
        });
        let count = |prefix: &str| calls.iter().filter(|c| c.starts_with(prefix)).count();
        assert_eq!(count("bl/"), 2);
        assert_eq!(count("ss/"), 1);
        assert_eq!(
            calls
                .iter()
                .filter(|c| c.starts_with("geo/"))
                .collect::<Vec<_>>(),
            [&format!("geo/{OTHER}")],
            "别处给了位置的不再查"
        );
        let dns = named(&result, "DNS");
        assert_eq!(dns.status, Status::Failed);
        assert_eq!(dns.regions, ["HK", "JP"]);
        let host = |ip: &str| dns.hosts.iter().find(|h| h.ip.to_string() == ip).unwrap();
        let jp = host(JP);
        assert_eq!(
            jp.seen_by,
            ["browserleaks", "surfshark", IPLEAK],
            "按 Plan 里的顺序"
        );
        assert_eq!(
            jp.place.as_deref(),
            Some("Tokyo"),
            "排在前面的网站给的位置优先"
        );
        assert_eq!(jp.isp.as_deref(), Some("Cloudflare"));
        assert_eq!(host(HK).place.as_deref(), Some("Hong Kong"));
        assert_eq!(
            host(OTHER).country.as_deref(),
            Some("JP"),
            "没给位置的在 IPLeak 查"
        );
        assert_eq!(dns.hosts.len(), 3);
    }

    #[test]
    fn more_dns_sites_failing_do_not_block_a_pass() {
        let (result, _, _) = check_with(&more_plan(), |url, n| {
            match url.split('/').next().unwrap() {
                "bl" => Reply {
                    status: 503,
                    body: String::new(),
                    ..Reply::default()
                },
                "ss" => ok("<html></html>".into()),
                _ => normal(url, n),
            }
        });
        assert_eq!(named(&result, "DNS").status, Status::Passed, "{result:?}");
        assert_eq!(result.status, Status::Passed);
    }

    #[test]
    fn ippure_and_more_dns_replies_are_parsed() {
        let body = r#"{"ip":"203.0.113.7","asn":64500,"asOrganization":"Example","countryCode":"TW","city":"Taipei","fraudScore":6,"isResidential":true,"isBroadcast":false}"#;
        let (quality, geo) = parse_quality(200, body).unwrap();
        assert_eq!(quality.score, 6);
        assert!(quality.residential && !quality.broadcast);
        assert_eq!(
            geo,
            Some(Geo {
                country: "TW".into(),
                place: Some("Taipei".into()),
                isp: Some("Example".into()),
                asn: Some(64500),
                timezone: None,
            })
        );
        assert_eq!(parse_quality(200, &body.replace("fraudScore", "x")), None);
        assert_eq!(parse_quality(200, &body.replace(":6,", ":600,")), None);
        assert_eq!(parse_quality(429, body), None);
        let no_place = parse_quality(200, &body.replace(r#""TW""#, r#""XX""#)).unwrap();
        assert_eq!(no_place.1, None, "位置认不出也留着评估");

        let bl = r#"{"74.125.41.30":["TW","Taiwan, Taipei","Google LLC"],"bad":["TW","x","y"],"2404:6800::1":["XX","",""]}"#;
        let found = parse_more_dns(DnsFormat::Browserleaks, 200, bl).unwrap();
        assert_eq!(found.len(), 2, "地址无效的跳过");
        let geo_of = |ip: &str| {
            found
                .iter()
                .find(|(found, _)| found.to_string() == ip)
                .unwrap()
                .1
                .clone()
        };
        assert_eq!(
            geo_of("74.125.41.30"),
            Some(Geo {
                country: "TW".into(),
                place: Some("Taipei".into()),
                isp: Some("Google LLC".into()),
                asn: None,
                timezone: None,
            })
        );
        assert_eq!(geo_of("2404:6800::1"), None);
        assert_eq!(
            parse_more_dns(DnsFormat::Browserleaks, 200, "{}"),
            Some(vec![])
        );

        let ss = r#"{"74.125.41.30":{"ISP":"Google Servers","Country":"Taiwan","City":"","IP":"74.125.41.30","Leak":true,"CountryCode":"TW"}}"#;
        let found = parse_more_dns(DnsFormat::Surfshark, 200, ss).unwrap();
        let geo = found[0].1.as_ref().unwrap();
        assert_eq!(geo.place, None);
        assert_eq!(geo.isp.as_deref(), Some("Google Servers"));
        assert_eq!(parse_more_dns(DnsFormat::Surfshark, 200, "[]"), None);
        assert_eq!(parse_more_dns(DnsFormat::Surfshark, 0, ""), None);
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
                ..Reply::default()
            },
            "trace/claude.com" if n == 0 => ok("<html>Just a moment...</html>".into()),
            _ => normal(url, n),
        });
        let count = |u: &str| calls.iter().filter(|c| *c == u).count();
        assert_eq!(count("trace/claude.ai"), 1, "限流不重试");
        assert_eq!(count("trace/claude.com"), 2, "人机验证页重试一次");
        let claude = named(&result, "Claude");
        assert_eq!(claude.status, Status::Unexecuted);
        assert_eq!(claude.problem.as_deref(), Some("claude.ai 限流了"));
        assert_eq!(claude.regions, ["JP"], "其他网站的结果照常显示");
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
        assert_eq!(
            claude.problem.as_deref(),
            Some("api.anthropic.com 没有给出结果")
        );
        assert_eq!(result.status, Status::Failed);
    }

    #[test]
    fn claude_domains_keep_their_own_address_and_region() {
        let (result, _) = check(|url, n| match url {
            "trace/claude.com" => trace(EXIT, "HK"),
            "trace/api.anthropic.com" => trace("2001:db8::7", "JP"),
            _ => normal(url, n),
        });
        let claude = named(&result, "Claude");
        assert_eq!(claude.status, Status::Failed);
        assert_eq!(claude.hosts.len(), 3);
        assert_eq!(claude.hosts[0].seen_by, ["claude.ai"]);
        assert_eq!(claude.hosts[0].supported, Some(true));
        assert_eq!(claude.hosts[1].seen_by, ["claude.com"]);
        assert_eq!(claude.hosts[1].supported, Some(false));
        assert_eq!(claude.hosts[2].seen_by, ["api.anthropic.com"]);
        assert!(claude.hosts[2].ip.is_ipv6());
    }

    #[test]
    fn missing_claude_com_cannot_be_replaced_by_other_domains() {
        let (result, calls) = check(|url, n| match url {
            "trace/claude.com" => Reply::default(),
            _ => normal(url, n),
        });
        let claude = named(&result, "Claude");
        assert_eq!(
            calls
                .iter()
                .filter(|url| *url == "trace/claude.com")
                .count(),
            2
        );
        assert_eq!(claude.problem.as_deref(), Some("claude.com 没有给出结果"));
        assert_eq!(claude.hosts[0].seen_by, ["claude.ai", "api.anthropic.com"]);
        assert_eq!(result.status, Status::Unexecuted);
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
        assert!(dns.hosts.is_empty());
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
