//! 代理：导入、改名、删除、更新和测延迟。一个代理可以给多个档案用。
//! 节点内容保存在 `proxies/<编号>/`，来源没了也能继续使用。

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Weak},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use ioswitch_log::{Id, Level, Operation, Outcome};
use serde::{Deserialize, Serialize};
use serde_yaml_ng::Value;

use crate::{
    app::{Core, Inner, Measuring, lock, new_record_id, now_ms},
    network::{
        Error, Failure,
        clash::{self, ClashConfig, Hop, Index, Node},
        download, journal, latency, protect, store, subscription,
    },
};

const NAME_LIMIT: usize = 30;
const DEFAULT_INTERVAL: u32 = 1440;
const INTERVAL_LIMIT: u32 = 999_999;
/// 下载失败后隔几分钟再试。更新间隔更短时按间隔
const RETRY: u32 = 30;
const SOURCE: &str = "source.yaml";
const OVERLAY: &str = "overlay.yaml";

/// 订阅地址含有凭据，所以不实现 Debug，也不发给前端
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Proxy {
    pub id: String,
    pub name: String,
    pub source: Source,
    pub auto_update: bool,
    pub interval_minutes: u32,
    /// 内容的更新时间，毫秒
    pub updated: Option<u64>,
    pub usage: Option<Usage>,
    /// 上次成功之后的最近一次下载失败
    pub failure: Option<Failure>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub(crate) enum Source {
    /// 由 ioswitch 下载。`uid` 是它在 Clash Verge 里的编号
    Url {
        url: String,
        uid: Option<String>,
    },
    File {
        path: PathBuf,
    },
    /// Clash Verge 的本地配置。`merged` 表示已读到过合并后的内容，
    /// 之后即使不是当前配置，也不换回没有覆写的原文件
    Verge {
        uid: String,
        merged: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub used: u64,
    pub total: u64,
    /// 到期时间，秒
    pub expire: Option<u64>,
}

impl From<(u64, u64, Option<u64>)> for Usage {
    fn from((used, total, expire): (u64, u64, Option<u64>)) -> Self {
        Self {
            used,
            total,
            expire,
        }
    }
}

/// 发给前端的代理信息，不含地址和凭据
#[derive(Clone, Debug, Serialize)]
pub struct ProxyInfo {
    pub id: String,
    pub name: String,
    /// `url` 或 `file`
    pub kind: &'static str,
    pub host: Option<String>,
    pub updated: Option<u64>,
    pub usage: Option<Usage>,
    pub auto_update: bool,
    pub interval_minutes: u32,
    pub failure: Option<Failure>,
    /// 来源读取失败，仍在使用上次的内容
    pub error: Option<String>,
    pub updating: bool,
    pub nodes: Vec<Node>,
    /// 毫秒，0 表示超时，空值表示还在测
    pub delays: BTreeMap<String, Option<u32>>,
    pub testing: bool,
}

/// Clash Verge 里还没导入的配置
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Importable {
    pub uid: String,
    pub name: String,
    pub kind: &'static str,
}

/// 文件的修改时间和大小，用来发现更新
type Stamp = Vec<(PathBuf, Option<(SystemTime, u64)>)>;

fn stamp(files: &[&Path]) -> Stamp {
    let read = |file: &Path| {
        let meta = fs::metadata(file).ok()?;
        Some((meta.modified().ok()?, meta.len()))
    };
    files
        .iter()
        .map(|file| (file.to_path_buf(), read(file)))
        .collect()
}

/// 从 `source.yaml` 读出来的内容，只在内存里
#[derive(Default)]
pub(crate) struct Loaded {
    pub nodes: Vec<Node>,
    pub ports: Vec<u16>,
    error: Option<String>,
    stamp: Stamp,
    /// 上次自动读取失败。Clash Verge 可能正写到一半，连续两次才算真有问题
    unstable: bool,
}

/// Clash Verge 的配置清单，文件变化后才重新读取
#[derive(Default)]
pub(crate) struct Verge {
    pub index: Index,
    stamp: Stamp,
}

/// 代理的内容该从哪里读
enum Input {
    /// 整份配置
    Whole { file: PathBuf, merged: bool },
    /// 只更新用户在 Clash Verge 里另外加的部分
    Overlay { raw: PathBuf, merged: PathBuf },
}

impl Proxy {
    fn uid(&self) -> Option<&str> {
        match &self.source {
            Source::Url { uid, .. } => uid.as_deref(),
            Source::Verge { uid, .. } => Some(uid),
            Source::File { .. } => None,
        }
    }

    pub fn is_url(&self) -> bool {
        matches!(self.source, Source::Url { .. })
    }

    /// 是否到了自动更新的时间。`opening` 表示刚打开软件，不等失败后的间隔。`minute` 是一分钟的毫秒数
    fn due(&self, now: u64, opening: bool, minute: u64) -> bool {
        if !self.is_url() || !self.auto_update {
            return false;
        }
        // 定时器每分钟查一次，时钟校准可能让间隔略短于一分钟，留余量免得漏掉一轮
        let now = now + minute / 12;
        let interval = u64::from(self.interval_minutes) * minute;
        let retry = u64::from(self.interval_minutes.min(RETRY)) * minute;
        let stale = self.updated.is_none_or(|at| now >= at + interval);
        let waited = self
            .failure
            .as_ref()
            .is_none_or(|failure| opening || now >= failure.at + retry);
        stale && waited
    }

    fn input(&self, index: &Index, dir: Option<&Path>) -> Option<Input> {
        if let Source::File { path } = &self.source {
            return Some(Input::Whole {
                file: path.clone(),
                merged: false,
            });
        }
        let item = index.find(self.uid()?)?;
        let active = index
            .is_current(&item.uid)
            .then(|| clash::merged_file(dir?))
            .flatten();
        match (&self.source, active) {
            (Source::Url { .. }, Some(merged)) => Some(Input::Overlay {
                raw: item.file.clone(),
                merged,
            }),
            (Source::Verge { .. }, Some(file)) => Some(Input::Whole { file, merged: true }),
            (Source::Verge { merged: false, .. }, None) => Some(Input::Whole {
                file: item.file.clone(),
                merged: false,
            }),
            _ => None,
        }
    }
}

/// 去掉配置文件的后缀
fn clean_name(name: &str) -> &str {
    let name = name.trim();
    let lower = name.to_ascii_lowercase();
    [".yaml", ".yml"]
        .iter()
        .find(|suffix| lower.ends_with(*suffix))
        .map_or(name, |suffix| name[..name.len() - suffix.len()].trim_end())
}

fn taken(proxies: &[Proxy], name: &str, id: Option<&str>) -> bool {
    let name = name.to_lowercase();
    proxies
        .iter()
        .any(|proxy| proxy.name.to_lowercase() == name && Some(proxy.id.as_str()) != id)
}

/// 导入时的名称：去后缀、限制长度，撞名时加序号
fn unique_name(proxies: &[Proxy], name: &str) -> String {
    let name: String = clean_name(name)
        .chars()
        .filter(|char| !char.is_control())
        .collect();
    let cut = |limit: usize| {
        let text: String = name.trim().chars().take(limit).collect();
        match text.trim_end() {
            "" => "代理".to_string(),
            text => text.into(),
        }
    };
    let first = cut(NAME_LIMIT);
    if !taken(proxies, &first, None) {
        return first;
    }
    (2..)
        .map(|index| {
            let suffix = format!(" {index}");
            cut(NAME_LIMIT - suffix.len()) + &suffix
        })
        .find(|name| !taken(proxies, name, None))
        .unwrap_or(first)
}

/// 准备导入的代理，内容已经核对过
struct Draft {
    proxy: Proxy,
    source: String,
    overlay: Option<String>,
}

impl Draft {
    fn new(name: &str, source: Source, text: String) -> Self {
        Self {
            proxy: Proxy {
                id: new_record_id(),
                name: name.into(),
                source,
                auto_update: true,
                interval_minutes: DEFAULT_INTERVAL,
                updated: None,
                usage: None,
                failure: None,
            },
            source: text,
            overlay: None,
        }
    }
}

fn to_text(value: &Value) -> Result<String, String> {
    serde_yaml_ng::to_string(value).map_err(|_| "无法保存代理内容".into())
}

fn read_text(file: &Path) -> Result<String, String> {
    let name = file.file_name().unwrap_or_default().to_string_lossy();
    fs::read_to_string(file).map_err(|_| format!("无法读取 {name}"))
}

/// 按字段名脱敏。改的是解析后的结构，行内映射、引号和多行值都盖得住
fn mask_config(value: &mut Value) {
    const MASK: &str = "••••••";
    match value {
        Value::Mapping(map) => {
            for (key, child) in map {
                let field = key
                    .as_str()
                    .unwrap_or_default()
                    .to_ascii_lowercase()
                    .replace('_', "-");
                if [
                    "password",
                    "passwd",
                    "secret",
                    "token",
                    "uuid",
                    "private-key",
                    "pre-shared-key",
                    "preshared-key",
                    "auth",
                    "header",
                    "cookie",
                    "credential",
                    "api-key",
                ]
                .iter()
                .any(|part| field.contains(part))
                    || matches!(
                        field.as_str(),
                        "url"
                            | "username"
                            | "key"
                            | "psk"
                            | "id"
                            | "users"
                            | "path"
                            | "obfs-param"
                            | "client-fingerprint-key"
                    )
                {
                    *child = Value::String(MASK.into());
                } else {
                    mask_config(child);
                }
            }
        }
        Value::Sequence(list) => list.iter_mut().for_each(mask_config),
        Value::Tagged(_) => *value = Value::String(MASK.into()),
        Value::String(text)
            if text.contains("://") && (text.contains('?') || text.contains('@')) =>
        {
            *text = MASK.into()
        }
        _ => {}
    }
}

fn modified_ms(file: &Path) -> Option<u64> {
    let at = fs::metadata(file).ok()?.modified().ok()?;
    Some(at.duration_since(UNIX_EPOCH).ok()?.as_millis() as u64)
}

/// 列出节点。订阅缓存读不到时仍给出显式节点，并附上原因
fn list_nodes(config: &ClashConfig) -> (Vec<Node>, Option<String>) {
    let (nodes, error) = match config.candidates() {
        Ok(nodes) => (nodes, None),
        Err(error) => (config.nodes(), Some(error.to_string())),
    };
    let error = error.or_else(|| nodes.is_empty().then(|| "没有可用节点".into()));
    (nodes, error)
}

impl Core {
    fn proxy_dir(&self, id: &str) -> PathBuf {
        self.data_dir.join("proxies").join(id)
    }

    /// 订阅缓存的相对路径从哪里算起
    fn provider_dir(&self, proxy: &Proxy) -> PathBuf {
        let own = self.proxy_dir(&proxy.id);
        match &proxy.source {
            Source::Url { uid: None, .. } => own,
            Source::File { path } => self
                .clash_dir
                .as_deref()
                .or_else(|| path.parent())
                .unwrap_or(&own)
                .into(),
            _ => self.clash_dir.clone().unwrap_or(own),
        }
    }

    fn proxy_config(&self, proxy: &Proxy) -> Result<ClashConfig, String> {
        let dir = self.proxy_dir(&proxy.id);
        let read = |name: &str| clash::read(&dir.join(name)).map_err(|error| error.to_string());
        let source = read(SOURCE)?;
        let base = self.provider_dir(proxy);
        if !proxy.is_url() {
            return Ok(ClashConfig::new(source, base));
        }
        let overlay = match dir.join(OVERLAY).exists() {
            true => Some(read(OVERLAY)?),
            false => None,
        };
        Ok(ClashConfig::subscribed(&source, overlay.as_ref(), base))
    }

    /// 打开软件时读取已保存的内容
    pub(crate) fn load_proxy(&self, proxy: &Proxy) -> Loaded {
        let mut loaded = Loaded::default();
        match self.proxy_config(proxy) {
            Ok(config) => {
                loaded.ports = config.ports();
                (loaded.nodes, loaded.error) = list_nodes(&config);
            }
            Err(error) => loaded.error = Some(error),
        }
        loaded
    }

    /// 解析代理里的一条线路
    pub(crate) fn resolve(&self, proxy: &Proxy, node: &str) -> Result<Vec<Hop>, String> {
        let error = match self
            .proxy_config(proxy)
            .and_then(|config| config.chain(node).map_err(|error| error.to_string()))
        {
            Ok(chain) => return Ok(chain),
            Err(error) => error,
        };
        // 覆写只有正在使用的配置能读到
        let inner = lock(&self.inner);
        let index = &inner.verge.index;
        match proxy.uid().and_then(|uid| index.find(uid)) {
            Some(item) if !index.is_current(&item.uid) => {
                Err(format!("{error}。请先在 Clash Verge 中启用“{}”", item.name))
            }
            _ => Err(error),
        }
    }

    /// Clash Verge 或配置文件变了就重新读取，界面不用手动刷新。
    /// 只更新可选节点，不影响正在运行的内核
    pub(crate) fn sync_proxies(&self) {
        let mut inner = lock(&self.inner);
        let dir = self.clash_dir.as_deref();
        if let Some(dir) = dir {
            let now = stamp(&[&dir.join("profiles.yaml")]);
            if now != inner.verge.stamp {
                // 读不了时保留原来的清单，下次再试
                if let Ok(index) = clash::index(dir) {
                    inner.verge = Verge { index, stamp: now };
                }
            }
        }
        let Inner {
            saved,
            loaded,
            verge,
            ..
        } = &mut *inner;
        let mut changed = false;
        for proxy in &mut saved.proxies {
            let Some(input) = proxy.input(&verge.index, dir) else {
                continue;
            };
            let state = loaded.entry(proxy.id.clone()).or_default();
            let now = match &input {
                Input::Whole { file, .. } => stamp(&[file]),
                Input::Overlay { raw, merged } => stamp(&[raw, merged]),
            };
            if now == state.stamp {
                continue;
            }
            let result = self.reread(proxy, &input);
            let failed = !matches!(&result, Ok((_, _, None)));
            if failed && !state.unstable {
                state.unstable = true;
                continue;
            }
            state.unstable = false;
            state.stamp = now;
            match result {
                Ok((nodes, ports, error)) => {
                    if !nodes.is_empty() {
                        state.nodes = nodes;
                        state.ports = ports;
                    }
                    state.error = error;
                    if let Input::Whole { file, merged } = &input {
                        proxy.updated = modified_ms(file);
                        if let Source::Verge { merged: seen, .. } = &mut proxy.source {
                            *seen |= merged;
                        }
                        changed = true;
                    }
                }
                Err(error) => state.error = Some(error),
            }
        }
        if changed {
            let _ = saved.save(&self.profiles_file);
        }
    }

    /// 重新读取来源并保存。读到的内容没有节点时不覆盖已保存的
    #[allow(clippy::type_complexity)]
    fn reread(
        &self,
        proxy: &Proxy,
        input: &Input,
    ) -> Result<(Vec<Node>, Vec<u16>, Option<String>), String> {
        let dir = self.proxy_dir(&proxy.id);
        let parse = |file: &Path| clash::read(file).map_err(|error| error.to_string());
        let (config, name, text) = match input {
            Input::Whole { file, .. } => (
                ClashConfig::new(parse(file)?, self.provider_dir(proxy)),
                SOURCE,
                read_text(file)?,
            ),
            Input::Overlay { raw, merged } => {
                let own = clash::overlay(&parse(raw)?, &parse(merged)?);
                let source = parse(&dir.join(SOURCE))?;
                let config = ClashConfig::subscribed(&source, Some(&own), self.provider_dir(proxy));
                (config, OVERLAY, to_text(&own)?)
            }
        };
        let (nodes, error) = list_nodes(&config);
        let file = dir.join(name);
        if !nodes.is_empty() && fs::read_to_string(&file).ok().as_ref() != Some(&text) {
            store::replace(&file, &text).map_err(|error| error.to_string())?;
        }
        Ok((nodes, config.ports(), error))
    }

    /// 所有代理和 Clash Verge 当前配置里写的端口，档案内禁止回连
    pub(crate) fn proxy_ports(&self) -> Vec<u16> {
        let dir = self.clash_dir.as_deref();
        let current = dir
            .and_then(clash::merged_file)
            .zip(dir)
            .and_then(|(file, dir)| ClashConfig::load(&file, dir.into()).ok());
        let inner = lock(&self.inner);
        let mut ports: Vec<u16> = inner
            .loaded
            .values()
            .flat_map(|loaded| loaded.ports.iter().copied())
            .collect();
        ports.extend(current.map(|config| config.ports()).unwrap_or_default());
        ports
    }

    pub(crate) fn proxy_infos(&self, inner: &Inner) -> Vec<ProxyInfo> {
        let info = |proxy: &Proxy| {
            let loaded = inner.loaded.get(&proxy.id);
            let host = match &proxy.source {
                Source::Url { url, .. } => host_of(url),
                _ => None,
            };
            ProxyInfo {
                id: proxy.id.clone(),
                name: proxy.name.clone(),
                kind: if proxy.is_url() { "url" } else { "file" },
                host,
                updated: proxy.updated,
                usage: proxy.usage.clone(),
                auto_update: proxy.auto_update,
                interval_minutes: proxy.interval_minutes,
                failure: proxy.failure.clone(),
                error: loaded.and_then(|loaded| loaded.error.clone()),
                updating: inner.updating.contains(&proxy.id),
                nodes: loaded
                    .map(|loaded| loaded.nodes.clone())
                    .unwrap_or_default(),
                delays: inner.delays.get(&proxy.id).cloned().unwrap_or_default(),
                testing: inner.measuring.contains_key(&proxy.id),
            }
        };
        inner.saved.proxies.iter().map(info).collect()
    }

    pub(crate) fn importable(inner: &Inner) -> Vec<Importable> {
        let known = |uid: &str| inner.saved.proxies.iter().any(|it| it.uid() == Some(uid));
        inner
            .verge
            .index
            .items
            .iter()
            .filter(|item| !known(&item.uid))
            .map(|item| Importable {
                uid: item.uid.clone(),
                name: clean_name(&item.name).into(),
                kind: if item.remote.is_some() { "url" } else { "file" },
            })
            .collect()
    }

    /// 第一次打开时导入 Clash Verge 正在使用的配置。`default` 是开发时指定的文件
    pub(crate) fn seed_proxies(&self, default: Option<&Path>) {
        let current = {
            let inner = lock(&self.inner);
            if inner.saved.seeded {
                return;
            }
            inner.verge.index.current.clone()
        };
        let _ = match (default, current) {
            (Some(file), _) => self.import_proxies(&[], &file.display().to_string()),
            (None, Some(uid)) => self.import_proxies(&[uid], ""),
            _ => return,
        };
    }

    /// 导入 Clash Verge 里的配置，以及一个订阅地址或文件。有一个不行就都不导入。
    /// 返回新代理的编号
    pub fn import_proxies(&self, uids: &[String], address: &str) -> Result<Vec<String>, String> {
        // 资源管理器的“复制文件地址”带引号
        let address = address.trim().trim_matches('"').trim();
        let mut drafts = vec![];
        for uid in uids {
            drafts.extend(self.draft_verge(uid)?);
        }
        if clash::is_web(address) {
            drafts.push(self.draft_url(address)?);
        } else if !address.is_empty() {
            drafts.push(self.draft_file(Path::new(address))?);
        }
        if drafts.is_empty() {
            return Err("请选择代理或输入地址".into());
        }
        for draft in &drafts {
            self.write_draft(draft)?;
        }
        let mut inner = lock(&self.inner);
        let mut saved = inner.saved.clone();
        let mut ids = vec![];
        for Draft { mut proxy, .. } in drafts {
            proxy.name = unique_name(&saved.proxies, &proxy.name);
            ids.push(proxy.id.clone());
            saved.proxies.push(proxy);
        }
        saved.seeded = true;
        if let Err(error) = saved.save(&self.profiles_file) {
            for id in &ids {
                let _ = fs::remove_dir_all(self.proxy_dir(id));
            }
            return Err(error);
        }
        for proxy in saved.proxies.iter().filter(|it| ids.contains(&it.id)) {
            let loaded = self.load_proxy(proxy);
            inner.loaded.insert(proxy.id.clone(), loaded);
        }
        inner.saved = saved;
        Ok(ids)
    }

    fn write_draft(&self, draft: &Draft) -> Result<(), String> {
        let dir = self.proxy_dir(&draft.proxy.id);
        let write = || -> Result<(), Error> {
            protect(&dir)?;
            store::replace(&dir.join(SOURCE), &draft.source)?;
            match &draft.overlay {
                Some(overlay) => store::replace(&dir.join(OVERLAY), overlay),
                None => Ok(()),
            }
        };
        write().map_err(|error| {
            let _ = fs::remove_dir_all(&dir);
            format!("无法保存代理：{error}")
        })
    }

    /// 已经导入过的返回 None
    fn draft_verge(&self, uid: &str) -> Result<Option<Draft>, String> {
        let (item, current) = {
            let inner = lock(&self.inner);
            if inner.saved.proxies.iter().any(|it| it.uid() == Some(uid)) {
                return Ok(None);
            }
            let index = &inner.verge.index;
            let item = index.find(uid).cloned();
            (item, index.is_current(uid))
        };
        let item = item.ok_or("Clash Verge 里没有这个配置了")?;
        let merged = current
            .then(|| clash::merged_file(self.clash_dir.as_deref()?))
            .flatten();
        let parse = |file: &Path| clash::read(file).map_err(|error| error.to_string());
        let Some(remote) = item.remote else {
            let source = Source::Verge {
                uid: uid.into(),
                merged: merged.is_some(),
            };
            let file = merged.unwrap_or(item.file);
            let mut draft = Draft::new(&item.name, source, read_text(&file)?);
            draft.proxy.updated = modified_ms(&file);
            self.check_draft(&draft, ClashConfig::new(parse(&file)?, PathBuf::new()))?;
            return Ok(Some(draft));
        };
        let source = Source::Url {
            url: remote.url,
            uid: Some(uid.into()),
        };
        let mut draft = Draft::new(&item.name, source, read_text(&item.file)?);
        let raw = parse(&item.file)?;
        let own = match merged {
            Some(merged) => Some(clash::overlay(&raw, &parse(&merged)?)),
            None => None,
        };
        draft.overlay = own.as_ref().map(to_text).transpose()?;
        draft.proxy.auto_update = remote.auto_update;
        draft.proxy.interval_minutes = remote.interval_minutes;
        draft.proxy.updated = remote
            .updated
            .map(|at| at * 1000)
            .or_else(|| modified_ms(&item.file));
        draft.proxy.usage = remote.usage.map(Into::into);
        let config = ClashConfig::subscribed(&raw, own.as_ref(), PathBuf::new());
        self.check_draft(&draft, config)?;
        Ok(Some(draft))
    }

    /// 至少要有一个显式节点，或者能从订阅缓存里读到节点
    fn check_draft(&self, draft: &Draft, config: ClashConfig) -> Result<(), String> {
        let config = config.with_dir(self.provider_dir(&draft.proxy));
        match list_nodes(&config) {
            (nodes, _) if !nodes.is_empty() => Ok(()),
            (_, error) => Err(format!(
                "“{}”{}",
                clean_name(&draft.proxy.name),
                error.unwrap_or_default()
            )),
        }
    }

    fn draft_url(&self, url: &str) -> Result<Draft, String> {
        let got = download::fetch(url, self.download_timeout).map_err(import_error)?;
        let name = got
            .name
            .filter(|name| !clean_name(name).is_empty())
            .or_else(|| host_of(url))
            .unwrap_or_default();
        let source = Source::Url {
            url: url.into(),
            uid: None,
        };
        let mut draft = Draft::new(&name, source, got.text);
        draft.proxy.updated = Some(now_ms());
        draft.proxy.usage = got.usage.map(Into::into);
        Ok(draft)
    }

    fn draft_file(&self, path: &Path) -> Result<Draft, String> {
        let yaml = path
            .extension()
            .and_then(|it| it.to_str())
            .is_some_and(|it| it.eq_ignore_ascii_case("yaml") || it.eq_ignore_ascii_case("yml"));
        if !yaml || !path.is_absolute() {
            return Err("请输入订阅地址或 YAML 文件路径".into());
        }
        if !path.is_file() {
            return Err("找不到这个文件".into());
        }
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let source = Source::File { path: path.into() };
        let mut draft = Draft::new(&name, source, read_text(path)?);
        draft.proxy.updated = modified_ms(path);
        let root = clash::read(path).map_err(|error| error.to_string())?;
        if !root.is_mapping() {
            return Err(subscription::reason("format").into());
        }
        self.check_draft(&draft, ClashConfig::new(root, PathBuf::new()))?;
        Ok(draft)
    }

    /// 改名和自动更新设置
    pub fn save_proxy(
        &self,
        id: &str,
        name: &str,
        auto_update: bool,
        interval_minutes: u32,
    ) -> Result<(), String> {
        let name = name.trim();
        if name.is_empty()
            || name.chars().count() > NAME_LIMIT
            || name.chars().any(char::is_control)
        {
            return Err("代理名需要 1 到 30 个字符".into());
        }
        if !(1..=INTERVAL_LIMIT).contains(&interval_minutes) {
            return Err("更新间隔需要 1 到 999999 分钟".into());
        }
        lock(&self.inner).edit(&self.profiles_file, |saved| {
            if taken(&saved.proxies, name, Some(id)) {
                return Err("已有同名代理".into());
            }
            let proxy = saved.proxy_mut(id)?;
            proxy.name = name.into();
            if proxy.is_url() {
                proxy.auto_update = auto_update;
                proxy.interval_minutes = interval_minutes;
            }
            Ok(())
        })
    }

    pub fn proxy_file(&self, id: &str, reveal: bool) -> Result<String, String> {
        let path = {
            let inner = lock(&self.inner);
            let proxy = inner.saved.proxy(id)?;
            self.proxy_dir(&proxy.id).join(SOURCE)
        };
        let mut source = clash::read(&path).map_err(|e| e.to_string())?;
        if !reveal {
            mask_config(&mut source);
        }
        to_text(&source)
    }

    /// 有档案在用时拒绝删除
    pub fn delete_proxy(&self, id: &str) -> Result<(), String> {
        let mut inner = lock(&self.inner);
        inner.edit(&self.profiles_file, |saved| {
            saved.proxy(id)?;
            let users = saved.profiles.iter().filter(|it| it.proxy == id).count();
            if users > 0 {
                return Err(format!("{users} 个档案正在使用这个代理"));
            }
            saved.proxies.retain(|proxy| proxy.id != id);
            let prefix = format!("{id}/");
            saved.exits.retain(|key, _| !key.starts_with(&prefix));
            Ok(())
        })?;
        inner.loaded.remove(id);
        inner.delays.remove(id);
        if let Some(measuring) = inner.measuring.get(id) {
            measuring.run.stop();
        }
        let _ = fs::remove_dir_all(self.proxy_dir(id));
        Ok(())
    }

    /// 立即下载。正在运行的档案用到它时原地换上新节点，失败继续用旧的
    pub fn update_proxy(&self, id: &str) -> Result<(), String> {
        let _operation = Operation::join("schedule").enter();
        let url = {
            let mut inner = lock(&self.inner);
            let Source::Url { url, .. } = &inner.saved.proxy(id)?.source else {
                return Err("配置文件不需要更新".into());
            };
            let url = url.clone();
            if !inner.updating.insert(id.into()) {
                return Err("正在更新".into());
            }
            url
        };
        let result = download::fetch(&url, self.download_timeout);
        let outcome = self.finish_update(id, result);
        lock(&self.inner).updating.remove(id);
        outcome.map_err(|error| format!("更新失败：{error}"))
    }

    fn finish_update(
        &self,
        id: &str,
        result: Result<download::Download, &'static str>,
    ) -> Result<(), Error> {
        // 和启动档案互斥，避免刚启动的档案用的还是旧节点
        let _line = lock(&self.line);
        let applied = result.and_then(|got| {
            let usage = got.usage.map(Usage::from);
            self.store_update(id, &got.text).map(|()| usage)
        });
        let mut inner = lock(&self.inner);
        let Ok(proxy) = inner.saved.proxy_mut(id) else {
            return Err(Error::Command("代理已被删除".into()));
        };
        let outcome = match applied {
            Ok(usage) => {
                proxy.updated = Some(now_ms());
                proxy.failure = None;
                proxy.usage = usage.or(proxy.usage.take());
                self.log_update(id, None);
                Ok(())
            }
            Err(class) => {
                let reason = subscription::reason(class).to_string();
                proxy.failure = Some(Failure {
                    at: now_ms(),
                    reason: reason.clone(),
                });
                self.log_update(id, Some(class));
                Err(Error::Command(reason))
            }
        };
        let _ = inner.saved.save(&self.profiles_file);
        outcome
    }

    /// 保存新内容并让正在运行的线路用上。
    fn store_update(&self, id: &str, text: &str) -> Result<(), &'static str> {
        let (proxy, active) = {
            let inner = lock(&self.inner);
            let proxy = inner.saved.proxy(id).map_err(|_| "unknown")?.clone();
            let active = inner
                .active
                .as_ref()
                .filter(|line| line.proxy == id)
                .and(inner.saved.current.clone());
            (proxy, active)
        };
        store::replace(&self.proxy_dir(id).join(SOURCE), text).map_err(|_| "save")?;
        let mut loaded = self.load_proxy(&proxy);
        {
            let mut inner = lock(&self.inner);
            if let Some(old) = inner.loaded.get(id) {
                loaded.stamp = old.stamp.clone();
            }
            inner.loaded.insert(id.into(), loaded);
        }
        let Some(profile) = active else {
            return Ok(());
        };
        let config = self.proxy_config(&proxy).map_err(|_| "parse")?;
        self.manager
            .apply(&profile, &config)
            .map(|_| ())
            .map_err(|_| "rejected")
    }

    /// 只写编号和结果，不含地址
    fn log_update(&self, id: &str, failure: Option<&'static str>) {
        let (level, outcome) = match failure {
            None => (Level::Info, Outcome::Success),
            Some(_) => (Level::Warn, Outcome::Failed),
        };
        let mut done = journal::event(
            level,
            "subscription",
            "subscription_downloaded",
            "IOSwitch tried to download a subscription",
        )
        .outcome(outcome)
        .detail("proxy", Id::parse(id));
        let log = &self.network().settings().log;
        let Some(class) = failure else {
            return log.record(self.streaks.success(id, done));
        };
        done = done.code(class);
        if !self.streaks.failed(log, id, &done) {
            log.record(done);
        }
    }

    /// 更新所有到期的代理，全部结束后返回
    pub fn update_due(&self, opening: bool) {
        let due: Vec<String> = {
            let inner = lock(&self.inner);
            let (now, minute) = (now_ms(), self.manager.settings().minute.as_millis() as u64);
            let all = inner.saved.proxies.iter();
            let due = all.filter(|it| it.due(now, opening, minute));
            due.map(|proxy| proxy.id.clone()).collect()
        };
        thread::scope(|scope| {
            for id in &due {
                scope.spawn(|| self.update_proxy(id));
            }
        });
    }

    /// 在后台定时更新。软件退出后线程跟着结束
    pub fn schedule(self: &Arc<Self>) {
        let core: Weak<Self> = Arc::downgrade(self);
        thread::spawn(move || {
            let mut opening = true;
            while let Some(core) = core.upgrade() {
                core.update_due(opening);
                core.record_exit();
                let minute = core.manager.settings().minute;
                drop(core);
                opening = false;
                thread::sleep(minute);
            }
        });
    }

    /// 在后台测全部节点的延迟。同一代理正在测全部时忽略，只测一个的会让给它
    pub fn test_proxy(self: &Arc<Self>, id: &str) -> Result<(), String> {
        self.measure(id, None)
    }

    /// 只测一个节点。档案运行后只需要当前节点的延迟，不必等全部测完
    pub fn test_node(self: &Arc<Self>, id: &str, node: &str) -> Result<(), String> {
        self.measure(id, Some(node))
    }

    fn measure(self: &Arc<Self>, id: &str, only: Option<&str>) -> Result<(), String> {
        let run = Arc::new(latency::Run::default());
        let (proxy, names) = {
            let mut inner = lock(&self.inner);
            let proxy = inner.saved.proxy(id)?.clone();
            match inner.measuring.get(id) {
                Some(current) if current.all || only.is_some() => return Ok(()),
                Some(current) => current.run.stop(),
                None => {}
            }
            let mut names: Vec<String> = inner.loaded.get(id).map_or(vec![], |loaded| {
                loaded.nodes.iter().map(|node| node.name.clone()).collect()
            });
            if let Some(only) = only {
                names.retain(|name| name == only);
                let Some(name) = names.first() else {
                    return Ok(());
                };
                inner
                    .delays
                    .entry(id.into())
                    .or_default()
                    .insert(name.clone(), None);
            } else {
                let pending = names.iter().map(|name| (name.clone(), None)).collect();
                inner.delays.insert(id.into(), pending);
            }
            let measuring = Measuring {
                run: run.clone(),
                all: only.is_none(),
            };
            inner.measuring.insert(id.into(), measuring);
            (proxy, names)
        };
        // 让位的那次可能还在清理，两次不能共用一个目录
        let dir = match only {
            Some(_) => format!("{}-one", proxy.id),
            None => proxy.id.clone(),
        };
        let core = self.clone();
        thread::spawn(move || {
            let config = core.proxy_config(&proxy).ok();
            let lines: Vec<_> = names
                .into_iter()
                .map(|name| {
                    let chain = config.as_ref().and_then(|it| it.chain(&name).ok());
                    (name, chain)
                })
                .collect();
            latency::run(
                core.manager.settings(),
                &dir,
                &lines,
                &run,
                |name, delay| {
                    if let Some(delays) = lock(&core.inner).delays.get_mut(&proxy.id) {
                        delays.insert(name.into(), Some(delay));
                    }
                },
            );
            let mut inner = lock(&core.inner);
            if inner
                .measuring
                .get(&proxy.id)
                .is_some_and(|current| Arc::ptr_eq(&current.run, &run))
            {
                inner.measuring.remove(&proxy.id);
            }
        });
        Ok(())
    }

    /// 退出软件前停掉所有测试，稍等目录删完
    pub(crate) fn stop_measuring(&self) {
        let runs: Vec<_> = lock(&self.inner)
            .measuring
            .values()
            .map(|measuring| measuring.run.clone())
            .collect();
        runs.iter().for_each(|run| run.stop());
        // 内核停掉后，正在发出的请求要约 2 秒才报错，等得太短会留下目录
        for _ in 0..100 {
            if lock(&self.inner).measuring.is_empty() {
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
    }
}

fn import_error(class: &'static str) -> String {
    let reason = subscription::reason(class);
    match class {
        "format" | "empty" => reason.into(),
        _ => format!("订阅下载失败：{reason}"),
    }
}

/// 只取主机名。路径和参数里有凭据
fn host_of(url: &str) -> Option<String> {
    Some(tauri::Url::parse(url).ok()?.host_str()?.into())
}

#[cfg(test)]
mod tests {
    use std::{
        io::{Read, Write},
        net::TcpListener,
        sync::mpsc::{Receiver, Sender, channel},
    };

    use super::*;
    use crate::network::Settings;

    #[test]
    fn proxy_file_masks_nested_credentials() {
        let mut yaml: Value = serde_yaml_ng::from_str(
            "mixed-port: 7890\nproxies: [{name: Tokyo, password: hidden1, uuid: hidden2}]\nproxy-providers:\n  A:\n    url: https://test.invalid/hidden3\n    header: {Authorization: hidden4}\nauthentication: [hidden5]\nprivate_key: |\n  hidden6\n"
        ).unwrap();
        mask_config(&mut yaml);
        let file = to_text(&yaml).unwrap();
        assert!(!file.contains("hidden"));
        assert!(file.contains("Tokyo") && file.contains("mixed-port: 7890"));
    }

    fn proxy(name: &str) -> Proxy {
        let source = Source::Url {
            url: "https://a.test/secret".into(),
            uid: None,
        };
        Draft::new(name, source, String::new()).proxy
    }

    #[test]
    fn imported_names_are_clean_and_unique() {
        let used = [proxy("isp1"), proxy("ISP1 2")];
        assert_eq!(unique_name(&used, "isp1.YML"), "isp1 3");
        assert_eq!(unique_name(&used, " 机场.yaml "), "机场");
        assert_eq!(unique_name(&used, ".yaml"), "代理");
        let long = "机".repeat(40);
        let first = unique_name(&[], &long);
        assert_eq!(first.chars().count(), NAME_LIMIT);
        let second = unique_name(&[proxy(&first)], &long);
        assert_eq!(second.chars().count(), NAME_LIMIT);
        assert!(second.ends_with(" 2"));
    }

    #[test]
    fn failed_updates_wait_before_retrying() {
        let start = 1_000_000_000_000;
        let mut item = proxy("a");
        item.updated = Some(start);
        const MINUTE: u64 = 60_000;
        let at = |minutes: u64| start + minutes * MINUTE;
        let due = |item: &Proxy, now, opening| item.due(now, opening, MINUTE);
        assert!(!due(&item, at(1439), false));
        assert!(due(&item, at(1440), false));
        assert!(due(&item, at(1440) - 100, false), "时钟校准后漏掉一轮");

        item.failure = Some(Failure {
            at: at(1440),
            reason: String::new(),
        });
        assert!(!due(&item, at(1469), false) && due(&item, at(1470), false));
        assert!(due(&item, at(1441), true), "重新打开时立即更新");
        item.interval_minutes = 5;
        assert!(!due(&item, at(1444), false) && due(&item, at(1445), false));
        item.auto_update = false;
        assert!(!due(&item, at(9999), true));
    }

    /// 收到请求后先通知测试，等测试放行再返回内容，用来在下载中途做别的事
    fn airport() -> (String, Receiver<()>, Sender<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/secret", listener.local_addr().unwrap());
        let (arrived, requests) = channel();
        let (replies, reply) = channel::<String>();
        thread::spawn(move || {
            for mut stream in listener.incoming().map_while(Result::ok) {
                let _ = stream.read(&mut [0; 2048]);
                let _ = arrived.send(());
                let Ok(body) = reply.recv() else { return };
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        (url, requests, replies)
    }

    /// 同一代理不重复下载，下载时删除代理也不会写回已删除的内容。
    #[test]
    fn updates_never_overlap_or_restore_deleted_proxies() {
        let dir = std::env::temp_dir().join(format!("ioswitch-proxies-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let settings = Settings::new("没有内核".into(), dir.join("run"), None);
        let core = Core::open(dir.clone(), None, None, settings).unwrap();
        let (url, requests, replies) = airport();
        let body = |name: &str| {
            format!("proxies: [{{name: {name}, type: socks5, server: 127.0.0.1, port: 1}}]")
        };
        replies.send(body("甲")).unwrap();
        let id = core.import_proxies(&[], &url).unwrap().remove(0);
        requests.recv().unwrap();
        let info = || core.snapshot().proxies.remove(0);
        let update = || core.update_proxy(&id);

        thread::scope(|scope| {
            let work = scope.spawn(update);
            requests.recv().unwrap();
            assert!(info().updating);
            assert!(update().unwrap_err().contains("正在更新"));
            replies.send(body("乙")).unwrap();
            work.join().unwrap().unwrap();
        });
        let updated = info();
        assert!(updated.failure.is_none() && !updated.updating);
        assert_eq!(updated.nodes[0].name, "乙");
        assert!(requests.try_recv().is_err(), "同一代理重复下载");

        thread::scope(|scope| {
            let work = scope.spawn(update);
            requests.recv().unwrap();
            core.delete_proxy(&id).unwrap();
            replies.send(body("丙")).unwrap();
            assert!(work.join().unwrap().is_err());
        });
        assert!(core.snapshot().proxies.is_empty());
        assert!(!core.proxy_dir(&id).exists(), "删除后又写回了内容");
        fs::remove_dir_all(dir).unwrap();
    }
}
