//! 桌面端、CLI、窗口助手和检查程序之间的消息。
//!
//! 每条消息是 4 字节小端长度加 JSON，JSON 外层带协议版本。版本不同时只回一条
//! [`Failure`]，它的格式不随版本变化，旧版 CLI 也能读懂“请更新”。
//! CLI 只能传模式、Shell 类型、工作目录和连接标记，不能指定启动命令、程序路径、
//! 代理入口或要接管的进程。

use std::{net::Ipv4Addr, path::PathBuf};

use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::{
    account::{Account, Tool},
    env::Issue,
    fence::Problem,
};

pub const VERSION: u32 = 1;
/// 安装程序用这个事件请桌面端退出
pub const QUIT_EVENT: &str = r"Local\ioswitch-desktop-quit";
/// 单条消息的上限。状态和回执都很小，超过就是异常数据
pub const MAX_FRAME: usize = 64 * 1024;

#[derive(Serialize, Deserialize)]
struct Envelope<T> {
    v: u32,
    m: T,
}

#[derive(Deserialize)]
struct Version {
    v: u32,
}

#[derive(Debug, PartialEq, Eq)]
pub enum DecodeError {
    /// 对方的协议版本和本程序不同
    Version(u32),
    Invalid(String),
}

pub fn encode<T: Serialize>(message: &T) -> Vec<u8> {
    serde_json::to_vec(&Envelope {
        v: VERSION,
        m: message,
    })
    .unwrap_or_default()
}

pub fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, DecodeError> {
    let version: Version =
        serde_json::from_slice(bytes).map_err(|error| DecodeError::Invalid(error.to_string()))?;
    if version.v != VERSION {
        return Err(DecodeError::Version(version.v));
    }
    serde_json::from_slice::<Envelope<T>>(bytes)
        .map(|envelope| envelope.m)
        .map_err(|error| DecodeError::Invalid(error.to_string()))
}

/// 版本不同时也能读出的失败回复
pub fn decode_failure(bytes: &[u8]) -> Option<Failure> {
    #[derive(Deserialize)]
    struct Any {
        m: Reply,
    }
    match serde_json::from_slice::<Any>(bytes).ok()?.m {
        Reply::Failed(failure) => Some(failure),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Shell {
    PowerShell,
    Cmd,
    Bash,
}

impl Shell {
    pub fn title(self) -> &'static str {
        match self {
            Self::PowerShell => "PowerShell",
            Self::Cmd => "Cmd",
            Self::Bash => "Git Bash",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// 在当前窗口进入普通子 Shell，不受管
    Plain,
    /// 由桌面端另开受管终端
    Managed,
}

/// CLI 发给桌面端
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    Status {
        /// 普通子 Shell 里的来源标记
        connection: Option<String>,
    },
    Connect {
        mode: Mode,
        shell: Shell,
        cwd: PathBuf,
        connection: Option<String>,
    },
    /// 普通连接的子 Shell 复核通过，请桌面端确认档案和运行没变
    Commit,
    Cancel,
    /// 用账号网页版打开终端里的外部网页
    Open {
        url: String,
        connection: Option<String>,
    },
    /// 终端里敲了 `claude`、`codex` 或 `agy`，问用哪个账号
    Account {
        tool: Tool,
        /// 它是由同一个命令启动的，或者在 VS Code、桌面应用里：接着用这个账号的编号
        pinned: Option<String>,
        /// 哪个终端
        terminal: Option<String>,
        connection: Option<String>,
    },
    /// 要打开 VS Code，问现在的默认账号
    Accounts {
        connection: Option<String>,
    },
    /// SSH 要连局域网里的这台设备。没信任的等用户决定
    Lan {
        ip: Ipv4Addr,
        connection: Option<String>,
    },
    /// `ioswitch -c` 因为断网保护不管用没有连接，或者开着的子 Shell 关掉了。只用来写日志
    Unfenced {
        why: Unfenced,
        opened: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Unfenced {
    Missing,
    Open,
    Failed,
    Unfinished,
}

impl From<&Problem> for Unfenced {
    fn from(problem: &Problem) -> Self {
        match problem {
            Problem::Missing => Self::Missing,
            Problem::Open => Self::Open,
            Problem::Failed(_) => Self::Failed,
            Problem::Unfinished => Self::Unfinished,
        }
    }
}

/// 桌面端回复 CLI
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reply", rename_all = "snake_case")]
pub enum Reply {
    Status(Status),
    /// 普通连接握手通过，等子 Shell 复核后再提交
    Prepared(Prepared),
    /// 当前终端已受管，或普通连接仍有效，不再启动子 Shell
    Already(Status),
    Connected(Connected),
    /// 已经接手，网页随后打开
    Opened,
    Account {
        account: Account,
        /// 这个终端里，同一个命令上次用的是别的账号
        changed: bool,
    },
    /// 没有默认账号的也在里面，编号是空的
    Accounts {
        accounts: Vec<(Tool, Account)>,
    },
    /// 可以连局域网里的这台设备
    Trusted,
    /// 已经写进日志
    Noted,
    Failed(Failure),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    pub version: String,
    /// 桌面端刚打开，正在自动启动上次的档案
    pub resuming: bool,
    pub profile: Option<ProfileStatus>,
    /// 发起查询的程序在当前运行的某个受管终端里
    pub caller_managed: bool,
    pub connection: Option<ConnectionStatus>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileStatus {
    pub name: String,
    pub node: String,
    pub core: CoreState,
    pub line: LineState,
    /// 运行中才有
    pub proxy_port: Option<u16>,
    /// 启动失败或运行中停止的原因
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoreState {
    Starting,
    Running,
    Stopped,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LineState {
    Normal,
    /// 订阅更新后节点或中转不在了，内核会拒绝请求
    Disconnected,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionStatus {
    /// 原档案已删除时为空
    pub profile: Option<String>,
    pub validity: Validity,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Validity {
    /// 仍是当前档案的这次运行
    Current,
    /// 桌面端已换成其他档案
    OtherProfile,
    /// 同一档案已重启或停止，原入口不能确认有效
    Expired,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Prepared {
    pub profile: String,
    pub node: String,
    pub proxy_port: u16,
    /// 写进子 Shell 的来源标记
    pub marker: String,
    /// 子 Shell 的 `TZ`，空的是清掉，没有时不动
    pub timezone: Option<String>,
    /// 节点所在国家的语言，例如 `en-US`，写进子 Shell 的 `LANG`
    pub language: Option<String>,
    /// 默认 CLI 账号的 Codex 数据目录，写进子 Shell 的 `CODEX_HOME`，给不经过 `cli/codex` 的用。
    /// 没有默认账号时是一个不存在的目录
    pub codex: PathBuf,
    /// 同上，写进 `CLAUDE_CONFIG_DIR`。没有默认账号时谁也建不出来
    pub claude: PathBuf,
    /// 见 [`crate::commands`]
    pub later: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Connected {
    pub profile: String,
    pub node: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Code {
    /// 桌面端在运行，但没有运行中的档案
    NoProfile,
    /// 没有默认 CLI 账号，或者正在用的账号已经删了
    NoAccount,
    /// 桌面端正在启动档案
    Starting,
    /// 握手后档案或运行变了
    Changed,
    /// 普通连接标记对应的运行已失效
    Stale,
    /// 双方权限级别不同
    Elevation,
    Version,
    Busy,
    Invalid,
    /// 受管终端没能打开
    Launch,
    /// 子 Shell 的代理设置冲突，没能恢复
    Conflict,
    /// 用户没有信任局域网里的这台设备
    Untrusted,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failure {
    pub code: Code,
    pub message: String,
}

impl Failure {
    pub fn new(code: Code, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

/// 启动保护的两个复核点
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    /// 用户启动脚本刚执行完，还没修正代理
    Profile,
    /// 已在当前 Shell 修正代理，进入交互前的最后核对
    Final,
}

/// 窗口助手和检查程序发给等待方（桌面端或普通连接的 CLI），走本次启动独有的管道
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Launch {
    /// 助手报到
    Hello { ticket: String },
    /// 助手已创建挂起的 Shell
    Spawned { ticket: String, pid: u32 },
    /// 检查程序报告脚本执行后的代理设置。只含代理相关变量
    Check {
        ticket: String,
        stage: Stage,
        env: Vec<(String, String)>,
        cwd: PathBuf,
    },
}

/// 等待方回复助手或检查程序
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reply", rename_all = "snake_case")]
pub enum LaunchReply {
    /// 允许助手按这份计划创建挂起的 Shell
    Start(StartPlan),
    /// 已核实 Shell 和作业，助手可以恢复主线程
    Resume,
    /// 启动保护结束，之后的 Ctrl+C 交给 Shell 和前台程序
    Released,
    /// 复核通过，继续。`notes` 是要提醒用户的冲突
    Continue { notes: Vec<Issue> },
    /// 不放行，说明原因后退出
    Deny { message: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartPlan {
    pub program: PathBuf,
    pub args: Vec<String>,
    /// 原样接在命令行最后，Cmd 的 `/k` 用
    pub raw: Option<String>,
    pub cwd: Option<PathBuf>,
    /// 档案代理入口。助手以自己的环境为底构造新环境
    pub proxy_port: u16,
    /// 启动脚本用的内部变量
    pub extra: Vec<(String, String)>,
    /// 见 [`crate::commands`]
    pub later: Option<PathBuf>,
    /// 放 Shell 的作业，已经复制到助手进程里的句柄
    pub job: u64,
}

/// 普通连接留在子 Shell 里的来源标记：档案编号和运行编号
pub fn marker(profile: &str, run: &str) -> String {
    format!("v1:{profile}:{run}")
}

pub fn parse_marker(text: &str) -> Option<(&str, &str)> {
    let rest = text.trim().strip_prefix("v1:")?;
    let (profile, run) = rest.rsplit_once(':')?;
    (!profile.is_empty() && !run.is_empty()).then_some((profile, run))
}

/// 一次性请求编号，也是本次启动管道名的一部分
pub fn ticket() -> String {
    let mut bytes = [0u8; 16];
    if getrandom::fill(&mut bytes).is_err() {
        return String::new();
    }
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_round_trip_with_version() {
        let request = Request::Connect {
            mode: Mode::Plain,
            shell: Shell::Bash,
            cwd: PathBuf::from(r"D:\工作 区"),
            connection: Some(marker("p1", "r1")),
        };
        let bytes = encode(&request);
        assert_eq!(decode::<Request>(&bytes), Ok(request));
    }

    #[test]
    fn other_version_is_reported_and_failure_still_readable() {
        let bytes = br#"{"v":2,"m":{"reply":"failed","code":"version","message":"x"}}"#;
        assert_eq!(decode::<Reply>(bytes), Err(DecodeError::Version(2)));
        assert_eq!(
            decode_failure(bytes),
            Some(Failure::new(Code::Version, "x"))
        );
    }

    #[test]
    fn unknown_operations_are_rejected() {
        let bytes = br#"{"v":1,"m":{"op":"run","command":"calc.exe"}}"#;
        assert!(matches!(
            decode::<Request>(bytes),
            Err(DecodeError::Invalid(_))
        ));
        let bytes = br#"{"v":1,"m":{"op":"connect","mode":"plain","shell":"cmd","cwd":"C:\\","connection":null,"program":"calc.exe"}}"#;
        // 多余的字段不起作用，也不会被当成启动命令
        assert!(matches!(
            decode::<Request>(bytes),
            Ok(Request::Connect { .. })
        ));
    }

    #[test]
    fn marker_keeps_profile_and_run() {
        let text = marker("1734-1", "ab12");
        assert_eq!(parse_marker(&text), Some(("1734-1", "ab12")));
        assert_eq!(parse_marker("v1::x"), None);
        assert_eq!(parse_marker("garbage"), None);
    }

    #[test]
    fn tickets_are_random_hex() {
        let (a, b) = (ticket(), ticket());
        assert_eq!(a.len(), 32);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }
}
