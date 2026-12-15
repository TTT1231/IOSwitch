//! 单档案网络：生成 Mihomo 配置、管理内核和受管应用。

pub mod clash;
mod config;
mod controller;
mod process;
pub mod system;

use std::{
    ffi::{OsStr, OsString},
    fmt, fs,
    io::Read,
    net::{IpAddr, Ipv4Addr, TcpListener},
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex, MutexGuard, PoisonError, Weak},
    thread,
    time::{Duration, Instant},
};

pub use config::render;
use process::Job;
use serde::{Deserialize, Serialize};
use serde_yaml_ng::Value;
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

/// 一个档案绑定一条线路。`chain` 第一项是出口节点，其余是它依赖的中转节点。
#[derive(Clone)]
pub struct Profile {
    pub name: String,
    pub chain: Vec<Value>,
    /// 已记录的出口。首次激活时为空，核对成功后由调用方保存。
    pub exit_ip: Option<Ipv4Addr>,
    pub lan: Vec<LanRule>,
}

/// 允许当前档案访问的局域网 TCP 服务
#[derive(Clone, Serialize, Deserialize)]
pub struct LanRule {
    pub ip: Ipv4Addr,
    pub port: u16,
}

#[derive(Clone)]
pub struct App {
    pub name: String,
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    /// 终端需要自己的控制台窗口
    pub console: bool,
}

#[derive(Clone)]
pub struct Settings {
    pub core: PathBuf,
    /// 存放含密钥的运行配置，停止后清空
    pub runtime_dir: PathBuf,
    /// 内核日志，不含密钥，放在运行目录之外
    pub log_file: PathBuf,
    /// 本机其他代理的端口，禁止回连
    pub known_proxies: Vec<u16>,
    pub exit_url: String,
    /// 额外信任的根证书（DER），只用于测试
    pub exit_ca: Option<Vec<u8>>,
    pub nameservers: Vec<String>,
    pub system_dns: Vec<String>,
    /// 首次尝试使用的控制端口和代理端口
    pub preferred_ports: Option<(u16, u16)>,
    pub make_secret: fn() -> String,
    pub timeout: Duration,
}

impl Settings {
    pub fn new(core: PathBuf, runtime_dir: PathBuf, log_file: PathBuf) -> Self {
        Self {
            core,
            runtime_dir,
            log_file,
            known_proxies: vec![],
            exit_url: "https://api.ipify.org".into(),
            exit_ca: None,
            nameservers: ["1.1.1.1", "8.8.8.8"]
                .map(|ip| format!("https://{ip}/dns-query#profile-proxy"))
                .to_vec(),
            system_dns: vec!["system".into()],
            preferred_ports: None,
            make_secret: random_secret,
            timeout: Duration::from_secs(10),
        }
    }
}

/// 回连拒绝覆盖的端口：配置里的代理端口、系统代理和本机正在运行的代理程序
pub fn known_proxy_ports(config_ports: &[u16]) -> Vec<u16> {
    let mut ports = config_ports.to_vec();
    ports.extend(system::system_proxy_ports());
    ports.extend(system::proxy_process_ports());
    ports.retain(|port| *port != 0);
    ports.sort_unstable();
    ports.dedup();
    ports
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Stopped,
    Starting,
    Running,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Endpoint {
    pub proxy_port: u16,
    pub controller_port: u16,
    pub core_pid: u32,
}

#[derive(Clone, Debug, Serialize)]
pub struct Check {
    pub name: &'static str,
    pub value: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct State {
    pub status: Status,
    pub profile: Option<String>,
    pub endpoint: Option<Endpoint>,
    pub exit_ip: Option<Ipv4Addr>,
    pub checks: Vec<Check>,
    pub apps: Vec<String>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    Config(String),
    Core(String),
    Exit(String),
    /// 旧档案的进程没有清理干净
    Leftover(Vec<u32>),
    App(String),
    /// 测试正在运行，相关操作暂时不能执行
    Busy(String),
    Command(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::Config(m) => write!(f, "配置无效：{m}"),
            Self::Core(m) => write!(f, "内核启动失败：{m}"),
            Self::Exit(m) => write!(f, "出口核对失败：{m}"),
            Self::Leftover(pids) => write!(f, "旧档案的进程没有退出：{pids:?}"),
            Self::App(m) => write!(f, "应用启动失败：{m}"),
            Self::Busy(m) => write!(f, "{m}"),
            Self::Command(m) => write!(f, "{m}"),
        }
    }
}

/// 结束受管应用，返回仍在运行的 PID
pub type Stopper = Box<dyn Fn() -> Vec<u32> + Send + Sync>;

const START_ATTEMPTS: usize = 3;
const WATCH_INTERVAL: Duration = Duration::from_millis(500);
const EXIT_INTERVAL: Duration = Duration::from_secs(60);
/// 会绕过或覆盖档案代理的变量，启动应用时清除
const CONFLICTING_ENV: [&str; 5] = [
    "all_proxy",
    "ftp_proxy",
    "npm_config_proxy",
    "npm_config_https_proxy",
    "npm_config_noproxy",
];

pub struct Manager(Arc<Shared>);

struct Shared {
    settings: Settings,
    stopper: Option<Stopper>,
    /// 激活、停止和故障清理互斥，同一时间只运行一个流程
    flow: Mutex<()>,
    /// 测试运行期间禁止切换档案和启动应用
    testing: Mutex<bool>,
    inner: Mutex<Inner>,
}

struct Inner {
    session: Option<Session>,
    last_ports: Vec<u16>,
    state: State,
}

/// 一次激活的全部资源。丢弃时结束内核和应用，并删除含密钥的配置。
struct Session {
    apps: Job,
    children: Vec<RunningApp>,
    core: Child,
    core_job: Job,
    endpoint: Endpoint,
    secret: String,
    runtime_dir: PathBuf,
}

struct RunningApp {
    name: String,
    child: ManagedChild,
}

enum ManagedChild {
    Standard(Child),
    Console(process::RawChild),
}

impl ManagedChild {
    fn is_running(&mut self) -> bool {
        match self {
            Self::Standard(child) => matches!(child.try_wait(), Ok(None)),
            Self::Console(child) => matches!(child.try_wait(), Ok(None)),
        }
    }
}

impl Session {
    fn healthy(&mut self) -> Result<(), String> {
        if !matches!(self.core.try_wait(), Ok(None)) {
            return Err("内核意外退出".into());
        }
        match owns_ports(self.endpoint) {
            Ok(true) => Ok(()),
            Ok(false) => Err("内核端口的归属发生变化".into()),
            Err(e) => Err(format!("无法核对内核端口：{e}")),
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.apps.stop();
        self.core_job.stop();
        let _ = self.core.wait();
        let _ = fs::remove_dir_all(&self.runtime_dir);
    }
}

impl Manager {
    pub fn new(settings: Settings) -> Self {
        Self::build(settings, None)
    }

    pub fn with_stopper(settings: Settings, stopper: Stopper) -> Self {
        Self::build(settings, Some(stopper))
    }

    fn build(settings: Settings, stopper: Option<Stopper>) -> Self {
        let inner = Inner {
            session: None,
            last_ports: vec![],
            state: State::empty(Status::Stopped),
        };
        Self(Arc::new(Shared {
            settings,
            stopper,
            flow: Mutex::new(()),
            testing: Mutex::new(false),
            inner: Mutex::new(inner),
        }))
    }

    /// 标记测试开始。守卫存活期间不允许切档、停止或启动应用
    pub fn begin_tests(&self) -> Result<TestGuard, Error> {
        let _flow = lock(&self.0.flow);
        let mut testing = lock(&self.0.testing);
        if *testing {
            return Err(Error::Busy("已有测试正在运行".into()));
        }
        *testing = true;
        Ok(TestGuard {
            shared: self.0.clone(),
        })
    }

    pub fn is_testing(&self) -> bool {
        *lock(&self.0.testing)
    }

    /// 停掉当前档案，再启动并核对新档案，全部通过后才启动应用
    pub fn activate(&self, profile: &Profile, apps: &[App]) -> Result<Endpoint, Error> {
        let shared = &self.0;
        let _flow = lock(&shared.flow);
        if *lock(&shared.testing) {
            return Err(Error::Busy("测试正在运行，不能切换档案".into()));
        }
        let result = shared.clean().and_then(|()| {
            let mut state = State::empty(Status::Starting);
            state.profile = Some(profile.name.clone());
            lock(&shared.inner).state = state;
            shared.start(profile)
        });
        let endpoint = match result {
            Ok(endpoint) => endpoint,
            Err(error) => {
                shared.fail(error.to_string());
                return Err(error);
            }
        };
        watch(Arc::downgrade(shared), endpoint);
        for app in apps {
            shared.launch(app)?;
        }
        Ok(endpoint)
    }

    /// 在当前档案中启动一个应用
    pub fn launch(&self, app: &App) -> Result<u32, Error> {
        let _flow = lock(&self.0.flow);
        if *lock(&self.0.testing) {
            return Err(Error::Busy("测试正在运行，不能启动应用".into()));
        }
        self.0.launch(app)
    }

    pub fn stop(&self) -> Result<(), Error> {
        let _flow = lock(&self.0.flow);
        match self.0.clean() {
            Ok(()) => {
                lock(&self.0.inner).state = State::empty(Status::Stopped);
                Ok(())
            }
            Err(error) => {
                self.0.fail(error.to_string());
                Err(error)
            }
        }
    }

    pub fn state(&self) -> State {
        let mut inner = lock(&self.0.inner);
        inner.refresh_apps();
        inner.state.clone()
    }

    /// 在当前档案的环境中运行命令并等待输出。命令在独立作业中运行，
    /// 超时或档案停止时连同派生进程一起结束
    pub fn run_command(
        &self,
        program: &str,
        args: &[String],
        timeout: Duration,
    ) -> Result<CommandOutput, Error> {
        let at = {
            let inner = lock(&self.0.inner);
            if inner.state.status != Status::Running {
                return Err(Error::Command("当前没有激活的档案".into()));
            }
            inner
                .session
                .as_ref()
                .map(|session| session.endpoint)
                .ok_or_else(|| Error::Command("当前没有激活的档案".into()))?
        };
        let mut command = Command::new(program);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        apply_proxy_env(&mut command, at);
        let job = Job::new().map_err(core_error)?;
        let mut child = job
            .spawn(&mut command, CREATE_NO_WINDOW)
            .map_err(|e| Error::Command(format!("无法启动 {program}：{e}")))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| Error::Command("无法读取命令输出".into()))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| Error::Command("无法读取命令输出".into()))?;
        let out_thread = read_pipe(stdout);
        let err_thread = read_pipe(stderr);
        let end = Instant::now() + timeout;
        let outcome = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Ok(status),
                Ok(None) => {}
                Err(error) => break Err(Error::Command(format!("等待命令失败：{error}"))),
            }
            if Instant::now() >= end {
                break Err(Error::Command(format!(
                    "命令超过 {} 秒未结束",
                    timeout.as_secs()
                )));
            }
            if self.state().status != Status::Running {
                break Err(Error::Command("档案已停止，命令已结束".into()));
            }
            thread::sleep(Duration::from_millis(50));
        };
        if outcome.is_err() {
            job.stop();
            let _ = child.wait();
        }
        let stdout = out_thread.join().unwrap_or_default();
        let stderr = err_thread.join().unwrap_or_default();
        let status = match outcome {
            Ok(status) => status,
            Err(error) => return Err(error),
        };
        Ok(CommandOutput {
            code: status.code(),
            stdout: String::from_utf8_lossy(&stdout).into_owned(),
            stderr: String::from_utf8_lossy(&stderr).into_owned(),
        })
    }

    pub fn log_offset(&self) -> u64 {
        fs::metadata(&self.0.settings.log_file)
            .map(|meta| meta.len())
            .unwrap_or(0)
    }

    pub fn log_since(&self, offset: u64) -> String {
        let bytes = fs::read(&self.0.settings.log_file).unwrap_or_default();
        let start = (offset as usize).min(bytes.len());
        String::from_utf8_lossy(&bytes[start..]).into_owned()
    }

    /// 读取指定偏移之后，包含目标的最后一条内核日志
    pub fn route_since(&self, offset: u64, target: &str) -> Option<String> {
        self.log_since(offset)
            .lines()
            .filter(|line| line.contains(target))
            .last()
            .map(str::to_owned)
    }
}

fn read_pipe<R: Read + Send + 'static>(mut pipe: R) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut bytes = vec![];
        let _ = pipe.read_to_end(&mut bytes);
        bytes
    })
}

/// 测试运行守卫，丢弃时解除限制
pub struct TestGuard {
    shared: Arc<Shared>,
}

impl Drop for TestGuard {
    fn drop(&mut self) {
        *lock(&self.shared.testing) = false;
    }
}

pub struct CommandOutput {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl State {
    fn empty(status: Status) -> Self {
        Self {
            status,
            profile: None,
            endpoint: None,
            exit_ip: None,
            checks: vec![],
            apps: vec![],
            error: None,
        }
    }
}

impl Inner {
    /// 移除已经退出的应用，保证界面拿到的是当前仍在运行的列表
    fn refresh_apps(&mut self) {
        let mut running = vec![];
        if let Some(session) = &mut self.session {
            session.children.retain_mut(|app| app.child.is_running());
            running = session
                .children
                .iter()
                .map(|app| app.name.clone())
                .collect();
        }
        self.state.apps = running;
    }
}

impl Shared {
    /// 清理当前会话。应用没有全部退出时仍会停掉内核，让残留进程断网。
    fn clean(&self) -> Result<(), Error> {
        let Some(session) = lock(&self.inner).session.take() else {
            return Ok(());
        };
        // 先关掉连接，再依次停应用和内核
        let _ = controller::request(
            session.endpoint,
            Some(&session.secret),
            "DELETE",
            "/connections",
        );
        let left = match &self.stopper {
            Some(stop) => stop(),
            None => session.apps.stop(),
        };
        let core_pid = session.endpoint.core_pid;
        drop(session);
        if !left.is_empty() {
            return Err(Error::Leftover(left));
        }
        match process::listeners() {
            Ok(all) if all.iter().any(|x| x.pid == core_pid) => {
                Err(Error::Leftover(vec![core_pid]))
            }
            Ok(_) => Ok(()),
            Err(e) => Err(Error::Core(format!("无法确认旧端口已关闭：{e}"))),
        }
    }

    fn fail(&self, message: String) {
        let mut inner = lock(&self.inner);
        let profile = inner.state.profile.take();
        inner.state = State {
            profile,
            error: Some(message),
            ..State::empty(Status::Failed)
        };
    }

    fn start(&self, profile: &Profile) -> Result<Endpoint, Error> {
        let mut session = self.start_core(profile)?;
        let mut checks = verify_core(&session)?;
        let exit = probe_exit(&self.settings, session.endpoint.proxy_port)?;
        if let Some(expected) = profile.exit_ip.filter(|expected| *expected != exit) {
            return Err(Error::Exit(format!("期望 {expected}，实际 {exit}")));
        }
        session.healthy().map_err(Error::Core)?;
        checks.push(Check {
            name: "出口 IP",
            value: exit.to_string(),
        });

        let endpoint = session.endpoint;
        let mut inner = lock(&self.inner);
        inner.session = Some(session);
        inner.state.status = Status::Running;
        inner.state.endpoint = Some(endpoint);
        inner.state.exit_ip = Some(exit);
        inner.state.checks = checks;
        Ok(endpoint)
    }

    fn start_core(&self, profile: &Profile) -> Result<Session, Error> {
        let mut last = String::new();
        for attempt in 0..START_ATTEMPTS {
            let (controller_port, proxy_port) = match self.settings.preferred_ports {
                Some(ports) if attempt == 0 => ports,
                _ => self.free_ports()?,
            };
            let secret = (self.settings.make_secret)();
            let text = render(
                &self.settings,
                profile,
                controller_port,
                proxy_port,
                &secret,
            )?;
            lock(&self.inner).last_ports = vec![controller_port, proxy_port];
            match self.spawn_core(&text, controller_port, proxy_port, secret) {
                Ok(session) => return Ok(session),
                Err(Error::Core(message)) => last = message,
                Err(error) => return Err(error),
            }
        }
        Err(Error::Core(last))
    }

    /// 取两个空闲端口，避开已知代理和上一轮用过的端口
    fn free_ports(&self) -> Result<(u16, u16), Error> {
        let mut avoid = self.settings.known_proxies.clone();
        avoid.extend(&lock(&self.inner).last_ports);
        // 先全部占住再一起释放，保证两个端口不同
        let mut held = vec![];
        let mut ports = vec![];
        while ports.len() < 2 {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(core_error)?;
            let port = listener.local_addr().map_err(core_error)?.port();
            held.push(listener);
            if !avoid.contains(&port) {
                ports.push(port);
            }
        }
        Ok((ports[0], ports[1]))
    }

    fn spawn_core(
        &self,
        text: &str,
        controller_port: u16,
        proxy_port: u16,
        secret: String,
    ) -> Result<Session, Error> {
        let mut session = self
            .run_core(text, controller_port, proxy_port, secret)
            .inspect_err(|_| {
                let _ = fs::remove_dir_all(&self.settings.runtime_dir);
            })?;
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            if !matches!(session.core.try_wait(), Ok(None)) {
                return Err(Error::Core("内核启动后立即退出".into()));
            }
            if owns_ports(session.endpoint).map_err(core_error)? {
                return Ok(session);
            }
            let all = process::listeners().map_err(core_error)?;
            let core_pid = session.endpoint.core_pid;
            let taken = all
                .iter()
                .find(|x| [controller_port, proxy_port].contains(&x.port) && x.pid != core_pid);
            if let Some(taken) = taken {
                return Err(Error::Core(format!("端口 {} 已被其他程序占用", taken.port)));
            }
            if Instant::now() > end {
                return Err(Error::Core("内核没有按时监听端口".into()));
            }
            thread::sleep(Duration::from_millis(50));
        }
    }

    /// 写入配置，通过内核自带的检查后启动
    fn run_core(
        &self,
        text: &str,
        controller_port: u16,
        proxy_port: u16,
        secret: String,
    ) -> Result<Session, Error> {
        let dir = &self.settings.runtime_dir;
        protect(dir)?;
        let file = dir.join("config.yaml");
        fs::write(&file, text).map_err(core_error)?;

        let mut check = self.core_command();
        check
            .arg("-t")
            .arg("-d")
            .arg(dir)
            .arg("-f")
            .arg(&file)
            .creation_flags(CREATE_NO_WINDOW);
        let check = check.output().map_err(core_error)?;
        if !check.status.success() {
            // 内核的错误可能引用节点内容，不转给界面
            return Err(Error::Config("内核不接受这个档案的节点配置".into()));
        }

        let log = fs::File::create(&self.settings.log_file).map_err(core_error)?;
        let mut command = self.core_command();
        command.arg("-d").arg(dir).arg("-f").arg(&file);
        command
            .stdin(Stdio::null())
            .stderr(log.try_clone().map_err(core_error)?)
            .stdout(log);
        let apps = Job::new().map_err(core_error)?;
        let core_job = Job::new().map_err(core_error)?;
        let core = core_job
            .spawn(&mut command, CREATE_NO_WINDOW)
            .map_err(core_error)?;
        let endpoint = Endpoint {
            proxy_port,
            controller_port,
            core_pid: core.id(),
        };
        Ok(Session {
            apps,
            children: vec![],
            core,
            core_job,
            endpoint,
            secret,
            runtime_dir: dir.clone(),
        })
    }

    fn core_command(&self) -> Command {
        let mut command = Command::new(&self.settings.core);
        // 这些变量会覆盖配置文件中的管理接口设置
        for (key, _) in
            std::env::vars_os().filter(|(key, _)| key.to_string_lossy().starts_with("CLASH_"))
        {
            command.env_remove(key);
        }
        command
    }

    fn launch(&self, app: &App) -> Result<u32, Error> {
        let mut inner = lock(&self.inner);
        let Some(session) = inner.session.as_mut() else {
            return Err(Error::App("当前没有激活的档案".into()));
        };
        let (pid, child) = if app.console {
            let env = profile_env(session.endpoint);
            let child = session
                .apps
                .spawn_console(&app.program, &app.args, &env, app.cwd.as_deref())
                .map_err(|e| Error::App(format!("{}：{e}", app.name)))?;
            (child.id(), ManagedChild::Console(child))
        } else {
            let mut command = Command::new(&app.program);
            command.args(&app.args);
            if let Some(cwd) = &app.cwd {
                command.current_dir(cwd);
            }
            apply_proxy_env(&mut command, session.endpoint);
            command
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            let child = session
                .apps
                .spawn(&mut command, CREATE_NO_WINDOW)
                .map_err(|e| Error::App(format!("{}：{e}", app.name)))?;
            (child.id(), ManagedChild::Standard(child))
        };
        session.children.push(RunningApp {
            name: app.name.clone(),
            child,
        });
        inner.refresh_apps();
        Ok(pid)
    }
}

fn apply_proxy_env(command: &mut Command, at: Endpoint) {
    let proxy = format!("http://127.0.0.1:{}", at.proxy_port);
    for key in CONFLICTING_ENV {
        command.env_remove(key);
    }
    command
        .env("http_proxy", &proxy)
        .env("https_proxy", &proxy)
        .env("no_proxy", "localhost,127.0.0.1");
}

fn profile_env(at: Endpoint) -> Vec<(OsString, OsString)> {
    let proxy = format!("http://127.0.0.1:{}", at.proxy_port);
    let mut env: Vec<(OsString, OsString)> = std::env::vars_os()
        .filter(|(key, _)| !proxy_env_overridden(key))
        .collect();
    env.push(("http_proxy".into(), proxy.clone().into()));
    env.push(("https_proxy".into(), proxy.into()));
    env.push(("no_proxy".into(), "localhost,127.0.0.1".into()));
    env
}

fn proxy_env_overridden(key: &OsStr) -> bool {
    let key = key.to_string_lossy();
    ["http_proxy", "https_proxy", "no_proxy"]
        .iter()
        .chain(CONFLICTING_ENV.iter())
        .any(|name| key.eq_ignore_ascii_case(name))
}

/// 持续检查内核，异常时停掉受管应用
fn watch(shared: Weak<Shared>, endpoint: Endpoint) {
    thread::spawn(move || {
        let mut next_exit = Instant::now() + EXIT_INTERVAL;
        loop {
            thread::sleep(WATCH_INTERVAL);
            let Some(shared) = shared.upgrade() else {
                return;
            };
            let mut changed = None;
            if Instant::now() > next_exit {
                let known = lock(&shared.inner).state.exit_ip;
                // 暂时连不上不算出口变化：请求只会失败，不会改走其他线路
                if let (Some(known), Ok(exit)) =
                    (known, probe_exit(&shared.settings, endpoint.proxy_port))
                    && known != exit
                {
                    changed = Some(format!("出口从 {known} 变成 {exit}"));
                }
                next_exit = Instant::now() + EXIT_INTERVAL;
            }
            let _flow = lock(&shared.flow);
            let problem = match &mut lock(&shared.inner).session {
                Some(session) if session.endpoint == endpoint => {
                    session.healthy().err().or(changed)
                }
                _ => return,
            };
            if let Some(problem) = problem {
                shared.fail(match shared.clean() {
                    Ok(()) => format!("{problem}，已停止受管应用"),
                    Err(error) => format!("{problem}，{error}"),
                });
                return;
            }
        }
    });
}

/// 内核只监听预期的两个回环端口
fn owns_ports(at: Endpoint) -> std::io::Result<bool> {
    let mut owned: Vec<_> = process::listeners()?
        .into_iter()
        .filter(|x| x.pid == at.core_pid)
        .collect();
    owned.sort_by_key(|x| x.port);
    let mut expected = [at.proxy_port, at.controller_port];
    expected.sort_unstable();
    Ok(owned.iter().map(|x| x.port).eq(expected)
        && owned.iter().all(|x| x.ip == Ipv4Addr::LOCALHOST))
}

fn verify_core(session: &Session) -> Result<Vec<Check>, Error> {
    let get = |secret: Option<&str>, path: &str| {
        controller::request(session.endpoint, secret, "GET", path)
    };
    let secret = Some(session.secret.as_str());
    if get(None, "/version")?.code != 401 {
        return Err(Error::Core("管理接口没有校验密钥".into()));
    }
    let version = get(secret, "/version")?;
    let Some(version) = version.body["version"]
        .as_str()
        .filter(|_| version.code == 200)
    else {
        return Err(Error::Core("无法读取内核版本".into()));
    };
    let config = get(secret, "/configs")?.body;
    let expected = config["mode"] == "rule"
        && config["ipv6"] == false
        && config["allow-lan"] == false
        && config["tun"]["enable"] == false;
    if !expected {
        return Err(Error::Core("运行中的配置与档案不一致".into()));
    }
    let node = get(secret, "/proxies/profile-proxy")?.body;
    let Some(kind) = node["type"]
        .as_str()
        .filter(|kind| !kind.starts_with("Reject"))
    else {
        return Err(Error::Core("没有找到档案绑定的节点".into()));
    };
    Ok(vec![
        Check {
            name: "内核版本",
            value: version.into(),
        },
        Check {
            name: "运行配置",
            value: "已关闭 TUN、IPv6 和局域网访问".into(),
        },
        Check {
            name: "绑定线路",
            value: kind.into(),
        },
    ])
}

/// 经 Listener 访问 HTTPS 服务，返回对方看到的 IPv4 地址
fn probe_exit(settings: &Settings, proxy_port: u16) -> Result<Ipv4Addr, Error> {
    use ureq::tls::{Certificate, RootCerts, TlsConfig};

    let fail = |e: ureq::Error| Error::Exit(format!("无法通过档案线路访问检测服务：{e}"));
    let roots = match &settings.exit_ca {
        Some(der) => RootCerts::new_with_certs(&[Certificate::from_der(der).to_owned()]),
        None => RootCerts::WebPki,
    };
    let agent = ureq::Agent::config_builder()
        .proxy(Some(
            ureq::Proxy::new(&format!("http://127.0.0.1:{proxy_port}")).map_err(fail)?,
        ))
        .timeout_global(Some(settings.timeout))
        .max_redirects(0)
        .tls_config(TlsConfig::builder().root_certs(roots).build())
        .build()
        .new_agent();
    let request = || {
        agent
            .get(&settings.exit_url)
            .call()?
            .body_mut()
            .read_to_string()
    };
    let text = request().or_else(|_| request()).map_err(fail)?;
    match text.trim().parse() {
        Ok(IpAddr::V4(ip)) => Ok(ip),
        Ok(IpAddr::V6(ip)) => Err(Error::Exit(format!("出口不是 IPv4 地址：{ip}"))),
        Err(_) => Err(Error::Exit("检测服务没有返回 IP 地址".into())),
    }
}

/// 运行目录只允许当前用户访问，里面的配置含有密钥和节点凭据
fn protect(dir: &Path) -> Result<(), Error> {
    let _ = fs::remove_dir_all(dir);
    fs::create_dir_all(dir).map_err(core_error)?;
    let user = format!("{}\\{}", env("USERDOMAIN")?, env("USERNAME")?);
    let output = Command::new("icacls")
        .arg(dir)
        .args(["/inheritance:r", "/grant:r", &format!("{user}:(OI)(CI)F")])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(core_error)?;
    if output.status.success() {
        Ok(())
    } else {
        Err(Error::Config("无法限制运行目录的访问权限".into()))
    }
}

fn env(key: &str) -> Result<String, Error> {
    std::env::var(key).map_err(|_| Error::Config(format!("缺少环境变量 {key}")))
}

fn random_secret() -> String {
    let mut bytes = [0; 32];
    // 随机源不可用时返回空串，生成配置会因此中止
    match getrandom::fill(&mut bytes) {
        Ok(()) => bytes.iter().map(|byte| format!("{byte:02x}")).collect(),
        Err(_) => String::new(),
    }
}

fn core_error(error: std::io::Error) -> Error {
    Error::Core(error.to_string())
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
