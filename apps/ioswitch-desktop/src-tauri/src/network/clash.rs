//! 读取 Clash Verge 的配置，提取选中的节点和它依赖的中转节点。
//! 不使用其中的规则、DNS 和端口设置。

use std::{
    collections::{BTreeMap, HashSet},
    fs,
    path::{Path, PathBuf},
    time::SystemTime,
};

use regex::Regex;
use serde::Serialize;
use serde_json::json;
use serde_yaml_ng::{Mapping, Value};
use sha2::{Digest, Sha256};

use super::{Error, canonical_proxy_type, config};

const MAX_DEPTH: usize = 5;
/// 底稿里记录哪些节点由 ioswitch 更新
const MANAGED: &str = "ioswitch-managed";

pub struct ClashConfig {
    root: Value,
    dir: PathBuf,
    /// 由 ioswitch 下载更新的节点，运行中可以原地替换
    managed: HashSet<String>,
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
        self.download().is_some_and(|s| s.modified.is_none())
    }

    /// 由内核下载更新的订阅
    pub(super) fn download(&self) -> Option<&Download> {
        match &self.subscription {
            Some(Subscription::Kernel(download)) => Some(download),
            _ => None,
        }
    }

    /// 由 ioswitch 下载更新
    pub(super) fn managed(&self) -> bool {
        matches!(self.subscription, Some(Subscription::Managed))
    }

    pub(super) fn name(&self) -> &str {
        text(&self.node, "name").unwrap_or_default()
    }
}

/// 节点由谁更新。两种都写成内核的 provider，运行中能换成新节点
#[derive(Clone)]
pub(super) enum Subscription {
    Kernel(Download),
    Managed,
}

#[derive(Clone)]
pub(super) struct Download {
    pub url: String,
    pub interval: u32,
    pub proxy: &'static str,
    pub header: Option<Value>,
    pub modified: Option<SystemTime>,
}

impl Download {
    /// 直连订阅的缓存过期了。激活时先等内核刷新，失败才沿用旧节点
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
            .filter(|url| is_web(url))
            .ok_or_else(|| Error::Config("自动更新订阅缺少有效的 HTTP(S) 地址".into()))?;
        // 只有订阅自己写了 DIRECT 才直连下载，没写的走档案出口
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

impl Node {
    fn read(node: &Value) -> Option<Self> {
        let kind = text(node, "type")?;
        canonical_proxy_type(kind)?;
        let name = text(node, "name")?;
        // 机场拿节点名写的套餐提醒，不是能用的节点
        let notices = ["剩余流量", "距离下次重置剩余", "套餐到期", "过期时间"];
        if notices.iter().any(|it| name.contains(it)) {
            return None;
        }
        Some(Self {
            name: name.into(),
            kind: kind.into(),
            relay: text(node, "dialer-proxy").map(Into::into),
        })
    }
}

/// Clash Verge 的数据目录，订阅缓存保存在这里
pub fn data_dir() -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("APPDATA")?)
        .join("io.github.clash-verge-rev.clash-verge-rev");
    dir.is_dir().then_some(dir)
}

/// Clash Verge 里的一份配置
#[derive(Clone)]
pub struct Item {
    pub uid: String,
    pub name: String,
    /// 没有合并用户修改的原文件
    pub file: PathBuf,
    /// 订阅地址类才有
    pub remote: Option<Remote>,
}

#[derive(Clone)]
pub struct Remote {
    pub url: String,
    pub auto_update: bool,
    pub interval_minutes: u32,
    /// 上次更新的秒级时间戳
    pub updated: Option<u64>,
    /// 已用、总量、到期时间（秒）
    pub usage: Option<(u64, u64, Option<u64>)>,
}

/// Clash Verge 的配置清单
#[derive(Clone, Default)]
pub struct Index {
    pub current: Option<String>,
    pub items: Vec<Item>,
}

impl Index {
    pub fn find(&self, uid: &str) -> Option<&Item> {
        self.items.iter().find(|item| item.uid == uid)
    }

    pub fn is_current(&self, uid: &str) -> bool {
        self.current.as_deref() == Some(uid)
    }
}

/// 当前启用的配置实际生效的内容，已合并用户在 Clash Verge 里的修改
pub fn merged_file(dir: &Path) -> Option<PathBuf> {
    let file = dir.join("clash-verge.yaml");
    file.is_file().then_some(file)
}

/// 读取全部订阅地址和配置文件，跳过覆写、脚本等条目
pub fn index(dir: &Path) -> Result<Index, Error> {
    let root = read(&dir.join("profiles.yaml"))?;
    let items = list(&root, "items").iter().filter_map(|item| {
        let raw = text(item, "file")?;
        let remote = match text(item, "type")? {
            "local" => None,
            "remote" => Some(Remote::read(item)?),
            _ => return None,
        };
        Some(Item {
            uid: text(item, "uid")?.into(),
            name: text(item, "name").unwrap_or(raw).into(),
            file: dir.join("profiles").join(raw),
            remote,
        })
    });
    Ok(Index {
        current: text(&root, "current").map(Into::into),
        items: items.collect(),
    })
}

impl Remote {
    fn read(item: &Value) -> Option<Self> {
        let number = |group: &str, key: &str| item.get(group)?.get(key)?.as_u64();
        let minutes = number("option", "update_interval");
        let allowed = item
            .get("option")
            .and_then(|option| option.get("allow_auto_update"))
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let total = number("extra", "total").unwrap_or(0);
        let used = ["upload", "download"]
            .iter()
            .filter_map(|key| number("extra", key))
            .fold(0u64, u64::saturating_add);
        Some(Self {
            url: text(item, "url").filter(|url| is_web(url))?.into(),
            // 0 在 Clash Verge 里表示不自动更新
            auto_update: allowed && minutes != Some(0),
            interval_minutes: match minutes {
                None | Some(0) => 1440,
                Some(minutes) => minutes.min(999_999) as u32,
            },
            updated: item.get("updated").and_then(Value::as_u64),
            usage: (total > 0).then(|| {
                let expire = number("extra", "expire").filter(|at| *at > 0);
                (used, total, expire)
            }),
        })
    }
}

/// 有效的 HTTP(S) 地址
pub fn is_web(url: &str) -> bool {
    tauri::Url::parse(url).is_ok_and(|u| matches!(u.scheme(), "https" | "http") && u.has_host())
}

/// 找出用户在 Clash Verge 里给订阅另外加的内容。`raw` 是机场给的原文件，`merged` 是实际生效的配置
pub fn overlay(raw: &Value, merged: &Value) -> Value {
    let original = |key: &str, item: &Value| {
        let name = text(item, "name");
        list(raw, key)
            .iter()
            .find(|old| text(old, "name") == name)
            .cloned()
    };
    let mut own = vec![];
    let mut relays = Mapping::new();
    for node in list(merged, "proxies") {
        let Some(old) = original("proxies", node) else {
            own.push(node.clone());
            continue;
        };
        if text(node, "dialer-proxy") != text(&old, "dialer-proxy")
            && let Some(name) = node.get("name")
        {
            let relay = node.get("dialer-proxy").cloned().unwrap_or(Value::Null);
            relays.insert(name.clone(), relay);
        }
    }
    let groups: Vec<Value> = list(merged, "proxy-groups")
        .iter()
        .filter(|group| original("proxy-groups", group).as_ref() != Some(group))
        .cloned()
        .collect();
    let known = raw.get("proxy-providers").and_then(Value::as_mapping);
    let providers: Mapping = merged
        .get("proxy-providers")
        .and_then(Value::as_mapping)
        .into_iter()
        .flatten()
        .filter(|(id, provider)| known.and_then(|all| all.get(id)) != Some(provider))
        .map(|(id, provider)| (id.clone(), provider.clone()))
        .collect();
    let mut result = Mapping::new();
    result.insert("proxies".into(), Value::Sequence(own));
    result.insert("relays".into(), Value::Mapping(relays));
    result.insert("proxy-groups".into(), Value::Sequence(groups));
    result.insert("proxy-providers".into(), Value::Mapping(providers));
    Value::Mapping(result)
}

/// 订阅的最新内容加上用户自己加的部分。机场节点用新参数，自己加的节点原样保留
fn merge(source: &Value, overlay: &Value) -> Value {
    let mut root = source.as_mapping().cloned().unwrap_or_default();
    for key in ["proxies", "proxy-groups"] {
        let own = list(overlay, key);
        let mut items: Vec<Value> = list(source, key)
            .iter()
            .filter(|item| !own.iter().any(|it| text(it, "name") == text(item, "name")))
            .cloned()
            .collect();
        if key == "proxies" {
            for node in &mut items {
                let relay = node
                    .get("name")
                    .and_then(|name| overlay.get("relays")?.get(name))
                    .cloned();
                match (relay, node.as_mapping_mut()) {
                    (Some(Value::Null), Some(node)) => {
                        node.remove("dialer-proxy");
                    }
                    (Some(relay), Some(node)) => {
                        node.insert("dialer-proxy".into(), relay);
                    }
                    _ => {}
                }
            }
        }
        items.extend(own.iter().cloned());
        root.insert(key.into(), Value::Sequence(items));
    }
    if let Some(own) = overlay.get("proxy-providers").and_then(Value::as_mapping) {
        let mut providers = source
            .get("proxy-providers")
            .and_then(Value::as_mapping)
            .cloned()
            .unwrap_or_default();
        providers.extend(own.clone());
        root.insert("proxy-providers".into(), Value::Mapping(providers));
    }
    Value::Mapping(root)
}

/// 节点参数的指纹，用来判断出口变化是否由更新引起。
/// 不含名称和中转，也不含 ioswitch 固定写入的字段，跨版本保持不变
pub fn fingerprint(node: &Value) -> String {
    fn canonical(value: &Value) -> serde_json::Value {
        match value {
            Value::Mapping(map) => {
                let sorted: BTreeMap<String, serde_json::Value> = map
                    .iter()
                    .map(|(key, value)| (scalar(key), canonical(value)))
                    .collect();
                json!(sorted)
            }
            Value::Sequence(items) => items.iter().map(canonical).collect(),
            Value::Tagged(tagged) => canonical(&tagged.value),
            other => scalar(other).into(),
        }
    }
    // 端口等字段写成数字或字符串含义相同
    fn scalar(value: &Value) -> String {
        match value {
            Value::String(text) => text.clone(),
            Value::Number(number) => number.to_string(),
            Value::Bool(flag) => flag.to_string(),
            _ => String::new(),
        }
    }
    let mut node = node.as_mapping().cloned().unwrap_or_default();
    for key in ["name", "dialer-proxy", "ip-version", "udp"] {
        node.remove(key);
    }
    let text = canonical(&Value::Mapping(node)).to_string();
    Sha256::digest(text)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// 生成档案自己的底稿：只含这条线路用到的节点和订阅，格式与来源相同，可以再次读取。
/// 来源切换到别的订阅或被删除后，档案仍能从底稿启动。
pub(super) fn base(chain: &[Hop]) -> Result<String, Error> {
    let mut proxies = vec![];
    let mut providers = serde_json::Map::new();
    let mut groups = vec![];
    let mut managed = vec![];
    for (index, hop) in chain.iter().enumerate() {
        let name = hop.name();
        // 前一跳用什么名字引用它，底稿里就保留什么名字
        let label = match index {
            0 => name,
            _ => text(&chain[index - 1].node, "dialer-proxy").unwrap_or(name),
        };
        let Some(sub) = hop.download() else {
            proxies.push(hop.node.clone());
            if hop.managed() {
                managed.push(name);
            }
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
    let mut base =
        json!({ "proxies": proxies, "proxy-providers": providers, "proxy-groups": groups });
    if !managed.is_empty() {
        base[MANAGED] = json!(managed);
    }
    serde_yaml_ng::to_string(&base).map_err(|_| Error::Config("无法生成档案底稿".into()))
}

/// 同一份订阅，内核上次运行时下载的节点比来源缓存新，就继续用新的
pub(super) fn keep_newer(chain: &mut [Hop], saved: &[Hop]) {
    for hop in chain {
        let Some(sub) = hop.download() else {
            continue;
        };
        let newer = saved.iter().find(|old| {
            old.download()
                .is_some_and(|it| it.url == sub.url && it.modified > sub.modified)
                && old.name() == hop.name()
        });
        if let Some(newer) = newer {
            let modified = newer.download().and_then(|it| it.modified);
            *hop = Hop {
                node: newer.node.clone(),
                subscription: Some(Subscription::Kernel(Download {
                    modified,
                    ..sub.clone()
                })),
            };
        }
    }
}

impl ClashConfig {
    /// `dir` 是订阅缓存相对路径的起点
    pub fn load(file: &Path, dir: PathBuf) -> Result<Self, Error> {
        Ok(Self::new(read(file)?, dir))
    }

    pub fn new(root: Value, dir: PathBuf) -> Self {
        Self {
            root,
            dir,
            managed: HashSet::new(),
        }
    }

    pub fn with_dir(self, dir: PathBuf) -> Self {
        Self { dir, ..self }
    }

    /// 由 ioswitch 更新的订阅，加上用户自己加的内容
    pub fn subscribed(source: &Value, own: Option<&Value>, dir: PathBuf) -> Self {
        let own = own.unwrap_or(&Value::Null);
        let added: HashSet<_> = names(list(own, "proxies")).collect();
        Self {
            managed: names(list(source, "proxies"))
                .filter(|name| !added.contains(name))
                .map(Into::into)
                .collect(),
            root: merge(source, own),
            dir,
        }
    }

    pub(super) fn load_base(file: &Path, dir: PathBuf) -> Result<Self, Error> {
        let mut config = Self::load(file, dir)?;
        config.managed = list(&config.root, MANAGED)
            .iter()
            .filter_map(Value::as_str)
            .map(Into::into)
            .collect();
        Ok(config)
    }

    /// 按名称取由 ioswitch 更新的节点
    pub(super) fn managed_node(&self, name: &str) -> Option<&Value> {
        list(&self.root, "proxies")
            .iter()
            .find(|node| text(node, "name") == Some(name))
            .filter(|_| self.managed.contains(name))
    }

    /// 配置中显式列出的节点，只含能当代理用的类型
    pub fn nodes(&self) -> Vec<Node> {
        let mut seen = HashSet::new();
        list(&self.root, "proxies")
            .iter()
            .filter_map(Node::read)
            .filter(|node| seen.insert(node.name.clone()))
            .collect()
    }

    /// 可选的候选节点：显式节点在前，其次是订阅缓存里的节点
    pub fn candidates(&self) -> Result<Vec<Node>, Error> {
        let mut result = self.nodes();
        // 同名时以显式节点为准，即使它的类型不能用
        let mut seen: HashSet<String> =
            names(list(&self.root, "proxies")).map(Into::into).collect();
        for provider in self.providers() {
            let Some((cache, _)) = self.cache(provider)? else {
                continue;
            };
            let nodes = list(&cache, "proxies").iter().filter_map(Node::read);
            result.extend(nodes.filter(|node| seen.insert(node.name.clone())));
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
            return Ok(Hop {
                node: node.clone(),
                subscription: self.managed.contains(name).then_some(Subscription::Managed),
            });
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
                // 没有缓存时只允许精确指定的节点，首次下载交给激活后的内核
                let download = Download::parse(provider, None)?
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
                    subscription: Some(Subscription::Kernel(download)),
                });
                continue;
            };
            for node in list(&cache, "proxies") {
                let name = text(node, "name").unwrap_or_default();
                if filters.is_empty() || filters.iter().any(|filter| filter.is_match(name)) {
                    members.push(Hop {
                        node: node.clone(),
                        subscription: Download::parse(provider, Some(modified))?
                            .map(Subscription::Kernel),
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
                    subscription: Download::parse(provider, Some(modified))?
                        .map(Subscription::Kernel),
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
        if !file.exists() && Download::interval(provider)? > 0 {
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

/// 没有缓存时只认精确名称，宽泛的正则猜不出会选中谁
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

pub(crate) fn read(file: &Path) -> Result<Value, Error> {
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

fn names(items: &[Value]) -> impl Iterator<Item = &str> {
    items.iter().filter_map(|item| text(item, "name"))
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
        let [old, new] = [&chain, &restored].map(|it| it[1].download().unwrap());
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
            let subscription = chain.last().unwrap().download().unwrap();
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

    #[test]
    fn airport_notices_are_not_nodes() {
        let (dir, mut config) = load("notices");
        let notices = "proxies:
  - { name: '剩余流量：88.5 GB', type: trojan, server: a.test, port: 1 }
  - { name: '距离下次重置剩余：12 天', type: trojan, server: a.test, port: 1 }
  - { name: '🔔 套餐到期：2027-01-01', type: trojan, server: a.test, port: 1 }
  - { name: '过期时间：2027-01-01', type: trojan, server: a.test, port: 1 }
";
        let list = |name: &str| {
            format!("{notices}  - {{ name: {name}, type: trojan, server: a.test, port: 1 }}\n")
        };
        config.root["proxies"] =
            serde_yaml_ng::from_str::<Value>(&list("香港")).unwrap()["proxies"].clone();
        fs::write(dir.join("providers/sub.yaml"), list("日本")).unwrap();
        let nodes = config.candidates().unwrap();
        let names: Vec<_> = nodes.iter().map(|node| node.name.as_str()).collect();
        assert_eq!(names, ["香港", "日本"], "直接列出的和订阅缓存里的都要去掉");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn overlay_survives_airport_updates() {
        let yaml = |text: &str| serde_yaml_ng::from_str::<Value>(text).unwrap();
        let raw = yaml(
            "
proxies:
  - { name: 香港, type: trojan, server: a.test, port: 1, password: x }
  - { name: 日本, type: trojan, server: b.test, port: 2, password: x }
proxy-groups:
  - { name: 全部, type: select, proxies: [香港, 日本] }
",
        );
        // 用户自己加了一个经机场中转的节点，给日本设了中转，还改过香港的端口
        let merged = yaml(
            "
proxies:
  - { name: 自建, type: socks5, server: own.test, port: 9, dialer-proxy: 中转 }
  - { password: x, name: 香港, type: trojan, server: a.test, port: 777 }
  - { name: 日本, type: trojan, server: b.test, port: 2, password: x, dialer-proxy: 香港 }
proxy-groups:
  - { name: 全部, type: select, proxies: [香港, 日本] }
  - { name: 中转, type: select, proxies: [香港] }
",
        );
        let own = overlay(&raw, &merged);
        assert_eq!(list(&own, "proxies").len(), 1);
        assert_eq!(
            list(&own, "proxy-groups").len(),
            1,
            "没改过的策略组不用保存"
        );

        // 香港换了服务器，台湾是新的
        let next = yaml(
            "
proxies:
  - { name: 香港, type: trojan, server: new.test, port: 3, password: x }
  - { name: 日本, type: trojan, server: b.test, port: 4, password: x }
  - { name: 台湾, type: trojan, server: c.test, port: 5, password: x }
",
        );
        let config = ClashConfig::subscribed(&next, Some(&own), PathBuf::new());
        let servers = |name: &str| {
            let chain = config.chain(name).unwrap();
            chain
                .iter()
                .map(|hop| {
                    let server = text(&hop.node, "server").unwrap().to_owned();
                    (server, hop.managed())
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            servers("自建"),
            [("own.test".into(), false), ("new.test".into(), true)]
        );
        assert_eq!(
            servers("日本"),
            [("b.test".into(), true), ("new.test".into(), true)]
        );
        assert_eq!(config.nodes().len(), 4);

        // 机场删掉的节点去掉，自己加的还在
        let gone = yaml("proxies: [{ name: 台湾, type: trojan, server: c.test, port: 5 }]");
        let config = ClashConfig::subscribed(&gone, Some(&own), PathBuf::new());
        let left: Vec<_> = config.nodes().into_iter().map(|node| node.name).collect();
        assert_eq!(left, ["台湾", "自建"]);
        assert!(config.chain("自建").is_err() && config.chain("日本").is_err());
    }

    #[test]
    fn fingerprint_ignores_order_and_names_but_not_parameters() {
        let print = |text: &str| fingerprint(&serde_yaml_ng::from_str(text).unwrap());
        let old =
            print("{ name: 甲, type: ss, server: a.test, port: 443, opts: { a: 1, b: [x] } }");
        let same = "{ opts: { b: [x], a: 1 }, port: '443', server: a.test, type: ss, name: 乙, udp: true, dialer-proxy: 丙 }";
        assert_eq!(old, print(same));
        assert_ne!(old, print(&same.replace("443", "444")));
        // 记录保存在磁盘上，算法变了会让所有出口记录失效
        assert_eq!(
            print("{ type: socks5, server: a.test, port: 1 }"),
            "96d747fdd879925d21a9ba85628ee3cc677b4c53b6e64de9445fd462f4dbdf4a"
        );
    }
}
