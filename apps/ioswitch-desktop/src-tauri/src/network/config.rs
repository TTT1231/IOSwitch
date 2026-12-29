//! 从模板生成完整的 Mihomo 运行配置。

use std::{
    fs,
    net::{Ipv4Addr, Ipv6Addr},
    path::Path,
};

use ioswitch_terminal::lan::{self, Net};
use serde_json::json;
use serde_yaml_ng::{Mapping, Value};
use sha2::{Digest, Sha256};

use super::{Error, Profile, Settings, clash::Hop, store, trackers};

const TEMPLATE: &str = include_str!("base.yaml");
/// 放行开关插在局域网的规则前面
const LAN_DENY_START: &str = "DOMAIN-SUFFIX,local,REJECT";
/// 网页版单独一个入口，端口和终端的一样，只是换了本机地址
pub(crate) const WEB_HOST: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 2);
pub(super) const WEB_RULES: &str = "ioswitch-web";
/// 内核一条规则最多收这么多个端口，超了整份配置都不接受
const RULE_PORTS: usize = 28;
/// 放行开关的规则集。出口核对通过前里面没有能匹配的规则，业务请求都被拒绝
pub(super) const GATE: &str = "ioswitch-gate";
const GATE_PATH: &str = "./providers/ioswitch-gate.yaml";
/// 防广告跟踪的规则集，只有网页版的入口用。关闭时里面没有能匹配的规则
pub(super) const TRACKERS: &str = "ioswitch-trackers";
const TRACKERS_PATH: &str = "./providers/ioswitch-trackers.yaml";
/// 局域网里信任的设备，只有终端的入口用
pub(super) const TRUSTED: &str = "ioswitch-trusted";
const TRUSTED_PATH: &str = "./providers/ioswitch-trusted.yaml";

pub fn render(
    settings: &Settings,
    profile: &Profile,
    controller_port: u16,
    proxy_port: u16,
    secret: &str,
) -> Result<String, Error> {
    let invalid = |message: &str| Error::Config(message.into());
    if controller_port == 0 || proxy_port == 0 || controller_port == proxy_port {
        return Err(invalid("控制端口和代理端口必须是两个不同的有效端口"));
    }
    if secret.len() != 64 || !secret.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(invalid("控制密钥缺失或格式不对"));
    }

    let mut config: Mapping = serde_yaml_ng::from_str(TEMPLATE).map_err(yaml)?;
    let mut set = |key: &str, value: serde_json::Value| -> Result<(), Error> {
        config.insert(key.into(), serde_yaml_ng::to_value(value).map_err(yaml)?);
        Ok(())
    };
    set(
        "external-controller",
        json!(format!("127.0.0.1:{controller_port}")),
    )?;
    set("secret", json!(secret))?;
    let log_level = settings.log_level.trim().to_ascii_lowercase();
    if !matches!(
        log_level.as_str(),
        "silent" | "error" | "warning" | "info" | "debug"
    ) {
        return Err(invalid(
            "日志级别只允许 silent、error、warning、info 或 debug",
        ));
    }
    set("log-level", json!(log_level))?;
    set(
        "listeners",
        json!(
            [
                ("ioswitch", Ipv4Addr::LOCALHOST, "ioswitch-profile"),
                (WEB_RULES, WEB_HOST, WEB_RULES),
            ]
            .map(|(name, listen, rule)| {
                json!({
                    "name": name,
                    "type": "mixed",
                    "listen": listen,
                    "port": proxy_port,
                    "udp": false,
                    "users": [],
                    "rule": rule,
                })
            })
        ),
    )?;
    set(
        "rule-providers",
        json!({
            GATE: { "type": "file", "behavior": "classical", "format": "yaml", "path": GATE_PATH },
            TRACKERS: { "type": "file", "behavior": "classical", "format": "yaml", "path": TRACKERS_PATH },
            TRUSTED: { "type": "file", "behavior": "classical", "format": "yaml", "path": TRUSTED_PATH },
        }),
    )?;
    bind_chain(&mut config, &profile.chain)?;

    let dns = config
        .get_mut("dns")
        .and_then(Value::as_mapping_mut)
        .ok_or_else(|| invalid("模板缺少 dns"))?;
    dns.insert("nameserver".into(), strings(&settings.nameservers));
    for key in [
        "default-nameserver",
        "proxy-server-nameserver",
        "direct-nameserver",
    ] {
        dns.insert(key.into(), strings(&settings.system_dns));
    }

    let rules = config
        .get_mut("sub-rules")
        .and_then(|value| value.get_mut("ioswitch-profile"))
        .and_then(Value::as_sequence_mut)
        .ok_or_else(|| invalid("模板缺少子规则"))?;
    if rules.pop() != Some("MATCH,REJECT".into()) {
        return Err(invalid("模板的子规则没有以拒绝结尾"));
    }
    rules.push("MATCH,profile-proxy".into());

    // 留着的子 Shell 在内核启动后马上就能连进来，核对出口时只放行核对本身。
    // 规则集读不到也算没放行
    let exit_url: ureq::http::Uri = settings
        .exit_url
        .parse()
        .map_err(|_| invalid("出口检测地址无效"))?;
    let exit_host = exit_url.host().ok_or_else(|| invalid("出口检测地址无效"))?;
    let gate = Value::from(format!(
        "AND,((NOT,((RULE-SET,{GATE}))),(NOT,((DOMAIN,{exit_host})))),REJECT"
    ));
    let at = rules
        .iter()
        .position(|rule| rule == LAN_DENY_START)
        .ok_or_else(|| invalid("模板缺少内网拒绝规则"))?;
    rules.insert(at, gate);

    // 拒绝回连必须早于本机放行，所以紧跟第一条 IPv6 规则
    let mut ports = settings.known_proxies.clone();
    ports.extend([proxy_port, controller_port]);
    ports.sort_unstable();
    ports.dedup();
    let deny = ports.chunks(RULE_PORTS).flat_map(|ports| {
        let ports = ports
            .iter()
            .map(u16::to_string)
            .collect::<Vec<_>>()
            .join("/");
        ["(DOMAIN,localhost)", "(IP-CIDR,127.0.0.0/8,no-resolve)"]
            .map(|host| Value::from(format!("AND,((DST-PORT,{ports}),{host}),REJECT")))
    });
    rules.splice(1..1, deny);

    // 网页版照上面的规则，网页访问不了局域网。终端和桌面应用可以连信任的设备，除了 DNS：路由器会把
    // 查询转到外网。没信任的按 TCP 拒绝，写法和网页版的不同，日志里才分得出是谁要连
    let mut web = rules.clone();
    web.insert(1, format!("RULE-SET,{TRACKERS},REJECT").into());
    let at = lan::RANGES
        .iter()
        .map(|net| {
            let net = range(net);
            let deny = format!("IP-CIDR,{net},REJECT,no-resolve");
            rules.iter().position(|rule| *rule == deny)
        })
        .collect::<Option<Vec<_>>>()
        .and_then(|all| all.into_iter().min())
        .ok_or_else(|| invalid("模板缺少内网拒绝规则"))?;
    let each = |head: &str| {
        lan::RANGES
            .map(|net| format!("AND,({head},(IP-CIDR,{},no-resolve)),REJECT", range(&net)).into())
    };
    let trusted = Value::from(format!("RULE-SET,{TRUSTED},DIRECT,no-resolve"));
    let own = each("(DST-PORT,53/853)")
        .into_iter()
        .chain([trusted])
        .chain(each("(NETWORK,TCP)"));
    rules.splice(at..at, own);
    config["sub-rules"][WEB_RULES] = Value::Sequence(web);
    serde_yaml_ng::to_string(&config).map_err(yaml)
}

/// 显示的写法省掉了 /32，规则里要写全
fn range(net: &Net) -> String {
    format!("{}/{}", net.ip, net.prefix)
}

/// 内核日志里，终端和桌面应用要连局域网里没信任的设备，被拒绝了
pub(super) fn refused_lan(line: &str) -> Option<Ipv4Addr> {
    let (_, rest) = line.split_once("[TCP] ")?.1.split_once(" --> ")?;
    let (target, rule) = rest.split_once(" match ")?;
    let (ip, port) = target.rsplit_once(':')?;
    let ip = ip.parse::<Ipv4Addr>().ok()?;
    // 自动分到的地址段里有云服务器的信息接口，很多工具启动时都去探一下
    let probed = ip.is_link_local();
    let ours = rule.contains("Network,tcp") && rule.contains("using REJECT");
    (ours && !["53", "853"].contains(&port) && lan::is_lan(ip) && !probed).then_some(ip)
}

/// 中转节点的名称前缀，后面跟第几跳
pub(super) const RELAY_PREFIX: &str = "profile-relay-";

pub(super) fn hop_name(index: usize) -> String {
    if index == 0 {
        "profile-proxy".into()
    } else {
        format!("{RELAY_PREFIX}{index}")
    }
}

pub(super) fn provider_id(index: usize) -> String {
    format!("profile-provider-{index}")
}

pub(super) fn provider_path(index: usize) -> String {
    format!("./providers/{}.yaml", provider_id(index))
}

/// 只写选中的节点，并沿用来源缓存的修改时间，免得切档后更新周期重新计时
pub(super) fn seed_providers(dir: &Path, chain: &[Hop]) -> Result<(), Error> {
    for (index, hop) in chain.iter().enumerate() {
        if hop.managed() {
            write_provider(dir, index, &hop.node)?;
            continue;
        }
        let Some(sub) = hop.download() else {
            continue;
        };
        let Some(modified) = sub.modified else {
            // 还没下载过。目录里若有旧文件，可能属于另一份订阅，不能让内核读到
            let _ = fs::remove_file(dir.join(provider_path(index)));
            continue;
        };
        write_provider(dir, index, &hop.node)?;
        fs::File::options()
            .write(true)
            .open(dir.join(provider_path(index)))
            .and_then(|file| file.set_modified(modified))
            .map_err(|_| Error::Config("无法初始化档案订阅缓存".into()))?;
    }
    Ok(())
}

/// 写入放行开关。两种内容的规则条数不同，放行后据此确认内核已经换上
pub(super) fn write_gate(dir: &Path, open: bool) -> Result<(), Error> {
    let rules: &[&str] = if open {
        &["NETWORK,TCP", "NETWORK,UDP"]
    } else {
        &["DOMAIN,closed.invalid"]
    };
    write_rules(dir, GATE_PATH, rules)
}

/// 放行开关打开时的规则条数
pub(super) const GATE_OPEN_COUNT: usize = 2;

/// 写入防广告跟踪的规则，返回条数。开和关的条数不同，切换后据此确认内核已经换上
pub(super) fn write_trackers(dir: &Path, block: bool) -> Result<usize, Error> {
    let rules: Vec<String> = if block {
        trackers::DOMAINS
            .iter()
            .map(|domain| format!("DOMAIN-SUFFIX,{domain}"))
            .collect()
    } else {
        vec!["DOMAIN,allowed.invalid".into()]
    };
    write_rules(dir, TRACKERS_PATH, &rules)?;
    Ok(rules.len())
}

/// 写入局域网里信任的设备，返回条数
pub(super) fn write_trusted(dir: &Path, nets: &[Net]) -> Result<usize, Error> {
    let mut rules = vec!["DOMAIN,trusted.invalid".to_string()];
    rules.extend(
        nets.iter()
            .map(|net| format!("IP-CIDR,{},no-resolve", range(net))),
    );
    write_rules(dir, TRUSTED_PATH, &rules)?;
    Ok(rules.len())
}

fn write_rules(dir: &Path, path: &str, rules: &[impl serde::Serialize]) -> Result<(), Error> {
    let text = serde_yaml_ng::to_string(&json!({ "payload": rules })).map_err(yaml)?;
    fs::create_dir_all(dir.join("providers"))
        .map_err(|_| Error::Config("无法写入内核规则".into()))?;
    store::replace(&dir.join(path), &text)
}

/// 写入只含一个节点的订阅文件，返回写入内容的指纹。内核会监视它，所以先写临时文件再替换
pub(super) fn write_provider(dir: &Path, index: usize, node: &Value) -> Result<String, Error> {
    let data = provider_text(node)?;
    fs::create_dir_all(dir.join("providers"))
        .map_err(|_| Error::Config("无法初始化档案订阅缓存".into()))?;
    store::replace(&dir.join(provider_path(index)), &data)?;
    Ok(file_print(data.as_bytes()))
}

pub(super) fn provider_text(node: &Value) -> Result<String, Error> {
    let mut cache = Mapping::new();
    cache.insert("proxies".into(), Value::Sequence(vec![node.clone()]));
    serde_yaml_ng::to_string(&cache).map_err(yaml)
}

/// 节点文件内容的指纹。和写入时的一个字节不同就算被改过
pub(super) fn file_print(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// 订阅文件里这个节点的参数指纹。文件不在或节点不在时为空
pub(super) fn provider_node_print(dir: &Path, index: usize, name: &str) -> Option<String> {
    let cache = super::clash::read(&dir.join(provider_path(index))).ok()?;
    let node = cache
        .get("proxies")?
        .as_sequence()?
        .iter()
        .find(|node| node.get("name").and_then(Value::as_str) == Some(name))?;
    Some(super::clash::fingerprint(node))
}

/// 节点不在订阅里了。文件不能为空，否则内核继续用旧节点，所以换成一个选不中的名称
pub(super) fn missing_node(name: &str) -> Value {
    let mut node = Mapping::new();
    node.insert("name".into(), format!("{name}（已移除）").into());
    node.insert("type".into(), "socks5".into());
    node.insert("server".into(), "127.0.0.1".into());
    node.insert("port".into(), 1.into());
    Value::Mapping(node)
}

/// 节点必须有服务器地址，且不能只有 IPv6
pub(super) fn check_server(node: &Value) -> Result<(), Error> {
    let server = node
        .get("server")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if server.is_empty() {
        return Err(Error::Config("节点缺少服务器地址".into()));
    }
    if server.trim_matches(['[', ']']).parse::<Ipv6Addr>().is_ok() {
        return Err(Error::Config("不支持只有 IPv6 地址的节点".into()));
    }
    Ok(())
}

/// 静态节点和固定到单个订阅成员的策略组共用同一套线路名称。
fn bind_chain(config: &mut Mapping, chain: &[Hop]) -> Result<(), Error> {
    if chain.is_empty() {
        return Err(Error::Config("档案没有绑定节点".into()));
    }
    let mut proxies = vec![];
    let mut providers = Mapping::new();
    let mut groups = vec![];
    for (index, hop) in chain.iter().enumerate() {
        let next = (index + 1 < chain.len()).then(|| hop_name(index + 1));
        let mut node = hop
            .node
            .as_mapping()
            .cloned()
            .ok_or_else(|| Error::Config("节点格式不对".into()))?;
        if !hop.needs_initial_download() {
            check_server(&hop.node)?;
        }
        if hop.subscription.is_some() {
            let name = node
                .get("name")
                .and_then(Value::as_str)
                .filter(|name| !name.is_empty() && !name.chars().any(char::is_control))
                .ok_or_else(|| Error::Config("订阅节点名称无效".into()))?;
            // Mihomo 用反引号分隔多个正则。名称内的反引号也必须转义。
            let literal = regex::escape(name).replace('\x60', r"\x60");
            let id = provider_id(index);
            let mut provider = json!({
                "type": "file",
                "path": provider_path(index),
                "override": {
                    "ip-version": "ipv4", "udp": false,
                    "dialer-proxy": next.unwrap_or_default(),
                },
            });
            if let Some(sub) = hop.download() {
                provider["type"] = "http".into();
                provider["url"] = json!(sub.url);
                provider["interval"] = sub.interval.into();
                provider["proxy"] = sub.proxy.into();
                if let Some(header) = &sub.header {
                    provider["header"] = json!(header);
                }
            }
            // 过滤放在组上。若在 provider 上过滤，零匹配会被视为下载失败并继续用旧节点。
            groups.push(
                serde_yaml_ng::to_value(json!({
                    "name": hop_name(index), "type": "select", "hidden": true,
                    "use": [id], "filter": format!(r"^{literal}\z"),
                    "exclude-type": "Direct|Compatible|Pass|Reject|RejectDrop|Dns|ReMatch",
                    "empty-fallback": "REJECT",
                }))
                .map_err(yaml)?,
            );
            providers.insert(id.into(), serde_yaml_ng::to_value(provider).map_err(yaml)?);
            continue;
        }
        node.insert("name".into(), hop_name(index).into());
        node.insert("ip-version".into(), "ipv4".into());
        node.insert("udp".into(), false.into());
        node.remove("dialer-proxy");
        if let Some(next) = next {
            node.insert("dialer-proxy".into(), next.into());
        }
        proxies.push(Value::Mapping(node));
    }
    config.insert("proxies".into(), Value::Sequence(proxies));
    if !providers.is_empty() {
        config.insert("proxy-providers".into(), Value::Mapping(providers));
        config.insert("proxy-groups".into(), Value::Sequence(groups));
    }
    Ok(())
}

fn strings(items: &[String]) -> Value {
    Value::Sequence(
        items
            .iter()
            .map(|item| Value::from(item.as_str()))
            .collect(),
    )
}

fn yaml(_: serde_yaml_ng::Error) -> Error {
    Error::Config("无法生成档案运行配置".into())
}
