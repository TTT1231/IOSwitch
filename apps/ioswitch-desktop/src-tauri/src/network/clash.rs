//! 读取 Clash Verge 的配置，提取选中的节点和它依赖的中转节点。
//! 不使用其中的规则、DNS 和端口设置。

use std::{
    fs,
    path::{Path, PathBuf},
    time::SystemTime,
};

use regex::Regex;
use serde::Serialize;
use serde_json::json;
use serde_yaml_ng::Value;

use super::{Error, config};

const MAX_DEPTH: usize = 5;

pub struct ClashConfig {
    root: Value,
    dir: PathBuf,
}

/// 线路中的一跳。订阅信息只在解析来源时附加，不从节点字段读取，也不发给前端。
#[derive(Clone)]
pub struct Hop {
    pub node: Value,
    pub(super) subscription: Option<Subscription>,
}

impl From<Value> for Hop {
    fn from(node: Value) -> Self {
        Self {
            node,
            subscription: None,
        }
    }
}

impl Hop {
    pub(super) fn needs_initial_download(&self) -> bool {
        self.subscription
            .as_ref()
            .is_some_and(|s| s.modified.is_none())
    }
}

#[derive(Clone)]
pub(super) struct Subscription {
    pub url: String,
    pub interval: u32,
    pub proxy: &'static str,
    pub header: Option<Value>,
    pub modified: Option<SystemTime>,
}

impl Subscription {
    /// 可独立下载的缓存已超过更新周期。激活时先等内核刷新，下载失败才沿用旧节点。
    pub fn expired(&self) -> bool {
        self.proxy == "DIRECT"
            && self
                .modified
                .and_then(|at| at.elapsed().ok())
                .is_some_and(|age| age.as_secs() >= u64::from(self.interval))
    }

    fn interval(provider: &Value) -> Result<u32, Error> {
        if text(provider, "type") != Some("http") {
            return Ok(0);
        }
        let Some(value) = provider.get("interval") else {
            return Ok(0);
        };
        value
            .as_u64()
            .and_then(|n| n.try_into().ok())
            .or_else(|| value.as_str()?.parse::<u32>().ok())
            .ok_or_else(|| Error::Config("订阅更新间隔必须是非负整数秒".into()))
    }

    fn parse(provider: &Value, modified: Option<SystemTime>) -> Result<Option<Self>, Error> {
        let interval = Self::interval(provider)?;
        if interval == 0 {
            return Ok(None);
        }
        let url = text(provider, "url")
            .filter(|url| {
                tauri::Url::parse(url)
                    .is_ok_and(|u| matches!(u.scheme(), "https" | "http") && u.has_host())
            })
            .ok_or_else(|| Error::Config("自动更新订阅缺少有效的 HTTP(S) 地址".into()))?;
        // DIRECT 只对明确指定它的下载器生效；没有指定时沿用档案出口，不能擅自改成直连。
        let proxy = match text(provider, "proxy") {
            Some("DIRECT") => "DIRECT",
            None | Some("" | "profile-proxy") if modified.is_some() => "profile-proxy",
            None | Some("" | "profile-proxy") => {
                return Err(Error::Config(
                    "通过档案线路更新订阅需要初始缓存，请先更新来源订阅".into(),
                ));
            }
            _ => {
                return Err(Error::Config(
                    "订阅更新指定了档案以外的代理，无法安全导入".into(),
                ));
            }
        };
        Ok(Some(Self {
            url: url.into(),
            interval,
            proxy,
            header: provider.get("header").cloned(),
            modified,
        }))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Node {
    pub name: String,
    pub kind: String,
    /// 中转组或中转节点的名称
    pub relay: Option<String>,
}

/// Clash Verge 的数据目录，订阅缓存保存在这里
pub fn data_dir() -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("APPDATA")?)
        .join("io.github.clash-verge-rev.clash-verge-rev");
    dir.is_dir().then_some(dir)
}

/// Clash Verge 里正在使用的订阅
pub struct Current {
    pub uid: String,
    pub name: String,
    /// 实际生效的配置，已合并用户在 Clash Verge 里的修改
    pub file: PathBuf,
}

/// 读取 Clash Verge 当前启用的订阅。没有启用任何订阅时返回 None
pub fn current(dir: &Path) -> Result<Option<Current>, Error> {
    let index = read(&dir.join("profiles.yaml"))?;
    let Some(uid) = text(&index, "current") else {
        return Ok(None);
    };
    let Some(item) = list(&index, "items")
        .iter()
        .find(|item| text(item, "uid") == Some(uid))
    else {
        return Ok(None);
    };
    let Some(raw) = text(item, "file") else {
        return Ok(None);
    };
    let merged = dir.join("clash-verge.yaml");
    Ok(Some(Current {
        uid: uid.into(),
        name: text(item, "name").unwrap_or(raw).into(),
        file: if merged.is_file() {
            merged
        } else {
            dir.join("profiles").join(raw)
        },
    }))
}

/// 生成档案自己的底稿：只含这条线路用到的节点和订阅，格式与来源相同，可以再次读取。
/// 来源切换到别的订阅或被删除后，档案仍能从底稿启动。
pub(super) fn base(chain: &[Hop]) -> Result<String, Error> {
    let mut proxies = vec![];
    let mut providers = serde_json::Map::new();
    let mut groups = vec![];
    for (index, hop) in chain.iter().enumerate() {
        let name = text(&hop.node, "name").unwrap_or_default();
        // 前一跳用什么名字引用它，底稿里就保留什么名字
        let label = match index {
            0 => name,
            _ => text(&chain[index - 1].node, "dialer-proxy").unwrap_or(name),
        };
        let Some(sub) = &hop.subscription else {
            proxies.push(hop.node.clone());
            if label != name {
                groups.push(json!({ "name": label, "type": "select", "proxies": [name] }));
            }
            continue;
        };
        let id = config::provider_id(index);
        let mut provider = json!({
            "type": "http",
            "url": sub.url,
            "path": config::provider_path(index),
            "interval": sub.interval,
        });
        if sub.proxy == "DIRECT" {
            provider["proxy"] = sub.proxy.into();
        }
        if let Some(header) = &sub.header {
            provider["header"] = json!(header);
        }
        providers.insert(id.clone(), provider);
        let filter = if is_plain(name) {
            name.to_string()
        } else {
            regex::escape(name).replace('\x60', r"\x60")
        };
        groups.push(json!({
            "name": label, "type": "select", "use": [id], "filter": format!("^{filter}$"),
        }));
    }
    let base = json!({ "proxies": proxies, "proxy-providers": providers, "proxy-groups": groups });
    serde_yaml_ng::to_string(&base).map_err(|_| Error::Config("无法生成档案底稿".into()))
}

/// 同一份订阅，内核上次运行时下载的节点比来源缓存新，就继续用新的
pub(super) fn keep_newer(chain: &mut [Hop], saved: &[Hop]) {
    for hop in chain {
        let Some(sub) = &hop.subscription else {
            continue;
        };
        let newer = saved.iter().find(|old| {
            old.subscription
                .as_ref()
                .is_some_and(|it| it.url == sub.url && it.modified > sub.modified)
                && text(&old.node, "name") == text(&hop.node, "name")
        });
        if let Some(newer) = newer {
            hop.node = newer.node.clone();
            let modified = newer.subscription.as_ref().and_then(|it| it.modified);
            if let Some(sub) = &mut hop.subscription {
                sub.modified = modified;
            }
        }
    }
}

impl ClashConfig {
    /// `dir` 是订阅缓存相对路径的起点
    pub fn load(file: &Path, dir: PathBuf) -> Result<Self, Error> {
        Ok(Self {
            root: read(file)?,
            dir,
        })
    }

    /// 配置中显式列出的节点
    pub fn nodes(&self) -> Vec<Node> {
        list(&self.root, "proxies")
            .iter()
            .filter_map(|node| {
                Some(Node {
                    name: text(node, "name")?.into(),
                    kind: text(node, "type")?.into(),
                    relay: text(node, "dialer-proxy").map(Into::into),
                })
            })
            .collect()
    }

    /// 可选的候选节点：显式节点在前，其次是订阅缓存里的节点
    pub fn candidates(&self) -> Result<Vec<Node>, Error> {
        let mut result = self.nodes();
        let mut seen: std::collections::HashSet<String> =
            result.iter().map(|node| node.name.clone()).collect();
        for provider in self.providers() {
            let Some((cache, _)) = self.cache(provider)? else {
                continue;
            };
            for node in list(&cache, "proxies").iter() {
                let Some(name) = text(node, "name") else {
                    continue;
                };
                if !seen.insert(name.to_string()) {
                    continue;
                }
                let Some(kind) = text(node, "type") else {
                    continue;
                };
                result.push(Node {
                    name: name.into(),
                    kind: kind.into(),
                    relay: text(node, "dialer-proxy").map(Into::into),
                });
            }
        }
        Ok(result)
    }

    /// 本机已有代理的端口，档案内禁止回连
    pub fn ports(&self) -> Vec<u16> {
        let controller = text(&self.root, "external-controller")
            .and_then(|x| x.rsplit_once(':')?.1.parse().ok());
        ["mixed-port", "port", "socks-port"]
            .iter()
            .filter_map(|key| self.root.get(key)?.as_u64()?.try_into().ok())
            .chain(controller)
            .filter(|port| *port != 0)
            .collect()
    }

    /// 返回节点和它的中转，顺序为出口在前
    pub fn chain(&self, name: &str) -> Result<Vec<Hop>, Error> {
        let mut chain = vec![];
        let mut next = Some(name.to_string());
        while let Some(name) = next {
            if chain.len() == MAX_DEPTH {
                return Err(Error::Config("中转层数过多，或节点互相引用".into()));
            }
            let node = self.resolve(&name, 0)?;
            next = text(&node.node, "dialer-proxy").map(Into::into);
            chain.push(node);
        }
        Ok(chain)
    }

    fn resolve(&self, name: &str, depth: usize) -> Result<Hop, Error> {
        if depth == MAX_DEPTH {
            return Err(Error::Config("策略组层数过多，或互相引用".into()));
        }
        let named = |node: &&Value| text(node, "name") == Some(name);
        if let Some(node) = list(&self.root, "proxies").iter().find(named) {
            return Ok(node.clone().into());
        }
        let Some(group) = list(&self.root, "proxy-groups").iter().find(named) else {
            return self
                .provider_node(name)?
                .ok_or_else(|| Error::Config(format!("找不到节点“{name}”")));
        };
        // 档案绑定固定线路，不跟随策略组切换，所以只接受唯一的成员
        let mut members = self.members(group, depth)?;
        match members.len() {
            1 => Ok(members.remove(0)),
            0 => Err(Error::Config(format!(
                "“{name}”里没有可用节点，请先在 Clash Verge 中更新订阅"
            ))),
            count => Err(Error::Config(format!(
                "“{name}”里有 {count} 个节点，无法确定用哪一个"
            ))),
        }
    }

    fn members(&self, group: &Value, depth: usize) -> Result<Vec<Hop>, Error> {
        let mut members = vec![];
        for name in list(group, "proxies").iter().filter_map(Value::as_str) {
            members.push(self.resolve(name, depth + 1)?);
        }
        let filters = match text(group, "filter") {
            Some(filter) => filter
                .split('`')
                .map(Regex::new)
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| Error::Config("不支持中转组的筛选条件".into()))?,
            None => vec![],
        };
        for id in list(group, "use").iter().filter_map(Value::as_str) {
            let provider = self
                .root
                .get("proxy-providers")
                .and_then(|all| all.get(id))
                .ok_or_else(|| Error::Config(format!("找不到订阅“{id}”")))?;
            let Some((cache, modified)) = self.cache(provider)? else {
                // 没有缓存时只允许精确指定的节点。首次下载由激活后的独立内核完成。
                let subscription = Subscription::parse(provider, None)?
                    .ok_or_else(|| Error::Config(format!("找不到订阅“{id}”的缓存")))?;
                let name = exact_filter(group).ok_or_else(|| {
                    Error::Config(
                        "订阅没有缓存，无法确定唯一中转，请先更新来源订阅或使用精确名称筛选".into(),
                    )
                })?;
                let mut node = Value::Mapping(Default::default());
                node["name"] = name.into();
                members.push(Hop {
                    node,
                    subscription: Some(subscription),
                });
                continue;
            };
            for node in list(&cache, "proxies") {
                let name = text(node, "name").unwrap_or_default();
                if filters.is_empty() || filters.iter().any(|filter| filter.is_match(name)) {
                    members.push(Hop {
                        node: node.clone(),
                        subscription: Subscription::parse(provider, Some(modified))?,
                    });
                }
            }
        }
        Ok(members)
    }

    fn provider_node(&self, name: &str) -> Result<Option<Hop>, Error> {
        for provider in self.providers() {
            let Some((cache, modified)) = self.cache(provider)? else {
                continue;
            };
            if let Some(node) = list(&cache, "proxies")
                .iter()
                .find(|node| text(node, "name") == Some(name))
            {
                return Ok(Some(Hop {
                    node: node.clone(),
                    subscription: Subscription::parse(provider, Some(modified))?,
                }));
            }
        }
        Ok(None)
    }

    fn providers(&self) -> impl Iterator<Item = &Value> {
        self.root
            .get("proxy-providers")
            .and_then(Value::as_mapping)
            .into_iter()
            .flat_map(|providers| providers.values())
    }

    fn cache(&self, provider: &Value) -> Result<Option<(Value, SystemTime)>, Error> {
        let Some(path) = text(provider, "path") else {
            return Ok(None);
        };
        let file = self.dir.join(path);
        if !file.exists() && Subscription::interval(provider)? > 0 {
            return Ok(None);
        }
        let cache = read(&file)?;
        let modified = file
            .metadata()
            .and_then(|m| m.modified())
            .map_err(|_| Error::Config("无法读取订阅缓存时间".into()))?;
        Ok(Some((cache, modified)))
    }
}

/// 无缓存时不能猜测宽泛正则会选中哪个节点。
fn exact_filter(group: &Value) -> Option<&str> {
    let name = text(group, "filter")?
        .strip_prefix('^')?
        .strip_suffix('$')?;
    is_plain(name).then_some(name)
}

/// 不含正则符号，可以原样当作精确名称
fn is_plain(name: &str) -> bool {
    !name.is_empty()
        && !name.contains([
            '\x60', '\\', '.', '+', '*', '?', '(', ')', '|', '[', ']', '{', '}', '^', '$',
        ])
}

fn read(file: &Path) -> Result<Value, Error> {
    let name = file.file_name().unwrap_or_default().to_string_lossy();
    let text =
        fs::read_to_string(file).map_err(|e| Error::Config(format!("无法读取 {name}：{e}")))?;
    // 解析错误可能引用原文，这里只报告位置，避免带出凭据
    serde_yaml_ng::from_str(&text).map_err(|e| {
        let line = e
            .location()
            .map(|at| format!("第 {} 行", at.line()))
            .unwrap_or_default();
        Error::Config(format!("{name} 不是有效的 YAML {line}"))
    })
}

fn list<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value
        .get(key)
        .and_then(Value::as_sequence)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: &str = r#"
mixed-port: 7890
external-controller: 127.0.0.1:9090
proxies:
  - { name: 出口, type: socks5, server: 192.0.2.1, port: 1, dialer-proxy: 中转 }
  - { name: 多选, type: http, server: 192.0.2.1, port: 1, dialer-proxy: 全部 }
  - { name: 循环, type: http, server: 192.0.2.1, port: 1, dialer-proxy: 循环 }
proxy-providers:
  sub: { type: http, url: "https://example.invalid", path: ./providers/sub.yaml }
proxy-groups:
  - { name: 中转, type: select, use: [sub], filter: "^🇹🇼 台湾 04$" }
  - { name: 全部, type: select, use: [sub] }
"#;
    const CACHE: &str = "
proxies:
  - { name: 🇹🇼 台湾 04, type: anytls, server: a.test, port: 2 }
  - { name: 🇹🇼 台湾 041, type: anytls, server: b.test, port: 2 }
";

    fn load(name: &str) -> (PathBuf, ClashConfig) {
        let dir =
            std::env::temp_dir().join(format!("ioswitch-clash-{}-{name}", std::process::id()));
        fs::create_dir_all(dir.join("providers")).unwrap();
        fs::write(dir.join("setting.yaml"), CONFIG).unwrap();
        fs::write(dir.join("providers/sub.yaml"), CACHE).unwrap();
        let config = ClashConfig::load(&dir.join("setting.yaml"), dir.clone()).unwrap();
        (dir, config)
    }

    #[test]
    fn resolves_relay_from_provider_cache() {
        let (dir, config) = load("relay");
        let chain = config.chain("出口").unwrap();
        assert_eq!(
            chain
                .iter()
                .map(|x| text(&x.node, "server").unwrap())
                .collect::<Vec<_>>(),
            ["192.0.2.1", "a.test"]
        );
        assert_eq!(config.nodes()[0].relay.as_deref(), Some("中转"));
        assert_eq!(config.ports(), [7890, 9090]);
        let names = |nodes: Vec<Node>| nodes.into_iter().map(|node| node.name).collect::<Vec<_>>();
        assert_eq!(
            names(config.candidates().unwrap())[3..],
            ["🇹🇼 台湾 04", "🇹🇼 台湾 041"],
            "订阅里的节点也要能选"
        );
        assert!(chain.iter().all(|hop| hop.subscription.is_none()));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn base_restores_the_same_line() {
        let restore = |dir: &Path, chain: &[Hop]| {
            let own = dir.join("own");
            fs::create_dir_all(&own).unwrap();
            fs::write(own.join("config.yaml"), base(chain).unwrap()).unwrap();
            config::seed_providers(&own, chain).unwrap();
            let name = text(&chain[0].node, "name").unwrap();
            ClashConfig::load(&own.join("config.yaml"), own.clone())
                .unwrap()
                .chain(name)
                .unwrap()
        };
        let nodes = |chain: &[Hop]| chain.iter().map(|hop| hop.node.clone()).collect::<Vec<_>>();

        // 中转是策略组里的固定节点
        let (dir, mut source) = load("base");
        let chain = source.chain("出口").unwrap();
        assert_eq!(nodes(&restore(&dir, &chain)), nodes(&chain));

        // 自动更新的订阅，节点名带正则符号，下载要带请求头
        let name = "🇹🇼 [IPLC] 台湾-04 (3x) #1 & a~b|c";
        fs::write(
            dir.join("providers/sub.yaml"),
            format!("proxies:\n  - {{ name: '{name}', type: anytls, server: a.test, port: 2 }}\n"),
        )
        .unwrap();
        source.root["proxy-groups"][0]["filter"] = "台湾-04".into();
        let provider = &mut source.root["proxy-providers"]["sub"];
        provider["interval"] = 86400.into();
        provider["proxy"] = "DIRECT".into();
        provider["header"] = serde_yaml_ng::from_str("{ User-Agent: [clash] }").unwrap();
        let chain = source.chain("出口").unwrap();
        let restored = restore(&dir, &chain);
        assert_eq!(nodes(&restored), nodes(&chain));
        let [old, new] = [&chain, &restored].map(|it| it[1].subscription.as_ref().unwrap());
        assert_eq!(
            (&new.url, new.interval, new.proxy, &new.header, new.modified),
            (&old.url, old.interval, old.proxy, &old.header, old.modified)
        );
        assert!(new.header.is_some());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn subscription_interval_does_not_imply_direct_access() {
        let (dir, mut config) = load("interval");
        let provider = &mut config.root["proxy-providers"]["sub"];
        provider["interval"] = 0.into();
        assert!(config.chain("出口").unwrap()[1].subscription.is_none());
        config.root["proxy-providers"]["sub"]["interval"] = 86400.into();
        for name in ["出口", "🇹🇼 台湾 04"] {
            let chain = config.chain(name).unwrap();
            let subscription = chain.last().unwrap().subscription.as_ref().unwrap();
            assert_eq!(subscription.proxy, "profile-proxy");
            assert_eq!(subscription.interval, 86400);
        }
        config.root["proxy-providers"]["sub"]["proxy"] = "other".into();
        assert!(config.chain("出口").is_err());
        config.root["proxy-providers"]["sub"]["proxy"] = "DIRECT".into();
        config.root["proxy-providers"]["sub"]["interval"] = (-1).into();
        assert!(config.chain("出口").is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn subscription_without_cache_requires_a_fixed_name_and_authorized_download() {
        let (dir, mut config) = load("without-cache");
        fs::remove_file(dir.join("providers/sub.yaml")).unwrap();
        config.root["proxy-providers"]["sub"]["interval"] = 86400.into();
        assert!(config.chain("出口").is_err());
        config.root["proxy-providers"]["sub"]["proxy"] = "DIRECT".into();
        assert_eq!(config.candidates().unwrap(), config.nodes());
        assert!(config.chain("出口").unwrap()[1].needs_initial_download());
        assert!(config.chain("多选").is_err());
        config.root["proxy-groups"][0]["filter"] = "^台湾.*$".into();
        assert!(config.chain("出口").is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rejects_ambiguous_or_broken_relay() {
        let (dir, config) = load("broken");
        for (name, reason) in [
            ("多选", "2 个节点"),
            ("循环", "互相引用"),
            ("不存在", "找不到"),
        ] {
            let error = config.chain(name).err().unwrap().to_string();
            assert!(error.contains(reason), "{error}");
        }
        fs::remove_file(dir.join("providers/sub.yaml")).unwrap();
        assert!(
            config
                .chain("出口")
                .err()
                .unwrap()
                .to_string()
                .contains("sub.yaml")
        );
        fs::remove_dir_all(dir).unwrap();
    }
}
