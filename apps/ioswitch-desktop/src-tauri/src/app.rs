//! 桌面应用的档案管理和前端调用的 Tauri 命令。

mod changes;

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    io::{self, Write as _},
    net::Ipv4Addr,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use ioswitch_log::{Level, Log, Operation, Options, Outcome, Running, Value};
use ioswitch_terminal::{
    erase, fence,
    process::{Refused, current_elevated},
};
use serde::{Deserialize, Serialize};
#[cfg(not(feature = "desktop-e2e"))]
use tauri::Manager as _;
use tauri::{AppHandle, State, WebviewWindow};
use tauri_plugin_dialog::DialogExt;
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

use crate::{
    accounts::{Account, BrowserEntry, Platform, Reopen, WebFailure, check_folder},
    badge,
    browser::Browser,
    browser::files,
    cli, lan, links,
    network::{
        self, App, Manager, Profile, Settings, State as NetworkState, Status, Traffic, clash,
        journal, language, latency, reason::Reason, zone::changed,
    },
    notice::Board,
    outside::Outside,
    proxies::{Importable, Loaded, Proxy, ProxyInfo, Verge},
    quota::{Quota, Quotas},
    terminals::{self, Finder, Found, Window},
    usage::Books,
};

/// 档案文件被别的程序占着时最多等多久
const READABLE: Duration = Duration::from_secs(3);
/// 档案名最多 20 个英文或 10 个中文
const PROFILE_NAME_LIMIT: usize = 20;

/// 例如 `10.0.19045`
fn windows_version() -> String {
    use windows_sys::{
        Wdk::System::SystemServices::RtlGetVersion,
        Win32::System::SystemInformation::OSVERSIONINFOW,
    };
    let mut info = OSVERSIONINFOW {
        dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32,
        ..Default::default()
    };
    // SAFETY: 结构体写明了自己的大小
    unsafe { RtlGetVersion(&mut info) };
    format!(
        "{}.{}.{}",
        info.dwMajorVersion, info.dwMinorVersion, info.dwBuildNumber
    )
}

/// 英文、数字和半角符号算 1，中文和别的都算 2。界面 dom.ts 里的算法要一样
fn name_width(name: &str) -> usize {
    name.chars().map(|c| if c.is_ascii() { 1 } else { 2 }).sum()
}

#[derive(Clone, Serialize)]
pub struct AppEntry {
    pub id: String,
    pub name: String,
    pub available: bool,
    pub reason: Option<String>,
}

/// 档案的名字和编号固定，节点可以随时换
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
    #[serde(default)]
    pub accounts: Vec<Account>,
    /// 默认 CLI 账号的编号，终端里的 `codex` 用它的数据
    #[serde(default)]
    pub cli: Option<String>,
    /// 同上，`agy` 用的
    #[serde(default)]
    pub gemini_cli: Option<String>,
    /// 同上，`claude` 用的
    #[serde(default)]
    pub claude_cli: Option<String>,
}

#[derive(Clone, Serialize)]
pub struct Snapshot {
    pub manager: NetworkState,
    pub profiles: Vec<SavedProfile>,
    /// 正在使用的档案。停止后仍指向它，方便再次激活
    pub current: Option<String>,
    pub proxies: Vec<ProxyInfo>,
    pub importable: Vec<Importable>,
    pub core_file: String,
    pub core_available: bool,
    pub apps: Vec<AppEntry>,
    /// 打开软件后正在自动启动上次的档案
    pub resuming: bool,
    /// 设置页的终端，顺序和“终端”菜单一致
    pub shells: Vec<ShellSettings>,
    /// 从托盘退出前先确认
    pub confirm_quit: bool,
    /// 断网保护装好了、规则都在。查的是 Windows 里的规则，真拦不拦得住要打开应用时才试
    pub fence: bool,
    /// 「Claude防护」开着没有，还没装过是 None，界面会请用户授权。
    /// 查的是 Windows 里的规则，不另外保存
    pub block_claude: Option<bool>,
    /// 填过 ipapi.is 密钥时是它的后四位，供核对；短于 8 位时为空字符串。没填是 None
    pub ipapi_key_tail: Option<String>,
    /// 网页版可以用的浏览器
    pub browsers: Vec<BrowserEntry>,
    pub webrtc_guard: bool,
    /// 网页版和终端的语言跟随出口地区
    pub follow_language: bool,
    /// 网页版拒绝广告和跟踪的域名
    pub block_trackers: bool,
    /// Windows 的时区跟随出口，`timezone_failed` 是没能改
    pub follow_timezone: bool,
    pub timezone_failed: bool,
    /// Windows 现在的时区和出口的一不一样，还不知道出口的时区时为空
    pub timezone_matches: Option<bool>,
    /// Windows 的语言跟随出口，`system_language_failed` 是没能改
    pub follow_system_language: bool,
    pub system_language_failed: bool,
    /// 浏览器数据的存放位置，`browsers_moved` 是用户自己选的
    pub browsers_dir: String,
    pub browsers_moved: bool,
    /// 自动打开时没能打开的网页版
    pub web_failures: Vec<WebFailure>,
    /// 终端里打开的网页，等用户选账号
    pub link: Option<links::Pending>,
    /// 局域网里信任的设备
    pub trusted: Vec<lan::Device>,
    /// 终端或桌面应用要连局域网里的一台设备，等用户决定
    pub lan: Option<lan::Ask>,
    /// 最近一次拦下从外面打开的桌面应用
    pub outside: Option<Outside>,
    pub guard_chatgpt: bool,
    pub guard_antigravity: bool,
    pub guard_claude: bool,
    /// GPT 账号的邮箱、套餐和额度
    pub quotas: HashMap<String, Quota>,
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
    pub(crate) profiles_file: PathBuf,
    core_file: PathBuf,
    apps: Vec<AppTarget>,
    /// 找终端窗口用的程序。需要同时持有时先锁 `inner`
    finder: Mutex<Finder>,
    /// 电脑上找到的 PowerShell，能用的在前
    powershells: Vec<ShellVersion>,
    /// 启动档案和更新它的节点互斥。需要同时持有时先锁它，再锁 `inner`
    pub(crate) line: Mutex<()>,
    /// 用到浏览器数据时拿读锁，换存放位置时拿写锁
    pub(crate) web_data: RwLock<()>,
    /// 建和删账号的 Codex 数据互斥，见 `use_codex`
    pub(crate) codex: Mutex<()>,
    pub(crate) uses: Mutex<cli::Uses>,
    /// 网页版里最近一次点的「打开应用」
    pub(crate) app_link: Mutex<Option<(String, Instant)>>,
    /// 各账号的额度。需要同时持有时先锁 `inner`
    pub(crate) quotas: Mutex<Quotas>,
    /// 各账号的用量。需要同时持有时先锁 `inner`
    pub(crate) usage: Mutex<Books>,
    pub(crate) inner: Mutex<Inner>,
    /// 把主窗口显示到前面。测试里没有窗口
    pub(crate) show: OnceLock<Box<dyn Fn() + Send + Sync>>,
    /// 正常退出时用它说明不是崩溃
    running: OnceLock<Running>,
    /// 设成真就不再记被拦下的直连
    blocked: OnceLock<Arc<AtomicBool>>,
    /// 各个代理的订阅连续更新失败了几次
    pub(crate) streaks: journal::Streaks,
    opened: Instant,
    /// 收在托盘时的弹窗
    pub(crate) notices: Board,
    /// 用户决定了信不信任一台设备，和 `inner` 一起用
    pub(crate) decided: Condvar,
}

pub(crate) struct Inner {
    log: Log,
    pub saved: Saved,
    pub loaded: HashMap<String, Loaded>,
    /// 上次查到的终端设置。快照每秒都取，不能每次都去看硬盘
    pub shells: Vec<ShellSettings>,
    pub verge: Verge,
    /// 内核正在使用的线路，没有运行时为空
    pub active: Option<Line>,
    /// 正在下载的代理
    pub updating: HashSet<String>,
    pub delays: HashMap<String, BTreeMap<String, Option<u32>>>,
    /// 正在测延迟的代理
    pub measuring: HashMap<String, Measuring>,
    pub resuming: bool,
    pub reopen: Reopen,
    pub web_failures: Vec<WebFailure>,
    pub web_seq: u64,
    pub links: links::Links,
    pub lan: lan::Lan,
    pub outside: Option<Outside>,
}

/// `all` 为假时只在测档案正在用的那个节点
pub(crate) struct Measuring {
    pub run: Arc<latency::Run>,
    pub all: bool,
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
    /// 用户对各个终端的设置。没设过的项自动选
    #[serde(default, skip_serializing_if = "ShellChoice::is_default")]
    pub powershell: ShellChoice,
    #[serde(default, skip_serializing_if = "ShellChoice::is_default")]
    pub cmd: ShellChoice,
    #[serde(default, skip_serializing_if = "ShellChoice::is_default")]
    pub git_bash: ShellChoice,
    /// 退出时勾了“不再提醒”，从托盘退出不再确认
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub quiet_quit: bool,
    /// 出口检查查 VPN、代理等标记用的 ipapi.is 密钥。不进快照
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ipapi_key: Option<String>,
    /// 关掉了网页版的 WebRTC 防护
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub webrtc_off: bool,
    /// 网页版和终端的语言不跟随出口地区
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub language_off: bool,
    /// 关掉了网页版的防广告跟踪
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub trackers_off: bool,
    /// Windows 的时区不跟随出口
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub timezone_off: bool,
    /// Windows 的语言跟随出口。会影响所有程序，用户打开才改
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub system_language: bool,
    /// 不拦从外面打开的 ChatGPT
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub chatgpt_free: bool,
    /// 不拦从外面打开的 Antigravity
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub antigravity_free: bool,
    /// 不拦从外面打开的 Claude
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub claude_free: bool,
    /// 用户选的浏览器数据位置，没选过时放在 IOSwitch 自己的目录里
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browsers_dir: Option<PathBuf>,
    /// 用户选的浏览器程序，没选过时自动找
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edge: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chrome: Option<PathBuf>,
    /// 局域网里信任的设备
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trusted: Vec<lan::Device>,
}

/// 设置页和“终端”菜单里的终端
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ShellId {
    Powershell,
    Cmd,
    GitBash,
}

impl ShellId {
    const ALL: [Self; 3] = [Self::Powershell, Self::Cmd, Self::GitBash];

    /// 和 `AppTarget` 的 id 相同
    fn id(self) -> &'static str {
        match self {
            Self::Powershell => "powershell",
            Self::Cmd => "cmd",
            Self::GitBash => "git-bash",
        }
    }

    fn of(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|shell| shell.id() == id)
    }

    /// 标签页标题和设置页的名字
    pub fn title(self) -> &'static str {
        match self {
            Self::Powershell => "PowerShell",
            Self::Cmd => "Cmd",
            Self::GitBash => "Bash",
        }
    }

    pub fn from_kind(kind: network::Shell) -> Self {
        match kind {
            network::Shell::PowerShell => Self::Powershell,
            network::Shell::Cmd => Self::Cmd,
            network::Shell::Bash => Self::GitBash,
        }
    }

    fn kind(self) -> network::Shell {
        match self {
            Self::Powershell => network::Shell::PowerShell,
            Self::Cmd => network::Shell::Cmd,
            Self::GitBash => network::Shell::Bash,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShellChoice {
    /// shell 本体，例如 pwsh.exe
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<Window>,
    /// 选“其他”时的终端程序和它的参数，参数里用 `{command}` 代表要运行的命令
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub terminal_args: String,
}

impl ShellChoice {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// 电脑上找到的一个 PowerShell
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ShellVersion {
    pub name: &'static str,
    pub program: PathBuf,
}

/// 窗口菜单的一项
#[derive(Clone, Serialize)]
pub struct WindowEntry {
    pub id: Window,
    pub name: &'static str,
}

/// 界面上显示的设置，没设过的项是自动选的结果
#[derive(Clone, Serialize)]
pub struct ShellSettings {
    pub id: ShellId,
    pub name: &'static str,
    /// 找不到时为空
    pub program: String,
    /// 电脑上找到的几个版本，点“更改”时列出来。只有 PowerShell 有
    pub versions: Vec<ShellVersion>,
    /// 实际会用的窗口
    pub window: Window,
    /// 电脑上能用的窗口，按默认顺序，不含“其他”
    pub windows: Vec<WindowEntry>,
    /// 选过但现在找不到的窗口，这时 `window` 是自动换上的
    pub window_missing: Option<String>,
    /// 选“其他”时的终端程序，文件不在了就为空
    pub terminal: String,
    pub terminal_args: String,
}

/// 设置页每次只改其中几项
#[derive(Deserialize)]
pub struct ShellPatch {
    shell: ShellId,
    program: Option<String>,
    window: Option<Window>,
    terminal: Option<String>,
    terminal_args: Option<String>,
}

impl Saved {
    pub(crate) fn trusts(&self, ip: Ipv4Addr) -> bool {
        self.trusted.iter().any(|own| own.net.contains(ip))
    }

    /// 拦不拦从外面打开的这个平台的应用
    pub(crate) fn guards(&self, kind: Platform) -> bool {
        match kind {
            Platform::Gpt => !self.chatgpt_free,
            Platform::Gemini => !self.antigravity_free,
            Platform::Claude => !self.claude_free,
        }
    }

    /// 设置页里防护的开关，写日志用
    fn protections(&self) -> [(&'static str, bool); 5] {
        [
            ("webrtc", !self.webrtc_off),
            ("trackers", !self.trackers_off),
            ("outside_chatgpt", self.guards(Platform::Gpt)),
            ("outside_claude", self.guards(Platform::Claude)),
            ("outside_antigravity", self.guards(Platform::Gemini)),
        ]
    }

    /// 没有这个文件是第一次用。坏了的另存一份，换回上次打开时的：从空白开始的话，
    /// 之后一保存就把原来的盖掉，账号的登录还在，却再也对不上
    fn load(file: &Path, log: &Log) -> Self {
        // `[]` 也读得成一份空白的，不算
        let parse = |bytes: Vec<u8>| {
            let whole = bytes.trim_ascii_start().starts_with(b"{");
            whole.then(|| serde_json::from_slice::<Self>(&bytes).ok())?
        };
        let last = file.with_extension("json.last");
        let end = Instant::now() + READABLE;
        let bytes = loop {
            match fs::read(file) {
                Ok(bytes) => break Some(bytes),
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Self::default(),
                // 杀毒和备份软件可能正占着
                Err(_) if Instant::now() < end => thread::sleep(Duration::from_millis(50)),
                Err(_) => break None,
            }
        };
        if let Some(saved) = bytes.and_then(parse) {
            let _ = fs::copy(file, last);
            return saved;
        }
        let _ = fs::copy(file, file.with_extension("json.bad"));
        let saved = fs::read(last).ok().and_then(parse);
        let damaged = journal::runtime(
            Level::Error,
            "settings",
            "settings_damaged",
            "The settings file could not be read and the last good copy was used",
        );
        log.record(damaged.detail("last_copy_used", saved.is_some()));
        saved.unwrap_or_default()
    }

    pub fn save(&self, file: &Path) -> Result<(), String> {
        let text = serde_json::to_string_pretty(self).map_err(|error| error.to_string())?;
        let temp = file.with_extension("json.tmp");
        // 真的写进磁盘才换上。不然这时断电，换上的可能是空的
        fs::File::create(&temp)
            .and_then(|mut out| out.write_all(text.as_bytes()).and_then(|()| out.sync_all()))
            .and_then(|()| fs::rename(&temp, file))
            .map_err(|error| format!("无法保存档案：{error}"))
    }

    pub fn find(&self, id: &str) -> Result<&SavedProfile, String> {
        self.profiles
            .iter()
            .find(|profile| profile.id == id)
            .ok_or_else(|| "这个档案已经不存在".into())
    }

    /// 选过的程序卸载或删掉了就不算，改用自动找到的
    pub fn browser_program(&self, browser: Browser) -> Option<PathBuf> {
        let chosen = match browser {
            Browser::Edge => &self.edge,
            Browser::Chrome => &self.chrome,
        };
        chosen.clone().filter(|path| path.is_file())
    }

    pub fn browser_slot(&mut self, browser: Browser) -> &mut Option<PathBuf> {
        match browser {
            Browser::Edge => &mut self.edge,
            Browser::Chrome => &mut self.chrome,
        }
    }

    fn shell(&self, shell: ShellId) -> &ShellChoice {
        match shell {
            ShellId::Powershell => &self.powershell,
            ShellId::Cmd => &self.cmd,
            ShellId::GitBash => &self.git_bash,
        }
    }

    fn shell_mut(&mut self, shell: ShellId) -> &mut ShellChoice {
        match shell {
            ShellId::Powershell => &mut self.powershell,
            ShellId::Cmd => &mut self.cmd,
            ShellId::GitBash => &mut self.git_bash,
        }
    }

    pub fn find_mut(&mut self, id: &str) -> Result<&mut SavedProfile, String> {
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
        if name.is_empty() || name.chars().any(char::is_control) {
            return Err("请输入档案名".into());
        }
        if name_width(name) > PROFILE_NAME_LIMIT {
            return Err("档案名最多 20 个英文或 10 个中文".into());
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
        #[cfg(not(feature = "desktop-e2e"))]
        let (data_dir, default, clash_dir) = (
            app.path()
                .app_local_data_dir()
                .map_err(|error| error.to_string())?,
            std::env::var_os("IOSWITCH_SETTING").map(PathBuf::from),
            clash::data_dir(),
        );
        #[cfg(feature = "desktop-e2e")]
        let (data_dir, default, clash_dir) = (crate::fixture::directory(app)?, None, None);
        let runtime_dir = data_dir.join("mihomo");
        // 旧版本的运行目录，里面可能留有密钥
        let _ = fs::remove_dir_all(data_dir.join("runtime"));
        let core_file = find_core();
        let mut settings = Settings::new(core_file, runtime_dir, None);
        settings.log = Log::start(Options::new(data_dir.join("logs")));
        settings.cli = find_cli();
        settings.timeout = Duration::from_secs(15);
        settings.hide_console = cfg!(feature = "desktop-e2e");
        settings.node_rules = !cfg!(feature = "desktop-e2e");
        // 界面验收不看开发的电脑上的防护
        #[cfg(feature = "desktop-e2e")]
        {
            settings.claude_guard = Arc::new(|| Some(false));
        }
        #[cfg(not(feature = "desktop-e2e"))]
        {
            settings.zone = Some(Arc::new(ioswitch_terminal::zone::Keeper::new(
                data_dir.join("timezone.json"),
                Box::new(ioswitch_terminal::zone::System),
                std::env::current_exe().ok(),
            )));
            settings.language = Some(Arc::new(ioswitch_terminal::language::Keeper::new(
                data_dir.join("language.json"),
                Box::new(ioswitch_terminal::language::System),
                std::env::current_exe().ok(),
            )));
            settings.desktop.guard = network::Guard::Store;
            settings.antigravity.guard = network::Guard::Antigravity;
            settings.claude.guard = network::Guard::Claude;
            // 和 GPT 的 `.codex` 一样放在用户目录下，路径短。
            // 不能用 AppData\Local\IOSwitch，那是安装目录
            settings.accounts_dir = app
                .path()
                .home_dir()
                .ok()
                .map(|dir| dir.join(erase::FOLDER));
        }
        let core = Self::build(data_dir, default, clash_dir, settings);
        #[cfg(feature = "desktop-e2e")]
        let core = {
            let mut core = core;
            let state = Arc::get_mut(&mut core).ok_or("验收环境初始化失败")?;
            if let Some(app) = state
                .apps
                .iter_mut()
                .find(|app| app.id == "powershell")
                .and_then(|target| target.app.as_mut())
            {
                app.args = crate::fixture::shell_args()?;
            }
            core
        };
        core.begin();
        // 采集组件是整台电脑的，界面验收不连它
        if !cfg!(feature = "desktop-e2e") {
            core.watch_blocked();
        }
        core.update_early();
        core.take_links();
        core.serve_homes();
        core.take_app_links();
        core.watch_lan();
        core.stop_services_too();
        Ok(core)
    }

    /// 不依赖 Tauri，测试也从这里创建。`default` 是开发时第一次打开要导入的文件
    pub fn open(
        data_dir: PathBuf,
        default: Option<PathBuf>,
        clash_dir: Option<PathBuf>,
        settings: Settings,
    ) -> Result<Arc<Self>, String> {
        let core = Self::build(data_dir, default, clash_dir, settings);
        core.update_early();
        core.take_links();
        core.serve_homes();
        core.take_app_links();
        core.watch_lan();
        core.stop_services_too();
        Ok(core)
    }

    /// 线路连不上、查出是机场节点的问题时，内核可以让这里提前下载一次订阅
    fn update_early(self: &Arc<Self>) {
        let core = Arc::downgrade(self);
        self.manager.set_updater(Arc::new(move |profile: &str| {
            let Some(core) = core.upgrade() else {
                return false;
            };
            let proxy = {
                let inner = lock(&core.inner);
                match (&inner.active, &inner.saved.current) {
                    (Some(line), Some(current)) if current == profile => line.proxy.clone(),
                    _ => return false,
                }
            };
            core.update_proxy(&proxy).is_ok()
        }));
    }

    /// 绕过代理直连、被 Windows 拦下的写进日志
    fn watch_blocked(&self) {
        let log = self.manager.settings().log.clone();
        let mark = self.data_dir.join("blocked");
        let _ = self.blocked.set(network::blocked::watch(log, mark));
    }

    /// 受管终端里打开的网页交给账号网页版
    fn take_links(self: &Arc<Self>) {
        let core = Arc::downgrade(self);
        self.manager.set_linker(Arc::new(move |url: &str| {
            if let Some(core) = core.upgrade() {
                // 只有档案刚好停了才会失败，终端也随之关闭
                let _ = core.open_link(url);
            }
        }));
    }

    fn build(
        data_dir: PathBuf,
        default: Option<PathBuf>,
        clash_dir: Option<PathBuf>,
        mut settings: Settings,
    ) -> Arc<Self> {
        // 每次打开都查一遍：旧版本留下的和别的程序后来开的权限也要去掉。
        // 改不了时照常打开，这时文件和以前一样能用
        let _ = crate::private::tighten(&data_dir);
        // 日志一直留着，文件会越来越多，不让打开等它
        let logs = data_dir.join("logs");
        std::thread::spawn(move || crate::private::tighten_logs(&logs));
        settings.later = Some(data_dir.join("commands"));
        let profiles_file = data_dir.join("profiles.json");
        let saved = Saved::load(&profiles_file, &settings.log);
        let resuming = saved.resumable().is_some();
        let ipapi_key = saved.ipapi_key.clone();
        let powershells = powershells();
        // 上次被强制结束时留下的临时文件，可能含有凭据
        network::clear_temp(&settings);
        // 上次没来得及复原的时区
        if let Some(zone) = &settings.zone
            && zone.original().is_some()
        {
            let restored = zone.restore();
            let restored = changed("timezone_restored", "previous_run", &restored);
            settings.log.record(restored);
        }
        if let Some(keeper) = &settings.language
            && keeper.pending()
        {
            let restored = keeper.restore();
            let name = "language_restored";
            let restored = language::changed(keeper, name, "previous_run", &restored);
            settings.log.record(restored);
        }
        let follow_timezone = !saved.timezone_off;
        let (follow_language, system_language) = (!saved.language_off, saved.system_language);
        let block_trackers = !saved.trackers_off;
        let trusted = saved.trusted.iter().map(|own| own.net).collect();
        let core = Arc::new(Self {
            clash_dir,
            download_timeout: settings.download_timeout,
            profiles_file,
            core_file: settings.core.clone(),
            data_dir,
            apps: app_targets(&powershells),
            finder: Mutex::new(Finder::new()),
            powershells,
            line: Mutex::new(()),
            web_data: RwLock::new(()),
            codex: Mutex::new(()),
            uses: Mutex::default(),
            app_link: Mutex::default(),
            quotas: Mutex::default(),
            usage: Mutex::default(),
            inner: Mutex::new(Inner {
                log: settings.log.clone(),
                saved,
                loaded: HashMap::new(),
                shells: vec![],
                verge: Verge::default(),
                active: None,
                updating: HashSet::new(),
                delays: HashMap::new(),
                measuring: HashMap::new(),
                resuming,
                reopen: Reopen::default(),
                web_failures: vec![],
                web_seq: 0,
                links: links::Links::default(),
                lan: lan::Lan::default(),
                outside: None,
            }),
            show: OnceLock::new(),
            running: OnceLock::new(),
            blocked: OnceLock::new(),
            streaks: journal::Streaks::default(),
            opened: Instant::now(),
            notices: Board::default(),
            decided: Condvar::new(),
            manager: Manager::new(settings),
        });
        core.manager.set_ipapi_key(ipapi_key);
        let _ = core.manager.set_block_trackers(block_trackers);
        let _ = core.manager.set_trusted(trusted);
        let _ = core.manager.follow_timezone(follow_timezone);
        core.manager.follow_language(follow_language);
        let _ = core.manager.follow_system_language(system_language);
        core.sweep_accounts();
        // 账号的登录就在里面。文件很多，平时只看一眼，真有别的账户能读才在后台逐个收回
        crate::private::evict(&core.browsers_root(&lock(&core.inner).saved));
        {
            let mut inner = lock(&core.inner);
            let proxies = inner.saved.proxies.clone();
            for proxy in proxies {
                let loaded = core.load_proxy(&proxy);
                inner.loaded.insert(proxy.id, loaded);
            }
            core.check_shells(&mut inner);
        }
        core.sync_proxies();
        core.seed_proxies(default.as_deref());
        core.update_known_proxies();
        core
    }

    /// 内核管理器。不经 Tauri 命令暴露给界面
    pub fn network(&self) -> &Manager {
        &self.manager
    }

    fn update_known_proxies(&self) {
        self.manager
            .update_known_proxies(network::known_proxy_ports(&self.proxy_ports()));
    }

    pub fn snapshot(&self) -> Snapshot {
        self.sync_proxies();
        self.record_exit();
        let mut manager = self.manager.state();
        // 界面验收不能给开发的电脑装上，当成用户关掉的，免得弹窗挡住
        let own = cfg!(feature = "desktop-e2e").then_some(false);
        let block_claude = fence::claude_blocked().or(own);
        let inner = lock(&self.inner);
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
            core_file: self.core_file.display().to_string(),
            core_available: self.core_file.is_file(),
            profiles: inner.saved.profiles.clone(),
            current: inner.saved.current.clone(),
            apps: self
                .apps
                .iter()
                .map(|target| self.app_info(target, &inner.saved))
                .collect(),
            resuming: inner.resuming,
            shells: inner.shells.clone(),
            confirm_quit: !inner.saved.quiet_quit,
            fence: fence::installed().unwrap_or(false),
            block_claude,
            ipapi_key_tail: inner.saved.ipapi_key.as_deref().map(|key| {
                let chars: Vec<char> = key.chars().collect();
                if chars.len() >= 8 {
                    chars[chars.len() - 4..].iter().collect()
                } else {
                    String::new()
                }
            }),
            browsers: Self::browser_entries(&inner.saved),
            webrtc_guard: !inner.saved.webrtc_off,
            follow_language: !inner.saved.language_off,
            block_trackers: !inner.saved.trackers_off,
            follow_timezone: !inner.saved.timezone_off,
            timezone_failed: self.manager.timezone_failed(),
            timezone_matches: self.manager.timezone_matches(),
            follow_system_language: inner.saved.system_language,
            system_language_failed: self.manager.system_language_failed(),
            browsers_dir: self.browsers_root(&inner.saved).display().to_string(),
            browsers_moved: inner.saved.browsers_dir.is_some(),
            web_failures: inner.web_failures.clone(),
            link: inner.links.pending.clone(),
            trusted: inner.saved.trusted.clone(),
            lan: inner.lan.asks.first().cloned(),
            outside: inner.outside,
            guard_chatgpt: inner.saved.guards(Platform::Gpt),
            guard_antigravity: inner.saved.guards(Platform::Gemini),
            guard_claude: inner.saved.guards(Platform::Claude),
            quotas: lock(&self.quotas).shown.clone(),
        }
    }

    pub fn confirm_quit(&self) -> bool {
        !lock(&self.inner).saved.quiet_quit
    }

    pub fn set_confirm_quit(&self, on: bool) -> Result<(), String> {
        let mut inner = lock(&self.inner);
        if inner.saved.quiet_quit == !on {
            return Ok(());
        }
        inner.edit(&self.profiles_file, |saved| {
            saved.quiet_quit = !on;
            Ok(())
        })
    }

    /// Windows 和终端的时区跟不跟随出口。没改成就保持原样
    pub fn set_follow_timezone(&self, on: bool) -> Result<(), String> {
        if self.manager.follow_timezone(on).is_err() {
            // 本来就开着的是重试，仍然开着，界面继续提示没改成
            if on && lock(&self.inner).saved.timezone_off {
                let _ = self.manager.follow_timezone(false);
            }
            return Err("没能改 Windows 的时区，请重试".into());
        }
        lock(&self.inner).edit(&self.profiles_file, |saved| {
            saved.timezone_off = !on;
            Ok(())
        })
    }

    /// Windows 的语言跟不跟随出口。没改成就保持原样
    pub fn set_follow_system_language(&self, on: bool) -> Result<(), String> {
        if self.manager.follow_system_language(on).is_err() {
            // 本来就开着的是重试，仍然开着，界面继续提示没改成
            if on && !lock(&self.inner).saved.system_language {
                let _ = self.manager.follow_system_language(false);
            }
            return Err("没能改 Windows 的语言，请重试".into());
        }
        lock(&self.inner).edit(&self.profiles_file, |saved| {
            saved.system_language = on;
            Ok(())
        })
    }

    /// 保存 ipapi.is 密钥。档案正在运行时马上用新密钥查风险标记
    pub fn set_ipapi_key(&self, key: &str) -> Result<(), String> {
        let key = key.trim();
        if key.is_empty() {
            return Err("先填入密钥".into());
        }
        // 密钥会拼进请求地址，只认字母、数字和连字符
        if key.len() > 64
            || !key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err("密钥格式不对，请从 ipapi.is 复制完整的密钥".into());
        }
        self.store_ipapi_key(Some(key.to_owned()))
    }

    /// 删除 ipapi.is 密钥。正在运行的档案的风险标记那一行换回填写框
    pub fn clear_ipapi_key(&self) -> Result<(), String> {
        self.store_ipapi_key(None)
    }

    fn store_ipapi_key(&self, key: Option<String>) -> Result<(), String> {
        lock(&self.inner).edit(&self.profiles_file, |saved| {
            saved.ipapi_key = key.clone();
            Ok(())
        })?;
        self.manager.set_ipapi_key(key);
        // 只补查风险标记，别的结果不动
        self.manager.recheck_security();
        Ok(())
    }

    /// 用户选了终端的位置就算可用，找不到等打开时再说
    fn app_info(&self, target: &AppTarget, saved: &Saved) -> AppEntry {
        let mut info = target.info();
        if ShellId::of(target.id).is_some_and(|shell| saved.shell(shell).program.is_some()) {
            info.available = true;
            info.reason = None;
        }
        info
    }

    fn shell_program(&self, shell: ShellId, choice: &ShellChoice) -> Option<PathBuf> {
        choice.program.clone().or_else(|| {
            self.apps
                .iter()
                .find(|target| target.id == shell.id())
                .and_then(|target| target.app.as_ref())
                .map(|app| app.program.clone())
        })
    }

    /// 这种终端能用的窗口。用户选的终端程序还在时排在最后，不会被自动选中
    fn windows(&self, shell: ShellId, program: Option<&Path>, choice: &ShellChoice) -> Vec<Found> {
        let mut found = lock(&self.finder).windows(shell, program);
        if let Some(terminal) = choice
            .terminal
            .as_ref()
            .filter(|path| terminals::exists(path))
        {
            found.push(Found {
                window: Window::Custom,
                program: Some(terminal.clone()),
            });
        }
        found
    }

    /// 重新找电脑上装了哪些终端窗口。会读 PATH 里的每个目录，有连不上的网络盘时可能要等一会儿
    pub fn find_windows(&self) {
        let finder = Finder::new();
        *lock(&self.finder) = finder;
        self.check_shells(&mut lock(&self.inner));
    }

    /// 核对找到过的窗口还在不在，记下来给快照用
    fn check_shells(&self, inner: &mut Inner) {
        inner.shells = ShellId::ALL
            .map(|shell| self.shell_settings(shell, inner.saved.shell(shell)))
            .to_vec();
    }

    fn shell_settings(&self, shell: ShellId, choice: &ShellChoice) -> ShellSettings {
        let shown = |path: Option<&PathBuf>| path.map(|path| path.display().to_string());
        let program = self.shell_program(shell, choice);
        let found = self.windows(shell, program.as_deref(), choice);
        let windows = found
            .iter()
            .filter(|item| item.window != Window::Custom)
            .map(|item| WindowEntry {
                id: item.window,
                name: item.window.name(),
            })
            .collect();
        let terminal = found
            .iter()
            .find(|item| item.window == Window::Custom)
            .and_then(|item| item.program.clone());
        let window = terminals::choose(found, choice.window).window;
        let missing = choice.window.filter(|chosen| *chosen != window);
        ShellSettings {
            id: shell,
            name: shell.title(),
            program: shown(program.as_ref()).unwrap_or_default(),
            versions: match shell {
                ShellId::Powershell => self.powershells.clone(),
                _ => vec![],
            },
            window,
            windows,
            window_missing: missing.map(|chosen| match (chosen, &choice.terminal) {
                (Window::Custom, Some(terminal)) => terminal.file_name().map_or_else(
                    || terminal.display().to_string(),
                    |name| name.to_string_lossy().into_owned(),
                ),
                _ => chosen.name().into(),
            }),
            terminal: shown(terminal.as_ref()).unwrap_or_default(),
            terminal_args: choice.terminal_args.clone(),
        }
    }

    pub fn set_shell(&self, patch: ShellPatch) -> Result<(), String> {
        let mut inner = lock(&self.inner);
        let mut choice = inner.saved.shell(patch.shell).clone();
        if let Some(program) = patch.program {
            choice.program = Some(existing(&program)?);
        }
        if let Some(terminal) = patch.terminal {
            choice.terminal = Some(existing(&terminal)?);
        }
        if let Some(args) = patch.terminal_args {
            choice.terminal_args = args.trim().into();
        }
        if let Some(window) = patch.window {
            let program = self.shell_program(patch.shell, &choice);
            let found = self.windows(patch.shell, program.as_deref(), &choice);
            if found.iter().all(|item| item.window != window) {
                // 菜单打开后才卸载的，别再列着
                self.check_shells(&mut inner);
                return Err(match window {
                    Window::Custom => "先选择终端程序".into(),
                    _ => format!("没有找到 {}，请换一种窗口", window.name()),
                });
            }
            choice.window = Some(window);
        }
        inner.edit(&self.profiles_file, |saved| {
            *saved.shell_mut(patch.shell) = choice;
            Ok(())
        })?;
        self.check_shells(&mut inner);
        Ok(())
    }

    /// 请求管理员确认，装上断网保护
    pub fn install_fence(&self) -> Result<(), String> {
        let trusted = lock(&self.inner).saved.trusted.clone();
        let nets: Vec<_> = trusted.iter().map(|own| own.net).collect();
        let user = ioswitch_terminal::process::user_sid().ok();
        let result = fence::request_install(self.cli()?, true, user.as_deref(), &nets);
        let installed = journal::security(
            Level::Info,
            "fence",
            "fence_install",
            "The user was asked to install the network fence",
        );
        let log = &self.manager.settings().log;
        log.record(journal::confirmed(installed, &result));
        result.map_err(|refused| match refused {
            Refused::Cancelled => "没有管理员确认，断网保护没有安装".into(),
            Refused::Failed(_) => "断网保护没有装上，请重试".into(),
        })
    }

    /// 请求管理员确认，打开或关掉「Claude防护」。Claude 桌面应用要靠它，开着时不让关
    pub fn set_block_claude(&self, on: bool) -> Result<(), String> {
        if !on && self.claude_open() {
            return Err("请先关掉打开着的 Claude 桌面应用".into());
        }
        let result = fence::request_block_claude(self.cli()?, on);
        let changed = journal::security(
            Level::Info,
            "claude_guard",
            "claude_guard_change",
            "The user was asked to change the Claude guard",
        );
        let log = &self.manager.settings().log;
        log.record(journal::confirmed(changed.detail("on", on), &result));
        result.map_err(|refused| match refused {
            Refused::Cancelled => "没有管理员确认，没有更改".into(),
            Refused::Failed(_) => "没有改成，请重试".into(),
        })
    }

    /// 有账号的 Claude 桌面应用开着，或者正在打开
    pub(crate) fn claude_open(&self) -> bool {
        let open = self.manager.state().desktop;
        let inner = lock(&self.inner);
        let mut accounts = inner.saved.profiles.iter().flat_map(|item| &item.accounts);
        accounts.any(|account| {
            account.kind == Platform::Claude && open.iter().any(|own| own.account == account.id)
        })
    }

    pub(crate) fn cli(&self) -> Result<&Path, String> {
        let cli = self.manager.settings().cli.as_deref();
        cli.ok_or_else(|| "缺少 ioswitch.exe，请重新安装 IOSwitch".into())
    }

    /// 按设置打开受管终端。`cwd` 是 CLI 发起命令时的目录，桌面菜单打开时用用户目录
    pub fn launch_shell(&self, shell: ShellId, cwd: Option<PathBuf>) -> Result<u32, String> {
        let target = self
            .apps
            .iter()
            .find(|target| target.id == shell.id())
            .ok_or_else(|| format!("未知应用 {}", shell.id()))?;
        self.launch_shell_with(shell, target, cwd)
    }

    fn launch_shell_with(
        &self,
        shell: ShellId,
        target: &AppTarget,
        cwd: Option<PathBuf>,
    ) -> Result<u32, String> {
        let (choice, node) = {
            let mut inner = lock(&self.inner);
            // 选过的窗口可能刚卸载，打开后要说明换成了哪个
            self.check_shells(&mut inner);
            let node = inner.active.as_ref().map(|line| line.node.clone());
            (inner.saved.shell(shell).clone(), node)
        };
        let mut app = target.app.clone().unwrap_or_else(|| App {
            name: target.name.into(),
            program: PathBuf::new(),
            args: default_args(shell),
            cwd: None,
            console: true,
        });
        app.program = self.shell_program(shell, &choice).ok_or_else(|| {
            let gap = if target.name.is_ascii() { " " } else { "" };
            format!("没有找到{gap}{}，请在设置里选择它的位置", target.name)
        })?;
        existing(&app.program.to_string_lossy())?;
        // 选过的窗口不在了就用默认的，界面会说明换成了哪个
        let found = self.windows(shell, Some(&app.program), &choice);
        let host = terminals::host(
            terminals::choose(found, choice.window),
            shell,
            &app.program,
            node.as_deref(),
            &choice.terminal_args,
        );
        app.cwd = cwd
            .or(app.cwd.take())
            .or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from));
        self.manager
            .launch_terminal(
                &app,
                shell.kind(),
                host.as_ref(),
                node.as_deref().map(badge::prompt).as_deref(),
            )
            .map_err(|error| error.to_string())
    }

    /// 新建档案只保存，不启动内核。没有档案在运行时把它设为当前档案
    pub fn create_profile(&self, name: &str, proxy: &str, node: &str) -> Result<String, String> {
        let running = self.is_running();
        let (id, source) = {
            let mut inner = lock(&self.inner);
            let source = inner.find_node(proxy, node)?;
            let id = new_record_id();
            inner.edit(&self.profiles_file, |saved| {
                let name = saved.check_name(name, None)?;
                saved.profiles.push(SavedProfile {
                    id: id.clone(),
                    name,
                    proxy: proxy.into(),
                    node: node.into(),
                    activated: false,
                    accounts: vec![],
                    cli: None,
                    gemini_cli: None,
                    claude_cli: None,
                });
                if !running {
                    saved.current = Some(id.clone());
                }
                Ok(())
            })?;
            (id, source)
        };
        self.save_base(&id, &source, node);
        Ok(id)
    }

    pub fn rename_profile(&self, id: &str, name: &str) -> Result<(), String> {
        lock(&self.inner).edit(&self.profiles_file, |saved| {
            let name = saved.check_name(name, Some(id))?;
            saved.find_mut(id)?.name = name;
            Ok(())
        })
    }

    /// 删除正在使用的档案时先停止它。它下面账号的浏览器数据一起删除
    pub fn delete_profile(&self, id: &str) -> Result<(), String> {
        let current = {
            let inner = lock(&self.inner);
            inner.saved.find(id)?;
            inner.saved.current.as_deref() == Some(id)
        };
        if current {
            self.stop()?;
        }
        let _data = self.use_web_data();
        let _codex = self.use_codex();
        let gone = self.retire_accounts(id)?;
        let removed = lock(&self.inner).edit(&self.profiles_file, |saved| {
            saved.profiles.retain(|profile| profile.id != id);
            if current {
                saved.current = None;
            }
            Ok(())
        });
        if let Err(error) = removed {
            gone.iter().for_each(|dir| files::unretire(dir));
            return Err(error);
        }
        self.prune_account_stats();
        self.manager.forget(id);
        for dir in gone {
            // 没删完的下次打开软件时接着删
            let _ = files::delete(&dir);
        }
        self.sweep_cowork();
        Ok(())
    }

    /// 选好节点就留一份底稿，之后来源变了也能激活。解析不了时留到激活时再报错
    fn save_base(&self, id: &str, proxy: &Proxy, node: &str) {
        if let Ok(chain) = self.resolve(proxy, node) {
            let _ = self.manager.save_base(id, &chain);
        }
    }

    /// 更换档案的代理和节点。档案正在使用时会停掉应用，用新线路重新启动内核
    pub fn set_line(self: &Arc<Self>, id: &str, proxy: &str, node: &str) -> Result<(), String> {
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
            inner.edit(&self.profiles_file, |saved| {
                let target = saved.find_mut(id)?;
                target.proxy = proxy.into();
                target.node = node.into();
                Ok(())
            })?;
            source
        };
        self.manager.reset_line(id);
        self.save_base(id, &source, node);
        Ok(())
    }

    /// 激活档案，使用它当前选择的节点
    pub fn activate(self: &Arc<Self>, id: &str) -> Result<(), String> {
        self.start(id, None)
    }

    /// 打开软件后启动上次使用的档案。只启动激活过的，失败时页面显示原因并可重试
    pub fn resume(self: &Arc<Self>) {
        let _operation = Operation::new("startup").enter();
        let target = lock(&self.inner).saved.resumable().cloned();
        if let Some(profile) = target
            && let Err(error) = self.start(&profile.id, None)
        {
            let failed = journal::runtime(
                Level::Warn,
                "profile",
                "profile_not_resumed",
                "The last used profile could not be started when IOSwitch opened",
            );
            let failed = Reason::of(&error).describe(journal::of(failed, &profile.id));
            let log = &self.manager.settings().log;
            log.record(failed.outcome(Outcome::Failed));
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

    fn start(self: &Arc<Self>, id: &str, line: Option<(&str, &str)>) -> Result<(), String> {
        let _line = lock(&self.line);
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
        {
            let mut inner = lock(&self.inner);
            inner.edit(&self.profiles_file, |saved| {
                // 解析期间代理可能刚被删掉
                saved.proxy(&target.proxy)?;
                let profile = saved.find_mut(id)?;
                profile.proxy = target.proxy.clone();
                profile.node = target.node.clone();
                saved.current = Some(id.into());
                Ok(())
            })?;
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
            proxy: Some(target.proxy.clone()),
        };
        self.note_open_web(id, line.is_some(), saved.current.as_deref() == Some(id));
        self.manager
            .activate(&profile, &[])
            .map_err(|e| e.to_string())?;
        let mut inner = lock(&self.inner);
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
        drop(inner);
        self.reopen_web();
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

    /// 重新检查当前出口和 DNS 的地区，不影响正在运行的应用
    pub fn recheck(&self) -> Result<(), String> {
        self.manager.recheck().map_err(|error| error.to_string())
    }

    pub fn stop(&self) -> Result<(), String> {
        self.record_exit();
        self.forget_open_web();
        let result = self.manager.stop().map_err(|error| error.to_string());
        lock(&self.inner).active = None;
        result
    }

    pub fn shutdown(&self) {
        let _operation = Operation::new("quit").enter();
        self.stop_measuring();
        self.record_exit();
        self.manager.shutdown();
        if let Some(stop) = self.blocked.get() {
            stop.store(true, Ordering::Relaxed);
        }
        let log = &self.manager.settings().log;
        log.record(
            journal::runtime(Level::Info, "app", "app_stopped", "IOSwitch stopped")
                .duration(self.opened.elapsed()),
        );
        if let Some(running) = self.running.get() {
            running.leave();
        }
        // 写不进去时不让退出一直等
        log.close(Duration::from_secs(2));
    }

    /// 记下界面上的一次操作。名字、地址和密钥都不写
    pub(crate) fn note<T>(
        &self,
        command: &'static str,
        began: Instant,
        result: &Result<T, String>,
    ) {
        let log = &self.manager.settings().log;
        let event = |level| {
            journal::runtime(level, "ui", "command", "A command from the window finished")
                .duration(began.elapsed())
                .detail("command", command)
        };
        match result {
            Ok(_) if QUIET.contains(&command) => {
                log.record(event(Level::Debug).outcome(Outcome::Success));
            }
            Ok(_) => log.record(event(Level::Info).outcome(Outcome::Success)),
            Err(message) => {
                let reason = Reason::of(message);
                // 网速每秒问一次，档案停着时一直不成，不算问题
                let usual = QUIET.contains(&command) && reason.code == "no_profile";
                let level = if usual { Level::Debug } else { Level::Warn };
                let failed = reason.describe(event(level)).outcome(Outcome::Failed);
                match usual {
                    true => log.record(failed),
                    false => log.repeat(failed),
                }
            }
        }
    }

    /// 开始记这次运行，先说清上次是怎么结束的。桌面端打开时调用一次
    pub fn begin(&self) {
        let log = &self.manager.settings().log;
        match Running::enter(log, &self.data_dir.join("running")) {
            Ok(running) => {
                let _ = self.running.set(running);
            }
            Err(error) => log.record(
                journal::runtime(
                    Level::Warn,
                    "app",
                    "run_not_marked",
                    "An abnormal exit of this run cannot be recognized later",
                )
                .error(&error),
            ),
        }
        log.record(
            journal::runtime(Level::Info, "app", "app_started", "IOSwitch started")
                .detail("version", Value::version(env!("CARGO_PKG_VERSION")))
                .detail("windows", Value::version(&windows_version()))
                .detail("arch", std::env::consts::ARCH)
                .detail("elevated", current_elevated()),
        );
    }

    pub fn launch(&self, id: &str) -> Result<u32, String> {
        let target = self
            .apps
            .iter()
            .find(|target| target.id == id)
            .ok_or_else(|| format!("未知应用 {id}"))?;
        if let Some(shell) = ShellId::of(id) {
            return self.launch_shell_with(shell, target, None);
        }
        let app = target
            .app
            .as_ref()
            .ok_or_else(|| target.reason.clone().unwrap_or_else(|| "应用不可用".into()))?;
        self.manager.launch(app).map_err(|error| error.to_string())
    }
}

static RUN_SEQ: AtomicU64 = AtomicU64::new(1);

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

/// 档案和代理的固定编号。和档案每次运行的编号无关，已保存的编号不变
pub(crate) fn new_record_id() -> String {
    format!("{}-{}", now_ms(), RUN_SEQ.fetch_add(1, Ordering::Relaxed))
}

impl Inner {
    /// 改一份副本，写盘成功才换进内存
    pub(crate) fn edit<T>(
        &mut self,
        file: &Path,
        change: impl FnOnce(&mut Saved) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut saved = self.saved.clone();
        let result = change(&mut saved)?;
        saved.save(file)?;
        let before = self.saved.protections();
        for (new, old) in saved.protections().into_iter().zip(before) {
            if new != old {
                let changed = journal::security(
                    Level::Info,
                    "settings",
                    "protection_switched",
                    "A protection was switched on or off",
                );
                let changed = changed.detail("protection", new.0).detail("on", new.1);
                self.log.record(changed);
            }
        }
        for changed in changes::between(&self.saved, &saved) {
            self.log.record(changed);
        }
        self.saved = saved;
        Ok(result)
    }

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

/// 验收跑业务命令用的 PowerShell 7。独立安装或解压的优先，没有时用商店版。
/// 受管终端用哪个见 [`powershells`]
pub fn powershell() -> Option<&'static Path> {
    static PATH: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    PATH.get_or_init(|| {
        standalone_powershell().or_else(|| find_store_app("Microsoft.PowerShell", &["pwsh.exe"]))
    })
    .as_deref()
}

fn standalone_powershell() -> Option<PathBuf> {
    let installed = ["ProgramFiles", "ProgramW6432"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(|dir| PathBuf::from(dir).join(r"PowerShell\7\pwsh.exe"));
    std::env::var_os("PATH")
        .into_iter()
        .flat_map(|paths| std::env::split_paths(&paths).collect::<Vec<_>>())
        .map(|dir| dir.join("pwsh.exe"))
        .chain(installed)
        .find(|path| path.is_file() && !ioswitch_terminal::process::packaged(path))
}

/// 电脑上找到的 PowerShell，默认用第一个。新版优先；独立安装的排在商店版前面，
/// 它启动的程序不会带上 PowerShell 的应用身份
pub fn powershells() -> Vec<ShellVersion> {
    let system =
        PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into()))
            .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    // 执行别名不能当普通文件读，只核对它存在
    let store = std::env::var_os("LOCALAPPDATA")
        .map(|dir| PathBuf::from(dir).join(r"Microsoft\WindowsApps\pwsh.exe"))
        .filter(|path| fs::symlink_metadata(path).is_ok());
    [
        ("PowerShell 7", standalone_powershell()),
        ("PowerShell 7 商店版", store),
        (
            "Windows PowerShell",
            Some(system).filter(|path| path.is_file()),
        ),
    ]
    .into_iter()
    .filter_map(|(name, program)| program.map(|program| ShellVersion { name, program }))
    .collect()
}

/// 同版的 ioswitch.exe，在桌面程序旁边的 cli 目录里
fn find_cli() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let cli = exe.parent()?.join("cli").join("ioswitch.exe");
    cli.is_file().then_some(cli)
}

fn app_targets(powershells: &[ShellVersion]) -> Vec<AppTarget> {
    let powershell = powershells.first().map(|version| version.program.clone());
    let mut targets = vec![];
    let shells: [(ShellId, &str, Option<PathBuf>, &str); 3] = [
        (
            ShellId::Powershell,
            "PowerShell",
            powershell,
            "找不到 PowerShell",
        ),
        (ShellId::Cmd, "Cmd", cmd(), "找不到 cmd"),
        (ShellId::GitBash, "Bash", git_bash(), "找不到 Bash"),
    ];
    for (shell, name, program, missing) in shells {
        let id = shell.id();
        targets.push(match program {
            Some(program) => AppTarget::available(
                id,
                name,
                App {
                    name: name.into(),
                    program,
                    args: default_args(shell),
                    cwd: None,
                    console: true,
                },
            ),
            None => AppTarget::missing(id, name, missing),
        });
    }
    // 桌面客户端的界面请求通常不读代理变量，验证通过前不提供启动入口
    targets.push(AppTarget::missing("claude", "Claude", "下期支持"));
    targets
}

fn default_args(shell: ShellId) -> Vec<String> {
    match shell {
        ShellId::Powershell => vec!["-NoLogo".into(), "-NoExit".into()],
        ShellId::Cmd | ShellId::GitBash => vec![],
    }
}

fn cmd() -> Option<PathBuf> {
    let path = std::env::var_os("ComSpec")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows\System32\cmd.exe"));
    path.is_file().then_some(path)
}

/// Git for Windows 的 bin\bash.exe。它会设好 Git Bash 的环境再启动真正的 bash。
/// 从 PATH 里的 git.exe 往上找安装目录，找不到再看默认安装位置
pub fn git_bash() -> Option<PathBuf> {
    let from_path = find_on_path("git").into_iter().flat_map(|git| {
        git.ancestors()
            .skip(1)
            .take(3)
            .map(Path::to_owned)
            .collect::<Vec<_>>()
    });
    let defaults = ["ProgramFiles", "LOCALAPPDATA"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(|dir| {
            let dir = PathBuf::from(dir);
            if dir.ends_with("Local") {
                dir.join(r"Programs\Git")
            } else {
                dir.join("Git")
            }
        });
    from_path
        .chain(defaults)
        .map(|root| root.join(r"bin\bash.exe"))
        .find(|bash| bash.is_file())
}

/// 用户选的程序要存在。商店应用的快捷方式不能当普通文件读，只核对它在
fn existing(path: &str) -> Result<PathBuf, String> {
    let path = PathBuf::from(path.trim().trim_matches('"'));
    if path.as_os_str().is_empty() || !terminals::exists(&path) {
        return Err(format!("找不到 {}", path.display()));
    }
    Ok(path)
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

#[tauri::command]
pub fn snapshot(core: State<'_, Arc<Core>>) -> Snapshot {
    core.snapshot()
}

pub(crate) async fn blocking<T, F>(core: State<'_, Arc<Core>>, run: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce(&Arc<Core>) -> Result<T, String> + Send + 'static,
{
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _operation = Operation::new("window").enter();
        let began = Instant::now();
        let result = run(&core);
        core.note(command_of(std::any::type_name::<F>()), began, &result);
        result
    })
    .await
    .map_err(|error| error.to_string())?
}

/// 很快做完、不放到后台的操作
pub(crate) fn noted<T>(
    core: &Core,
    command: &'static str,
    run: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    let _operation = Operation::new("window").enter();
    let began = Instant::now();
    let result = run();
    core.note(command, began, &result);
    result
}

/// 界面每隔一阵自己会问的，或者只是看看。做成了的平时只留在内存里
const QUIET: [&str; 7] = [
    "traffic",
    "usage",
    "find_windows",
    "installed_apps",
    "latest_apps",
    "proxy_file",
    "refresh_quota",
];

/// 闭包的类型名是 `…::函数名::{{closure}}::{{closure}}`，取出函数名
fn command_of(closure: &'static str) -> &'static str {
    let function = closure.split("::{{closure}}").next().unwrap_or_default();
    function.rsplit("::").next().unwrap_or_default()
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
    noted(&core, "rename_profile", || core.rename_profile(&id, &name))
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

/// 选数据存放位置
#[tauri::command]
pub async fn pick_folder(window: WebviewWindow) -> Result<Option<String>, String> {
    let folder = tauri::async_runtime::spawn_blocking(move || {
        let folder = window
            .dialog()
            .file()
            .set_parent(&window)
            .blocking_pick_folder()?;
        folder.into_path().ok()
    })
    .await
    .map_err(|error| error.to_string())?;
    if let Some(folder) = &folder {
        check_folder(folder)?;
    }
    Ok(folder.map(|folder| folder.display().to_string()))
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
pub async fn proxy_file(
    core: State<'_, Arc<Core>>,
    id: String,
    reveal: bool,
) -> Result<String, String> {
    blocking(core, move |core| core.proxy_file(&id, reveal)).await
}

#[tauri::command]
pub async fn delete_proxy(core: State<'_, Arc<Core>>, id: String) -> Result<(), String> {
    blocking(core, move |core| core.delete_proxy(&id)).await
}

#[tauri::command]
pub async fn update_proxy(core: State<'_, Arc<Core>>, id: String) -> Result<(), String> {
    blocking(core, move |core| core.update_proxy(&id)).await
}

/// 确认框里点了“退出”。勾了“不再提醒”时先记下，记不下也照常退出
#[tauri::command]
pub fn quit(app: tauri::AppHandle, core: State<'_, Arc<Core>>, remember: bool) {
    let log = &core.manager.settings().log;
    log.record(journal::runtime(
        Level::Info,
        "app",
        "quit_requested",
        "The user chose to quit",
    ));
    if remember {
        let _ = core.set_confirm_quit(false);
    }
    app.exit(0);
}

#[tauri::command]
pub async fn set_follow_timezone(core: State<'_, Arc<Core>>, on: bool) -> Result<(), String> {
    blocking(core, move |core| core.set_follow_timezone(on)).await
}

#[tauri::command]
pub async fn set_follow_system_language(
    core: State<'_, Arc<Core>>,
    on: bool,
) -> Result<(), String> {
    blocking(core, move |core| core.set_follow_system_language(on)).await
}

#[tauri::command]
pub fn set_confirm_quit(core: State<'_, Arc<Core>>, on: bool) -> Result<(), String> {
    noted(&core, "set_confirm_quit", || core.set_confirm_quit(on))
}

/// 保存后马上用新密钥查风险标记，结果从快照里读取
#[tauri::command]
pub fn set_ipapi_key(core: State<'_, Arc<Core>>, key: String) -> Result<(), String> {
    noted(&core, "set_ipapi_key", || core.set_ipapi_key(&key))
}

#[tauri::command]
pub fn clear_ipapi_key(core: State<'_, Arc<Core>>) -> Result<(), String> {
    noted(&core, "clear_ipapi_key", || core.clear_ipapi_key())
}

/// 用系统浏览器打开 ipapi.is 的注册页。地址写死，界面传不进别的
#[tauri::command]
pub fn open_ipapi_signup() -> Result<(), String> {
    Command::new("explorer.exe")
        .arg("https://ipapi.is/app/signup")
        .spawn()
        .map(|_| ())
        .map_err(|_| "没能打开浏览器，请手动访问 ipapi.is".to_string())
}

/// 只启动测试，结果从快照里逐个读取。给了 `node` 时只测这一个
#[tauri::command]
pub fn test_proxy(
    core: State<'_, Arc<Core>>,
    id: String,
    node: Option<String>,
) -> Result<(), String> {
    match node {
        Some(node) => core.test_node(&id, &node),
        None => core.test_proxy(&id),
    }
}

/// 只开始检查，结果从快照里读取
#[tauri::command]
pub fn recheck(core: State<'_, Arc<Core>>) -> Result<(), String> {
    noted(&core, "recheck", || core.recheck())
}

/// 档案启动以来一共传了多少，界面按前后两次的差算网速
#[tauri::command]
pub async fn traffic(core: State<'_, Arc<Core>>) -> Result<Traffic, String> {
    blocking(core, |core| {
        core.manager.traffic().map_err(|error| error.to_string())
    })
    .await
}

/// 只重查 ipapi.is 的风险标记，结果从快照里读取
#[tauri::command]
pub fn recheck_security(core: State<'_, Arc<Core>>) {
    core.manager.recheck_security();
}

#[tauri::command]
pub async fn refresh_subscription(core: State<'_, Arc<Core>>) -> Result<(), String> {
    blocking(core, |core| core.refresh_subscription()).await
}

#[tauri::command]
pub async fn activate(core: State<'_, Arc<Core>>, id: String) -> Result<(), String> {
    blocking(core, move |core| core.activate(&id)).await
}

/// Windows Terminal 第一次打开要等它报告进程，不能挡住界面
#[tauri::command]
pub async fn launch_app(core: State<'_, Arc<Core>>, id: String) -> Result<u32, String> {
    blocking(core, move |core| core.launch(&id)).await
}

/// 等用户在管理员确认窗口里点完，不能占着界面线程
#[tauri::command]
pub async fn install_fence(core: State<'_, Arc<Core>>) -> Result<(), String> {
    blocking(core, |core| core.install_fence()).await
}

#[tauri::command]
pub async fn set_block_claude(core: State<'_, Arc<Core>>, on: bool) -> Result<(), String> {
    blocking(core, move |core| core.set_block_claude(on)).await
}

/// 进入设置页和切回来时找一次终端窗口，不用一直查
#[tauri::command]
pub async fn find_windows(core: State<'_, Arc<Core>>) -> Result<(), String> {
    blocking(core, |core| {
        core.find_windows();
        Ok(())
    })
    .await
}

#[tauri::command]
pub fn set_shell(core: State<'_, Arc<Core>>, patch: ShellPatch) -> Result<(), String> {
    noted(&core, "set_shell", || core.set_shell(patch))
}

/// 选 PowerShell 或终端程序的位置
#[tauri::command]
pub async fn pick_program(window: WebviewWindow) -> Result<Option<String>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let file = window
            .dialog()
            .file()
            .set_parent(&window)
            .add_filter("程序", &["exe"])
            .blocking_pick_file()?;
        Some(file.into_path().ok()?.display().to_string())
    })
    .await
    .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::{Core, Saved, app_targets, command_of, noted, powershells, windows_version};
    use crate::network::Settings;
    use ioswitch_log::{Log, Options};
    use std::{fs, os::windows::fs::OpenOptionsExt, thread, time::Duration};

    #[test]
    fn commands_are_named_after_their_function() {
        fn name<F: FnOnce()>(_: F) -> &'static str {
            command_of(std::any::type_name::<F>())
        }
        fn add_account() -> &'static str {
            let nested = || name(|| {});
            nested()
        }
        assert_eq!(add_account(), "add_account");
        assert!(windows_version().starts_with("10.0."));
    }

    /// 从打开到退出，再到上次没有正常退出。用户起的名字不写进去
    #[test]
    fn a_run_is_recorded_from_start_to_end() {
        let dir = std::env::temp_dir().join(format!("ioswitch-run-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let open = || {
            let mut settings = Settings::new("没有内核".into(), dir.join("run"), None);
            settings.log = Log::start(Options::new(dir.join("logs")));
            let core = Core::open(dir.clone(), None, None, settings).unwrap();
            core.begin();
            core
        };
        let core = open();
        assert!(dir.join("running").exists());
        let renamed = noted(&core, "rename_profile", || {
            core.rename_profile("x", "私密名字")
        });
        assert!(renamed.is_err());
        core.shutdown();
        assert!(!dir.join("running").exists());
        // 这次没有退出
        open();
        let last = open();
        last.shutdown();

        let read = |category: &str| -> Vec<serde_json::Value> {
            let files = fs::read_dir(dir.join("logs").join(category)).unwrap();
            let texts = files.map(|file| fs::read_to_string(file.unwrap().path()).unwrap());
            let all = texts.collect::<String>();
            all.lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect()
        };
        let lines = read("runtime");
        let names: Vec<_> = lines.iter().map(|line| &line["event"]).collect();
        assert_eq!(names[..3], ["app_started", "command", "app_stopped"]);
        assert_eq!(lines[1]["details"]["command"], "rename_profile");
        assert_eq!(lines[1]["error_code"], "gone");
        assert!(!format!("{lines:?}").contains("私密名字"));
        // 同一个进程里别的用例出错也会记进来
        let mut interrupted = read("crash");
        interrupted.retain(|line| line["event"] == "previous_run_interrupted");
        assert_eq!(interrupted.len(), 1, "{interrupted:?}");
        assert_eq!(interrupted[0]["error_code"], "unknown");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn profile_names_fit_twenty_letters_or_ten_chinese_characters() {
        let saved = Saved::default();
        let allowed = |name: &str| saved.check_name(name, None).is_ok();
        for name in ["a", &"a".repeat(20), &"档".repeat(10), "  工作 work  "] {
            assert!(allowed(name), "{name:?}");
        }
        assert!(allowed(&format!("{}{}", "档".repeat(5), "a".repeat(10))));
        for name in ["", "  ", &"a".repeat(21), &"档".repeat(11)] {
            assert!(!allowed(name), "{name:?}");
        }
        assert!(!allowed(&format!("{}a", "档".repeat(10))));
    }

    /// 断电、写坏了或被别的程序占着，都不能变成空白的再把原来的盖掉
    #[test]
    fn a_broken_file_does_not_lose_the_profiles() {
        let dir = std::env::temp_dir().join(format!("ioswitch-saved-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("profiles.json");
        assert!(!Saved::load(&file, &Log::off()).seeded, "第一次用是空白的");
        let saved = Saved {
            seeded: true,
            current: Some("一号".into()),
            ..Saved::default()
        };
        saved.save(&file).unwrap();
        let current = || Saved::load(&file, &Log::off()).current;
        assert_eq!(current().as_deref(), Some("一号"));
        for broken in ["", "\0\0\0\0", "{\"profiles\": [{", "[]"] {
            fs::write(&file, broken).unwrap();
            assert_eq!(current().as_deref(), Some("一号"), "{broken:?}");
            assert_eq!(
                fs::read(file.with_extension("json.bad")).unwrap(),
                broken.as_bytes()
            );
        }
        saved.save(&file).unwrap();
        let held = fs::File::options()
            .read(true)
            .share_mode(0)
            .open(&file)
            .unwrap();
        let wait = thread::spawn(move || {
            thread::sleep(Duration::from_millis(300));
            drop(held);
        });
        assert_eq!(current().as_deref(), Some("一号"));
        wait.join().unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn newest_powershell_is_the_default() {
        let found = powershells();
        let order = ["PowerShell 7", "PowerShell 7 商店版", "Windows PowerShell"];
        let places: Vec<_> = found
            .iter()
            .map(|version| order.iter().position(|name| *name == version.name).unwrap())
            .collect();
        assert!(places.is_sorted(), "{found:?}");
        // 每台 Windows 都有系统自带的，排在最后
        assert_eq!(
            found.last().map(|version| version.name),
            Some("Windows PowerShell")
        );
        let targets = app_targets(&found);
        let target = targets.iter().find(|target| target.id == "powershell");
        let app = target.unwrap().app.as_ref().unwrap();
        assert_eq!(app.program, found[0].program);
    }
}
