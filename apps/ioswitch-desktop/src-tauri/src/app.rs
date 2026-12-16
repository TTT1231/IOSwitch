//! 桌面应用的档案和测试状态，以及前端调用的 Tauri 命令。

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    io::Write,
    net::Ipv4Addr,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager as TauriManager, State};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

use crate::{
    network::{
        self, App, Endpoint, Manager, Profile, Settings, State as NetworkState, Status, clash,
        clash::{ClashConfig, Hop, Node},
    },
    tests::{self, CaseInfo, SwitchRecord, TestContext, TestResult, TestRunner},
};

#[derive(Clone, Serialize)]
pub struct AppEntry {
    pub id: String,
    pub name: String,
    pub available: bool,
    pub reason: Option<String>,
}

/// 档案有自己的名字和身份。节点只是它当前的网络出口，可以随时更换。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedProfile {
    pub id: String,
    pub name: String,
    pub node: String,
    /// 节点来自哪份配置。来源换成别的配置后，档案改用自己的底稿
    #[serde(default)]
    pub origin: Option<String>,
    /// 激活成功过。之后打开软件时自动启动，不再要求激活
    #[serde(default)]
    pub activated: bool,
}

#[derive(Clone, Serialize)]
pub struct Snapshot {
    pub manager: NetworkState,
    pub profiles: Vec<SavedProfile>,
    /// 正在使用的档案。停止后仍指向它，方便再次激活
    pub current: Option<String>,
    /// 正在读取的配置文件
    pub source: String,
    pub source_name: String,
    /// 用户自己指定的文件，为空时自动使用 Clash Verge 当前订阅
    pub chosen: Option<String>,
    pub origin: String,
    pub clash_dir: String,
    pub nodes: Vec<Node>,
    pub config_error: Option<String>,
    pub log_file: String,
    pub core_file: String,
    pub core_available: bool,
    pub saved_exits: HashMap<String, Ipv4Addr>,
    pub cases: Vec<CaseInfo>,
    pub results: Vec<TestResult>,
    pub last_switch: Option<SwitchRecord>,
    pub host_ready: bool,
    pub host_error: Option<String>,
    pub host_file: String,
    pub evidence_file: String,
    pub probe_log_file: String,
    pub apps: Vec<AppEntry>,
    pub running_tests: bool,
    /// 打开软件后正在自动启动上次的档案
    pub resuming: bool,
}

struct AppTarget {
    id: &'static str,
    name: &'static str,
    app: Option<App>,
    reason: Option<String>,
}

impl AppTarget {
    fn available(id: &'static str, name: &'static str, app: App) -> Self {
        Self {
            id,
            name,
            app: Some(app),
            reason: None,
        }
    }

    fn missing(id: &'static str, name: &'static str, reason: &str) -> Self {
        Self {
            id,
            name,
            app: None,
            reason: Some(reason.into()),
        }
    }

    fn info(&self) -> AppEntry {
        AppEntry {
            id: self.id.into(),
            name: self.name.into(),
            available: self.app.is_some(),
            reason: self.reason.clone(),
        }
    }
}

pub struct Core {
    manager: Manager,
    /// 开发和测试时固定的默认来源
    default: Option<PathBuf>,
    clash_dir: Option<PathBuf>,
    log_file: PathBuf,
    profiles_file: PathBuf,
    host_file: PathBuf,
    evidence_file: PathBuf,
    probe_log_file: PathBuf,
    core_file: PathBuf,
    apps: Vec<AppTarget>,
    inner: Mutex<Inner>,
}

/// 节点来源：用户指定的文件，或 Clash Verge 当前启用的订阅
#[derive(Clone, Default, PartialEq, Eq)]
struct Source {
    file: PathBuf,
    name: String,
    /// 区分不同来源。Clash Verge 切换订阅后会变
    origin: String,
}

impl Source {
    fn file(path: &Path) -> Self {
        Self {
            file: path.into(),
            name: path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into(),
            origin: path.display().to_string(),
        }
    }

    fn clash_verge(dir: Option<&Path>) -> Result<Self, String> {
        let dir = dir.ok_or("没有找到 Clash Verge，请选择配置文件")?;
        let current = clash::current(dir)
            .map_err(|_| "无法读取 Clash Verge 的当前订阅")?
            .ok_or("Clash Verge 没有启用订阅")?;
        Ok(Self {
            file: current.file,
            name: current.name,
            origin: format!("clash-verge:{}", current.uid),
        })
    }
}

/// 来源文件的修改时间和大小，用来发现更新
type Stamp = Vec<Option<(SystemTime, u64)>>;

struct Inner {
    source: Source,
    stamp: Stamp,
    /// 上次自动读取失败。Clash Verge 可能正写到一半，连续两次才算真有问题
    unstable: bool,
    nodes: Vec<Node>,
    config_error: Option<String>,
    saved: Saved,
    results: BTreeMap<String, TestResult>,
    last_switch: Option<SwitchRecord>,
    /// 当前环境是否由切换档案或节点得到
    switched: bool,
    host_ready: bool,
    host_error: Option<String>,
    running_tests: bool,
    resuming: bool,
}

/// `exits` 按节点记录出口，多个档案用同一节点时共用一条
#[derive(Clone, Default, Serialize, Deserialize)]
struct Saved {
    #[serde(default)]
    profiles: Vec<SavedProfile>,
    #[serde(default)]
    current: Option<String>,
    /// 用户选的配置来源，为空时用默认位置
    #[serde(default)]
    source: Option<PathBuf>,
    #[serde(default)]
    exits: HashMap<String, Ipv4Addr>,
}

impl Saved {
    /// 文件损坏时另存一份再从空白开始，避免后续保存覆盖原有档案
    fn load(file: &Path) -> Self {
        let Ok(text) = fs::read_to_string(file) else {
            return Self::default();
        };
        serde_json::from_str(&text).unwrap_or_else(|_| {
            let _ = fs::copy(file, file.with_extension("json.bad"));
            Self::default()
        })
    }

    fn save(&self, file: &Path) -> Result<(), String> {
        let text = serde_json::to_string_pretty(self).map_err(|error| error.to_string())?;
        let temp = file.with_extension("json.tmp");
        fs::write(&temp, text)
            .and_then(|()| fs::rename(&temp, file))
            .map_err(|error| format!("无法保存档案：{error}"))
    }

    fn find(&self, id: &str) -> Result<&SavedProfile, String> {
        self.profiles
            .iter()
            .find(|profile| profile.id == id)
            .ok_or_else(|| "这个档案已经不存在".into())
    }

    fn find_mut(&mut self, id: &str) -> Result<&mut SavedProfile, String> {
        self.profiles
            .iter_mut()
            .find(|profile| profile.id == id)
            .ok_or_else(|| "这个档案已经不存在".into())
    }

    /// 打开软件时应当自动启动的档案
    fn resumable(&self) -> Option<&SavedProfile> {
        self.find(self.current.as_deref()?)
            .ok()
            .filter(|profile| profile.activated)
    }

    /// 去掉首尾空白，核对长度和重名。`id` 是正在改名的档案
    fn check_name(&self, name: &str, id: Option<&str>) -> Result<String, String> {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > 30 || name.chars().any(char::is_control) {
            return Err("档案名需要 1 到 30 个字符".into());
        }
        if self
            .profiles
            .iter()
            .any(|profile| profile.name == name && Some(profile.id.as_str()) != id)
        {
            return Err(format!("档案“{name}”已存在，换个名字"));
        }
        Ok(name.into())
    }
}

impl Core {
    pub fn new(app: &AppHandle) -> Result<Arc<Self>, String> {
        let data_dir = app
            .path()
            .app_local_data_dir()
            .map_err(|error| error.to_string())?;
        fs::create_dir_all(data_dir.join("logs")).map_err(|error| error.to_string())?;
        let log_file = data_dir.join("logs").join("mihomo.log");
        let runtime_dir = data_dir.join("mihomo");
        // 旧版本的运行目录和日志。目录里可能留有密钥
        let _ = fs::remove_dir_all(data_dir.join("runtime"));
        if !log_file.exists() {
            let _ = fs::rename(log_file.with_file_name("core.log"), &log_file);
        }
        let default = std::env::var_os("IOSWITCH_SETTING").map(PathBuf::from);
        let core_file = find_core();
        let mut settings = Settings::new(core_file, runtime_dir, log_file);
        settings.timeout = std::time::Duration::from_secs(15);
        Self::open(data_dir, default, clash::data_dir(), settings)
    }

    /// 不依赖 Tauri，测试也从这里创建
    pub fn open(
        data_dir: PathBuf,
        default: Option<PathBuf>,
        clash_dir: Option<PathBuf>,
        mut settings: Settings,
    ) -> Result<Arc<Self>, String> {
        let log_file = settings.log_file.clone();
        let probe_log_file = settings.probe_log_file.clone();
        let core_file = settings.core.clone();
        let evidence_file = log_file.with_file_name("evidence.jsonl");
        let profiles_file = data_dir.join("profiles.json");
        let host_file = data_dir.join("host.json");
        let saved = Saved::load(&profiles_file);
        let resuming = saved.resumable().is_some();
        let located = locate(
            saved.source.as_deref(),
            default.as_deref(),
            clash_dir.as_deref(),
        );
        let (source, loaded) = match located {
            Ok(source) => {
                let loaded = load_config(&source.file, clash_dir.as_deref());
                (source, loaded)
            }
            Err(error) => (Source::default(), LoadedConfig::failed(error)),
        };
        let stamp = stamp(&source, clash_dir.as_deref());
        let (host_ready, host_error) = match capture_host(&host_file) {
            Ok(()) => (true, None),
            Err(error) => (false, Some(error)),
        };
        settings.known_proxies = network::known_proxy_ports(&loaded.ports);
        let manager = Manager::new(settings);
        let apps = app_targets();
        Ok(Arc::new(Self {
            manager,
            default,
            clash_dir,
            log_file,
            profiles_file,
            host_file,
            evidence_file,
            probe_log_file,
            core_file,
            apps,
            inner: Mutex::new(Inner {
                source,
                stamp,
                unstable: false,
                nodes: loaded.nodes,
                config_error: loaded.error,
                saved,
                results: BTreeMap::new(),
                last_switch: None,
                switched: false,
                host_ready,
                host_error,
                running_tests: false,
                resuming,
            }),
        }))
    }

    /// 来源文件或 Clash Verge 的当前订阅变了就重新读取，界面不用手动刷新。
    /// 只更新可选节点，不影响正在运行的内核
    fn follow_source(&self) {
        let (chosen, known) = {
            let inner = lock(&self.inner);
            if inner.running_tests {
                return;
            }
            (inner.saved.source.clone(), inner.stamp.clone())
        };
        let dir = self.clash_dir.as_deref();
        let current = lock(&self.inner).source.clone();
        if stamp(&current, dir) == known {
            return;
        }
        let (source, loaded) = match locate(chosen.as_deref(), self.default.as_deref(), dir) {
            Ok(source) => {
                let loaded = load_config(&source.file, dir);
                (source, loaded)
            }
            Err(error) => (current, LoadedConfig::failed(error)),
        };
        let mut inner = lock(&self.inner);
        if inner.saved.source != chosen {
            return;
        }
        if loaded.error.is_some() && !inner.unstable {
            inner.unstable = true;
            return;
        }
        inner.unstable = false;
        inner.stamp = stamp(&source, dir);
        inner.source = source;
        if loaded.error.is_none() || !loaded.nodes.is_empty() {
            inner.nodes = loaded.nodes;
        }
        inner.config_error = loaded.error;
    }

    pub fn snapshot(&self) -> Snapshot {
        self.follow_source();
        let manager = self.manager.state();
        let mut inner = lock(&self.inner);
        if manager.status != Status::Running && !inner.results.is_empty() {
            inner.results.clear();
        }
        Snapshot {
            manager,
            source: inner.source.file.display().to_string(),
            source_name: inner.source.name.clone(),
            chosen: inner
                .saved
                .source
                .as_ref()
                .map(|path| path.display().to_string()),
            origin: inner.source.origin.clone(),
            clash_dir: self
                .clash_dir
                .as_ref()
                .map(|dir| dir.display().to_string())
                .unwrap_or_default(),
            nodes: inner.nodes.clone(),
            config_error: inner.config_error.clone(),
            log_file: self.log_file.display().to_string(),
            core_file: self.core_file.display().to_string(),
            core_available: self.core_file.is_file(),
            profiles: inner.saved.profiles.clone(),
            current: inner.saved.current.clone(),
            saved_exits: inner.saved.exits.clone(),
            cases: tests::cases(),
            results: inner.results.values().cloned().collect(),
            last_switch: inner.last_switch.clone(),
            host_ready: inner.host_ready,
            host_error: inner.host_error.clone(),
            host_file: self.host_file.display().to_string(),
            evidence_file: self.evidence_file.display().to_string(),
            probe_log_file: self.probe_log_file.display().to_string(),
            apps: self.apps.iter().map(AppTarget::info).collect(),
            running_tests: inner.running_tests,
            resuming: inner.resuming,
        }
    }

    /// 新建档案只保存，不启动内核。没有档案在运行时把它设为当前档案
    pub fn create_profile(&self, name: &str, node: &str) -> Result<String, String> {
        let running = self.is_running();
        let mut inner = lock(&self.inner);
        if !inner.nodes.iter().any(|item| item.name == node) {
            return Err("请先选择一个节点作为网络出口".into());
        }
        let mut saved = inner.saved.clone();
        let profile = SavedProfile {
            id: new_run_id(),
            name: saved.check_name(name, None)?,
            node: node.into(),
            origin: Some(inner.source.origin.clone()),
            activated: false,
        };
        self.save_base(&profile.id, &inner.source, node);
        let id = profile.id.clone();
        saved.profiles.push(profile);
        if !running {
            saved.current = Some(id.clone());
        }
        saved.save(&self.profiles_file)?;
        inner.saved = saved;
        Ok(id)
    }

    pub fn rename_profile(&self, id: &str, name: &str) -> Result<(), String> {
        let mut inner = lock(&self.inner);
        let mut saved = inner.saved.clone();
        let name = saved.check_name(name, Some(id))?;
        saved.find_mut(id)?.name = name;
        saved.save(&self.profiles_file)?;
        inner.saved = saved;
        Ok(())
    }

    /// 删除正在使用的档案时先停止它
    pub fn delete_profile(&self, id: &str) -> Result<(), String> {
        let current = {
            let inner = lock(&self.inner);
            inner.saved.find(id)?;
            inner.saved.current.as_deref() == Some(id)
        };
        if current {
            if self.manager.is_testing() {
                return Err("测试正在运行，不能删除当前档案".into());
            }
            self.stop()?;
        }
        let mut inner = lock(&self.inner);
        let mut saved = inner.saved.clone();
        saved.profiles.retain(|profile| profile.id != id);
        if current {
            saved.current = None;
        }
        saved.save(&self.profiles_file)?;
        inner.saved = saved;
        self.manager.forget(id);
        Ok(())
    }

    /// 从当前来源解析线路
    fn resolve(&self, source: &Source, node: &str) -> Result<(ClashConfig, Vec<Hop>), String> {
        let dir = provider_dir(&source.file, self.clash_dir.as_deref());
        let config = ClashConfig::load(&source.file, dir).map_err(|error| error.to_string())?;
        let chain = config.chain(node).map_err(|error| error.to_string())?;
        Ok((config, chain))
    }

    /// 选好节点就留一份底稿，之后来源变了也能激活。解析不了时留到激活时再报错
    fn save_base(&self, id: &str, source: &Source, node: &str) {
        if let Ok((_, chain)) = self.resolve(source, node) {
            let _ = self.manager.save_base(id, &chain);
        }
    }

    /// 更换档案的网络出口。档案正在使用时会停掉应用，用新节点重新启动内核
    pub fn set_node(&self, id: &str, node: &str) -> Result<(), String> {
        let live = matches!(
            self.manager.state().status,
            Status::Running | Status::Failed
        );
        let current = lock(&self.inner).saved.current.as_deref() == Some(id);
        if live && current {
            return self.start(id, Some(node));
        }
        let mut inner = lock(&self.inner);
        if !inner.nodes.iter().any(|item| item.name == node) {
            return Err(format!("配置来源里没有节点“{node}”"));
        }
        let mut saved = inner.saved.clone();
        let target = saved.find_mut(id)?;
        target.node = node.into();
        target.origin = Some(inner.source.origin.clone());
        saved.save(&self.profiles_file)?;
        self.save_base(id, &inner.source, node);
        inner.saved = saved;
        Ok(())
    }

    /// 激活档案，使用它当前选择的节点
    pub fn activate(&self, id: &str) -> Result<(), String> {
        self.start(id, None)
    }

    /// 打开软件后启动上次使用的档案。只启动激活过的，失败时页面显示原因并可重试
    pub fn resume(&self) {
        let target = lock(&self.inner).saved.resumable().cloned();
        if let Some(profile) = target
            && let Err(error) = self.start(&profile.id, None)
        {
            self.manager.report_failure(&profile.name, error);
        }
        lock(&self.inner).resuming = false;
    }

    /// 正在运行的受管应用，用于退出前提醒
    pub fn running_apps(&self) -> Vec<String> {
        let mut apps = self.manager.state().apps;
        apps.sort_unstable();
        apps.dedup();
        apps
    }

    fn is_running(&self) -> bool {
        matches!(
            self.manager.state().status,
            Status::Running | Status::Starting
        )
    }

    fn start(&self, id: &str, node: Option<&str>) -> Result<(), String> {
        if self.manager.is_testing() {
            return Err("测试正在运行，不能切换档案或节点".into());
        }
        let before = self.manager.state();
        let (source, saved) = {
            let inner = lock(&self.inner);
            (inner.source.clone(), inner.saved.clone())
        };
        let mut target = saved.find(id)?.clone();
        if let Some(node) = node {
            target.node = node.into();
        }
        // 先确认线路能解析，再动正在运行的环境和已保存的节点。
        // 来源还是原来那份就用最新内容，换成别的订阅或读不到时用档案自己的底稿
        let same = node.is_some()
            || target
                .origin
                .as_ref()
                .is_none_or(|from| *from == source.origin);
        let live = self.resolve(&source, &target.node);
        let ports = live
            .as_ref()
            .map(|(config, _)| config.ports())
            .unwrap_or_default();
        let (live, problem) = match live {
            Ok((_, chain)) if same => (Some(chain), None),
            Ok(_) => (None, None),
            Err(error) if node.is_some() => return Err(error),
            Err(error) => (None, Some(error)),
        };
        if live.is_some() {
            target.origin = Some(source.origin.clone());
        }
        let chain = self
            .manager
            .line(id, &target.node, live)
            .ok_or_else(|| problem.unwrap_or_else(|| format!("找不到节点“{}”", target.node)))?;
        self.manager
            .update_known_proxies(network::known_proxy_ports(&ports));
        let old = saved
            .current
            .as_deref()
            .and_then(|current| saved.find(current).ok())
            .cloned();
        {
            let mut inner = lock(&self.inner);
            let mut saved = inner.saved.clone();
            let profile = saved.find_mut(id)?;
            profile.node = target.node.clone();
            profile.origin = target.origin.clone();
            saved.current = Some(id.into());
            saved.save(&self.profiles_file)?;
            inner.saved = saved;
        }
        let profile = Profile {
            id: target.id.clone(),
            name: target.name.clone(),
            chain,
            exit_ip: saved.exits.get(&target.node).copied(),
            lan: vec![],
        };
        let result = self.manager.activate(&profile, &[]);
        let mut inner = lock(&self.inner);
        inner.results.clear();
        if let Err(error) = result {
            inner.last_switch = None;
            inner.switched = false;
            return Err(error.to_string());
        }
        let exit = self
            .manager
            .state()
            .exit_ip
            .ok_or_else(|| "激活后没有记录出口 IP".to_string())?;
        inner.saved.exits.insert(target.node.clone(), exit);
        if let Ok(profile) = inner.saved.find_mut(id) {
            profile.activated = true;
        }
        let _ = inner.saved.save(&self.profiles_file);
        match (before.status, before.endpoint, old) {
            // 重启同一条线路沿用原端口，不算切换
            (Status::Running, Some(at), Some(old))
                if old.id != target.id || old.node != target.node =>
            {
                inner.switched = true;
                inner.last_switch = Some(SwitchRecord {
                    from: label(&old),
                    to: label(&target),
                    old_core_pid: at.core_pid,
                    old_proxy_port: at.proxy_port,
                    old_controller_port: at.controller_port,
                });
            }
            _ => {
                inner.last_switch = None;
                inner.switched = false;
            }
        }
        Ok(())
    }

    pub fn refresh_subscription(&self) -> Result<(), String> {
        self.manager
            .refresh_subscriptions()
            .map_err(|error| error.to_string())
    }

    pub fn stop(&self) -> Result<(), String> {
        let result = self.manager.stop().map_err(|error| error.to_string());
        let mut inner = lock(&self.inner);
        inner.results.clear();
        inner.last_switch = None;
        inner.switched = false;
        result
    }

    pub fn shutdown(&self) {
        self.manager.shutdown();
    }

    pub fn launch(&self, id: &str) -> Result<u32, String> {
        let target = self
            .apps
            .iter()
            .find(|target| target.id == id)
            .ok_or_else(|| format!("未知应用 {id}"))?;
        let app = target
            .app
            .as_ref()
            .ok_or_else(|| target.reason.clone().unwrap_or_else(|| "应用不可用".into()))?;
        self.manager.launch(app).map_err(|error| error.to_string())
    }

    pub fn reload_config(&self) -> Result<(), String> {
        if self.manager.is_testing() {
            return Err("测试正在运行，不能重新读取配置".into());
        }
        if self.manager.state().status == Status::Starting {
            return Err("档案正在启动，请稍后再试".into());
        }
        let chosen = lock(&self.inner).saved.source.clone();
        self.apply_source(chosen)
    }

    pub fn set_source(&self, path: String) -> Result<(), String> {
        if self.manager.is_testing() {
            return Err("测试正在运行，不能更换配置来源".into());
        }
        if self.manager.state().status == Status::Starting {
            return Err("档案正在启动，请稍后再试".into());
        }
        let path = path.trim();
        let chosen = (!path.is_empty()).then(|| PathBuf::from(path));
        self.apply_source(chosen)
    }

    /// `chosen` 是用户指定的文件，为 None 时使用 Clash Verge 当前订阅
    fn apply_source(&self, chosen: Option<PathBuf>) -> Result<(), String> {
        let dir = self.clash_dir.as_deref();
        let source = locate(chosen.as_deref(), self.default.as_deref(), dir)?;
        if !source.file.is_file() {
            return Err(format!("找不到配置文件：{}", source.file.display()));
        }
        let config = ClashConfig::load(&source.file, provider_dir(&source.file, dir))
            .map_err(|error| error.to_string())?;
        let known_proxies = network::known_proxy_ports(&config.ports());
        let (nodes, error) = match config.candidates() {
            Ok(nodes) => (nodes, None),
            Err(error) => (config.nodes(), Some(error.to_string())),
        };
        let mut inner = lock(&self.inner);
        if inner.saved.source != chosen {
            let mut saved = inner.saved.clone();
            saved.source = chosen;
            saved.save(&self.profiles_file)?;
            inner.saved = saved;
        }
        inner.stamp = stamp(&source, dir);
        inner.unstable = false;
        inner.source = source;
        inner.nodes = nodes;
        inner.config_error = error;
        inner.results.clear();
        inner.last_switch = None;
        inner.switched = false;
        self.manager.update_known_proxies(known_proxies);
        Ok(())
    }

    pub fn run_tests(
        &self,
        ids: Option<Vec<String>>,
        app: Option<AppHandle>,
    ) -> Result<(), String> {
        let known = tests::cases();
        let selected = match ids {
            None => known.into_iter().map(|case| case.id).collect::<Vec<_>>(),
            Some(requested) => {
                let mut seen = HashSet::new();
                for id in &requested {
                    if !known.iter().any(|case| &case.id == id) {
                        return Err(format!("未知测试用例 {id}"));
                    }
                    if !seen.insert(id.clone()) {
                        return Err(format!("测试用例重复：{id}"));
                    }
                }
                requested
            }
        };
        let guard = self
            .manager
            .begin_tests()
            .map_err(|error| error.to_string())?;
        {
            lock(&self.inner).running_tests = true;
        }
        let run_id = new_run_id();
        let outcome = self.run_tests_inner(&selected, app.as_ref(), &run_id);
        {
            lock(&self.inner).running_tests = false;
        }
        drop(guard);
        outcome
    }

    fn current_node(&self) -> Option<String> {
        let inner = lock(&self.inner);
        let id = inner.saved.current.as_deref()?;
        Some(inner.saved.find(id).ok()?.node.clone())
    }

    fn run_tests_inner(
        &self,
        ids: &[String],
        app: Option<&AppHandle>,
        run_id: &str,
    ) -> Result<(), String> {
        let context = {
            let inner = lock(&self.inner);
            TestContext {
                host_file: self.host_file.clone(),
                host_ready: inner.host_ready,
                last_switch: inner.last_switch.clone(),
                switched: inner.switched,
            }
        };
        let runner = TestRunner::new(&self.manager, &context);
        for id in ids {
            let result = match runner.run(id) {
                Ok(result) => result,
                Err(error) => {
                    let state = self.manager.state();
                    let record = EvidenceRecord {
                        kind: "test-error",
                        run_id,
                        timestamp_ms: now_ms(),
                        node: self.current_node(),
                        profile: state.profile,
                        endpoint: state.endpoint,
                        result: None,
                        error: Some(&error),
                    };
                    append_evidence(&self.evidence_file, &record)?;
                    return Err(error);
                }
            };
            let state = self.manager.state();
            let record = EvidenceRecord {
                kind: "test-case",
                run_id,
                timestamp_ms: now_ms(),
                node: self.current_node(),
                profile: state.profile,
                endpoint: state.endpoint,
                result: Some(&result),
                error: None,
            };
            {
                let mut inner = lock(&self.inner);
                inner.results.insert(id.clone(), result.clone());
            }
            append_evidence(&self.evidence_file, &record)
                .map_err(|error| format!("测试结果已生成，但证据写入失败：{error}"))?;
            if let Some(app) = app {
                let _ = app.emit("test-result", &result);
            }
        }
        Ok(())
    }
}

fn label(profile: &SavedProfile) -> String {
    format!("{} · {}", profile.name, profile.node)
}

static RUN_SEQ: AtomicU64 = AtomicU64::new(1);

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

fn new_run_id() -> String {
    format!("{}-{}", now_ms(), RUN_SEQ.fetch_add(1, Ordering::Relaxed))
}

#[derive(Serialize)]
struct EvidenceRecord<'a> {
    kind: &'static str,
    run_id: &'a str,
    timestamp_ms: u64,
    profile: Option<String>,
    node: Option<String>,
    endpoint: Option<Endpoint>,
    result: Option<&'a TestResult>,
    error: Option<&'a str>,
}

fn append_evidence(path: &Path, record: &EvidenceRecord) -> Result<(), String> {
    let line = serde_json::to_string(record).map_err(|error| error.to_string())?;
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|error| format!("{}：{error}", path.display()))?;
    writeln!(file, "{line}").map_err(|error| format!("{}：{error}", path.display()))
}

struct LoadedConfig {
    nodes: Vec<Node>,
    error: Option<String>,
    ports: Vec<u16>,
}

impl LoadedConfig {
    fn failed(error: String) -> Self {
        Self {
            nodes: vec![],
            error: Some(error),
            ports: vec![],
        }
    }
}

fn locate(
    chosen: Option<&Path>,
    default: Option<&Path>,
    clash: Option<&Path>,
) -> Result<Source, String> {
    match chosen.or(default) {
        Some(file) => Ok(Source::file(file)),
        None => Source::clash_verge(clash),
    }
}

/// 订阅缓存的相对路径从哪里算起：Clash Verge 的目录，没装时用配置文件所在目录
fn provider_dir(file: &Path, clash: Option<&Path>) -> PathBuf {
    clash
        .or_else(|| file.parent())
        .unwrap_or(Path::new("."))
        .into()
}

fn stamp(source: &Source, clash: Option<&Path>) -> Stamp {
    let mut files = vec![source.file.clone()];
    if let Some(dir) = clash {
        files.push(dir.join("profiles.yaml"));
        files.push(dir.join("clash-verge.yaml"));
    }
    files
        .iter()
        .map(|file| {
            let meta = fs::metadata(file).ok()?;
            Some((meta.modified().ok()?, meta.len()))
        })
        .collect()
}

fn load_config(source: &Path, clash: Option<&Path>) -> LoadedConfig {
    let config = match ClashConfig::load(source, provider_dir(source, clash)) {
        Ok(config) => config,
        Err(error) => return LoadedConfig::failed(error.to_string()),
    };
    let ports = config.ports();
    match config.candidates() {
        Ok(nodes) => LoadedConfig {
            nodes,
            error: None,
            ports,
        },
        Err(error) => LoadedConfig {
            nodes: config.nodes(),
            error: Some(error.to_string()),
            ports,
        },
    }
}

fn capture_host(file: &Path) -> Result<(), String> {
    let output = Command::new(powershell().ok_or("找不到 PowerShell 7")?)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &tests::host_snapshot_script(),
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|error| format!("无法运行 PowerShell 7：{error}"))?;
    if !output.status.success() {
        return Err(format!(
            "记录宿主机网络设置失败：{}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let text = text.trim_start_matches('\u{feff}');
    if text.trim().is_empty() {
        return Err("宿主机网络设置为空".into());
    }
    fs::write(file, text).map_err(|error| error.to_string())
}

fn find_core() -> PathBuf {
    let current = std::env::current_exe().ok();
    if let Some(dir) = current.as_ref().and_then(|path| path.parent()) {
        for name in ["mihomo.exe", "mihomo-x86_64-pc-windows-msvc.exe"] {
            let path = dir.join(name);
            if path.is_file() {
                return path;
            }
        }
    }
    if let Some(path) = std::env::var_os("IOSWITCH_MIHOMO") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return path;
        }
    }
    current
        .and_then(|path| path.parent().map(|dir| dir.join("mihomo.exe")))
        .unwrap_or_else(|| PathBuf::from("mihomo.exe"))
}

/// 交互终端和固定用例使用同一个 PowerShell 安装。
pub fn powershell() -> Option<&'static Path> {
    static PATH: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    PATH.get_or_init(|| {
        find_store_app("Microsoft.PowerShell", &["pwsh.exe"]).or_else(|| find_on_path("pwsh"))
    })
    .as_deref()
}

fn app_targets() -> Vec<AppTarget> {
    let mut targets = vec![];
    match powershell() {
        Some(pwsh) => {
            targets.push(AppTarget::available(
                "powershell",
                "PowerShell 7",
                App {
                    name: "PowerShell 7".into(),
                    program: pwsh.to_owned(),
                    args: vec!["-NoLogo".into(), "-NoExit".into()],
                    cwd: None,
                    console: true,
                },
            ));
        }
        None => targets.push(AppTarget::missing(
            "powershell",
            "PowerShell 7",
            "找不到 pwsh",
        )),
    }
    // 桌面客户端的界面流量通常不读取代理环境变量，完成接入和实测前不提供启动入口。
    for (id, name) in [
        ("chatgpt", "ChatGPT"),
        ("codex", "Codex"),
        ("claude", "Claude"),
    ] {
        targets.push(AppTarget::missing(id, name, "下期支持"));
    }
    targets
}

fn find_on_path(name: &str) -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&paths) {
        for suffix in [".exe", ".cmd", ".bat", ""] {
            let candidate = dir.join(format!("{name}{suffix}"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn find_store_app(prefix: &str, parts: &[&str]) -> Option<PathBuf> {
    let script = format!(
        "(Get-AppxPackage -Name {} | Sort-Object Version -Descending | Select-Object -First 1).InstallLocation",
        ps_quote(prefix)
    );
    let output = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let location = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if location.is_empty() {
        return None;
    }
    let exe = parts
        .iter()
        .fold(PathBuf::from(location), |path, part| path.join(part));
    exe.is_file().then_some(exe)
}

fn ps_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod evidence_tests {
    use super::{EvidenceRecord, append_evidence};
    use crate::tests::{TestResult, Verdict};
    use std::fs;

    #[test]
    fn evidence_records_are_appended_as_jsonl() {
        let dir =
            std::env::temp_dir().join(format!("ioswitch-evidence-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("evidence.jsonl");
        let result = TestResult {
            id: "B03".into(),
            title: "出口与档案一致".into(),
            command: "curl.exe -x <proxy> https://api.ipify.org".into(),
            verdict: Verdict::Passed,
            output: "档案 203.0.113.24".into(),
            route: Some("profile-proxy".into()),
            exit_code: Some(0),
            duration_ms: 12,
            detail: None,
            dns: Some("目标 api.ipify.org：未观察到".into()),
            udp: Some("未观察到进程树中的本地 UDP 端点".into()),
        };
        let first = EvidenceRecord {
            kind: "test-case",
            run_id: "run-1",
            timestamp_ms: 1,
            profile: Some("A".into()),
            node: Some("N".into()),
            endpoint: None,
            result: Some(&result),
            error: None,
        };
        let second = EvidenceRecord {
            kind: "test-error",
            run_id: "run-1",
            timestamp_ms: 2,
            profile: Some("A".into()),
            node: Some("N".into()),
            endpoint: None,
            result: None,
            error: Some("内部错误"),
        };
        append_evidence(&path, &first).unwrap();
        append_evidence(&path, &second).unwrap();

        let text = fs::read_to_string(&path).unwrap();
        let lines: Vec<serde_json::Value> = text
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines.len(), 2, "证据应按次追加，不覆盖已有记录");
        assert_eq!(lines[0]["kind"], "test-case");
        assert_eq!(lines[0]["run_id"], "run-1");
        assert_eq!(lines[0]["result"]["id"], "B03");
        assert_eq!(lines[0]["result"]["dns"], "目标 api.ipify.org：未观察到");
        assert_eq!(lines[1]["kind"], "test-error");
        assert_eq!(lines[1]["error"], "内部错误");
        let _ = fs::remove_dir_all(&dir);
    }
}

#[tauri::command]
pub fn snapshot(core: State<'_, Arc<Core>>) -> Snapshot {
    core.snapshot()
}

async fn blocking<T: Send + 'static>(
    core: State<'_, Arc<Core>>,
    run: impl FnOnce(&Core) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || run(&core))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
pub fn create_profile(
    core: State<'_, Arc<Core>>,
    name: String,
    node: String,
) -> Result<String, String> {
    core.create_profile(&name, &node)
}

#[tauri::command]
pub fn rename_profile(core: State<'_, Arc<Core>>, id: String, name: String) -> Result<(), String> {
    core.rename_profile(&id, &name)
}

#[tauri::command]
pub async fn delete_profile(core: State<'_, Arc<Core>>, id: String) -> Result<(), String> {
    blocking(core, move |core| core.delete_profile(&id)).await
}

#[tauri::command]
pub async fn set_node(core: State<'_, Arc<Core>>, id: String, node: String) -> Result<(), String> {
    blocking(core, move |core| core.set_node(&id, &node)).await
}

#[tauri::command]
pub async fn refresh_subscription(core: State<'_, Arc<Core>>) -> Result<(), String> {
    blocking(core, Core::refresh_subscription).await
}

#[tauri::command]
pub async fn activate(core: State<'_, Arc<Core>>, id: String) -> Result<(), String> {
    blocking(core, move |core| core.activate(&id)).await
}

#[tauri::command]
pub fn launch_app(core: State<'_, Arc<Core>>, id: String) -> Result<u32, String> {
    core.launch(&id)
}

#[tauri::command]
pub fn reload_config(core: State<'_, Arc<Core>>) -> Result<(), String> {
    core.reload_config()
}

#[tauri::command]
pub fn set_source(core: State<'_, Arc<Core>>, path: String) -> Result<(), String> {
    core.set_source(path)
}

#[tauri::command]
pub async fn run_tests(
    app: AppHandle,
    core: State<'_, Arc<Core>>,
    ids: Option<Vec<String>>,
) -> Result<(), String> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || core.run_tests(ids, Some(app)))
        .await
        .map_err(|error| error.to_string())?
}
