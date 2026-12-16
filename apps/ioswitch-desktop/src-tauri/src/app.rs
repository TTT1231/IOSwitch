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
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager as TauriManager, State, WebviewWindow};
use tauri_plugin_dialog::DialogExt;
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

use crate::{
    network::{
        self, App, Endpoint, Manager, Profile, Settings, State as NetworkState, Status, clash,
        latency,
    },
    proxies::{Importable, Loaded, Proxy, ProxyInfo, Verge},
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
    /// 节点来自哪个代理
    pub proxy: String,
    pub node: String,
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
    pub proxies: Vec<ProxyInfo>,
    pub importable: Vec<Importable>,
    pub log_file: String,
    pub core_file: String,
    pub core_available: bool,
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
    pub(crate) manager: Manager,
    pub(crate) data_dir: PathBuf,
    pub(crate) clash_dir: Option<PathBuf>,
    pub(crate) download_timeout: Duration,
    pub(crate) log_file: PathBuf,
    pub(crate) profiles_file: PathBuf,
    host_file: PathBuf,
    evidence_file: PathBuf,
    probe_log_file: PathBuf,
    core_file: PathBuf,
    apps: Vec<AppTarget>,
    /// 启动档案和更新它的节点互斥。需要同时持有时先锁它，再锁 `inner`
    pub(crate) line: Mutex<()>,
    pub(crate) inner: Mutex<Inner>,
}

pub(crate) struct Inner {
    pub saved: Saved,
    pub loaded: HashMap<String, Loaded>,
    pub verge: Verge,
    /// 内核正在使用的线路，没有运行时为空
    pub active: Option<Line>,
    /// 正在下载的代理
    pub updating: HashSet<String>,
    pub delays: HashMap<String, BTreeMap<String, Option<u32>>>,
    /// 正在测延迟的代理
    pub measuring: HashMap<String, Arc<latency::Run>>,
    results: BTreeMap<String, TestResult>,
    last_switch: Option<SwitchRecord>,
    /// 当前环境是否由切换档案或节点得到
    switched: bool,
    host_ready: bool,
    host_error: Option<String>,
    pub running_tests: bool,
    resuming: bool,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Line {
    pub proxy: String,
    pub node: String,
}

impl Line {
    fn of(profile: &SavedProfile) -> Self {
        Self {
            proxy: profile.proxy.clone(),
            node: profile.node.clone(),
        }
    }

    /// 出口记录的键。不同代理里的同名节点分开记录
    fn key(&self) -> String {
        format!("{}/{}", self.proxy, self.node)
    }
}

/// 核对过的出口。节点参数变了以后 IP 可以跟着变
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SavedExit {
    ip: Ipv4Addr,
    print: String,
}

/// `exits` 按代理和节点记录出口，多个档案用同一节点时共用一条
#[derive(Clone, Default, Serialize, Deserialize)]
pub(crate) struct Saved {
    #[serde(default)]
    pub profiles: Vec<SavedProfile>,
    #[serde(default)]
    pub current: Option<String>,
    #[serde(default)]
    pub proxies: Vec<Proxy>,
    #[serde(default)]
    pub exits: HashMap<String, SavedExit>,
    /// 已经有过代理。第一次打开时的自动导入只做一次
    #[serde(default)]
    pub seeded: bool,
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

    pub fn save(&self, file: &Path) -> Result<(), String> {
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

    pub fn proxy(&self, id: &str) -> Result<&Proxy, String> {
        self.proxies
            .iter()
            .find(|proxy| proxy.id == id)
            .ok_or_else(|| "这个代理已经不存在".into())
    }

    pub fn proxy_mut(&mut self, id: &str) -> Result<&mut Proxy, String> {
        self.proxies
            .iter_mut()
            .find(|proxy| proxy.id == id)
            .ok_or_else(|| "这个代理已经不存在".into())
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
        settings.timeout = Duration::from_secs(15);
        Self::open(data_dir, default, clash::data_dir(), settings)
    }

    /// 不依赖 Tauri，测试也从这里创建。`default` 是开发时第一次打开要导入的文件
    pub fn open(
        data_dir: PathBuf,
        default: Option<PathBuf>,
        clash_dir: Option<PathBuf>,
        settings: Settings,
    ) -> Result<Arc<Self>, String> {
        let log_file = settings.log_file.clone();
        let profiles_file = data_dir.join("profiles.json");
        let host_file = data_dir.join("host.json");
        let saved = Saved::load(&profiles_file);
        let resuming = saved.resumable().is_some();
        let (host_ready, host_error) = match capture_host(&host_file) {
            Ok(()) => (true, None),
            Err(error) => (false, Some(error)),
        };
        // 上次测延迟时被强制结束，目录里可能留有凭据
        let _ = fs::remove_dir_all(latency::root(&settings));
        let core = Arc::new(Self {
            clash_dir,
            download_timeout: settings.download_timeout,
            profiles_file,
            host_file,
            evidence_file: log_file.with_file_name("evidence.jsonl"),
            probe_log_file: settings.probe_log_file.clone(),
            core_file: settings.core.clone(),
            log_file,
            data_dir,
            apps: app_targets(),
            line: Mutex::new(()),
            inner: Mutex::new(Inner {
                saved,
                loaded: HashMap::new(),
                verge: Verge::default(),
                active: None,
                updating: HashSet::new(),
                delays: HashMap::new(),
                measuring: HashMap::new(),
                results: BTreeMap::new(),
                last_switch: None,
                switched: false,
                host_ready,
                host_error,
                running_tests: false,
                resuming,
            }),
            manager: Manager::new(settings),
        });
        {
            let mut inner = lock(&core.inner);
            let proxies = inner.saved.proxies.clone();
            for proxy in proxies {
                let loaded = core.load_proxy(&proxy);
                inner.loaded.insert(proxy.id, loaded);
            }
        }
        core.sync_proxies();
        core.seed_proxies(default.as_deref());
        core.update_known_proxies();
        Ok(core)
    }

    fn update_known_proxies(&self) {
        self.manager
            .update_known_proxies(network::known_proxy_ports(&self.proxy_ports()));
    }

    pub fn snapshot(&self) -> Snapshot {
        self.sync_proxies();
        self.record_exit();
        let mut manager = self.manager.state();
        let mut inner = lock(&self.inner);
        if manager.status != Status::Running && !inner.results.is_empty() {
            inner.results.clear();
        }
        let current = inner.active.as_ref().map(|line| line.proxy.clone());
        if let Some(proxy) = current.and_then(|id| inner.saved.proxy(&id).ok()) {
            for sub in manager.subscriptions.iter_mut().filter(|sub| sub.managed) {
                sub.interval = proxy.interval_minutes.saturating_mul(60);
                sub.updated = proxy.updated;
                sub.failure = proxy.failure.clone();
            }
        }
        Snapshot {
            manager,
            proxies: self.proxy_infos(&inner),
            importable: Self::importable(&inner),
            log_file: self.log_file.display().to_string(),
            core_file: self.core_file.display().to_string(),
            core_available: self.core_file.is_file(),
            profiles: inner.saved.profiles.clone(),
            current: inner.saved.current.clone(),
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
    pub fn create_profile(&self, name: &str, proxy: &str, node: &str) -> Result<String, String> {
        let running = self.is_running();
        let (id, source) = {
            let mut inner = lock(&self.inner);
            let source = inner.find_node(proxy, node)?;
            let mut saved = inner.saved.clone();
            let id = new_run_id();
            let name = saved.check_name(name, None)?;
            saved.profiles.push(SavedProfile {
                id: id.clone(),
                name,
                proxy: proxy.into(),
                node: node.into(),
                activated: false,
            });
            if !running {
                saved.current = Some(id.clone());
            }
            saved.save(&self.profiles_file)?;
            inner.saved = saved;
            (id, source)
        };
        self.save_base(&id, &source, node);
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

    /// 选好节点就留一份底稿，之后来源变了也能激活。解析不了时留到激活时再报错
    fn save_base(&self, id: &str, proxy: &Proxy, node: &str) {
        if let Ok(chain) = self.resolve(proxy, node) {
            let _ = self.manager.save_base(id, &chain);
        }
    }

    /// 更换档案的代理和节点。档案正在使用时会停掉应用，用新线路重新启动内核
    pub fn set_line(&self, id: &str, proxy: &str, node: &str) -> Result<(), String> {
        let live = matches!(
            self.manager.state().status,
            Status::Running | Status::Failed
        );
        let current = lock(&self.inner).saved.current.as_deref() == Some(id);
        if live && current {
            return self.start(id, Some((proxy, node)));
        }
        let source = {
            let mut inner = lock(&self.inner);
            let source = inner.find_node(proxy, node)?;
            let mut saved = inner.saved.clone();
            let target = saved.find_mut(id)?;
            target.proxy = proxy.into();
            target.node = node.into();
            saved.save(&self.profiles_file)?;
            inner.saved = saved;
            source
        };
        self.manager.reset_line(id);
        self.save_base(id, &source, node);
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

    fn start(&self, id: &str, line: Option<(&str, &str)>) -> Result<(), String> {
        if self.manager.is_testing() {
            return Err("测试正在运行，不能切换档案或节点".into());
        }
        let _line = lock(&self.line);
        let before = self.manager.state();
        self.sync_proxies();
        self.record_exit();
        let saved = lock(&self.inner).saved.clone();
        let mut target = saved.find(id)?.clone();
        if let Some((proxy, node)) = line {
            target.proxy = proxy.into();
            target.node = node.into();
        }
        // 先确认线路能解析，再动正在运行的环境和已保存的节点。
        // 代理能解析就用最新内容，解析不了时用档案自己的底稿
        let live = saved
            .proxy(&target.proxy)
            .and_then(|proxy| self.resolve(proxy, &target.node));
        let (live, problem) = match live {
            Ok(chain) => (Some(chain), None),
            Err(error) if line.is_some() => return Err(error),
            Err(error) => (None, Some(error)),
        };
        if Line::of(&target) != Line::of(saved.find(id)?) {
            self.manager.reset_line(id);
        }
        let chain = self
            .manager
            .line(id, &target.node, live)
            .ok_or_else(|| problem.unwrap_or_else(|| format!("找不到节点“{}”", target.node)))?;
        self.update_known_proxies();
        let old = saved
            .current
            .as_deref()
            .and_then(|current| saved.find(current).ok())
            .cloned();
        {
            let mut inner = lock(&self.inner);
            let mut saved = inner.saved.clone();
            // 解析期间代理可能刚被删掉
            saved.proxy(&target.proxy)?;
            let profile = saved.find_mut(id)?;
            profile.proxy = target.proxy.clone();
            profile.node = target.node.clone();
            saved.current = Some(id.into());
            saved.save(&self.profiles_file)?;
            inner.saved = saved;
            inner.active = None;
        }
        let key = Line::of(&target).key();
        let print = chain.first().map(|hop| clash::fingerprint(&hop.node));
        let profile = Profile {
            id: target.id.clone(),
            name: target.name.clone(),
            chain,
            // 出口节点的参数变过，就不再要求 IP 与记录一致
            exit_ip: saved
                .exits
                .get(&key)
                .filter(|exit| Some(&exit.print) == print.as_ref())
                .map(|exit| exit.ip),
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
            .exit()
            .ok_or_else(|| "激活后没有记录出口 IP".to_string())?;
        let exit = SavedExit {
            ip: exit.ip,
            print: exit.print,
        };
        inner.saved.exits.insert(key, exit);
        inner.active = Some(Line::of(&target));
        if let Ok(profile) = inner.saved.find_mut(id) {
            profile.activated = true;
        }
        let _ = inner.saved.save(&self.profiles_file);
        match (before.status, before.endpoint, old) {
            // 重启同一条线路沿用原端口，不算切换
            (Status::Running, Some(at), Some(old))
                if old.id != target.id || Line::of(&old) != Line::of(&target) =>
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

    /// 订阅更新可能让出口 IP 跟着变，把内核核对过的结果记下来
    pub(crate) fn record_exit(&self) {
        let mut inner = lock(&self.inner);
        let (Some(line), Some(exit)) = (&inner.active, self.manager.exit()) else {
            return;
        };
        if inner.saved.current.as_ref() != Some(&exit.profile) {
            return;
        }
        let key = line.key();
        let exit = SavedExit {
            ip: exit.ip,
            print: exit.print,
        };
        if inner.saved.exits.get(&key) != Some(&exit) {
            inner.saved.exits.insert(key, exit);
            let _ = inner.saved.save(&self.profiles_file);
        }
    }

    /// 立即更新当前线路用到的订阅。由谁下载就交给谁更新
    pub fn refresh_subscription(&self) -> Result<(), String> {
        let subs = self.manager.state().subscriptions;
        let proxy = lock(&self.inner)
            .active
            .as_ref()
            .map(|line| line.proxy.clone());
        if subs.iter().any(|sub| sub.managed)
            && let Some(id) = proxy
        {
            self.update_proxy(&id)?;
            if subs.iter().all(|sub| sub.managed) {
                return Ok(());
            }
        }
        self.manager
            .refresh_subscriptions()
            .map_err(|error| error.to_string())
    }

    pub fn stop(&self) -> Result<(), String> {
        self.record_exit();
        let result = self.manager.stop().map_err(|error| error.to_string());
        let mut inner = lock(&self.inner);
        inner.active = None;
        inner.results.clear();
        inner.last_switch = None;
        inner.switched = false;
        result
    }

    pub fn shutdown(&self) {
        self.stop_measuring();
        self.record_exit();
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

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

pub(crate) fn new_run_id() -> String {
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

impl Inner {
    /// 确认代理里有这个节点，返回代理
    fn find_node(&self, proxy: &str, node: &str) -> Result<Proxy, String> {
        let found = self.saved.proxy(proxy)?;
        let nodes = self.loaded.get(proxy).map(|loaded| &loaded.nodes);
        if !nodes.is_some_and(|nodes| nodes.iter().any(|item| item.name == node)) {
            return Err(format!("“{}”里没有节点“{node}”", found.name));
        }
        Ok(found.clone())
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

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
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
pub async fn create_profile(
    core: State<'_, Arc<Core>>,
    name: String,
    proxy: String,
    node: String,
) -> Result<String, String> {
    blocking(core, move |core| core.create_profile(&name, &proxy, &node)).await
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
pub async fn set_line(
    core: State<'_, Arc<Core>>,
    id: String,
    proxy: String,
    node: String,
) -> Result<(), String> {
    blocking(core, move |core| core.set_line(&id, &proxy, &node)).await
}

#[tauri::command]
pub async fn import_proxies(
    core: State<'_, Arc<Core>>,
    uids: Vec<String>,
    address: String,
) -> Result<Vec<String>, String> {
    blocking(core, move |core| core.import_proxies(&uids, &address)).await
}

/// 网页的文件输入框拿不到完整路径，所以用系统对话框
#[tauri::command]
pub async fn pick_file(window: WebviewWindow) -> Result<Option<String>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let file = window
            .dialog()
            .file()
            .set_parent(&window)
            .add_filter("YAML", &["yaml", "yml"])
            .blocking_pick_file()?;
        Some(file.into_path().ok()?.display().to_string())
    })
    .await
    .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn save_proxy(
    core: State<'_, Arc<Core>>,
    id: String,
    name: String,
    auto_update: bool,
    interval_minutes: u32,
) -> Result<(), String> {
    blocking(core, move |core| {
        core.save_proxy(&id, &name, auto_update, interval_minutes)
    })
    .await
}

#[tauri::command]
pub async fn delete_proxy(core: State<'_, Arc<Core>>, id: String) -> Result<(), String> {
    blocking(core, move |core| core.delete_proxy(&id)).await
}

#[tauri::command]
pub async fn update_proxy(core: State<'_, Arc<Core>>, id: String) -> Result<(), String> {
    blocking(core, move |core| core.update_proxy(&id)).await
}

/// 只启动测试，结果从快照里逐个读取
#[tauri::command]
pub fn test_proxy(core: State<'_, Arc<Core>>, id: String) -> Result<(), String> {
    core.test_proxy(&id)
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
