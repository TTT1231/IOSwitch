//! 桌面应用的档案和测试状态，以及前端调用的 Tauri 命令。

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    net::Ipv4Addr,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager as TauriManager, State};

use crate::{
    network::{
        self, App, Manager, Profile, Settings, State as NetworkState, Status, clash,
        clash::{ClashConfig, Node},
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

#[derive(Clone, Serialize)]
pub struct Snapshot {
    pub manager: NetworkState,
    pub source: String,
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
    pub apps: Vec<AppEntry>,
    pub running_tests: bool,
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
    clash_dir: PathBuf,
    log_file: PathBuf,
    profiles_file: PathBuf,
    host_file: PathBuf,
    core_file: PathBuf,
    apps: Vec<AppTarget>,
    inner: Mutex<Inner>,
}

struct Inner {
    source: PathBuf,
    nodes: Vec<Node>,
    config_error: Option<String>,
    exits: HashMap<String, Ipv4Addr>,
    results: BTreeMap<String, TestResult>,
    last_switch: Option<SwitchRecord>,
    switched_profiles: HashSet<String>,
    host_ready: bool,
    host_error: Option<String>,
    running_tests: bool,
}

#[derive(Default, Serialize, Deserialize)]
struct SavedProfiles {
    #[serde(default)]
    exits: HashMap<String, Ipv4Addr>,
}

impl Core {
    pub fn new(app: &AppHandle) -> Result<Arc<Self>, String> {
        let data_dir = app
            .path()
            .app_local_data_dir()
            .map_err(|error| error.to_string())?;
        fs::create_dir_all(data_dir.join("logs")).map_err(|error| error.to_string())?;
        let log_file = data_dir.join("logs").join("core.log");
        let runtime_dir = data_dir.join("runtime");
        let profiles_file = data_dir.join("profiles.json");
        let host_file = data_dir.join("host.json");
        let source = default_source();
        let clash_dir = clash::data_dir().unwrap_or_else(|| {
            source
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."))
        });
        let loaded = load_config(&source, &clash_dir);
        let exits = fs::read_to_string(&profiles_file)
            .ok()
            .and_then(|text| serde_json::from_str::<SavedProfiles>(&text).ok())
            .map(|saved| saved.exits)
            .unwrap_or_default();
        let (host_ready, host_error) = match capture_host(&host_file) {
            Ok(()) => (true, None),
            Err(error) => (false, Some(error)),
        };
        let core_file = find_core();
        let mut settings = Settings::new(core_file.clone(), runtime_dir, log_file.clone());
        settings.known_proxies = network::known_proxy_ports(&loaded.ports);
        settings.timeout = std::time::Duration::from_secs(15);
        let manager = Manager::new(settings);
        let apps = app_targets();
        Ok(Arc::new(Self {
            manager,
            clash_dir,
            log_file,
            profiles_file,
            host_file,
            core_file,
            apps,
            inner: Mutex::new(Inner {
                source,
                nodes: loaded.nodes,
                config_error: loaded.error,
                exits,
                results: BTreeMap::new(),
                last_switch: None,
                switched_profiles: HashSet::new(),
                host_ready,
                host_error,
                running_tests: false,
            }),
        }))
    }

    pub fn snapshot(&self) -> Snapshot {
        let manager = self.manager.state();
        let mut inner = lock(&self.inner);
        if manager.status != Status::Running && !inner.results.is_empty() {
            inner.results.clear();
        }
        Snapshot {
            manager,
            source: inner.source.display().to_string(),
            clash_dir: self.clash_dir.display().to_string(),
            nodes: inner.nodes.clone(),
            config_error: inner.config_error.clone(),
            log_file: self.log_file.display().to_string(),
            core_file: self.core_file.display().to_string(),
            core_available: self.core_file.is_file(),
            saved_exits: inner.exits.clone(),
            cases: tests::cases(),
            results: inner.results.values().cloned().collect(),
            last_switch: inner.last_switch.clone(),
            host_ready: inner.host_ready,
            host_error: inner.host_error.clone(),
            host_file: self.host_file.display().to_string(),
            apps: self.apps.iter().map(AppTarget::info).collect(),
            running_tests: inner.running_tests,
        }
    }

    pub fn activate(&self, node: &str) -> Result<(), String> {
        if self.manager.is_testing() {
            return Err("测试正在运行，不能切换档案".into());
        }
        let before = self.manager.state();
        let (source, exit_ip) = {
            let inner = lock(&self.inner);
            (inner.source.clone(), inner.exits.get(node).copied())
        };
        let config = ClashConfig::load(&source, self.clash_dir.clone())
            .map_err(|error| error.to_string())?;
        let chain = config.chain(node).map_err(|error| error.to_string())?;
        let profile = Profile {
            name: node.into(),
            chain,
            exit_ip,
            lan: vec![],
        };
        match self.manager.activate(&profile, &[]) {
            Ok(_) => {
                let state = self.manager.state();
                let exit = state
                    .exit_ip
                    .ok_or_else(|| "激活后没有记录出口 IP".to_string())?;
                let mut inner = lock(&self.inner);
                inner.exits.insert(node.to_string(), exit);
                inner.results.clear();
                if before.status == Status::Running {
                    if let Some(old) = before.endpoint {
                        let old_profile = before.profile.clone().unwrap_or_default();
                        if old_profile != node {
                            inner.switched_profiles.insert(node.to_string());
                        }
                        inner.last_switch = Some(SwitchRecord {
                            from: old_profile,
                            to: node.into(),
                            old_core_pid: old.core_pid,
                            old_proxy_port: old.proxy_port,
                            old_controller_port: old.controller_port,
                        });
                    }
                } else {
                    inner.last_switch = None;
                    inner.switched_profiles.clear();
                }
                let _ = save_exits(&self.profiles_file, &inner.exits);
                Ok(())
            }
            Err(error) => {
                let mut inner = lock(&self.inner);
                inner.results.clear();
                inner.last_switch = None;
                inner.switched_profiles.clear();
                Err(error.to_string())
            }
        }
    }

    pub fn stop(&self) -> Result<(), String> {
        let result = self.manager.stop().map_err(|error| error.to_string());
        let mut inner = lock(&self.inner);
        inner.results.clear();
        inner.last_switch = None;
        inner.switched_profiles.clear();
        result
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
        let state = self.manager.state();
        if matches!(state.status, Status::Running | Status::Starting) {
            return Err("请先停止当前档案".into());
        }
        let source = lock(&self.inner).source.clone();
        self.apply_source(source)
    }

    pub fn set_source(&self, path: String) -> Result<(), String> {
        if self.manager.is_testing() {
            return Err("测试正在运行，不能更换配置来源".into());
        }
        let state = self.manager.state();
        if matches!(state.status, Status::Running | Status::Starting) {
            return Err("请先停止当前档案".into());
        }
        let path = path.trim();
        let source = if path.is_empty() {
            default_source()
        } else {
            PathBuf::from(path)
        };
        self.apply_source(source)
    }

    fn apply_source(&self, source: PathBuf) -> Result<(), String> {
        if !source.is_file() {
            return Err(format!("找不到配置文件：{}", source.display()));
        }
        let config = ClashConfig::load(&source, self.clash_dir.clone())
            .map_err(|error| error.to_string())?;
        let (nodes, error) = match config.candidates() {
            Ok(nodes) => (nodes, None),
            Err(error) => (config.nodes(), Some(error.to_string())),
        };
        let mut inner = lock(&self.inner);
        inner.source = source;
        inner.nodes = nodes;
        inner.config_error = error;
        inner.results.clear();
        inner.last_switch = None;
        inner.switched_profiles.clear();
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
        let outcome = self.run_tests_inner(&selected, app.as_ref());
        {
            lock(&self.inner).running_tests = false;
        }
        drop(guard);
        outcome
    }

    fn run_tests_inner(&self, ids: &[String], app: Option<&AppHandle>) -> Result<(), String> {
        let context = {
            let inner = lock(&self.inner);
            TestContext {
                host_file: self.host_file.clone(),
                host_ready: inner.host_ready,
                last_switch: inner.last_switch.clone(),
                switched_profiles: inner.switched_profiles.clone(),
            }
        };
        let runner = TestRunner::new(&self.manager, &context);
        for id in ids {
            let result = runner.run(id)?;
            {
                let mut inner = lock(&self.inner);
                inner.results.insert(id.clone(), result.clone());
            }
            if let Some(app) = app {
                let _ = app.emit("test-result", &result);
            }
        }
        Ok(())
    }
}

struct LoadedConfig {
    nodes: Vec<Node>,
    error: Option<String>,
    ports: Vec<u16>,
}

fn load_config(source: &Path, dir: &Path) -> LoadedConfig {
    let config = match ClashConfig::load(source, dir.to_path_buf()) {
        Ok(config) => config,
        Err(error) => {
            return LoadedConfig {
                nodes: vec![],
                error: Some(error.to_string()),
                ports: vec![],
            };
        }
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

fn default_source() -> PathBuf {
    if let Some(path) = std::env::var_os("IOSWITCH_SETTING") {
        return PathBuf::from(path);
    }
    std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_default()
        .join("Desktop")
        .join("setting.yaml")
}

fn save_exits(file: &Path, exits: &HashMap<String, Ipv4Addr>) -> Result<(), String> {
    let saved = SavedProfiles {
        exits: exits.clone(),
    };
    let text = serde_json::to_string_pretty(&saved).map_err(|error| error.to_string())?;
    fs::write(file, text).map_err(|error| error.to_string())
}

fn capture_host(file: &Path) -> Result<(), String> {
    let output = Command::new("pwsh")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &tests::host_snapshot_script(),
        ])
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

fn app_targets() -> Vec<AppTarget> {
    let mut targets = vec![];
    match find_store_app("Microsoft.PowerShell", &["pwsh.exe"]).or_else(|| find_on_path("pwsh")) {
        Some(pwsh) => {
            targets.push(AppTarget::available(
                "powershell",
                "PowerShell 7",
                App {
                    name: "PowerShell 7".into(),
                    program: pwsh,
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
    for (id, name, prefix, parts) in [
        ("chatgpt", "ChatGPT", "OpenAI.Codex", ["app", "ChatGPT.exe"]),
        ("codex", "Codex", "OpenAI.Codex", ["app", "Codex.exe"]),
        ("claude", "Claude", "Claude", ["app", "claude.exe"]),
    ] {
        match find_store_app(prefix, &parts) {
            Some(program) => targets.push(AppTarget::available(
                id,
                name,
                shell_launch(name, &program, &[], false),
            )),
            None => targets.push(AppTarget::missing(id, name, "未找到应用")),
        }
    }
    targets
}

/// 由 cmd 在当前目录下启动，避免带空格的路径被 cmd 的引号规则破坏。
/// cmd 会一直等待子进程，因此应用的启动和退出都在同一个受管进程树里
fn shell_launch(name: &str, program: &Path, extra: &[&str], console: bool) -> App {
    let cmd = std::env::var_os("ComSpec")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("cmd.exe"));
    let mut args = vec![
        "/c".into(),
        program
            .file_name()
            .map(|value| value.to_string_lossy().into_owned())
            .unwrap_or_else(|| program.display().to_string()),
    ];
    args.extend(extra.iter().map(|value| (*value).to_string()));
    App {
        name: name.into(),
        program: cmd,
        args,
        cwd: program.parent().map(Path::to_path_buf),
        console,
    }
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

#[tauri::command]
pub fn snapshot(core: State<'_, Arc<Core>>) -> Snapshot {
    core.snapshot()
}

#[tauri::command]
pub async fn activate(core: State<'_, Arc<Core>>, node: String) -> Result<(), String> {
    let core = core.inner().clone();
    let result = tauri::async_runtime::spawn_blocking(move || core.activate(&node))
        .await
        .map_err(|error| error.to_string())?;
    result
}

#[tauri::command]
pub async fn stop_profile(core: State<'_, Arc<Core>>) -> Result<(), String> {
    let core = core.inner().clone();
    let result = tauri::async_runtime::spawn_blocking(move || core.stop())
        .await
        .map_err(|error| error.to_string())?;
    result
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
    let result = tauri::async_runtime::spawn_blocking(move || core.run_tests(ids, Some(app)))
        .await
        .map_err(|error| error.to_string())?;
    result
}
