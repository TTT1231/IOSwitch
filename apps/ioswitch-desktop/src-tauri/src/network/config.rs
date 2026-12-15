//! 从模板生成完整的 Mihomo 运行配置。

use std::net::Ipv6Addr;

use serde_json::json;
use serde_yaml_ng::{Mapping, Value};

use super::{Error, Profile, Settings};

const TEMPLATE: &str = include_str!("base.yaml");
/// 局域网授权必须放在默认拒绝规则之前
const LAN_DENY_START: &str = "DOMAIN-SUFFIX,local,REJECT";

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
    set(
        "listeners",
        json!([{
            "name": "ioswitch",
            "type": "mixed",
            "listen": "127.0.0.1",
            "port": proxy_port,
            "udp": false,
            "users": [],
            "rule": "ioswitch-profile",
        }]),
    )?;
    config.insert("proxies".into(), Value::Sequence(nodes(&profile.chain)?));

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

    let mut allow = vec![];
    for lan in &profile.lan {
        if !lan.ip.is_private() || lan.port == 0 {
            return Err(invalid("局域网授权只接受单个内网 IPv4 地址和端口"));
        }
        let (ip, port) = (lan.ip, lan.port);
        allow.push(Value::from(format!(
            "AND,((NETWORK,TCP),(DST-PORT,{port}),(IP-CIDR,{ip}/32,no-resolve)),DIRECT"
        )));
    }
    let at = rules
        .iter()
        .position(|rule| rule == LAN_DENY_START)
        .ok_or_else(|| invalid("模板缺少内网拒绝规则"))?;
    rules.splice(at..at, allow);

    // 拒绝回连必须早于本机放行，所以紧跟第一条 IPv6 规则
    let mut ports = settings.known_proxies.clone();
    ports.extend([proxy_port, controller_port]);
    ports.sort_unstable();
    ports.dedup();
    let ports = ports
        .iter()
        .map(u16::to_string)
        .collect::<Vec<_>>()
        .join("/");
    rules.splice(
        1..1,
        ["(DOMAIN,localhost)", "(IP-CIDR,127.0.0.0/8,no-resolve)"]
            .map(|host| Value::from(format!("AND,((DST-PORT,{ports}),{host}),REJECT"))),
    );
    serde_yaml_ng::to_string(&config).map_err(yaml)
}

/// 把线路统一命名为 profile-proxy、profile-relay-1……并重新连接前后依赖
fn nodes(chain: &[Value]) -> Result<Vec<Value>, Error> {
    if chain.is_empty() {
        return Err(Error::Config("档案没有绑定节点".into()));
    }
    let name = |index: usize| {
        if index == 0 {
            "profile-proxy".to_string()
        } else {
            format!("profile-relay-{index}")
        }
    };
    let mut result = vec![];
    for (index, node) in chain.iter().enumerate() {
        let mut node = node
            .as_mapping()
            .cloned()
            .ok_or_else(|| Error::Config("节点格式不对".into()))?;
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
        node.insert("name".into(), name(index).into());
        node.insert("ip-version".into(), "ipv4".into());
        node.insert("udp".into(), false.into());
        node.remove("dialer-proxy");
        if index + 1 < chain.len() {
            node.insert("dialer-proxy".into(), name(index + 1).into());
        }
        result.push(Value::Mapping(node));
    }
    Ok(result)
}

fn strings(items: &[String]) -> Value {
    Value::Sequence(
        items
            .iter()
            .map(|item| Value::from(item.as_str()))
            .collect(),
    )
}

fn yaml(error: serde_yaml_ng::Error) -> Error {
    Error::Config(error.to_string())
}
