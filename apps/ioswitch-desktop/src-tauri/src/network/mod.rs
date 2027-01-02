//! 单档案网络：生成 Mihomo 配置、管理内核和受管应用。

pub(crate) mod adapters;
mod alert;
mod antigravity;
pub(crate) mod blocked;
mod browser;
mod chooser;
pub mod clash;
mod claude;
mod codex;
mod config;
mod controller;
mod desktop;
pub mod download;
mod hosts;
mod instance;
pub mod ipcheck;
pub(crate) mod journal;
pub(crate) mod language;
pub mod latency;
mod leak;
mod lifecycle;
pub mod observe;
mod policy;
mod process;
pub(crate) mod reason;
mod refused;
pub mod rules;
pub(crate) mod store;
pub mod subscription;
pub mod system;
mod terminal;
mod trackers;
mod window;
pub(crate) mod zone;

use std::{
    ffi::OsString,
    fmt, fs,
    io::{BufRead, BufReader, Read, Seek, SeekFrom, Write},
    net::{IpAddr, Ipv4Addr, TcpListener, TcpStream},
    os::windows::{io::AsHandle, process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

pub use alert::{Alarm, Alert, Cause};
pub use browser::{Launch as BrowserLaunch, WebState};
pub(crate) use chooser::Choosers;
use clash::Download;
pub(crate) use config::WEB_HOST;
pub use config::render;
pub(crate) use desktop::scheme;
pub use desktop::{DesktopState, Guard, Launch as DesktopLaunch, Options as DesktopOptions};
use ioswitch_log::{Level, Log, Operation, Outcome};
use ioswitch_terminal::fence::{Fence, Problem, Watch, claude_blocked, request_trust};
use ioswitch_terminal::lan::{Net, is_lan};
use ioswitch_terminal::process::Refused;
pub use ioswitch_terminal::protocol::Shell;
use ioswitch_terminal::zone::Keeper;
use journal::{Fault, Route, Steps, event};
use lifecycle::Tag;
use process::{Apps, Job};
pub use process::{Connection, UdpEndpoint, connections, listeners, stop_starting, udp_endpoints};
use rules::Verdict;
use serde::Serialize;
use serde_yaml_ng::Value;
pub use subscription::{Failure, SubscriptionStatus};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

use crate::accounts::Platform;

/// 一个档案绑定一条线路。`chain` 第一项是出口节点，其余是它依赖的中转节点。
#[derive(Clone)]
pub struct Profile {
    /// 档案的固定编号，也是它在运行目录下的文件夹名
    pub id: String,
    pub name: String,
    pub chain: Vec<clash::Hop>,
    /// 已记录的出口。首次激活时为空，核对成功后由调用方保存。
    pub exit_ip: Option<Ipv4Addr>,
    /// 节点来自哪个代理。只用来写日志
    pub proxy: Option<String>,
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

/// 显示终端的程序，例如 Windows Terminal。`args` 里的 [`Host::COMMAND`]
/// 换成要运行的终端命令，没写就加在最后
#[derive(Clone, Debug)]
pub struct Host {
    pub program: PathBuf,
    pub args: Vec<String>,
}

impl Host {
    pub const COMMAND: &str = "{command}";

    fn args(&self, command: Vec<OsString>) -> Vec<OsString> {
        let mut command = Some(command);
        let mut args = vec![];
        for arg in &self.args {
            match command.take_if(|_| arg == Self::COMMAND) {
                Some(command) => args.extend(command),
                None => args.push(arg.into()),
            }
        }
        args.extend(command.into_iter().flatten());
        args
    }

    /// 参数里固定的窗口标题
    fn title(&self) -> Option<&str> {
        let at = self.args.iter().position(|arg| arg == "--title")?;
        self.args.get(at + 1).map(String::as_str)
    }
}

#[derive(Clone)]
pub struct Settings {
    pub core: PathBuf,
    /// 各档案的内核文件，含密钥和节点凭据，只允许当前用户访问。停止后保留
    pub runtime_dir: PathBuf,
    /// 只在运行中用到的临时文件，只允许当前用户访问，启动时整个清空
    pub temp_dir: PathBuf,
    pub log: Log,
    /// 测试和验收用：内核的输出写到哪。里面有访问过的网站，正式使用时为空
    pub core_output: Option<PathBuf>,
    /// 本机其他代理的端口，禁止回连
    pub known_proxies: Vec<u16>,
    pub exit_url: String,
    /// 额外信任的根证书（DER），只用于测试
    pub exit_ca: Option<Vec<u8>>,
    /// 隐藏终端窗口，只用于测试
    pub hide_console: bool,
    pub nameservers: Vec<String>,
    pub system_dns: Vec<String>,
    /// 首次尝试使用的控制端口和代理端口
    pub preferred_ports: Option<(u16, u16)>,
    pub make_secret: fn() -> String,
    pub timeout: Duration,
    /// 运行期核对出口的间隔
    pub exit_interval: Duration,
    /// 上次没查到出口时隔多久再查，不会比上面的间隔长
    pub exit_retry: Duration,
    /// 内核输出的级别。默认 info，排查内部解析线路时用 debug
    pub log_level: String,
    /// ioswitch 下载订阅的总超时
    pub download_timeout: Duration,
    /// 定时更新订阅时一分钟有多长，测试会改短
    pub minute: Duration,
    /// 测延迟访问的地址和每次测试的上限
    pub latency_url: String,
    pub latency_timeout: Duration,
    /// 激活后检查出口和 DNS 地区访问的地址。为空时不检查
    pub ip_check: Option<ipcheck::Plan>,
    /// 这么久没查过就在后台重查。平时订阅每天更新成功时会跟着查，这里兜底
    pub check_age: Duration,
    /// 后台重查时有没查到的，隔多久再查
    pub check_retry: Duration,
    /// 打开网页版和受管终端前看节点符不符合条件。真实验收没有 ipapi.is 密钥，只在那里关掉
    pub node_rules: bool,
    /// 同版的 ioswitch.exe：受管终端的窗口助手和启动脚本里的检查程序
    pub cli: Option<PathBuf>,
    /// 后来才装的命令，包装程序放哪。见 `ioswitch_terminal::commands`
    pub later: Option<PathBuf>,
    /// 测试用：替换断网保护的核对
    pub fence: Option<Fence>,
    /// 「Claude防护」开着没有。用户关掉的是假，没有了是空
    pub claude_guard: Arc<dyn Fn() -> Option<bool> + Send + Sync>,
    /// 别的软件给 Claude 桌面应用设的策略里有哪些项
    pub claude_policy: Arc<dyn Fn() -> std::io::Result<Vec<String>> + Send + Sync>,
    /// 账号网页版的浏览器
    pub browser: crate::browser::Options,
    /// ChatGPT 桌面应用
    pub desktop: DesktopOptions,
    /// Antigravity 桌面应用
    pub antigravity: DesktopOptions,
    /// Claude 桌面应用
    pub claude: DesktopOptions,
    /// 账号数据默认放哪。为空时放在 IOSwitch 自己的数据目录里，测试用
    pub accounts_dir: Option<PathBuf>,
    /// 测试用：代替 `codex` 的程序和参数。为空时用电脑上装的
    pub codex: Option<(PathBuf, Vec<OsString>)>,
    /// 测试用：查额度时代替 Claude Code 的程序和参数。为空时用电脑上装的
    pub claude_code: Option<(PathBuf, Vec<OsString>)>,
    /// 测试用：替换 Claude OAuth 接口地址（默认 `https://api.anthropic.com`）
    pub claude_api_base: Option<String>,
    /// 测试用：替换 Claude 网页/桌面端接口地址（默认 `https://claude.ai`）
    pub claude_web_base: Option<String>,
    /// 测试用：代替 Antigravity 后台程序的程序和参数。为空时用电脑上装的
    pub antigravity_service: Option<(PathBuf, Vec<OsString>)>,
    /// 测试用：代替 `agy` 的程序和参数。为空时用电脑上装的
    pub agy: Option<(PathBuf, Vec<OsString>)>,
    /// 改 Windows 的时区。为空时不改，测试不能动电脑的时区
    pub zone: Option<Arc<Keeper>>,
    /// 改 Windows 的语言。为空时不改，同上
    pub language: Option<Arc<ioswitch_terminal::language::Keeper>>,
    /// 改断网保护里信任的设备，会请管理员确认
    pub lan_rule: LanRule,
    /// 这台电脑自己的地址，用它连自己不算局域网
    pub own_ips: Arc<dyn Fn() -> Vec<Ipv4Addr> + Send + Sync>,
}

pub type LanRule = Arc<dyn Fn(&Path, Net, bool) -> Result<(), Refused> + Send + Sync>;
/// 要连的设备还没信任
pub type LanAsker = Arc<dyn Fn(Ipv4Addr) + Send + Sync>;

impl Settings {
    /// `core_output` 只有测试和验收才给
    pub fn new(
        core: PathBuf,
        runtime_dir: PathBuf,
        core_output: impl Into<Option<PathBuf>>,
    ) -> Self {
        Self {
            core,
            temp_dir: runtime_dir.with_file_name("temp"),
            runtime_dir,
            log: Log::off(),
            core_output: core_output.into(),
            known_proxies: vec![],
            exit_url: "https://api.ipify.org".into(),
            exit_ca: None,
            hide_console: false,
            nameservers: ["1.1.1.1", "8.8.8.8"]
                .map(|ip| format!("https://{ip}/dns-query#profile-proxy"))
                .to_vec(),
            system_dns: vec!["system".into()],
            preferred_ports: None,
            make_secret: random_secret,
            timeout: Duration::from_secs(10),
            exit_interval: Duration::from_secs(5 * 60),
            exit_retry: Duration::from_secs(60),
            log_level: "info".into(),
            download_timeout: Duration::from_secs(60),
            minute: Duration::from_secs(60),
            latency_url: "http://cp.cloudflare.com/generate_204".into(),
            latency_timeout: Duration::from_secs(5),
            ip_check: Some(ipcheck::Plan::default()),
            check_age: Duration::from_secs(72 * 60 * 60),
            check_retry: Duration::from_secs(60 * 60),
            node_rules: true,
            cli: None,
            later: None,
            fence: None,
            claude_guard: Arc::new(claude_blocked),
            claude_policy: Arc::new(policy::claude),
            browser: crate::browser::Options::default(),
            desktop: DesktopOptions::default(),
            antigravity: DesktopOptions::default(),
            claude: DesktopOptions::default(),
            accounts_dir: None,
            codex: None,
            claude_code: None,
            claude_api_base: None,
            claude_web_base: None,
            antigravity_service: None,
            agy: None,
            zone: None,
            language: None,
            lan_rule: Arc::new(request_trust),
            own_ips: Arc::new(|| adapters::all().iter().map(|own| own.ip).collect()),
        }
    }
}

impl Settings {
    fn claude_guarded(&self) -> bool {
        (self.claude_guard)() == Some(true)
    }

    /// 这个平台的桌面应用
    pub fn desktop_of(&self, platform: Platform) -> &DesktopOptions {
        match platform {
            Platform::Gpt => &self.desktop,
            Platform::Claude => &self.claude,
            Platform::Gemini => &self.antigravity,
        }
    }
}

/// 禁止回连的端口：配置里的代理端口、系统代理和本机其他代理程序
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

/// 测试用：替换管理接口的健康检查
pub type ControllerProbe = Arc<dyn Fn(Endpoint, &str) -> Result<(), String> + Send + Sync>;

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
    /// 激活时核对过的内核版本、节点类型和订阅。界面显示的是 `ip_check`，这些只留在后端
    #[serde(skip)]
    pub checks: Vec<Check>,
    /// 激活后在后台检查出口和 DNS 地区，没开检查时为空
    pub ip_check: Option<ipcheck::IpCheck>,
    pub apps: Vec<String>,
    /// 正在核对或已经打开的账号网页版
    pub web: Vec<WebState>,
    /// 打开的和正在打开的桌面应用
    pub desktop: Vec<DesktopState>,
    /// 当前线路依赖的订阅。没有自动更新时为空
    pub subscriptions: Vec<SubscriptionStatus>,
    /// 线路连续连不上时查出的原因。恢复后为空
    pub stalled: Option<Stall>,
    pub error: Option<String>,
}

/// 线路连续连不上，分段测出来是哪一段的问题
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Stall {
    /// 机场节点（线路最后一跳）连不上
    Node,
    /// 机场节点能连上，出口节点连不上
    Exit,
}

/// 立即下载档案线路用到的、由 ioswitch 更新的订阅，返回是否下载成功。参数是档案编号
pub type Updater = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// 接住受管终端里打开的外部网页
pub type Linker = Arc<dyn Fn(&str) + Send + Sync>;

pub(crate) use claude::DirectError;

/// 查到的账号和额度
pub(crate) enum Answers {
    Codex(codex::Answer),
    Gemini(antigravity::Answer),
    Claude(claude::Answer),
    ClaudeDirect(claude::DirectAnswer),
}

/// 终端打开时给命令行工具设的数据目录
#[derive(Clone)]
pub struct Homes {
    pub codex: PathBuf,
    pub claude: PathBuf,
}

/// 参数是档案编号
pub type FindHomes = Arc<dyn Fn(&str) -> Option<Homes> + Send + Sync>;

/// 账号的网页版里点了「打开 Antigravity」或「打开 Claude」。参数是账号编号、应用的平台和链接
pub type AppLinker = Arc<dyn Fn(&str, Platform, &str) + Send + Sync>;

/// 正在使用的出口，供调用方保存
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Exit {
    /// 档案编号
    pub profile: String,
    pub ip: Ipv4Addr,
    /// 得到这个 IP 时出口节点的参数指纹
    pub print: String,
}

/// 订阅更新对运行中线路的影响
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Applied {
    /// 当前没有运行这个档案，或线路里没有由 ioswitch 更新的节点
    Idle,
    Updated,
    /// 节点已不在订阅里，内核会拒绝请求
    Missing,
    /// 中转的层数或来源变了，保持原线路，下次激活生效
    Deferred,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    Config(String),
    Core(String),
    Exit(String),
    /// 旧档案的进程没有清理干净
    Leftover(Vec<u32>),
    App(String),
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
            Self::Command(m) => write!(f, "{m}"),
        }
    }
}

/// 结束受管应用，返回仍在运行的 PID
pub type Stopper = Box<dyn Fn() -> Vec<u32> + Send + Sync>;

const START_ATTEMPTS: usize = 3;
/// 内核从监听端口到开始转发最多等多久。和单次请求的时限分开，测试会把那个改短
const FORWARD_WAIT: Duration = Duration::from_secs(10);
/// 订阅下载请求的最长等待
const DOWNLOAD_WAIT: Duration = Duration::from_secs(30);
const WATCH_INTERVAL: Duration = Duration::from_millis(500);
/// 隔多久看一次有没有程序绕过档案连上外网
const LEAK_INTERVAL: Duration = Duration::from_secs(5);
/// 管理接口连续失败这么多次才算失联，短暂卡顿不结束用户的应用
const CONTROLLER_FAILURES: u32 = 3;
/// 运行期查出口连续失败这么多次才算线路连不上
const STALL_FAILURES: u32 = 2;
const EXIT_CHECK: &str = "出口 IP";
/// 打开前核对出口，单次请求最多等这么久，失败还会重试一次。实测一般 0.8 秒，最慢 1.2 秒
const OPEN_TIMEOUT: Duration = Duration::from_secs(5);
/// 打开时激活后的检查还没查完，最多等这么久
const RULES_WAIT: Duration = Duration::from_secs(60);

pub struct Manager(Arc<Shared>);

struct Shared {
    settings: Settings,
    stopper: Option<Stopper>,
    controller_probe: Option<ControllerProbe>,
    /// 禁止回连的端口，换配置来源后由调用方更新
    known_proxies: Mutex<Vec<u16>>,
    /// 用户填的 ipapi.is 密钥。每次检查开始时读取
    ipapi_key: Mutex<Option<String>>,
    /// 网页版拒绝跟踪域名。切换和启动时写规则都先锁它再锁 `inner`
    block_trackers: Mutex<bool>,
    /// 局域网里信任的设备。加锁的顺序同上
    trusted: Mutex<Vec<Net>>,
    lan_asker: Arc<Mutex<Option<LanAsker>>>,
    checkups: Arc<Mutex<journal::Checkups>>,
    leaks: Mutex<leak::Leaks>,
    /// 激活、停止和故障清理互斥，同一时间只运行一个流程
    flow: Mutex<()>,
    inner: Mutex<Inner>,
    /// 软件正在退出，不再启动内核和应用。拿着 `inner` 的锁改
    quitting: AtomicBool,
    /// 线路连不上时提前更新订阅。没有设置时只提示
    updater: Mutex<Option<Updater>>,
    linker: Mutex<Option<Linker>>,
    homes: Mutex<Option<FindHomes>>,
    app_linker: Mutex<Option<AppLinker>>,
    alarm: Mutex<Option<Alarm>>,
    /// 应用都关掉以后、停内核之前再做的事
    after: Mutex<Option<Box<dyn Fn() + Send>>>,
    /// 给 Chrome 写了 WebRTC 策略，还没告诉用户
    chrome_policy: AtomicBool,
    /// 要先锁它再锁 `inner`
    zone: Mutex<zone::Zone>,
    /// 同上
    language: Mutex<language::Language>,
    /// 终端的语言跟随出口
    language_shells: AtomicBool,
    /// 哪个档案因为故障停着，再激活成功时写明恢复了
    fault: Mutex<Option<(String, Fault)>>,
}

struct Inner {
    log: Log,
    session: Option<Session>,
    last_ports: Vec<u16>,
    state: State,
    /// 第几次出口检查。重新检查或换了会话后，旧的检查结果不再写入
    check_run: u64,
    /// 什么时候在后台重查。正在查时为空
    check_due: Option<Instant>,
    /// 单独补查的 ipapi.is 结果，整轮检查之后再写回时用它覆盖
    security: Option<ipcheck::SecurityPart>,
    /// 单独补查的次数。密钥再次更换后旧结果丢弃
    security_run: u64,
    /// 线路每恢复一次加一，用来丢弃过期的提前更新结果
    outage: u64,
    probe: Probe,
    /// 最近一次检查时节点不适合的平台，同一个问题只说一次
    unfit: Vec<Platform>,
}

impl Inner {
    /// 还是这个会话的第 `run` 次检查
    fn checking(&self, endpoint: Endpoint, run: u64) -> bool {
        let session = self.session.as_ref();
        self.check_run == run && session.is_some_and(|session| session.endpoint == endpoint)
    }

    /// 订阅更新成功，跟着重查一次节点。正在查的不用再查
    fn check_soon(&mut self) {
        if self.check_due.is_some() {
            self.check_due = Some(Instant::now());
        }
    }
}

/// 打开终端或网页版时请运行监视立即重查一次出口。`done` 追上 `asked` 就是查完了
#[derive(Clone, Copy, Default)]
struct Probe {
    asked: u64,
    done: u64,
    /// 最近一次查到了出口
    ok: bool,
}

/// 一次激活的全部资源。丢弃时结束内核和应用，磁盘上的配置留给下次启动。
struct Session {
    /// 本次运行的编号，每次启动都换新，用来识别过期请求
    run_id: String,
    apps: Apps,
    /// 打开过受管终端或网页版，要一直看着断网保护
    fenced: bool,
    children: Vec<RunningApp>,
    core: Child,
    core_job: Job,
    log_thread: Option<thread::JoinHandle<()>>,
    endpoint: Endpoint,
    secret: String,
    /// 当前档案的文件夹
    dir: PathBuf,
    subscriptions: Vec<subscription::Tracked>,
    recorder: subscription::Recorder,
    profile: String,
    route: Route,
    /// 内核正在使用的线路
    chain: Vec<clash::Hop>,
    /// 核对出口 IP 时的节点参数指纹
    exit_print: String,
}

/// 登记的受管实例：直接启动的应用、受管终端或账号网页版，各有自己的作业
struct RunningApp {
    id: u64,
    tag: Tag,
    name: String,
    kind: Kind,
    stage: Stage,
    /// 根进程。受管终端是窗口助手，报到前为空
    child: Option<ManagedChild>,
    job: Arc<process::Job>,
    /// 接管窗口里点击的链接，受管终端才有
    window: Option<window::Guard>,
    /// 账号网页版才有
    web: Option<browser::Web>,
    /// 桌面应用才有
    desktop: Option<desktop::Desktop>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    App,
    Terminal,
    Browser,
    Desktop,
}

impl Kind {
    /// 写在日志里的
    fn code(self) -> &'static str {
        match self {
            Self::App => "app",
            Self::Terminal => "terminal",
            Self::Browser => "browser",
            Self::Desktop => "desktop",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// 还没通过最终确认，不算受管终端，不进运行列表
    Starting,
    Running,
}

enum ManagedChild {
    Standard(Child),
    Console(process::RawChild),
    Handle(ioswitch_terminal::process::Process),
}

impl ManagedChild {
    /// 已经退出时的退出码，还在运行或查不到时为空
    fn exit_code(&mut self) -> Option<i64> {
        match self {
            // 崩溃的代码在这里是负数，和别处写成一样的
            Self::Standard(child) => {
                (child.try_wait().ok()??.code()).map(|code| (code as u32).into())
            }
            Self::Console(child) => child.try_wait().ok()?.map(i64::from),
            Self::Handle(process) => process.wait(Some(Duration::ZERO)).ok()?.map(i64::from),
        }
    }

    fn is_running(&mut self) -> bool {
        match self {
            Self::Standard(child) => matches!(child.try_wait(), Ok(None)),
            Self::Console(child) => matches!(child.try_wait(), Ok(None)),
            Self::Handle(process) => process.alive(),
        }
    }
}

static INSTANCE: AtomicU64 = AtomicU64::new(1);

fn next_instance() -> u64 {
    INSTANCE.fetch_add(1, Ordering::Relaxed)
}

/// 正在运行的档案，供本地管道回答 CLI
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Run {
    /// 档案编号
    pub profile: String,
    pub run: String,
    pub proxy_port: u16,
}

fn new_run_id() -> String {
    let mut bytes = [0u8; 12];
    let _ = getrandom::fill(&mut bytes);
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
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

    /// 出口节点现在的参数指纹。内核自己下载的节点以它保存的文件为准
    fn live_print(&self) -> Option<String> {
        let exit = self.chain.first()?;
        if exit.download().is_none() {
            return Some(clash::fingerprint(&exit.node));
        }
        config::provider_node_print(&self.dir, 0, exit.name())
    }

    /// 由 ioswitch 写入的节点文件被改过或删掉了
    fn tampered(&mut self) -> bool {
        let dir = &self.dir;
        self.subscriptions.iter_mut().any(|sub| sub.tampered(dir))
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.apps.track_children();
        self.apps.stop();
        self.core_job.stop();
        let _ = self.core.wait();
        if let Some(thread) = self.log_thread.take() {
            let _ = thread.join();
        }
    }
}

impl Manager {
    pub fn new(settings: Settings) -> Self {
        Self::build(settings, None, None)
    }

    pub fn with_stopper(settings: Settings, stopper: Stopper) -> Self {
        Self::build(settings, Some(stopper), None)
    }

    /// 测试用：替换管理接口的健康检查
    pub fn with_controller_probe(settings: Settings, probe: ControllerProbe) -> Self {
        Self::build(settings, None, Some(probe))
    }

    fn build(
        settings: Settings,
        stopper: Option<Stopper>,
        controller_probe: Option<ControllerProbe>,
    ) -> Self {
        let known = settings.known_proxies.clone();
        let inner = Inner {
            log: settings.log.clone(),
            session: None,
            last_ports: vec![],
            state: State::empty(Status::Stopped),
            check_run: 0,
            check_due: None,
            security: None,
            security_run: 0,
            outage: 0,
            probe: Probe::default(),
            unfit: vec![],
        };
        Self(Arc::new(Shared {
            settings,
            stopper,
            controller_probe,
            known_proxies: Mutex::new(known),
            ipapi_key: Mutex::new(None),
            block_trackers: Mutex::new(true),
            trusted: Mutex::default(),
            lan_asker: Arc::default(),
            checkups: Arc::default(),
            leaks: Mutex::new(leak::Leaks::new()),
            flow: Mutex::new(()),
            inner: Mutex::new(inner),
            quitting: AtomicBool::new(false),
            updater: Mutex::new(None),
            linker: Mutex::new(None),
            homes: Mutex::new(None),
            app_linker: Mutex::new(None),
            alarm: Mutex::new(None),
            after: Mutex::new(None),
            chrome_policy: AtomicBool::new(false),
            zone: Mutex::new(zone::Zone::default()),
            language: Mutex::default(),
            language_shells: AtomicBool::new(true),
            fault: Mutex::new(None),
        }))
    }

    /// 线路连不上时怎么提前更新由 ioswitch 下载的订阅
    pub fn set_updater(&self, updater: Updater) {
        *lock(&self.0.updater) = Some(updater);
    }

    /// 受管终端里打开的外部网页交给谁。没设时不拦日常浏览器
    pub fn set_linker(&self, linker: Linker) {
        *lock(&self.0.linker) = Some(linker);
    }

    /// 受管终端里命令行工具的数据目录。没设时不动用户的变量
    pub fn set_homes(&self, homes: FindHomes) {
        *lock(&self.0.homes) = Some(homes);
    }

    pub fn set_app_linker(&self, linker: AppLinker) {
        *lock(&self.0.app_linker) = Some(linker);
    }

    /// 档案停下、换线路、出问题全部关闭时，应用都关掉以后、停内核之前调用
    pub fn set_after(&self, after: impl Fn() + Send + 'static) {
        *lock(&self.0.after) = Some(Box::new(after));
    }

    /// 换了 ipapi.is 密钥。下次检查起用新的，不自动重新检查
    pub fn set_ipapi_key(&self, key: Option<String>) {
        *lock(&self.0.ipapi_key) = key;
    }

    /// 网页版拒不拒绝跟踪域名。运行中的内核马上换上，不重启；没换成就保持原样
    pub fn set_block_trackers(&self, on: bool) -> Result<(), Error> {
        let shared = &self.0;
        let mut block = lock(&shared.block_trackers);
        let running = lock(&shared.inner).session.as_ref().map(|session| {
            (
                session.endpoint,
                session.secret.clone(),
                session.dir.clone(),
            )
        });
        if let Some((at, secret, dir)) = running
            && let Err(error) = switch_trackers(at, &secret, &dir, on)
        {
            let same = |session: &Session| session.endpoint == at;
            // 正好停下或换了档案，下次启动会按新的写
            if lock(&shared.inner).session.as_ref().is_some_and(same) {
                let _ = switch_trackers(at, &secret, &dir, *block);
                return Err(error);
            }
        }
        *block = on;
        Ok(())
    }

    pub fn set_lan_asker(&self, asker: LanAsker) {
        *lock(&self.0.lan_asker) = Some(asker);
    }

    pub fn own_ips(&self) -> Vec<Ipv4Addr> {
        (self.0.settings.own_ips)()
    }

    /// 换局域网里信任的设备。运行中的内核马上换上，不重启；没换成就保持原样
    pub fn set_trusted(&self, nets: Vec<Net>) -> Result<(), Error> {
        let shared = &self.0;
        let mut trusted = lock(&shared.trusted);
        let running = lock(&shared.inner).session.as_ref().map(|session| {
            (
                session.endpoint,
                session.secret.clone(),
                session.dir.clone(),
            )
        });
        if let Some((at, secret, dir)) = running
            && let Err(error) = switch_trusted(at, &secret, &dir, &shared.reachable(&nets))
        {
            let same = |session: &Session| session.endpoint == at;
            if lock(&shared.inner).session.as_ref().is_some_and(same) {
                let _ = switch_trusted(at, &secret, &dir, &shared.reachable(&trusted));
                return Err(error);
            }
        }
        *trusted = nets;
        Ok(())
    }

    /// 更新禁止回连的端口，下次生成配置时生效
    pub fn update_known_proxies(&self, ports: Vec<u16>) {
        let mut known = lock(&self.0.known_proxies);
        *known = ports;
    }

    pub fn settings(&self) -> &Settings {
        &self.0.settings
    }

    fn dir(&self, id: &str) -> PathBuf {
        self.0.settings.runtime_dir.join(id)
    }

    /// 决定档案用哪份线路。`live` 是刚从来源解析的结果，来源不可用时为 None，改用档案自己的底稿
    pub fn line(
        &self,
        id: &str,
        node: &str,
        live: Option<Vec<clash::Hop>>,
    ) -> Option<Vec<clash::Hop>> {
        let dir = self.dir(id);
        let Some(mut chain) = live else {
            return store::load_base(&dir, node);
        };
        if let Some(saved) = store::load_base(&dir, node) {
            clash::keep_newer(&mut chain, &saved);
        }
        Some(chain)
    }

    /// 给还没启动的档案留一份底稿
    pub fn save_base(&self, id: &str, chain: &[clash::Hop]) -> Result<(), Error> {
        store::save_base(&self.dir(id), chain)
    }

    /// 档案换了线路，丢掉原来的底稿、端口和密钥
    pub fn reset_line(&self, id: &str) {
        store::reset(&self.dir(id));
    }

    /// 删除档案的全部内核文件
    pub fn forget(&self, id: &str) {
        if !id.is_empty() {
            let _ = fs::remove_dir_all(self.dir(id));
        }
    }

    /// 停掉当前档案，再启动并核对新档案，全部通过后才启动应用
    pub fn activate(&self, profile: &Profile, apps: &[App]) -> Result<Endpoint, Error> {
        let shared = &self.0;
        let _flow = lock(&shared.flow);
        shared.not_quitting()?;
        let running = |inner: &Inner| Some(inner.session.as_ref()?.profile.clone());
        let previous = running(&lock(&shared.inner));
        let steps = Steps::new(&shared.settings.log, profile, previous.as_deref());
        let why = match previous.is_some_and(|previous| previous == profile.id) {
            true => "line_restarted",
            false => "profile_switched",
        };
        let result = shared.clean(true, why).and_then(|()| {
            let mut state = State::empty(Status::Starting);
            state.profile = Some(profile.name.clone());
            lock(&shared.inner).state = state;
            shared.start(profile, &steps)
        });
        shared.settle(&steps, &profile.id, result.as_ref().map(|_| ()));
        let endpoint = match result {
            Ok(endpoint) => endpoint,
            Err(error) => {
                shared.fail(error.to_string());
                return Err(error);
            }
        };
        let run = lock(&shared.inner)
            .session
            .as_ref()
            .map(|session| session.run_id.clone())
            .unwrap_or_default();
        watch_core(shared, &run);
        watch_fence(Arc::downgrade(shared), run.clone());
        watch(Arc::downgrade(shared), endpoint, run);
        // 先放开锁：`if let` 里的临时锁会一直持有到分支结束，`check` 还要再锁一次
        let exit = lock(&shared.inner).state.exit_ip;
        if let Some(exit) = exit {
            shared.check(endpoint, exit);
        }
        for app in apps {
            shared.launch(app)?;
        }
        Ok(endpoint)
    }

    /// 重新检查当前出口和 DNS 的地区，不影响正在运行的应用
    pub fn recheck(&self) -> Result<(), Error> {
        let (endpoint, exit) = {
            let inner = lock(&self.0.inner);
            match (&inner.session, inner.state.status, inner.state.exit_ip) {
                (Some(session), Status::Running, Some(exit)) => (session.endpoint, exit),
                _ => return Err(not_active()),
            }
        };
        self.0.check(endpoint, exit);
        Ok(())
    }

    /// 内核启动以来一共传了多少
    pub fn traffic(&self) -> Result<Traffic, Error> {
        let (at, secret) = {
            let inner = lock(&self.0.inner);
            match (&inner.session, inner.state.status) {
                (Some(session), Status::Running) => (session.endpoint, session.secret.clone()),
                _ => return Err(not_active()),
            }
        };
        let reply = controller::request(at, Some(&secret), "GET", "/connections")?;
        match (
            reply.body["uploadTotal"].as_u64(),
            reply.body["downloadTotal"].as_u64(),
        ) {
            (Some(up), Some(down)) => Ok(Traffic { up, down }),
            _ => Err(Error::Core("管理接口没有返回流量".into())),
        }
    }

    /// 换了 ipapi.is 密钥后只重查风险标记，出口、网站和 DNS 的结果不动。
    /// 删掉密钥时直接换回填写框。没有运行的档案时什么也不做，下次激活自然会查
    pub fn recheck_security(&self) {
        self.0.check_security();
    }

    /// 还没启动内核就已确定无法使用，例如节点不在配置里。已有会话时不覆盖它的状态
    pub fn report_failure(&self, profile: &str, message: String) {
        let _flow = lock(&self.0.flow);
        {
            let mut inner = lock(&self.0.inner);
            if inner.session.is_some() {
                return;
            }
            inner.state.profile = Some(profile.into());
        }
        self.0.fail(message);
    }

    /// 在当前档案中启动一个应用
    pub fn launch(&self, app: &App) -> Result<u32, Error> {
        self.confirm_exit()?;
        let _flow = lock(&self.0.flow);
        self.0.launch(app)
    }

    /// 打开应用前核对出口，和档案记下的一致才返回成功。网页版由浏览器自己核对，不用它
    pub fn confirm_exit(&self) -> Result<(), Error> {
        self.0.confirm_exit()
    }

    /// 打开受管终端，返回实际 Shell 的 PID。给了 `host` 就在用户选的终端程序里打开，
    /// 否则用系统的控制台窗口。隐藏窗口的测试总是用控制台窗口。
    /// `badge` 加在提示符前面，表明这是受管终端。等窗口和启动脚本时不持有流程锁
    pub fn launch_terminal(
        &self,
        app: &App,
        shell: Shell,
        host: Option<&Host>,
        badge: Option<&str>,
    ) -> Result<u32, Error> {
        let host = host.filter(|_| !self.0.settings.hide_console);
        self.opening(Tag::terminal(shell), |tag| {
            self.0.launch_terminal(app, shell, host, badge, tag)
        })
    }

    /// 打开账号的网页版。先在后台核对出口，一致才打开窗口。已经打开时只唤起原窗口。
    /// 返回真是第一次给 Chrome 写了 WebRTC 策略，要告诉用户
    pub fn open_browser(&self, launch: &BrowserLaunch) -> Result<bool, Error> {
        self.opening(Tag::browser(launch), |tag| self.0.open_browser(launch, tag))?;
        Ok(self.0.chrome_policy.swap(false, Ordering::Relaxed))
    }

    /// 正常关闭一个账号的网页版，没打开时什么也不做
    pub fn close_browser(&self, account: &str) {
        self.0.close_browser(account);
    }

    /// 打开账号的桌面应用。已经打开时回到原来的窗口
    pub fn open_desktop(&self, launch: &DesktopLaunch) -> Result<(), Error> {
        self.opening(Tag::desktop(launch), |tag| self.0.open_desktop(launch, tag))
    }

    /// 让官方的 `codex` 查账号和额度，`home` 是账号的数据目录
    pub fn ask_codex(&self, home: &Path) -> Result<codex::Answer, Error> {
        self.0.ask_codex(home)
    }

    /// 经档案代理直接调用 Claude 官方接口查邮箱、套餐和额度
    pub(crate) fn ask_claude_direct(
        &self,
        creds: &crate::claude::Credentials,
        expected_id: Option<&str>,
    ) -> Result<claude::DirectAnswer, claude::DirectError> {
        self.0.ask_claude_direct(creds, expected_id)
    }

    /// 让官方的 Claude Code 查账号和额度，`home` 是账号的数据目录
    pub(crate) fn ask_claude(&self, home: &Path) -> Result<claude::Answer, Error> {
        self.0.ask_claude(home)
    }

    pub(crate) fn has_claude_code(&self) -> bool {
        self.0.has_claude_code()
    }

    /// 在哪登录的就让谁查账号和额度，`account` 是账号自己的目录
    pub(crate) fn ask_gemini(
        &self,
        account: &Path,
        login: crate::gemini::Login,
    ) -> Result<antigravity::Answer, Error> {
        self.0.ask_gemini(account, login)
    }

    /// 这个账号的桌面应用开着，或者正在打开
    pub fn has_desktop(&self, account: &str) -> bool {
        let inner = lock(&self.0.inner);
        let apps = inner.session.iter().flat_map(|session| &session.children);
        let mut desktops = apps.filter_map(|app| app.desktop.as_ref());
        desktops.any(|desktop| desktop.account == account)
    }

    /// 让一个账号的桌面应用正常退出，没打开时什么也不做
    pub fn close_desktop(&self, account: &str) {
        self.0.close_desktop(account);
    }

    /// 正在运行的档案。启动中、失败或停止时为空
    pub fn run(&self) -> Option<Run> {
        let inner = lock(&self.0.inner);
        if inner.state.status != Status::Running {
            return None;
        }
        inner.session.as_ref().map(|session| Run {
            profile: session.profile.clone(),
            run: session.run_id.clone(),
            proxy_port: session.endpoint.proxy_port,
        })
    }

    /// 进程是否在当前运行的某个受管终端里。按终端的作业判断，不看代理变量、进程名或父进程
    pub fn owns(&self, process: &ioswitch_terminal::process::Process) -> bool {
        self.inside(process, |app| {
            app.kind == Kind::Terminal && app.stage == Stage::Running
        })
    }

    /// 进程能不能问账号：在受管终端或桌面应用里。启动脚本里也可能敲 `codex`，不用等终端打开完
    pub fn holds(&self, process: &ioswitch_terminal::process::Process) -> bool {
        self.inside(process, |app| {
            matches!(app.kind, Kind::Terminal | Kind::Desktop)
        })
    }

    /// 进程在哪个账号的网页版里
    pub(crate) fn web_of(&self, process: &ioswitch_terminal::process::Process) -> Option<String> {
        let inner = lock(&self.0.inner);
        let mut apps = inner.session.as_ref()?.children.iter();
        apps.find_map(|app| {
            let web = app.web.as_ref()?;
            let own = app.job.contains(process).unwrap_or(false);
            own.then(|| web.account.clone())
        })
    }

    fn inside(
        &self,
        process: &ioswitch_terminal::process::Process,
        which: impl Fn(&RunningApp) -> bool,
    ) -> bool {
        let inner = lock(&self.0.inner);
        inner.session.as_ref().is_some_and(|session| {
            let contains = || {
                let mut apps = session.children.iter().filter(|app| which(app));
                apps.any(|app| app.job.contains(process).unwrap_or(false))
            };
            // 终端里再打开的商店版 PowerShell，它启动的程序不在作业里。
            // 刚启动的可能还没轮到运行监视收进来，先收一次再判断
            contains() || (session.apps.track_children().is_ok() && contains())
        })
    }

    pub fn stop(&self) -> Result<(), Error> {
        let _operation = Operation::join("background").enter();
        let _flow = lock(&self.0.flow);
        match self.0.clean(true, "profile_stopped") {
            Ok(()) => {
                lock(&self.0.inner).state = State::empty(Status::Stopped);
                self.0.release_zone();
                self.0.release_language();
                Ok(())
            }
            Err(error) => {
                self.0.fail(error.to_string());
                Err(error)
            }
        }
    }

    /// 退出软件前调用，之后不能再启动。正在启动时不等它超时：此时还没有应用，内核会随本进程一起结束
    pub fn shutdown(&self) {
        {
            let _inner = lock(&self.0.inner);
            self.0.quitting.store(true, Ordering::SeqCst);
        }
        loop {
            if let Ok(_flow) = self.0.flow.try_lock() {
                let _ = self.0.clean(true, "ioswitch_quit");
                break;
            }
            if lock(&self.0.inner).state.status == Status::Starting {
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
        let _ = self.follow_timezone(false);
        let _ = self.follow_system_language(false);
    }

    pub fn state(&self) -> State {
        let mut inner = lock(&self.0.inner);
        inner.refresh_apps();
        inner.state.subscriptions = inner.session.as_ref().map_or(vec![], |session| {
            session
                .subscriptions
                .iter()
                .map(|sub| sub.status(&session.dir, &session.recorder))
                .collect()
        });
        inner.state.clone()
    }

    /// 正在使用的出口。订阅更新后可能和激活时不同
    pub fn exit(&self) -> Option<Exit> {
        let inner = lock(&self.0.inner);
        let session = inner.session.as_ref()?;
        Some(Exit {
            profile: session.profile.clone(),
            ip: inner.state.exit_ip?,
            print: session.exit_print.clone(),
        })
    }

    /// 订阅更新后让正在运行的档案用上新节点。不重启内核，不停应用。
    /// 线路上的节点换了参数或没了，就断开经过线路的连接，让程序立即重连；
    /// 线路上的节点都没变时什么也不动。`config` 是更新后的完整配置
    pub fn apply(&self, id: &str, config: &clash::ClashConfig) -> Result<Applied, Error> {
        let result = self.swap_nodes(id, config);
        let (level, outcome, code) = match &result {
            Ok(Applied::Idle) => return result,
            Ok(Applied::Updated) => (Level::Info, Outcome::Success, None),
            Ok(Applied::Missing) => (Level::Warn, Outcome::Partial, Some("node_missing")),
            Ok(Applied::Deferred) => (Level::Info, Outcome::Partial, Some("line_changed")),
            Err(error) => (Level::Warn, Outcome::Failed, Some(journal::kind(error))),
        };
        let mut applied = event(
            level,
            "subscription",
            "subscription_applied",
            "Updated nodes were applied to the running line",
        )
        .outcome(outcome);
        if let Some(code) = code {
            applied = applied.code(code);
        }
        let route = self.0.route();
        self.0
            .settings
            .log
            .record(route.about(journal::of(applied, id)));
        result
    }

    fn swap_nodes(&self, id: &str, config: &clash::ClashConfig) -> Result<Applied, Error> {
        let _flow = lock(&self.0.flow);
        let (at, secret, dir, old, route, before) = {
            let inner = lock(&self.0.inner);
            let Some(session) = inner
                .session
                .as_ref()
                .filter(|session| session.profile == id)
            else {
                return Ok(Applied::Idle);
            };
            let before: Vec<_> = session
                .subscriptions
                .iter()
                .map(|sub| (sub.index, sub.written.clone(), sub.missing))
                .collect();
            (
                session.endpoint,
                session.secret.clone(),
                session.dir.clone(),
                session.chain.clone(),
                session.route.clone(),
                before,
            )
        };
        if !old.iter().any(clash::Hop::managed) {
            return Ok(Applied::Idle);
        }
        // 每一跳的名称和更新方式都没变，才算同一条线路
        let same = config.chain(old[0].name()).ok().filter(|new| {
            new.len() == old.len()
                && new.iter().zip(&old).all(|(new, old)| {
                    new.name() == old.name()
                        && new.managed() == old.managed()
                        && new.download().is_some() == old.download().is_some()
                })
        });
        let fresh: Vec<(usize, Option<Value>)> = old
            .iter()
            .enumerate()
            .filter(|(_, hop)| hop.managed())
            .map(|(index, hop)| {
                let node = match &same {
                    Some(new) => Some(&new[index].node),
                    None => config.managed_node(hop.name()),
                };
                let node = node.filter(|node| config::check_server(node).is_ok());
                (index, node.cloned())
            })
            .collect();
        if same.is_none() && fresh.iter().all(|(_, node)| node.is_some()) {
            return Ok(Applied::Deferred);
        }
        let mut chain = old.clone();
        let mut missing = false;
        let mut moved = false;
        let result = (|| {
            for (index, node) in fresh {
                let name = old[index].name();
                let next = node.clone().unwrap_or_else(|| config::missing_node(name));
                let (written, was_missing) = before
                    .iter()
                    .find(|(at, ..)| *at == index)
                    .map(|(_, written, missing)| (written.clone(), *missing))
                    .unwrap_or_default();
                // 内容和正在用的一字不差，这一跳没变
                let text = config::provider_text(&next)?;
                if written.as_deref() == Some(config::file_print(text.as_bytes()).as_str()) {
                    missing |= was_missing;
                    continue;
                }
                moved = true;
                let print = config::write_provider(&dir, index, &next)?;
                self.0.wrote(index, print);
                let path = format!("/providers/proxies/{}", config::provider_id(index));
                let reply = controller::request(at, Some(&secret), "PUT", &path)?;
                if reply.code != 204 {
                    // 内核仍在用旧节点，文件也换回来
                    let print = config::write_provider(&dir, index, &chain[index].node)?;
                    self.0.wrote(index, print);
                    return Err(Error::Command("内核不接受更新后的节点".into()));
                }
                let updated = node_updated(&route, index, node.is_some());
                self.0.settings.log.record(updated);
                let path = format!("/proxies/{}", config::hop_name(index));
                let group = controller::request(at, Some(&secret), "GET", &path)?;
                let lost = group.body["now"] != name;
                missing |= lost;
                if let Some(node) = node {
                    chain[index].node = node;
                }
                if let Some(session) = &mut lock(&self.0.inner).session {
                    session.chain = chain.clone();
                    for sub in &mut session.subscriptions {
                        if sub.index == index {
                            sub.missing = lost;
                        }
                    }
                }
            }
            Ok(())
        })();
        // 旧连接还连着换掉的节点，多数已经不通，只会卡到超时
        if moved {
            close_line(at, &secret);
        }
        result?;
        if missing {
            return Ok(Applied::Missing);
        }
        if moved {
            store::write_base(&dir, &chain)?;
        }
        lock(&self.0.inner).check_soon();
        Ok(Applied::Updated)
    }

    /// 让内核立即更新当前线路里由它下载的订阅。不重启内核，也不影响正在运行的应用
    pub fn refresh_subscriptions(&self) -> Result<(), Error> {
        let (at, secret, recorder, indexes) = {
            let inner = lock(&self.0.inner);
            let session = inner.session.as_ref().ok_or_else(not_active)?;
            let indexes: Vec<_> = session
                .subscriptions
                .iter()
                .filter(|sub| !sub.managed)
                .map(|sub| sub.index)
                .collect();
            (
                session.endpoint,
                session.secret.clone(),
                session.recorder.clone(),
                indexes,
            )
        };
        if indexes.is_empty() {
            return Err(Error::Command("当前线路没有自动更新的订阅".into()));
        }
        for index in indexes {
            let path = format!("/providers/proxies/{}", config::provider_id(index));
            let reply = controller::request_within(at, Some(&secret), "PUT", &path, DOWNLOAD_WAIT)?;
            if reply.code != 204 {
                // 响应可能带订阅地址，只保留固定类别
                let class = error_class(reply.body["message"].as_str().unwrap_or_default());
                recorder.fail(index, class);
                return Err(Error::Command(format!(
                    "订阅更新失败：{}",
                    subscription::reason(class)
                )));
            }
        }
        Ok(())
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
            inner
                .session
                .as_ref()
                .filter(|_| inner.state.status == Status::Running)
                .map(|session| session.endpoint)
                .ok_or_else(not_active)?
        };
        let mut command = Command::new(program);
        command.args(args);
        apply_proxy_env(&mut command, at, &self.0.settings);
        run_observed(command, timeout, || self.state().status == Status::Running)
    }

    /// 测试和验收用：内核已经输出了多少，见 [`Settings::core_output`]
    pub fn log_offset(&self) -> u64 {
        let file = self.0.settings.core_output.as_ref();
        file.and_then(|file| Some(fs::metadata(file).ok()?.len()))
            .unwrap_or(0)
    }

    pub fn log_since(&self, offset: u64) -> String {
        let mut bytes = vec![];
        if let Some(file) = &self.0.settings.core_output
            && let Ok(mut file) = fs::File::open(file)
        {
            let _ = file
                .seek(SeekFrom::Start(offset))
                .and_then(|_| file.read_to_end(&mut bytes));
        }
        String::from_utf8_lossy(&bytes).into_owned()
    }

    /// 读取指定偏移之后，包含目标的最后一条内核日志
    pub fn route_since(&self, offset: u64, target: &str) -> Option<String> {
        self.log_since(offset)
            .lines()
            .rev()
            .find(|line| line.contains(target))
            .map(str::to_owned)
    }

    /// DoH 诊断用：让内核解析一个域名
    pub fn dns_query(&self, name: &str, qtype: &str) -> Result<DnsQueryResult, Error> {
        if name.is_empty()
            || name.len() > 253
            || name
                .chars()
                .any(|char| matches!(char, '/' | '?' | '#' | '&' | '\\'))
        {
            return Err(Error::Command("DNS 查询域名格式不对".into()));
        }
        let qtype = qtype.to_ascii_uppercase();
        if !matches!(qtype.as_str(), "A" | "AAAA") {
            return Err(Error::Command("DNS 查询类型只支持 A 或 AAAA".into()));
        }
        let (at, secret) = {
            let inner = lock(&self.0.inner);
            if inner.state.status != Status::Running {
                return Err(not_active());
            }
            let session = inner.session.as_ref().ok_or_else(not_active)?;
            (session.endpoint, session.secret.clone())
        };
        let path = format!("/dns/query?name={}&type={qtype}", percent_encode(name));
        let reply = controller::request(at, Some(&secret), "GET", &path)?;
        Ok(DnsQueryResult {
            code: reply.code,
            body: reply.body,
        })
    }
}

/// 按字节
#[derive(Clone, Copy, Debug, Serialize)]
pub struct Traffic {
    pub up: u64,
    pub down: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct DnsQueryResult {
    pub code: u16,
    pub body: serde_json::Value,
}

fn percent_encode(value: &str) -> String {
    let mut encoded = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// 在独立作业中执行并采样进程树的 TCP 连接。原样使用调用方提供的环境。
pub fn run_observed(
    mut command: Command,
    timeout: Duration,
    active: impl Fn() -> bool,
) -> Result<CommandOutput, Error> {
    const SAMPLE_INTERVAL: Duration = Duration::from_millis(10);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let job = Job::new().map_err(core_error)?;
    let mut child = job
        .spawn(&mut command, CREATE_NO_WINDOW)
        .map_err(|e| Error::Command(format!("无法启动测试命令：{e}")))?;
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
    let mut connections = Vec::new();
    let mut udp = Vec::new();
    let mut sample_error = None;
    let mut udp_error = None;
    let outcome = loop {
        // 先采样再检查退出，尽量保留子进程退出前的最后一段连接。
        match process::connections(job.pids()) {
            Ok(rows) => {
                for row in rows {
                    if !connections.contains(&row) {
                        connections.push(row);
                    }
                }
            }
            Err(error) => sample_error = Some(error.to_string()),
        }
        match process::udp_endpoints(job.pids()) {
            Ok(rows) => {
                for row in rows {
                    if !udp.contains(&row) {
                        udp.push(row);
                    }
                }
            }
            Err(error) => udp_error = Some(error.to_string()),
        }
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
        if !active() {
            break Err(Error::Command("档案已停止，命令已结束".into()));
        }
        thread::sleep(SAMPLE_INTERVAL);
    };
    // 脱离作业的子进程也要结束
    let _ = job.track_children();
    job.stop();
    job.stop();
    if outcome.is_err() {
        let _ = child.wait();
    }
    let stdout = out_thread.join().unwrap_or_default();
    let stderr = err_thread.join().unwrap_or_default();
    let status = outcome?;
    Ok(CommandOutput {
        code: status.code(),
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
        connections: sample_error.map_or(Ok(connections), Err),
        udp: udp_error.map_or(Ok(udp), Err),
    })
}

fn read_pipe<R: Read + Send + 'static>(mut pipe: R) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut bytes = vec![];
        let _ = pipe.read_to_end(&mut bytes);
        bytes
    })
}

pub struct CommandOutput {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub connections: Result<Vec<Connection>, String>,
    pub udp: Result<Vec<UdpEndpoint>, String>,
}

impl State {
    fn empty(status: Status) -> Self {
        Self {
            status,
            profile: None,
            endpoint: None,
            exit_ip: None,
            checks: vec![],
            ip_check: None,
            apps: vec![],
            web: vec![],
            desktop: vec![],
            subscriptions: vec![],
            stalled: None,
            error: None,
        }
    }
}

impl Inner {
    /// 移除已经退出的应用
    fn refresh_apps(&mut self) {
        let mut running = vec![];
        let mut web = vec![];
        let mut desktop = vec![];
        if let Some(session) = &mut self.session {
            let log = &self.log;
            // 还在启动的终端没有根进程，先留着。浏览器可能自己重启换进程，ChatGPT 退出后
            // 还要收拾它留下的程序，都由各自的监视移除
            session.children.retain_mut(|app| {
                let open = app.stage == Stage::Starting
                    || matches!(app.kind, Kind::Browser | Kind::Desktop)
                    || app.child.as_mut().is_some_and(ManagedChild::is_running);
                if !open {
                    // 只是这时候才发现，和正在做的事没有关系
                    let _own = Operation::new("background").enter();
                    app.close(log, "exited");
                }
                open
            });
            running = session
                .children
                .iter()
                .filter(|app| app.stage == Stage::Running)
                .map(|app| app.name.clone())
                .collect();
            web = session
                .children
                .iter()
                .filter_map(|app| {
                    let found = app.web.as_ref()?;
                    Some(WebState {
                        account: found.account.clone(),
                        browser: found.browser,
                        open: app.stage == Stage::Running,
                        check: found.check.clone(),
                    })
                })
                .collect();
            desktop = session
                .children
                .iter()
                .filter_map(|app| {
                    Some(DesktopState {
                        account: app.desktop.as_ref()?.account.clone(),
                        open: app.stage == Stage::Running,
                    })
                })
                .collect();
        }
        self.state.apps = running;
        self.state.web = web;
        self.state.desktop = desktop;
    }
}

impl Shared {
    fn not_quitting(&self) -> Result<(), Error> {
        match self.quitting.load(Ordering::SeqCst) {
            true => Err(Error::Command("IOSwitch 正在退出".into())),
            false => Ok(()),
        }
    }

    /// 查到一半档案停了，说的是档案停了，不是它没有回应或要重新登录
    fn while_running<T>(
        &self,
        at: Endpoint,
        ask: impl FnOnce() -> Result<T, Error>,
    ) -> Result<T, Error> {
        ask().map_err(|error| match self.endpoint() == Some(at) {
            true => error,
            false => not_active(),
        })
    }

    /// 清理当前会话：先拿走会话（未完成的终端启动随即取消），结束受管应用和后台服务，最后停内核。
    /// 全程不请求管理接口：它可能正卡着，端口也可能已被别的程序占用，会把密钥发给对方。
    /// 即使有应用没退出也照样停内核，让残留进程断网
    /// 用户主动停档、切档、换线路时（`gentle`），先让网页版的浏览器和 ChatGPT 保存好数据自己退出。
    /// `why` 是为什么清理，每个关掉的应用都写上
    fn clean(&self, gentle: bool, why: &'static str) -> Result<(), Error> {
        let Some(session) = lock(&self.inner).session.take() else {
            return Ok(());
        };
        let (route, began) = (session.route.clone(), Instant::now());
        let open = session.children.iter();
        let open = open.filter(|app| app.stage == Stage::Running);
        let open: Vec<_> = open.map(|app| (app.tag.clone(), app.job.clone())).collect();
        let result = self.close(session, gentle);
        let apps = open.len();
        for (tag, job) in open {
            let left = !job.pids().is_empty();
            self.settings.log.record(tag.closed(why, left));
        }
        let (level, outcome) = match &result {
            Ok(()) => (Level::Info, Outcome::Success),
            Err(_) => (Level::Error, Outcome::Failed),
        };
        let mut stopped = event(
            level,
            "core",
            "core_stopped",
            "Managed apps and Mihomo were stopped",
        )
        .outcome(outcome)
        .duration(began.elapsed())
        .detail("reason", why)
        .detail("gentle", gentle)
        .detail("apps", apps);
        if let Err(error) = &result {
            stopped = stopped.code(journal::kind(error));
        }
        self.settings.log.record(route.about(stopped));
        result
    }

    /// 激活有了结果。因为故障停着的档案激活成功就是恢复了，没成功就是新的故障
    fn settle(&self, steps: &Steps<'_>, profile: &str, result: Result<(), &Error>) {
        let mut fault = lock(&self.fault);
        let known = fault.as_ref().filter(|(id, _)| id == profile);
        let incident = steps.finish(result, known.map(|(_, fault)| fault));
        match incident {
            None if result.is_ok() && known.is_some() => *fault = None,
            Some(incident) if known.is_none() => {
                *fault = Some((profile.into(), Fault::new(incident)));
            }
            _ => {}
        }
    }

    /// 正在用的线路，写日志用
    fn route(&self) -> Route {
        let inner = lock(&self.inner);
        let session = inner.session.as_ref();
        session.map_or_else(Route::default, |session| session.route.clone())
    }

    /// 说到一个进程的事件，补上它属于哪个应用
    fn about_pid(&self, pid: u32, event: ioswitch_log::Event) -> ioswitch_log::Event {
        let process = ioswitch_terminal::process::Process::open_query(pid).ok();
        match process.and_then(|process| self.tag_of(&process)) {
            Some(tag) => tag.about(event),
            None => event,
        }
    }

    /// 断网保护失效，马上要关掉全部应用。先看有没有已经直接连上外网的
    fn note_unfenced(&self, problem: &Problem) {
        let affected = lock(&self.inner).affected();
        let log = &self.settings.log;
        let about = |pid, event| self.about_pid(pid, event);
        lock(&self.leaks).lost(log, problem, affected, &about);
        log.record(self.route().about(journal::fence_lost(problem)));
    }

    fn close(&self, session: Session, gentle: bool) -> Result<(), Error> {
        if gentle {
            let (own, other): (Vec<_>, Vec<_>) = session.children.iter().partition(|app| {
                matches!(app.kind, Kind::Browser | Kind::Desktop) && app.stage == Stage::Running
            });
            if !own.is_empty() {
                for app in other {
                    app.job.stop();
                }
                let jobs = |kind| {
                    let same = own.iter().filter(|app| app.kind == kind);
                    same.map(|app| app.job.clone()).collect::<Vec<_>>()
                };
                let (web, desktop) = (jobs(Kind::Browser), jobs(Kind::Desktop));
                thread::scope(|scope| {
                    scope.spawn(|| browser::close(&web, self.settings.browser.close));
                    scope.spawn(|| desktop::quit(&desktop, self.settings.desktop.close));
                });
            }
        }
        let (left, tracked) = match &self.stopper {
            Some(stop) => (stop(), Ok(())),
            None => {
                // 查不全也要把已知的都关掉，最后再报错
                let (mut left, tracked) = match session.apps.track_children() {
                    Ok(missing) => (missing, Ok(())),
                    Err(error) => (vec![], Err(core_error(error))),
                };
                left.extend(session.apps.stop());
                (left, tracked)
            }
        };
        if let Some(after) = &*lock(&self.after) {
            after();
        }
        let core_pid = session.endpoint.core_pid;
        drop(session);
        if !left.is_empty() {
            return Err(Error::Leftover(left));
        }
        tracked?;
        match process::listeners() {
            Ok(all) if all.iter().any(|x| x.pid == core_pid) => {
                Err(Error::Leftover(vec![core_pid]))
            }
            Ok(_) => Ok(()),
            Err(e) => Err(Error::Core(format!("无法确认旧端口已关闭：{e}"))),
        }
    }

    /// 刚写过第 `index` 跳的节点文件，之后按这次的内容核对
    fn wrote(&self, index: usize, print: String) {
        if let Some(session) = &mut lock(&self.inner).session
            && let Some(sub) = session
                .subscriptions
                .iter_mut()
                .find(|sub| sub.index == index)
        {
            sub.wrote(print);
        }
    }

    /// 线路连不上、分段测出是机场节点的问题时，提前更新一次订阅。
    /// 订阅里这个节点换了参数就会自动恢复，不提示；下载失败或节点没变才提示连不上
    fn update_early(self: &Arc<Self>, endpoint: Endpoint, run: String, index: usize, outage: u64) {
        let shared = Arc::downgrade(self);
        thread::spawn(Operation::carry(move || {
            let Some(shared) = shared.upgrade() else {
                return;
            };
            let current = |inner: &Inner| {
                inner
                    .session
                    .as_ref()
                    .filter(|session| session.endpoint == endpoint && session.run_id == run)
                    .map(|session| {
                        let hop = &session.chain[index];
                        (
                            session.dir.clone(),
                            session.profile.clone(),
                            session.secret.clone(),
                            session.recorder.clone(),
                            hop.name().to_string(),
                            hop.download().is_some(),
                        )
                    })
            };
            let Some((dir, profile, secret, recorder, name, kernel)) =
                current(&lock(&shared.inner))
            else {
                return;
            };
            let before = config::provider_node_print(&dir, index, &name);
            let downloaded = if kernel {
                let path = format!("/providers/proxies/{}", config::provider_id(index));
                match controller::request_within(
                    endpoint,
                    Some(&secret),
                    "PUT",
                    &path,
                    DOWNLOAD_WAIT,
                ) {
                    Ok(reply) if reply.code == 204 => true,
                    Ok(reply) => {
                        // 响应可能带订阅地址，只保留固定类别
                        let class = error_class(reply.body["message"].as_str().unwrap_or_default());
                        recorder.fail(index, class);
                        false
                    }
                    Err(_) => false,
                }
            } else {
                let updater = lock(&shared.updater).clone();
                updater.is_some_and(|update| update(&profile))
            };
            let after = config::provider_node_print(&dir, index, &name);
            let tried = event(
                Level::Info,
                "subscription",
                "subscription_early_update",
                "Subscription was updated early because a node is unreachable",
            )
            .outcome(if downloaded {
                Outcome::Success
            } else {
                Outcome::Failed
            })
            .detail("node_present", after.is_some())
            .detail("node_changed", after != before);
            let tried = shared.route().at(journal::of(tried, &profile), index);
            shared.settings.log.record(tried);
            // 节点没了由“网络已断开”提示，参数变了会自动恢复
            let stall =
                (!downloaded || (after.is_some() && after == before)).then_some(Stall::Node);
            let mut inner = lock(&shared.inner);
            if inner.outage == outage && current(&inner).is_some() {
                inner.state.stalled = stall;
            }
        }));
    }

    /// 每次核对都写进日志，`stage` 是什么时候核对的
    fn fence(&self, stage: &'static str) -> Option<Fence> {
        let own = || self.settings.cli.as_deref().map(Fence::new);
        let fence = self.settings.fence.clone().or_else(own)?;
        let (log, checkups) = (self.settings.log.clone(), self.checkups.clone());
        Some(fence.telling(move |checked| {
            let broken = journal::broken(stage, &checked);
            let event = lock(&checkups).event(stage, checked);
            match broken {
                true => {
                    log.incident(event);
                }
                false => log.record(event),
            }
        }))
    }

    /// 断网保护没装或拦不住，就不打开受管终端和网页版。拦不住时已经开着的也关掉，
    /// 不等 [`watch_fence`] 下次试连
    fn check_fence(&self) -> Result<(), Error> {
        let fence = self
            .fence(journal::BEFORE_OPEN)
            .ok_or_else(|| Error::Command("缺少 ioswitch.exe，请重新安装 IOSwitch".into()))?;
        let mut result = fence.verify();
        // 关掉应用会丢没保存的内容，再试一次才算数
        if matches!(result, Err(Problem::Open)) {
            result = fence.verify();
        }
        let Err(problem) = result else {
            return Ok(());
        };
        if matches!(problem, Problem::Open) {
            let _flow = lock(&self.flow);
            let running = lock(&self.inner)
                .session
                .as_ref()
                .is_some_and(|session| session.fenced && session.apps.active());
            if running {
                self.note_unfenced(&problem);
                self.stop_apps(Cause::Fence, "断网保护失效");
            }
        }
        Err(Error::Command(problem.message()))
    }

    /// 真的经线路查一次出口。运行监视隔一阵才查，这期间出口可能已经变了。
    /// 调用时不能拿着流程锁：对不上时要等运行监视重查
    fn confirm_exit(&self) -> Result<(), Error> {
        let refuse = |message: &str| Err(Error::Command(message.into()));
        let (run, port) = {
            let inner = lock(&self.inner);
            match &inner.session {
                Some(session) if inner.state.status == Status::Running => {
                    (session.run_id.clone(), session.endpoint.proxy_port)
                }
                _ => return Err(not_active()),
            }
        };
        let known = || {
            let inner = lock(&self.inner);
            let session = inner.session.as_ref();
            session
                .filter(|session| session.run_id == run)
                .and(inner.state.exit_ip)
        };
        let mut settings = self.settings.clone();
        settings.timeout = settings.timeout.min(OPEN_TIMEOUT);
        let measured = probe_exit(&settings, port, "before_open");
        let refused = |code: &'static str, expected: Ipv4Addr, actual: Option<Ipv4Addr>| {
            let ip = |ip: Ipv4Addr| ioswitch_log::Value::ip(ip.into());
            let refused = event(
                Level::Warn,
                "exit",
                "open_refused",
                "An app was not opened because the exit could not be confirmed",
            );
            let refused = refused
                .outcome(Outcome::Cancelled)
                .code(code)
                .detail("expected_ip", ip(expected))
                .detail("actual_ip", actual.map(ip));
            self.settings.log.record(self.route().about(refused));
        };
        let Some(expected) = known() else {
            return refuse("档案已停止或切换，没有打开，请重试");
        };
        let Ok(measured) = measured else {
            refused("exit_unreachable", expected, None);
            return refuse("连不上这个节点，没有打开。请稍后重试，或换一个节点");
        };
        // 订阅刚换了出口节点的参数时会接受新的出口，否则运行监视会关掉全部应用
        if measured == expected
            || (self.recheck_exit(&|| known().is_some()) == Some(true) && known() == Some(measured))
        {
            return Ok(());
        }
        refused("exit_changed", expected, Some(measured));
        refuse("节点的 IP 变了，没有打开")
    }

    fn run_id(&self) -> Option<String> {
        let inner = lock(&self.inner);
        inner.session.as_ref().map(|session| session.run_id.clone())
    }

    /// 看节点符不符合平台的条件，没查完时等它查完。`current` 返回假时不再等
    fn check_node(&self, platform: Platform, current: &dyn Fn() -> bool) -> Result<(), Error> {
        if !self.settings.node_rules || self.settings.ip_check.is_none() {
            return Ok(());
        }
        let refuse = |message: String| Err(Error::Command(message));
        let end = Instant::now() + RULES_WAIT;
        loop {
            if !current() {
                return refuse("档案已停止或切换，请重试".into());
            }
            let verdict = {
                let inner = lock(&self.inner);
                let check = inner.state.ip_check.as_ref();
                // 刚接受新出口时，结果还是旧出口的
                let check = check.filter(|check| Some(check.exit) == inner.state.exit_ip);
                let verdict =
                    check.map_or(Verdict::Checking, |check| rules::judge(platform, check));
                if let (Verdict::Refused(_), Some(check), Some(session)) =
                    (&verdict, check, &inner.session)
                {
                    let refused = journal::node_refused(platform, check);
                    self.settings.log.record(session.route.about(refused));
                }
                verdict
            };
            match verdict {
                Verdict::Passed => return Ok(()),
                Verdict::Refused(message) => return refuse(message),
                Verdict::Checking if Instant::now() >= end => {
                    return refuse("节点还在检查，请稍后再试".into());
                }
                Verdict::Checking => thread::sleep(Duration::from_millis(50)),
            }
        }
    }

    /// 让运行监视立即重查一次出口，沿用它的判断。返回查没查到，会话换了时为空
    fn recheck_exit(&self, current: &dyn Fn() -> bool) -> Option<bool> {
        let asked = {
            let mut inner = lock(&self.inner);
            inner.probe.asked += 1;
            inner.probe.asked
        };
        // 单次请求失败会重试一次，再加上监视自己的间隔
        let end = Instant::now() + self.settings.timeout * 2 + Duration::from_secs(10);
        while Instant::now() < end {
            thread::sleep(Duration::from_millis(50));
            if !current() {
                return None;
            }
            let probe = lock(&self.inner).probe;
            if probe.done >= asked {
                return Some(probe.ok);
            }
        }
        Some(false)
    }

    /// 运行中发现线路不可靠，立即停掉应用和内核。调用时要拿着流程锁
    fn stop_apps(&self, cause: Cause, problem: &str) {
        let _operation = Operation::join("background").enter();
        // 停掉以后就不知道原来开着什么了
        let (used, affected, route, profile, exited) = {
            let mut inner = lock(&self.inner);
            let used = inner.in_use();
            let affected = inner.affected();
            let session = inner.session.as_mut();
            let (route, profile, exited) = session.map_or_else(Default::default, |session| {
                let exited = session.core.try_wait().ok().flatten();
                let exited = exited.and_then(|exit| exit.code());
                (session.route.clone(), session.profile.clone(), exited)
            });
            (used, affected, route, profile, exited)
        };
        let result = self.clean(false, cause.code());
        let left = result.is_err();
        let stopped = event(
            Level::Critical,
            "profile",
            "profile_stopped_by_failure",
            "All managed apps were closed because the line is no longer reliable",
        )
        .code(cause.code())
        .outcome(if left {
            Outcome::Partial
        } else {
            Outcome::Success
        })
        .detail("apps_open", used)
        .detail("affected", affected)
        // 空着说明内核当时还在运行
        .detail("core_exit_code", exited);
        let incident = self.settings.log.incident(route.about(stopped));
        *lock(&self.fault) = Some((profile, Fault::new(incident)));
        self.fail(match result {
            Ok(()) => format!("{problem}，已停止受管应用"),
            Err(error) => format!("{problem}，{error}"),
        });
        if used {
            self.alarm(Alert::Stopped { cause, left });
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
        drop(inner);
        self.release_zone();
        self.release_language();
    }

    /// 在后台检查出口和 DNS 的地区，不挡激活和应用。上一次还没查完就作废，
    /// 结果只写回同一个会话
    fn check(self: &Arc<Self>, endpoint: Endpoint, exit: Ipv4Addr) {
        let Some(mut plan) = self.settings.ip_check.clone() else {
            return;
        };
        if let Some(key) = lock(&self.ipapi_key).clone() {
            plan.ipapi_key = Some(key);
        }
        let run = {
            let mut inner = lock(&self.inner);
            // 重新检查和停止同时发生时，会话可能已经换了
            if !inner
                .session
                .as_ref()
                .is_some_and(|session| session.endpoint == endpoint)
            {
                return;
            }
            inner.check_run += 1;
            inner.check_due = None;
            inner.security = None;
            inner.state.ip_check = Some(ipcheck::IpCheck::checking(&plan, exit));
            inner.check_run
        };
        let shared = Arc::downgrade(self);
        thread::spawn(Operation::carry(move || {
            let current = |inner: &Inner| inner.checking(endpoint, run);
            let agent = match shared.upgrade() {
                Some(shared) => agent(&shared.settings, endpoint.proxy_port, true).ok(),
                None => return,
            };
            let get = check_get(agent);
            let stop = || {
                shared
                    .upgrade()
                    .is_none_or(|shared| !current(&lock(&shared.inner)))
            };
            // 查完一部分就写回一部分，界面边查边显示
            let report = |check: &ipcheck::IpCheck| {
                if let Some(shared) = shared.upgrade() {
                    let mut inner = lock(&shared.inner);
                    if current(&inner) {
                        let check = match &inner.security {
                            Some(part) => check.clone().with_security(part),
                            None => check.clone(),
                        };
                        inner.state.ip_check = Some(check);
                    }
                    drop(inner);
                    shared.follow_zone();
                    shared.follow_language();
                }
            };
            let found = ipcheck::run(&plan, exit, &get, &stop, &report);
            if let Some(shared) = shared.upgrade() {
                let mut inner = lock(&shared.inner);
                if !current(&inner) {
                    return;
                }
                inner.check_due = Some(shared.next_check(&found));
                drop(inner);
                shared.judge();
            }
        }));
    }

    fn next_check(&self, found: &ipcheck::IpCheck) -> Instant {
        Instant::now()
            + if found.complete() {
                self.settings.check_age
            } else {
                self.settings.check_retry
            }
    }

    /// 在后台重查，查完才换上新结果，打开应用不用等。没查到的沿用上次的
    fn refresh_check(self: &Arc<Self>, endpoint: Endpoint) {
        let Some(mut plan) = self.settings.ip_check.clone() else {
            return;
        };
        plan.ipapi_key = lock(&self.ipapi_key).clone().or(plan.ipapi_key);
        let (exit, run, security_run) = {
            let mut inner = lock(&self.inner);
            let run = inner.check_run;
            let Some(exit) = inner.state.ip_check.as_ref().map(|check| check.exit) else {
                return;
            };
            if !inner.checking(endpoint, run) {
                return;
            }
            inner.check_due = None;
            (exit, run, inner.security_run)
        };
        let shared = Arc::downgrade(self);
        thread::spawn(Operation::carry(move || {
            let agent = match shared.upgrade() {
                Some(shared) => agent(&shared.settings, endpoint.proxy_port, true).ok(),
                None => return,
            };
            let get = check_get(agent);
            let stop = || {
                shared
                    .upgrade()
                    .is_none_or(|shared| !lock(&shared.inner).checking(endpoint, run))
            };
            let found = ipcheck::run(&plan, exit, &get, &stop, &|_| {});
            let Some(shared) = shared.upgrade() else {
                return;
            };
            let mut inner = lock(&shared.inner);
            if !inner.checking(endpoint, run) {
                return;
            }
            inner.check_due = Some(shared.next_check(&found));
            if let Some(last) = inner.state.ip_check.take() {
                let mut check = found.or_last(&last);
                // 查的时候换了密钥，以单独补查的为准
                if inner.security_run != security_run
                    && let Some(part) = &inner.security
                {
                    check = check.with_security(part);
                }
                inner.state.ip_check = Some(check);
            }
            drop(inner);
            shared.judge();
            shared.follow_zone();
            shared.follow_language();
        }));
    }

    fn check_security(self: &Arc<Self>) {
        let Some(mut plan) = self.settings.ip_check.clone() else {
            return;
        };
        plan.ipapi_key = lock(&self.ipapi_key).clone();
        let has_key = plan.ipapi_key.is_some();
        let (endpoint, exit, run) = {
            let mut inner = lock(&self.inner);
            let (Some(session), Some(check)) = (&inner.session, &inner.state.ip_check) else {
                return;
            };
            let (endpoint, exit) = (session.endpoint, check.exit);
            inner.security_run += 1;
            let part = if has_key {
                ipcheck::SecurityPart::checking()
            } else {
                ipcheck::SecurityPart::missing()
            };
            inner.state.ip_check = inner.state.ip_check.take().map(|c| c.with_security(&part));
            inner.security = Some(part);
            (endpoint, exit, (inner.check_run, inner.security_run))
        };
        if !has_key {
            return;
        }
        let shared = Arc::downgrade(self);
        thread::spawn(Operation::carry(move || {
            let agent = match shared.upgrade() {
                Some(shared) => agent(&shared.settings, endpoint.proxy_port, true).ok(),
                None => return,
            };
            let get = check_get(agent);
            let part = ipcheck::check_security(&plan, exit, &get);
            let Some(shared) = shared.upgrade() else {
                return;
            };
            let mut inner = lock(&shared.inner);
            let same_session = inner
                .session
                .as_ref()
                .is_some_and(|session| session.endpoint == endpoint);
            if same_session && (inner.check_run, inner.security_run) == run {
                inner.state.ip_check = inner.state.ip_check.take().map(|c| c.with_security(&part));
                inner.security = Some(part);
                drop(inner);
                shared.judge();
            }
        }));
    }

    fn start(&self, profile: &Profile, steps: &Steps<'_>) -> Result<Endpoint, Error> {
        let mut session = self.start_core(profile, steps)?;
        session.run_id = new_run_id();
        steps.enter("core_verify");
        let mut checks = verify_core(&session, profile, self.settings.timeout)?;
        steps.enter("core_forwarding");
        wait_forwarding(&mut session)?;
        let Session {
            subscriptions, dir, ..
        } = &mut session;
        for sub in subscriptions {
            sub.settle(dir);
        }
        steps.enter("exit_check");
        let exit = probe_exit(&self.settings, session.endpoint.proxy_port, "activation")?;
        let planned = session.exit_print.clone();
        if let Some(print) = session.live_print() {
            session.exit_print = print;
        }
        // 内核刚把出口节点更新成别的参数时，IP 跟着变是正常的
        if let Some(expected) = profile.exit_ip.filter(|expected| *expected != exit)
            && session.exit_print == planned
        {
            steps.because("exit_changed");
            steps.record(exit_changed(expected, exit));
            return Err(Error::Exit(format!("期望 {expected}，实际 {exit}")));
        }
        steps.enter("open_gate");
        session.healthy().map_err(Error::Core)?;
        checks.push(Check {
            name: EXIT_CHECK,
            value: exit.to_string(),
        });

        let endpoint = session.endpoint;
        store::Controller {
            host: Ipv4Addr::LOCALHOST,
            port: endpoint.controller_port,
            secret: session.secret.clone(),
            proxy_port: endpoint.proxy_port,
            node: exit_name(profile),
            updated_at: 0,
        }
        .save(&session.dir)?;
        // 启动途中可能切换过，锁到会话登记好，之后的切换才找得到它
        let block = lock(&self.block_trackers);
        switch_trackers(endpoint, &session.secret, &session.dir, *block)?;
        let trusted = lock(&self.trusted);
        let nets = self.reachable(&trusted);
        switch_trusted(endpoint, &session.secret, &session.dir, &nets)?;
        open_gate(&session)?;
        let mut inner = lock(&self.inner);
        self.not_quitting()?;
        inner.session = Some(session);
        inner.state.status = Status::Running;
        inner.state.endpoint = Some(endpoint);
        inner.state.exit_ip = Some(exit);
        inner.state.checks = checks;
        drop(inner);
        let confirmed = event(
            Level::Info,
            "exit",
            "exit_confirmed",
            "Exit address was confirmed",
        );
        steps.record(confirmed.detail("exit_ip", ioswitch_log::Value::ip(exit.into())));
        Ok(endpoint)
    }

    fn start_core(&self, profile: &Profile, steps: &Steps<'_>) -> Result<Session, Error> {
        let mut last = String::new();
        let dir = self.settings.runtime_dir.join(&profile.id);
        // 重启同一条线路时沿用原来的端口和密钥，被占用才换新的
        let mut saved = store::Controller::load(&dir, &exit_name(profile));
        for attempt in 0..START_ATTEMPTS {
            let (controller_port, proxy_port, secret) = match saved.take() {
                Some(saved) => (saved.port, saved.proxy_port, saved.secret),
                None => {
                    let (controller, proxy) = match self.settings.preferred_ports {
                        Some(ports) if attempt == 0 => ports,
                        _ => self.free_ports()?,
                    };
                    (controller, proxy, (self.settings.make_secret)())
                }
            };
            // 禁止回连的端口会随时变化，每次生成配置都取当前值
            let mut settings = self.settings.clone();
            settings.known_proxies = lock(&self.known_proxies).clone();
            let text = render(&settings, profile, controller_port, proxy_port, &secret)?;
            lock(&self.inner).last_ports = vec![controller_port, proxy_port];
            steps.enter("core_start");
            let ports = (controller_port, proxy_port);
            match self.spawn_core(profile, &text, ports, secret, steps) {
                Ok(session) => return Ok(session),
                Err(Error::Core(message)) => {
                    steps.core_failed(attempt);
                    last = message;
                }
                Err(error) => return Err(error),
            }
        }
        Err(Error::Core(last))
    }

    /// 内核放行的局域网地址：信任的，和这台电脑自己的
    fn reachable(&self, trusted: &[Net]) -> Vec<Net> {
        let own = (self.settings.own_ips)();
        let own = own.into_iter().filter_map(Net::one);
        trusted.iter().copied().chain(own).collect()
    }

    /// 取两个空闲端口，避开已知代理和上一轮用过的端口
    fn free_ports(&self) -> Result<(u16, u16), Error> {
        let mut avoid = lock(&self.known_proxies).clone();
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
        profile: &Profile,
        text: &str,
        (controller_port, proxy_port): (u16, u16),
        secret: String,
        steps: &Steps<'_>,
    ) -> Result<Session, Error> {
        let mut session =
            self.run_core(profile, text, (controller_port, proxy_port), secret, steps)?;
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            if !matches!(session.core.try_wait(), Ok(None)) {
                steps.because("core_exited");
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
                steps.because("port_taken");
                return Err(Error::Core(format!("端口 {} 已被其他程序占用", taken.port)));
            }
            if Instant::now() > end {
                steps.because("listen_timeout");
                return Err(Error::Core("内核没有按时监听端口".into()));
            }
            thread::sleep(Duration::from_millis(50));
        }
    }

    /// 写入配置，通过内核自带的检查后启动
    fn run_core(
        &self,
        profile: &Profile,
        text: &str,
        (controller_port, proxy_port): (u16, u16),
        secret: String,
        steps: &Steps<'_>,
    ) -> Result<Session, Error> {
        let dir = &self.settings.runtime_dir.join(&profile.id);
        store::save_base(dir, &profile.chain)?;
        // 内核自己的下载标记与这里重写过的订阅缓存对不上，每次都从头记
        let _ = fs::remove_file(dir.join("cache.db"));
        config::write_gate(dir, false)?;
        config::write_trackers(dir, *lock(&self.block_trackers))?;
        config::write_trusted(dir, &self.reachable(&lock(&self.trusted)))?;
        let file = dir.join(store::ACTIVE);
        store::replace(&file, text)?;

        let mut check = core_command(&self.settings.core);
        check
            .arg("-t")
            .arg("-d")
            .arg(dir)
            .arg("-f")
            .arg(&file)
            .creation_flags(CREATE_NO_WINDOW);
        let check = check.output().map_err(core_error)?;
        if !check.status.success() {
            // 内核的错误可能引用节点内容，不转给界面，也不写日志
            steps.because("config_rejected");
            return Err(Error::Config("内核不接受这个档案的节点配置".into()));
        }

        let output = self.settings.core_output.as_ref().map(|path| {
            let file = fs::File::options().create(true).append(true).open(path);
            file.map_err(core_error)
        });
        let output = output.transpose()?;
        let mut command = core_command(&self.settings.core);
        command.arg("-d").arg(dir).arg("-f").arg(&file);
        command.stdin(Stdio::null());
        let log = self.settings.log.clone();
        let recorder = subscription::Recorder::new(log.clone(), Route::of(profile));
        // 合并两条输出流，逐行看完就丢掉
        let (reader, writer) = std::io::pipe().map_err(core_error)?;
        command
            .stderr(writer.try_clone().map_err(core_error)?)
            .stdout(writer);
        let (subscribed, asker) = (recorder.clone(), self.lan_asker.clone());
        let mut refusals = refused::Refusals::new(&profile.id);
        let log_thread = Some(
            thread::Builder::new()
                .spawn(move || {
                    read_output(reader, output, &subscribed, &log, |line| {
                        if let Some(refused) = refusals.see(line) {
                            log.repeat(refused);
                        }
                        if let Some(ip) = config::refused_lan(line)
                            && let Some(ask) = &*lock(&asker)
                        {
                            ask(ip);
                        }
                    });
                })
                .map_err(core_error)?,
        );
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
            run_id: String::new(),
            apps: Apps::default(),
            fenced: false,
            children: vec![],
            core,
            core_job,
            log_thread,
            endpoint,
            secret,
            dir: dir.clone(),
            subscriptions: subscription::track(profile)?,
            recorder,
            profile: profile.id.clone(),
            route: Route::of(profile),
            chain: profile.chain.clone(),
            exit_print: profile
                .chain
                .first()
                .map(|hop| clash::fingerprint(&hop.node))
                .unwrap_or_default(),
        })
    }

    fn launch(&self, app: &App) -> Result<u32, Error> {
        let mut inner = lock(&self.inner);
        let Some(session) = inner.session.as_mut() else {
            return Err(Error::App("当前没有激活的档案".into()));
        };
        let (pid, child, job) = if app.console {
            let env = profile_env(session.endpoint, &self.settings);
            let (child, job) = session
                .apps
                .launch(|job| {
                    job.spawn_console(
                        &app.program,
                        &app.args,
                        &env,
                        app.cwd.as_deref(),
                        self.settings.hide_console,
                    )
                })
                .map_err(|e| Error::App(format!("{}：{e}", app.name)))?;
            (child.id(), ManagedChild::Console(child), job)
        } else {
            let mut command = Command::new(&app.program);
            command.args(&app.args);
            if let Some(cwd) = &app.cwd {
                command.current_dir(cwd);
            }
            apply_proxy_env(&mut command, session.endpoint, &self.settings);
            command
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            let (child, job) = session
                .apps
                .launch(|job| job.spawn(&mut command, CREATE_NO_WINDOW))
                .map_err(|e| Error::App(format!("{}：{e}", app.name)))?;
            (child.id(), ManagedChild::Standard(child), job)
        };
        let mut opened = RunningApp {
            id: next_instance(),
            tag: Tag::new(Kind::App).within(&session.profile),
            name: app.name.clone(),
            kind: Kind::App,
            stage: Stage::Starting,
            child: Some(child),
            job,
            window: None,
            web: None,
            desktop: None,
        };
        opened.open(&self.settings.log);
        session.children.push(opened);
        inner.refresh_apps();
        Ok(pid)
    }
}

fn core_command(core: &Path) -> Command {
    let mut command = Command::new(core);
    // 这些变量会覆盖配置文件中的管理接口设置
    for (key, _) in
        std::env::vars_os().filter(|(key, _)| key.to_string_lossy().starts_with("CLASH_"))
    {
        command.env_remove(key);
    }
    command
}

/// 错误原文可能带订阅地址、认证信息或正文，只返回固定类别
fn provider_error_class(line: &str) -> &'static str {
    line.split_once(" pull error: ")
        .map_or("unknown", |(_, message)| error_class(message))
}

fn error_class(message: &str) -> &'static str {
    let message = message.trim_end_matches(['"', '\r']);
    // v1.19.36 的 Get 错误带 URL，读取响应体超时则是裸 context 错误。
    let detail = message.rsplit_once("\": ").map_or(message, |(_, e)| e);
    match detail {
        s if s.contains("TLS handshake timeout") => "tls_timeout",
        s if s.contains("x509:") => "certificate",
        s if s.contains("no such host") => "dns",
        s if s.contains("connection reset") || s.contains("forcibly closed") => "reset",
        s if s.contains("connection refused") => "refused",
        s if s.contains("dial tcp") && s.contains("timeout") => "connect_timeout",
        s if s.contains("context deadline exceeded") || s.contains("i/o timeout") => {
            if message.starts_with("Get ") {
                "request_timeout"
            } else if message.starts_with("context deadline exceeded") || s.contains("reading body")
            {
                "body_timeout"
            } else {
                "timeout"
            }
        }
        "EOF" | "unexpected EOF" => "incomplete",
        s if s.starts_with("401 ") => "http_401",
        s if s.starts_with("403 ") => "http_403",
        s if s.starts_with("404 ") => "http_404",
        s if s.starts_with("429 ") => "http_429",
        s if s.starts_with("503 ") => "http_503",
        s if s.starts_with("5") && s.get(3..4) == Some(" ") => "http_5xx",
        s if s.contains("yaml:")
            || s.contains("doesn't have any proxy")
            || s.contains("file must have") =>
        {
            "parse"
        }
        _ => "unknown",
    }
}

/// 当前线路的出口节点名
fn exit_name(profile: &Profile) -> String {
    profile
        .chain
        .first()
        .and_then(|hop| hop.node["name"].as_str())
        .unwrap_or_default()
        .into()
}

/// 逐行看内核的输出：局域网授权、订阅更新和出了什么问题都从这里认。看完就丢掉，
/// `output` 只在测试和验收时有
fn read_output(
    reader: impl Read,
    mut output: Option<impl Write>,
    recorder: &subscription::Recorder,
    log: &Log,
    mut see: impl FnMut(&str),
) {
    for bytes in BufReader::new(reader).split(b'\n').map_while(Result::ok) {
        let line = String::from_utf8_lossy(&bytes);
        see(&line);
        // 缓存过期等提示不是下载失败，不计入
        if line.contains(" pull error: ")
            && let Some(index) = provider_index(&line)
        {
            recorder.fail(index, provider_error_class(&line));
        } else if let Some(trouble) = journal::trouble(&line) {
            log.repeat(trouble);
        }
        if let Some(output) = &mut output
            && !about_subscription(&line)
        {
            let _ = writeln!(output, "{}", observe::without_program(&line));
        }
    }
}

/// 可能带着订阅地址，或者解析失败时回显的原文
fn about_subscription(line: &str) -> bool {
    line.contains("[Provider]")
        || line.contains("profile-provider-")
        || (line.contains("://") && !line.contains("[DNS]"))
}

fn provider_index(line: &str) -> Option<usize> {
    let (_, rest) = line.split_once("profile-provider-")?;
    let end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    rest[..end].parse().ok()
}

fn apply_proxy_env(command: &mut Command, at: Endpoint, settings: &Settings) {
    command.env_clear().envs(profile_env(at, settings));
}

/// 以 ioswitch 自己的环境为底，只改代理相关的变量，再接上 SSH 和几个命令行工具。规则和受管终端、普通连接共用
fn profile_env(at: Endpoint, settings: &Settings) -> Vec<(OsString, OsString)> {
    use ioswitch_terminal::commands;
    let mut env = ioswitch_terminal::env::build(std::env::vars_os(), at.proxy_port);
    let ssh = settings.cli.as_deref().map(ioswitch_terminal::ssh::dir);
    if let Some(ssh) = ssh.filter(|dir| dir.join("ssh.exe").is_file()) {
        let names = commands::NAMES.map(|name| (name != "code").then_some(name));
        let names: Vec<_> = names.into_iter().flatten().collect();
        commands::attach(&mut env, &ssh, settings.later.as_deref(), &names);
    }
    env
}

/// 桌面应用和后台查额度用的。关掉证书校验的变量在终端里会提醒，这里没有地方提醒，直接去掉
fn app_env(at: Endpoint, settings: &Settings) -> Vec<(OsString, OsString)> {
    let mut env = profile_env(at, settings);
    env.retain(|(key, _)| !key.eq_ignore_ascii_case(ioswitch_terminal::leftover::NODE_TLS));
    env
}

fn controller_healthy(shared: &Shared, at: Endpoint, secret: &str) -> Result<(), String> {
    if let Some(probe) = &shared.controller_probe {
        return probe(at, secret);
    }
    let reply = controller::request(at, Some(secret), "GET", "/version")
        .map_err(|error| error.to_string())?;
    if reply.code != 200 {
        return Err(format!("管理接口返回状态码 {}", reply.code));
    }
    if reply.body["version"]
        .as_str()
        .is_none_or(|version| version.is_empty())
    {
        return Err("管理接口版本响应无效".into());
    }
    Ok(())
}

/// 断开经过线路的连接，让程序立即重连、用上新节点。内核经线路访问 DoH 的连接、
/// 中转那一层的连接也在列表里，一起断开。本机和局域网的直连不经过线路，不受影响
fn close_line(at: Endpoint, secret: &str) {
    let line = config::hop_name(0);
    let on_line = |hop: &serde_json::Value| {
        hop.as_str()
            .is_some_and(|hop| hop == line || hop.starts_with(config::RELAY_PREFIX))
    };
    let _ = close_connections(at, secret, |item| {
        item["chains"]
            .as_array()
            .is_some_and(|chains| chains.iter().any(on_line))
    });
}

/// 断开内核里符合条件的连接
fn close_connections(
    at: Endpoint,
    secret: &str,
    chosen: impl Fn(&serde_json::Value) -> bool,
) -> Result<(), Error> {
    let reply = controller::request(at, Some(secret), "GET", "/connections")?;
    let ids: Vec<String> = reply.body["connections"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|item| chosen(item))
        .filter_map(|item| item["id"].as_str().map(percent_encode))
        .collect();
    for id in ids {
        let _ = controller::request(at, Some(secret), "DELETE", &format!("/connections/{id}"));
    }
    Ok(())
}

/// 查出口连续失败后分段测：先测整条线路，再只测最后一跳（机场节点）
enum Diagnosis {
    /// 线路是通的，只是查出口的网站连不上
    Fine,
    /// 这一跳（机场节点）连不上
    Node(usize),
    /// 机场节点通，出口节点连不上
    Exit,
}

fn diagnose(settings: &Settings, at: Endpoint, secret: &str, last: usize) -> Diagnosis {
    let reachable = |index: usize| {
        let limit = settings.latency_timeout;
        let path = format!(
            "/proxies/{}/delay?timeout={}&url={}",
            config::hop_name(index),
            limit.as_millis(),
            percent_encode(&settings.latency_url),
        );
        controller::request_within(
            at,
            Some(secret),
            "GET",
            &path,
            limit + Duration::from_secs(2),
        )
        .is_ok_and(|reply| reply.code == 200)
    };
    if reachable(0) {
        Diagnosis::Fine
    } else if last == 0 || !reachable(last) {
        Diagnosis::Node(last)
    } else {
        Diagnosis::Exit
    }
}

/// 内核一退出就停掉受管应用。[`watch`] 要等当前这轮请求结束才看得到，
/// Windows 上连一个没人监听的端口就要 2 秒，这期间端口可能被别的程序占用
fn watch_core(shared: &Arc<Shared>, run: &str) {
    let core = {
        let inner = lock(&shared.inner);
        let Some(session) = inner.session.as_ref().filter(|s| s.run_id == run) else {
            return;
        };
        // 复制失败时仍有 watch 兜底
        let Ok(core) = session.core.as_handle().try_clone_to_owned() else {
            return;
        };
        core
    };
    let (shared, run) = (Arc::downgrade(shared), run.to_owned());
    thread::spawn(move || {
        process::wait_exit(&core);
        let Some(shared) = shared.upgrade() else {
            return;
        };
        let _flow = lock(&shared.flow);
        // 正常停止和切换也会结束内核，那时会话已经拿走或换了
        let ours = lock(&shared.inner)
            .session
            .as_ref()
            .is_some_and(|session| session.run_id == run);
        if ours {
            shared.stop_apps(Cause::Core, "内核意外退出");
        }
    });
}

/// 开着受管终端或网页版时，一直看着断网保护。失效就全部关掉。
/// 有没有程序已经直接连上外网也在这里看，`ioswitch -c` 里的也算
fn watch_fence(shared: Weak<Shared>, run: String) {
    thread::spawn(move || {
        let mut watch: Option<Watch> = None;
        let mut leaks = Instant::now() + LEAK_INTERVAL;
        loop {
            thread::sleep(WATCH_INTERVAL);
            let Some(shared) = shared.upgrade() else {
                return;
            };
            let fenced = {
                let inner = lock(&shared.inner);
                match &inner.session {
                    Some(session) if session.run_id == run => {
                        session.fenced && session.apps.active()
                    }
                    _ => return,
                }
            };
            if Instant::now() >= leaks {
                let about = |pid, event| shared.about_pid(pid, event);
                lock(&shared.leaks).look(&shared.settings.log, &about);
                leaks = Instant::now() + LEAK_INTERVAL;
            }
            let Some(fence) = shared.fence(journal::WHILE_OPEN).filter(|_| fenced) else {
                watch = None;
                continue;
            };
            let watch = watch.get_or_insert_with(|| Watch::new(fence));
            let Some(problem) = watch.poll() else {
                continue;
            };
            let _operation = Operation::new("background").enter();
            let _flow = lock(&shared.flow);
            let current = lock(&shared.inner)
                .session
                .as_ref()
                .is_some_and(|session| session.run_id == run);
            if current {
                shared.note_unfenced(&problem);
                shared.stop_apps(Cause::Fence, "断网保护失效");
            }
            return;
        }
    });
}

/// 持续检查内核、端口归属、Controller 和出口，异常时停掉受管应用
fn watch(shared: Weak<Shared>, endpoint: Endpoint, run: String) {
    thread::spawn(move || {
        let Some((interval, retry)) = shared.upgrade().map(|shared| {
            let interval = shared.settings.exit_interval;
            (interval, shared.settings.exit_retry.min(interval))
        }) else {
            return;
        };
        let mut next_exit = Instant::now() + interval;
        let mut failures = 0;
        // 上一轮核对时的指纹。内核先写文件再换节点，连续两轮相同才确定新节点已经生效
        let mut settled = None;
        // 连续几次查不到出口。每次连不上只分段测一次，恢复后重新计
        let mut exit_failures = 0;
        let mut diagnosed = false;
        // 说过断了，恢复时才说恢复
        let (mut cut, mut told) = (false, false);
        // 线路连不上的故障，和节点从什么时候起没了。恢复时写明断了多久
        let (mut outage, mut lost): (Option<Fault>, Option<Instant>) = (None, None);
        loop {
            thread::sleep(WATCH_INTERVAL);
            let Some(shared) = shared.upgrade() else {
                return;
            };
            // 这一轮看到的和接着做的，算同一次操作
            let _operation = Operation::new("background").enter();
            // 管理接口请求不持 flow 锁，卡住时不挡停止和切档
            let current = {
                let inner = lock(&shared.inner);
                inner
                    .session
                    .as_ref()
                    .filter(|session| session.endpoint == endpoint)
                    .map(|session| (session.endpoint, session.secret.clone(), inner.probe))
            };
            let Some((at, secret, asked)) = current else {
                return;
            };
            let mut changed = None;
            let mut accepted = None;
            let mut recovered = false;
            let mut diagnosis = None;
            // 打开终端或网页版时出口对不上，会请这里提前查一次
            let mut answer = None;
            if Instant::now() > next_exit || asked.asked != asked.done {
                let known = lock(&shared.inner).state.exit_ip;
                let prints = || {
                    let inner = lock(&shared.inner);
                    let session = inner.session.as_ref()?;
                    Some((session.exit_print.clone(), session.live_print()?))
                };
                let probe = known.map(|known| {
                    (
                        known,
                        probe_exit(&shared.settings, endpoint.proxy_port, "running"),
                    )
                });
                answer = Some(matches!(probe, Some((_, Ok(_)))));
                match probe {
                    Some((known, Ok(exit))) => {
                        recovered = diagnosed;
                        exit_failures = 0;
                        diagnosed = false;
                        match prints() {
                            // 出口节点的参数更新过，新 IP 是正常结果
                            Some((old, live)) if old != live => {
                                if known != exit || settled.as_ref() == Some(&live) {
                                    accepted = Some((exit, live.clone()));
                                }
                                settled = Some(live);
                            }
                            _ if known != exit => {
                                let found = shared.route().about(exit_changed(known, exit));
                                shared.settings.log.record(found);
                                changed =
                                    Some((Cause::Exit, format!("出口从 {known} 变成 {exit}")));
                            }
                            _ => {}
                        }
                    }
                    // 暂时连不上不算出口变化：请求只会失败，不会改走其他线路。
                    // 连续失败才分段测，看是哪一段连不上；节点已不在订阅里时不再重复排查或提前更新
                    Some((_, Err(_))) => {
                        exit_failures += 1;
                        if exit_failures >= STALL_FAILURES && !diagnosed {
                            let state = lock(&shared.inner).session.as_ref().map(|session| {
                                (
                                    session.subscriptions.iter().any(|sub| sub.missing),
                                    session.chain.len().saturating_sub(1),
                                )
                            });
                            if let Some((false, last)) = state {
                                diagnosed = true;
                                let found = diagnose(&shared.settings, at, &secret, last);
                                let affected = lock(&shared.inner).affected();
                                let unreachable = line_unreachable(&found, &shared.route());
                                let unreachable = unreachable.detail("affected", affected);
                                let incident = shared.settings.log.incident(unreachable);
                                outage = Some(Fault::new(incident));
                                diagnosis = Some(found);
                            }
                        }
                    }
                    None => {}
                }
                next_exit = Instant::now() + if exit_failures > 0 { retry } else { interval };
            }
            // 内核退出和端口变化由下面的 healthy 立即处理，不受这里的次数影响
            let controller_error = match controller_healthy(&shared, at, &secret) {
                Ok(()) => {
                    failures = 0;
                    None
                }
                Err(error) => {
                    failures += 1;
                    shared.settings.log.repeat(event(
                        Level::Warn,
                        "core",
                        "controller_unreachable",
                        "Mihomo control interface did not answer",
                    ));
                    (failures >= CONTROLLER_FAILURES).then_some(error)
                }
            };
            let _flow = lock(&shared.flow);
            let mut inner = lock(&shared.inner);
            let problem = match &mut inner.session {
                Some(session)
                    if session.endpoint == endpoint
                        && session.secret == secret
                        && session.run_id == run =>
                {
                    // 终端关了也接着收：它留在后台的程序还归这个档案管
                    let _ = session.apps.track_children();
                    let Session {
                        subscriptions,
                        dir,
                        recorder,
                        route,
                        ..
                    } = session;
                    // 内核下载的线路节点没了或换了参数，旧连接多半已经不通
                    let mut close = false;
                    let mut updated = false;
                    for sub in subscriptions {
                        if sub.poll(dir, recorder)
                            && controller_error.is_none()
                            && sub.check(at, &secret)
                        {
                            close = true;
                            let missing = event(
                                Level::Warn,
                                "subscription",
                                "node_missing",
                                "A node of the running line is no longer in its subscription",
                            );
                            shared.settings.log.record(route.at(missing, sub.index));
                        }
                        if sub.take_moved() {
                            close = true;
                            let updated = node_updated(route, sub.index, true);
                            shared.settings.log.record(updated);
                        }
                        updated |= sub.take_fresh();
                    }
                    if close && controller_error.is_none() {
                        close_line(at, &secret);
                    }
                    if let Some((_, print)) = &accepted {
                        session.exit_print = print.clone();
                    }
                    let tampered = session
                        .tampered()
                        .then(|| (Cause::Config, "节点配置被改动".to_string()));
                    let problem = session
                        .healthy()
                        .err()
                        .or(controller_error)
                        .map(|error| (Cause::Core, error))
                        .or(tampered)
                        .or(changed);
                    if updated {
                        inner.check_soon();
                    }
                    problem
                }
                _ => return,
            };
            let missing = |session: &Session| session.subscriptions.iter().any(|sub| sub.missing);
            let node_missing = inner.session.as_ref().is_some_and(missing);
            if node_missing {
                diagnosed = false;
                lost.get_or_insert_with(Instant::now);
            } else if let Some(since) = lost.take()
                && let Some(session) = &inner.session
            {
                let back = event(
                    Level::Info,
                    "subscription",
                    "node_back",
                    "The missing node of the running line is available again",
                );
                let back = match outage.take() {
                    Some(fault) => fault.recovered(back),
                    None => back
                        .detail("recovered", true)
                        .detail("down_ms", since.elapsed().as_millis()),
                };
                shared.settings.log.record(session.route.about(back));
            }
            // 机场节点连不上时，能提前更新订阅的先更新，结果出来再决定提示什么
            let mut early = None;
            if !node_missing {
                match diagnosis {
                    Some(Diagnosis::Exit) => inner.state.stalled = Some(Stall::Exit),
                    Some(Diagnosis::Node(index)) => {
                        let updatable = inner.session.as_ref().is_some_and(|session| {
                            let hop = &session.chain[index];
                            (hop.managed() && lock(&shared.updater).is_some())
                                || hop.download().is_some_and(|sub| sub.proxy == "DIRECT")
                        });
                        if updatable {
                            early = Some((index, inner.outage));
                        } else {
                            inner.state.stalled = Some(Stall::Node);
                        }
                    }
                    Some(Diagnosis::Fine) | None => {}
                }
            }
            if recovered {
                let recovered = event(
                    Level::Info,
                    "line",
                    "line_recovered",
                    "The line is reachable again",
                );
                let recovered = match outage.take() {
                    Some(fault) => fault.recovered(recovered),
                    None => recovered,
                };
                let route = inner.session.as_ref().map(|session| &session.route);
                let recovered = route
                    .into_iter()
                    .fold(recovered, |it, route| route.about(it));
                shared.settings.log.record(recovered);
                inner.state.stalled = None;
                inner.outage += 1;
            }
            let down = inner.state.stalled.is_some() || node_missing;
            if problem.is_some() {
                // 马上全部关闭，只说那一件
            } else if down && !cut {
                cut = true;
                told = inner.in_use();
                if told {
                    shared.alarm(Alert::Cut);
                }
            } else if cut && !down && exit_failures == 0 {
                cut = false;
                if told {
                    shared.alarm(Alert::Back);
                }
            }
            let mut moved = None;
            if let Some((exit, _)) = accepted {
                if inner.state.exit_ip != Some(exit) {
                    let accepted = event(
                        Level::Info,
                        "exit",
                        "exit_accepted",
                        "A new exit address was accepted after a node update",
                    );
                    let ip = |ip: Ipv4Addr| ioswitch_log::Value::ip(ip.into());
                    let accepted = accepted
                        .detail("exit_ip", ip(exit))
                        .detail("previous_ip", inner.state.exit_ip.map(ip));
                    let route = inner.session.as_ref().map(|session| &session.route);
                    let accepted = route
                        .into_iter()
                        .fold(accepted, |it, route| route.about(it));
                    shared.settings.log.record(accepted);
                }
                inner.state.exit_ip = Some(exit);
                for check in &mut inner.state.checks {
                    if check.name == EXIT_CHECK {
                        check.value = exit.to_string();
                    }
                }
                // 出口换了，原来的检查结果不再成立
                if inner
                    .state
                    .ip_check
                    .as_ref()
                    .is_some_and(|check| check.exit != exit)
                {
                    moved = Some(exit);
                }
            }
            if let Some(ok) = answer {
                inner.probe.done = asked.asked;
                inner.probe.ok = ok;
            }
            // 线路不通时查了也没有结果，等恢复了再查
            let due =
                exit_failures == 0 && inner.check_due.is_some_and(|due| Instant::now() >= due);
            drop(inner);
            if let Some(exit) = moved.filter(|_| problem.is_none()) {
                shared.check(endpoint, exit);
            } else if due && problem.is_none() {
                shared.refresh_check(endpoint);
            }
            if let Some((index, outage)) = early.filter(|_| problem.is_none()) {
                shared.update_early(endpoint, run.clone(), index, outage);
            }
            if let Some((cause, problem)) = problem {
                shared.stop_apps(cause, &problem);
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
        .map(|x| (x.ip, x.port))
        .collect();
    owned.sort_unstable();
    let mut expected = [
        (Ipv4Addr::LOCALHOST, at.proxy_port),
        (Ipv4Addr::LOCALHOST, at.controller_port),
        (WEB_HOST, at.proxy_port),
    ];
    expected.sort_unstable();
    Ok(owned == expected)
}

/// 把配置和 `/proxies` 里的节点类型归一到同一个名字。不认识的类型返回 None，
/// 只排除 Reject 会放行直连节点
fn canonical_proxy_type(kind: &str) -> Option<&'static str> {
    match kind.to_ascii_lowercase().as_str() {
        "socks5" | "socks" => Some("socks5"),
        "http" => Some("http"),
        "ss" | "shadowsocks" => Some("shadowsocks"),
        "vmess" => Some("vmess"),
        "vless" => Some("vless"),
        "trojan" => Some("trojan"),
        "snell" => Some("snell"),
        "hysteria" => Some("hysteria"),
        "hysteria2" | "hy2" => Some("hysteria2"),
        "tuic" => Some("tuic"),
        "wireguard" | "wg" => Some("wireguard"),
        "ssh" => Some("ssh"),
        "mieru" => Some("mieru"),
        "anytls" => Some("anytls"),
        "shadowtls" => Some("shadowtls"),
        _ => None,
    }
}

fn expected_proxy_type(node: &Value) -> Result<&'static str, Error> {
    let kind = node
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(|| Error::Core("档案节点缺少类型".into()))?;
    canonical_proxy_type(kind)
        .ok_or_else(|| Error::Core(format!("档案节点类型不受支持或不可作为代理：{kind}")))
}

/// 等内核刷新过期的订阅缓存。超时返回 false，此时内核仍在使用旧节点。
fn wait_refresh(session: &Session, index: usize, sub: &Download, deadline: Instant) -> bool {
    let file = session.dir.join(config::provider_path(index));
    loop {
        let modified = fs::metadata(&file).and_then(|meta| meta.modified()).ok();
        if modified > sub.modified {
            // 内核先写文件再替换节点，留出切换时间
            thread::sleep(Duration::from_millis(100));
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(100));
    }
}

/// Listener 可能早于首次订阅下载就绪。只等待空 provider，已加载却缺少固定节点时直接拒绝。
fn subscription_member(
    session: &Session,
    index: usize,
    name: &str,
    deadline: Instant,
) -> Result<serde_json::Value, Error> {
    let get =
        |path: &str| controller::request(session.endpoint, Some(&session.secret), "GET", path);
    let path = format!("/providers/proxies/{}", config::provider_id(index));
    loop {
        let provider = get(&path)?.body;
        if let Some(nodes) = provider["proxies"]
            .as_array()
            .filter(|nodes| !nodes.is_empty())
        {
            let group = get(&format!("/proxies/{}", config::hop_name(index)))?.body;
            if group["type"] != "Selector"
                || group["now"] != name
                || group["all"] != serde_json::json!([name])
            {
                return Err(Error::Core(
                    "订阅未提供档案绑定的唯一节点，已拒绝激活".into(),
                ));
            }
            return nodes
                .iter()
                .find(|item| item["name"] == name)
                .cloned()
                .ok_or_else(|| Error::Core("无法核对档案订阅节点".into()));
        }
        if Instant::now() >= deadline {
            return Err(Error::Core("订阅未按时加载，已拒绝激活".into()));
        }
        thread::sleep(Duration::from_millis(100));
    }
}

fn verify_core(
    session: &Session,
    profile: &Profile,
    timeout: Duration,
) -> Result<Vec<Check>, Error> {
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
    let deadline = Instant::now() + timeout;
    let mut exit_type = None;
    let mut stale = vec![];
    for (index, hop) in profile.chain.iter().enumerate() {
        // 刚从订阅下载的节点可能换了协议，只要仍是可用的代理类型就接受
        let mut downloaded = hop.needs_initial_download();
        let node = if hop.subscription.is_some() {
            if let Some(sub) = hop.download().filter(|sub| sub.expired()) {
                downloaded = wait_refresh(session, index, sub, deadline);
                if !downloaded {
                    stale.push(index);
                }
            }
            subscription_member(session, index, hop.name(), deadline)?
        } else {
            get(secret, &format!("/proxies/{}", config::hop_name(index)))?.body
        };
        let actual = node["type"].as_str().unwrap_or_default();
        let actual_type = canonical_proxy_type(actual)
            .ok_or_else(|| Error::Core("运行节点类型不可作为档案代理".into()))?;
        if !downloaded {
            let expected = expected_proxy_type(&hop.node)?;
            if actual_type != expected {
                return Err(Error::Core(format!(
                    "运行节点类型与档案不一致：期望 {expected}，实际 {actual}"
                )));
            }
        }
        if index == 0 {
            exit_type = Some(actual.to_string());
        }
    }
    let mut checks = vec![
        Check {
            name: "内核版本",
            value: version.into(),
        },
        Check {
            name: "运行配置",
            value: "已关闭 TUN、IPv6 和局域网访问".into(),
        },
        Check {
            name: "节点类型",
            value: exit_type.ok_or_else(|| Error::Core("档案没有绑定节点".into()))?,
        },
    ];
    for (index, sub) in profile
        .chain
        .iter()
        .enumerate()
        .filter_map(|(index, hop)| Some((index, hop.download()?)))
    {
        let interval = if sub.interval.is_multiple_of(3600) {
            format!("{} 小时", sub.interval / 3600)
        } else {
            format!("{} 秒", sub.interval)
        };
        let route = if sub.proxy == "DIRECT" {
            "仅订阅下载直连"
        } else {
            "经档案代理下载"
        };
        checks.push(Check {
            name: "订阅更新",
            value: if stale.contains(&index) {
                format!("每 {interval}，{route}。本次刷新未完成，暂用旧缓存")
            } else {
                format!("每 {interval}，{route}")
            },
        });
    }
    Ok(checks)
}

/// 内核先监听端口，加载完才开始转发，其间会直接断开连接，不能当成线路不通。
/// 请求一个本机临时端口，收到连接就说明已经开始转发，不访问外网。
fn wait_forwarding(session: &mut Session) -> Result<(), Error> {
    let end = Instant::now() + FORWARD_WAIT;
    while Instant::now() < end {
        session.healthy().map_err(Error::Core)?;
        if forwards(session.endpoint.proxy_port).unwrap_or(false) {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(50));
    }
    Err(Error::Core("内核没有按时开始转发".into()))
}

/// 出口核对通过，让内核开始接受业务请求。确认换上了才算激活成功
fn open_gate(session: &Session) -> Result<(), Error> {
    config::write_gate(&session.dir, true)?;
    let (at, secret) = (session.endpoint, &session.secret);
    if !reload_rules(at, secret, config::GATE, config::GATE_OPEN_COUNT)? {
        return Err(Error::Core("内核没有开始接受请求".into()));
    }
    Ok(())
}

/// 让内核重新读取一个规则集，返回条数对不对
fn reload_rules(at: Endpoint, secret: &str, name: &str, count: usize) -> Result<bool, Error> {
    let request = |method: &str, path: &str| controller::request(at, Some(secret), method, path);
    let updated = request("PUT", &format!("/providers/rules/{name}"))?.code == 204;
    let rules = request("GET", "/providers/rules")?.body;
    Ok(updated && rules["providers"][name]["ruleCount"] == count)
}

/// 换上网页版的防广告跟踪规则
fn switch_trackers(at: Endpoint, secret: &str, dir: &Path, block: bool) -> Result<(), Error> {
    let count = config::write_trackers(dir, block)?;
    if !reload_rules(at, secret, config::TRACKERS, count)? {
        return Err(Error::Core("内核没有换上防广告跟踪的规则".into()));
    }
    if block {
        // 规则只管新连接。浏览器会接着用已经连上的，刷新网页也拦不住
        close_connections(at, secret, |item| {
            let meta = &item["metadata"];
            meta["inboundName"] == config::WEB_RULES
                && meta["host"].as_str().is_some_and(trackers::matches)
        })?;
    }
    Ok(())
}

/// 换上局域网里信任的设备。规则只管新连接，不再信任的要断开
fn switch_trusted(at: Endpoint, secret: &str, dir: &Path, nets: &[Net]) -> Result<(), Error> {
    let count = config::write_trusted(dir, nets)?;
    if !reload_rules(at, secret, config::TRUSTED, count)? {
        return Err(Error::Core("内核没有换上信任的设备".into()));
    }
    close_connections(at, secret, |item| {
        let ip = item["metadata"]["destinationIP"].as_str();
        ip.and_then(|ip| ip.parse().ok())
            .is_some_and(|ip| is_lan(ip) && !nets.iter().any(|net| net.contains(ip)))
    })
}

fn forwards(proxy_port: u16) -> std::io::Result<bool> {
    let target = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    target.set_nonblocking(true)?;
    let address = target.local_addr()?;
    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, proxy_port))?;
    write!(
        stream,
        "CONNECT {address} HTTP/1.1\r\nHost: {address}\r\n\r\n"
    )?;
    let end = Instant::now() + Duration::from_millis(500);
    while Instant::now() < end {
        if target.accept().is_ok() {
            return Ok(true);
        }
        thread::sleep(Duration::from_millis(10));
    }
    Ok(false)
}

#[track_caller]
fn exit_changed(expected: Ipv4Addr, actual: Ipv4Addr) -> ioswitch_log::Event {
    let ip = |ip: Ipv4Addr| ioswitch_log::Value::ip(ip.into());
    event(
        Level::Error,
        "exit",
        "exit_changed",
        "Exit address is different from the recorded one",
    )
    .detail("expected_ip", ip(expected))
    .detail("actual_ip", ip(actual))
}

/// 订阅更新换了这一跳的参数。`present` 是它还在不在订阅里
#[track_caller]
fn node_updated(route: &Route, index: usize, present: bool) -> ioswitch_log::Event {
    let updated = event(
        Level::Info,
        "subscription",
        "node_updated",
        "The parameters of a node in the running line were changed by its subscription",
    );
    route.at(updated, index).detail("node_present", present)
}

fn line_unreachable(found: &Diagnosis, route: &Route) -> ioswitch_log::Event {
    let (code, hop) = match found {
        Diagnosis::Fine => ("check_service_unreachable", None),
        Diagnosis::Node(index) => ("node_unreachable", Some(*index)),
        Diagnosis::Exit => ("exit_node_unreachable", Some(0)),
    };
    let unreachable = event(
        Level::Warn,
        "line",
        "line_unreachable",
        "The exit check kept failing and the line was tested",
    )
    .code(code);
    match hop {
        Some(index) => route.at(unreachable, index),
        None => route.about(unreachable),
    }
}

/// 经档案入口发请求的客户端，不跟随跳转。`any_status` 为 true 时非 2xx 也照常返回响应
fn agent(
    settings: &Settings,
    proxy_port: u16,
    any_status: bool,
) -> Result<ureq::Agent, ureq::Error> {
    use ureq::tls::{Certificate, RootCerts, TlsConfig};

    let roots = match &settings.exit_ca {
        Some(der) => RootCerts::new_with_certs(&[Certificate::from_der(der).to_owned()]),
        None => RootCerts::WebPki,
    };
    Ok(ureq::Agent::config_builder()
        .proxy(Some(ureq::Proxy::new(&format!(
            "http://127.0.0.1:{proxy_port}"
        ))?))
        .timeout_global(Some(settings.timeout))
        .max_redirects(0)
        .http_status_as_error(!any_status)
        // 检查要读 Google 的整页，压缩后只有七分之一
        .accept_encoding(if any_status { "gzip" } else { "" })
        .tls_config(TlsConfig::builder().root_certs(roots).build())
        .build()
        .new_agent())
}

/// 出口检查用的请求函数。没有客户端时所有请求都算失败
fn check_get(agent: Option<ureq::Agent>) -> impl Fn(&str) -> ipcheck::Reply {
    move |url| {
        agent
            .as_ref()
            .map_or_else(ipcheck::Reply::default, |agent| check_reply(agent, url))
    }
}

/// Google 登录页解压后有 1.2 MB，地区写在最后
const CHECK_LIMIT: u64 = 4 * 1024 * 1024;

/// 出口检查的一次请求。正文没读完就不能用，只保留限流：收到 429 响应头就算限流
fn check_reply(agent: &ureq::Agent, url: &str) -> ipcheck::Reply {
    let Ok(mut response) = agent.get(url).call() else {
        return ipcheck::Reply::default();
    };
    let status = response.status().as_u16();
    let location = response
        .headers()
        .get("location")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    match response
        .body_mut()
        .with_config()
        .limit(CHECK_LIMIT)
        .read_to_string()
    {
        Ok(body) => ipcheck::Reply {
            status,
            body,
            location,
        },
        Err(_) => ipcheck::Reply {
            status: if status == 429 { 429 } else { 0 },
            ..ipcheck::Reply::default()
        },
    }
}

/// 经档案入口查出口的 IPv4 地址，失败重试一次。每次失败都记日志，便于排查偶发的激活失败
fn probe_exit(
    settings: &Settings,
    proxy_port: u16,
    stage: &'static str,
) -> Result<Ipv4Addr, Error> {
    let fail = |e: ureq::Error| Error::Exit(format!("无法通过档案线路访问检测服务：{e}"));
    let agent = agent(settings, proxy_port, false).map_err(fail)?;
    let request = || {
        agent
            .get(&settings.exit_url)
            .call()?
            .body_mut()
            .read_to_string()
    };
    let failed = |attempt: u8, error: &ureq::Error| {
        let failed = event(
            Level::Warn,
            "exit",
            "exit_check_attempt_failed",
            "A request for the exit address failed",
        );
        let mut failed = failed
            .code(journal::fetch_class(error))
            .detail("stage", stage)
            .detail("attempt", attempt);
        if let ureq::Error::StatusCode(code) = error {
            failed = failed.detail("http_status", *code);
        }
        // 断网时隔一分钟就有一次
        settings.log.repeat(failed);
    };
    let text = match request() {
        Ok(text) => text,
        Err(first) => {
            failed(1, &first);
            match request() {
                Ok(text) => {
                    let recovered = event(
                        Level::Info,
                        "exit",
                        "exit_check_recovered",
                        "The exit address was read on the second attempt",
                    );
                    settings.log.record(recovered.detail("stage", stage));
                    text
                }
                Err(second) => {
                    failed(2, &second);
                    return Err(Error::Exit(format!(
                        "无法通过档案线路访问检测服务：首次尝试：{first}；重试：{second}"
                    )));
                }
            }
        }
    };
    let invalid = |code: &'static str| {
        let invalid = event(
            Level::Warn,
            "exit",
            "exit_check_invalid",
            "The check service did not return an IPv4 address",
        );
        settings
            .log
            .repeat(invalid.code(code).detail("stage", stage));
    };
    match text.trim().parse() {
        Ok(IpAddr::V4(ip)) => Ok(ip),
        Ok(IpAddr::V6(ip)) => {
            invalid("ipv6");
            Err(Error::Exit(format!("出口不是 IPv4 地址：{ip}")))
        }
        Err(_) => {
            invalid("not_an_ip");
            Err(Error::Exit("检测服务没有返回 IP 地址".into()))
        }
    }
}

/// 档案目录只允许当前用户访问，里面的配置含有密钥和节点凭据
pub(crate) fn protect(dir: &Path) -> Result<(), Error> {
    fs::create_dir_all(dir).map_err(core_error)?;
    let user = format!("{}\\{}", env("USERDOMAIN")?, env("USERNAME")?);
    let output = Command::new("icacls")
        .arg(dir)
        .args(["/inheritance:r", "/grant:r", &format!("{user}:(OI)(CI)F")])
        // 有的系统会给新目录直接加上 SYSTEM 和管理员的权限，不算继承，要单独去掉
        .args(["/remove:g", "*S-1-5-18", "*S-1-5-32-544"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(core_error)?;
    if output.status.success() {
        Ok(())
    } else {
        Err(Error::Config("无法限制运行目录的访问权限".into()))
    }
}

/// 启动时清掉上次留下的临时文件。上次的受管终端和测延迟内核已随上次的 IOSwitch 结束，
/// 不会还在用。旧版本把它们放在 `latency/` 和档案目录里，一起清掉
pub fn clear_temp(settings: &Settings) {
    let _ = fs::remove_dir_all(&settings.temp_dir);
    let _ = fs::remove_dir_all(settings.runtime_dir.with_file_name("latency"));
    let profiles = fs::read_dir(&settings.runtime_dir).into_iter().flatten();
    for profile in profiles.flatten() {
        for file in fs::read_dir(profile.path()).into_iter().flatten().flatten() {
            let name = file.file_name();
            let name = name.to_string_lossy();
            if name.starts_with("ioswitch-") && name.ends_with(".sh") {
                let _ = fs::remove_file(file.path());
            }
        }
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

fn not_active() -> Error {
    Error::Command("当前没有激活的档案".into())
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use ioswitch_log::Log;

    use super::{
        Host, canonical_proxy_type, percent_encode, provider_error_class, read_output,
        subscription::Recorder,
    };

    #[test]
    fn host_puts_command_where_asked() {
        let host = |args: &[&str]| Host {
            program: "t.exe".into(),
            args: args.iter().map(|arg| (*arg).into()).collect(),
        };
        let command = || vec!["pwsh".into(), "-NoExit".into()];
        assert_eq!(
            host(&["start", "--", "{command}", "--x"]).args(command()),
            ["start", "--", "pwsh", "-NoExit", "--x"]
        );
        assert_eq!(host(&["-e"]).args(command()), ["-e", "pwsh", "-NoExit"]);
        assert_eq!(host(&[]).args(command()), ["pwsh", "-NoExit"]);
    }

    #[test]
    fn download_diagnostics_keep_only_the_failure_class() {
        for (message, class) in [
            (
                "Get https://example.invalid/token: context deadline exceeded",
                "request_timeout",
            ),
            ("context deadline exceeded", "body_timeout"),
            (
                "context deadline exceeded (Client.Timeout or context cancellation while reading body)",
                "body_timeout",
            ),
            (
                "Get https://example.invalid/token: net/http: TLS handshake timeout",
                "tls_timeout",
            ),
            (
                "Get https://example.invalid/token: x509: certificate signed by unknown authority",
                "certificate",
            ),
            ("429 Too Many Requests", "http_429"),
            ("yaml: line 2: secret", "parse"),
            ("token=secret", "unknown"),
        ] {
            let line =
                format!("level=error msg=\"[Provider] profile-provider-1 pull error: {message}\"");
            assert_eq!(provider_error_class(&line), class);
        }
    }

    /// 验收时写出来的内核输出里也没有订阅地址
    #[test]
    fn core_output_for_tests_hides_subscriptions_and_keeps_dns_and_routes() {
        let lines = concat!(
            "level=error msg=\"Get https://example.invalid/private-path?token=secret: EOF\"\n",
            "level=warning msg=\"[Provider] parse error with private-contents\"\n",
            "[TCP] --> 1.1.1.1:443 using profile-proxy\n",
            "[DNS] resolve example.test A from https://1.1.1.1/dns-query\n"
        );
        let mut kept = vec![];
        let log = Log::off();
        let recorder = Recorder::new(log.clone(), super::Route::default());
        read_output(lines.as_bytes(), Some(&mut kept), &recorder, &log, |_| {});
        let kept = String::from_utf8(kept).unwrap();
        assert!(!kept.contains("private") && !kept.contains("secret"));
        assert!(kept.contains("using profile-proxy") && kept.contains("https://1.1.1.1/dns-query"));
    }

    #[test]
    fn canonical_proxy_type_matches_mihomo_runtime_names() {
        for (configured, runtime) in [
            ("socks5", "Socks5"),
            ("http", "Http"),
            ("ss", "Shadowsocks"),
            ("vmess", "Vmess"),
            ("vless", "Vless"),
            ("trojan", "Trojan"),
            ("wireguard", "WireGuard"),
            ("hysteria2", "Hysteria2"),
            ("anytls", "AnyTLS"),
        ] {
            assert_eq!(
                canonical_proxy_type(configured),
                canonical_proxy_type(runtime),
                "{configured} / {runtime}"
            );
        }
    }

    #[test]
    fn direct_and_unknown_proxy_types_are_not_accepted() {
        for kind in [
            "direct", "Direct", "reject", "Reject", "fallback", "unknown",
        ] {
            assert!(canonical_proxy_type(kind).is_none(), "{kind}");
        }
    }

    #[test]
    fn percent_encodes_dns_query_name() {
        assert_eq!(percent_encode("registry.npmjs.org"), "registry.npmjs.org");
        assert_eq!(percent_encode("a b.test"), "a%20b.test");
        assert_eq!(percent_encode("x&y=1"), "x%26y%3D1");
    }
}
