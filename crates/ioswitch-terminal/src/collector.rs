//! 采集组件：把 Windows 按断网保护和「Claude防护」拦下的连接告诉桌面端，写进安全日志。
//!
//! 读拦截记录要管理员。安装时把 `ioswitch.exe` 复制一份到只有管理员能改的目录，由计划任务以系统身份运行，
//! 之后桌面端打开时启动它，不用再确认。它只连着桌面端时运行，只报这个用户被我们的规则拦下的，
//! 不接受别的命令，也不写文件。

use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, Write},
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    os::windows::{
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    ptr,
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use windows_sys::Win32::{
    Foundation::{ERROR_ALREADY_EXISTS, FILETIME, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE},
    NetworkManagement::WindowsFilteringPlatform::{
        FWP_IP_VERSION_V6, FWP_UINT32, FWPM_ENGINE_COLLECT_NET_EVENTS,
        FWPM_NET_EVENT_ENUM_TEMPLATE0, FWPM_NET_EVENT_FLAG_APP_ID_SET,
        FWPM_NET_EVENT_FLAG_IP_PROTOCOL_SET, FWPM_NET_EVENT_FLAG_IP_VERSION_SET,
        FWPM_NET_EVENT_FLAG_REMOTE_ADDR_SET, FWPM_NET_EVENT_FLAG_REMOTE_PORT_SET,
        FWPM_NET_EVENT_FLAG_USER_ID_SET, FWPM_NET_EVENT_SUBSCRIPTION0,
        FWPM_NET_EVENT_TYPE_CLASSIFY_DROP, FWPM_NET_EVENT3, FwpmEngineGetOption0, FwpmFreeMemory0,
        FwpmNetEventCreateEnumHandle0, FwpmNetEventDestroyEnumHandle0, FwpmNetEventEnum3,
        FwpmNetEventSubscribe2, FwpmNetEventUnsubscribe0,
    },
    Security::{
        AdjustTokenPrivileges,
        Authorization::{GetSecurityInfo, SE_KERNEL_OBJECT},
        EqualSid, GetTokenInformation, LUID_AND_ATTRIBUTES, OWNER_SECURITY_INFORMATION, PSID,
        SE_PRIVILEGE_REMOVED, SECURITY_ATTRIBUTES, TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES,
        TOKEN_QUERY, TokenPrivileges,
    },
    Storage::FileSystem::{
        CREATE_NEW, CreateDirectoryW, CreateFileW, FILE_APPEND_DATA, FILE_ATTRIBUTE_NORMAL,
        FILE_GENERIC_READ, FILE_GENERIC_WRITE,
    },
    System::{
        Com::CoTaskMemFree,
        SystemInformation::{GetSystemDirectoryW, GetSystemTimeAsFileTime, GetTickCount64},
        Threading::{CREATE_NO_WINDOW, GetCurrentProcess, OpenProcessToken},
    },
    UI::Shell::{FOLDERID_ProgramFiles, KF_FLAG_DEFAULT, SHGetKnownFolderPath},
};

use crate::{
    fence::{self, Engine, Local, check, descriptor, wide},
    pipe::{self, Listener, Pipe, Wait},
    process,
};

/// 内部入口：`ioswitch-collector __collect <用户的 SID>`，由计划任务运行
pub const COMMAND: &str = "__collect";
/// `ioswitch __fence install` 后面带上它，连采集组件一起装
pub const WORD: &str = "collector";

/// 更新 IOSwitch 不换已经装好的组件，免得每次更新都要用户确认。
/// 改了它和桌面端之间的消息，或者它必须跟着更新的地方，这里加一，更新时会再确认一次
const VERSION: u32 = 1;
const FOLDER: &str = "IOSwitch Collector";
const PROGRAM: &str = "ioswitch-collector.exe";

/// 只有管理员和系统能改，别人只能读。属主也要写明：属主随时能改权限
const LOCKED_DIR: &str = "O:BAG:BAD:PAI(A;OICI;FA;;;BA)(A;OICI;FA;;;SY)(A;OICI;0x1200a9;;;AU)";
const LOCKED_FILE: &str = "O:BAG:BAD:PAI(A;;FA;;;BA)(A;;FA;;;SY)(A;;0x1200a9;;;AU)";

/// 桌面端对管道的权限。少了创建实例这一项，别的程序冒充不了组件
const CLIENT: u32 = (FILE_GENERIC_READ | FILE_GENERIC_WRITE) & !FILE_APPEND_DATA;

/// 计划任务启动后，这么久没有桌面端来连就退出
const FIRST: Duration = Duration::from_secs(30);
/// 桌面端断开后再等一会儿，重新打开时不用再启动一次
const AGAIN: Duration = Duration::from_secs(3);
const HELLO: Duration = Duration::from_secs(5);
/// 这段时间里一样的合成一条
const GATHER: Duration = Duration::from_millis(250);
/// 没有事时隔这么久说一声，对方没了才能发现
const BEAT: Duration = Duration::from_secs(3);
/// 刚发生的要过一会儿才进历史记录
const SETTLE: Duration = Duration::from_secs(1);
/// 来不及处理时最多攒这么多，再多的只计数
const QUEUE: usize = 4096;
/// 一条消息里最多几项，不能超过管道一条消息的上限
const BATCH: usize = 100;
const NAME: usize = 128;

// ---- 消息 ----

/// 被哪一类规则拦下的
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Guard {
    /// 从 IOSwitch 打开的程序没走代理
    Direct,
    LanDns,
    /// 桌面应用自带的 SSH，或者应用的主程序
    AppSsh,
    /// 直连 Claude 的服务器
    ClaudeAddress,
    /// 不从 IOSwitch 打开的 Claude，或者受管的没走代理
    ClaudeProgram,
    Cowork,
}

/// 一种拦截，`count` 是合起来的次数
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Blocked {
    /// 最后一次的时间，FILETIME 格式
    pub at: u64,
    pub guard: Guard,
    /// 程序的文件名，不带目录
    pub program: Option<String>,
    pub address: IpAddr,
    pub port: Option<u16>,
    /// IP 协议号
    pub protocol: Option<u8>,
    pub count: u64,
}

/// 上次之后、这次连上之前的补全了没有
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum History {
    /// 没有要求补
    None,
    Complete,
    /// Windows 已经丢掉了一部分，或者中间重启过
    Partial,
    /// 读不了
    Failed,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Message {
    /// 开始了。`until` 之前的从历史里补，之后的实时报
    Ready {
        until: u64,
        history: History,
    },
    Blocked(Vec<Blocked>),
    /// 太多了没来得及处理的，里面可能有不归我们管的
    Lost(u64),
    /// 还连着
    Alive,
    /// Windows 关掉了拦截记录，不去改它
    Off,
    /// 系统错误编号
    Failed(i32),
}

#[derive(Serialize, Deserialize)]
struct Hello {
    /// 从这个时间之后的历史开始补，没有就不补
    since: Option<u64>,
}

fn send<T: Serialize>(pipe: &Pipe, message: &T) -> io::Result<()> {
    pipe.write_frame(
        &serde_json::to_vec(message)?,
        Wait::up_to(Duration::from_secs(10)),
    )
}

fn receive<T: DeserializeOwned>(pipe: &Pipe, wait: Wait) -> io::Result<T> {
    Ok(serde_json::from_slice(&pipe.read_frame(wait)?)?)
}

/// FILETIME 换成系统时间
pub fn time(at: u64) -> SystemTime {
    const EPOCH: u64 = 116_444_736_000_000_000;
    let since = at.saturating_sub(EPOCH);
    SystemTime::UNIX_EPOCH + Duration::from_micros(since / 10)
}

fn ticks(time: FILETIME) -> u64 {
    u64::from(time.dwHighDateTime) << 32 | u64::from(time.dwLowDateTime)
}

fn now() -> u64 {
    let mut now = FILETIME::default();
    // SAFETY: 输出指针有效
    unsafe { GetSystemTimeAsFileTime(&mut now) };
    ticks(now)
}

// ---- 装和删 ----

/// 这个文字要放进路径、计划任务和访问控制里
fn valid(sid: &str) -> bool {
    let plain = |c: char| c.is_ascii_digit() || c == '-';
    sid.strip_prefix("S-1-")
        .is_some_and(|rest| rest.chars().all(plain))
        && fence::sid(sid).is_ok()
}

/// 放组件的文件夹。不看环境变量：提权时它可能被用户自己的设置改掉
fn root() -> io::Result<PathBuf> {
    let mut text = ptr::null_mut();
    // SAFETY: 输出指针有效，得到的文字以 0 结尾，用完释放
    unsafe {
        let code = SHGetKnownFolderPath(
            &FOLDERID_ProgramFiles,
            KF_FLAG_DEFAULT as u32,
            ptr::null_mut(),
            &mut text,
        );
        let found = (code >= 0).then(|| {
            let len = (0..).take_while(|i| *text.add(*i) != 0).count();
            String::from_utf16_lossy(std::slice::from_raw_parts(text, len))
        });
        CoTaskMemFree(text.cast());
        let dir = found.ok_or_else(|| io::Error::from_raw_os_error(code))?;
        Ok(Path::new(&dir).join(FOLDER))
    }
}

fn home(sid: &str) -> io::Result<PathBuf> {
    match valid(sid) {
        true => Ok(root()?.join(sid)),
        false => Err(io::ErrorKind::InvalidInput.into()),
    }
}

fn program(sid: &str) -> io::Result<PathBuf> {
    Ok(home(sid)?.join(format!("v{VERSION}")).join(PROGRAM))
}

/// 给这个用户装过这一版。普通权限就能查
pub fn installed_for(sid: &str) -> bool {
    program(sid).is_ok_and(|path| path.is_file())
}

/// 给当前用户装过这一版
pub fn installed() -> bool {
    process::user_sid().is_ok_and(|sid| installed_for(&sid))
}

/// 给这个用户装过，不管是哪一版
pub fn present_for(sid: &str) -> bool {
    home(sid).is_ok_and(|path| path.exists())
}

fn task(sid: &str) -> String {
    format!("IOSwitch Collector {sid}")
}

/// 由系统目录里的 `schtasks.exe` 操作计划任务
fn schtasks(args: &[&str]) -> io::Result<()> {
    let mut buffer = [0u16; 260];
    // SAFETY: 缓冲区长度如实传入
    let len = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    let dir = String::from_utf16_lossy(buffer.get(..len).unwrap_or_default());
    let status = Command::new(Path::new(&dir).join("schtasks.exe"))
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .status()?;
    match status.success() {
        true => Ok(()),
        false => Err(io::Error::other("计划任务没有成功")),
    }
}

/// 以系统身份运行。用户自己能启动它，改不了
fn definition(sid: &str, program: &Path) -> String {
    let program = program
        .to_string_lossy()
        .replace('&', "&amp;")
        .replace('<', "&lt;");
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Author>IOSwitch</Author>
    <Description>IOSwitch 打开时，记录被断网保护和 Claude防护 拦下的连接</Description>
    <SecurityDescriptor>D:P(A;;FA;;;BA)(A;;FA;;;SY)(A;;GRGX;;;{sid})</SecurityDescriptor>
  </RegistrationInfo>
  <Principals>
    <Principal id="Author">
      <UserId>S-1-5-18</UserId>
      <RunLevel>HighestAvailable</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Hidden>true</Hidden>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{program}</Command>
      <Arguments>{COMMAND} {sid}</Arguments>
    </Exec>
  </Actions>
</Task>
"#
    )
}

/// 新建只有管理员能改的文件夹，已有的不动
fn lock_dir(path: &Path) -> io::Result<()> {
    let (access, _) = descriptor(LOCKED_DIR)?;
    let attributes = attributes(&access);
    // SAFETY: 路径以 0 结尾，安全属性在调用期间有效
    if unsafe { CreateDirectoryW(wide(&path.to_string_lossy()).as_ptr(), &attributes) } == 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(ERROR_ALREADY_EXISTS as i32) {
            return Err(error);
        }
    }
    Ok(())
}

/// 新建只有管理员能改的文件
fn lock_file(path: &Path, content: &[u8]) -> io::Result<()> {
    let (access, _) = descriptor(LOCKED_FILE)?;
    let attributes = attributes(&access);
    // SAFETY: 路径以 0 结尾，安全属性在调用期间有效；句柄检查后只交给 OwnedHandle 一次
    let mut file = unsafe {
        let handle = CreateFileW(
            wide(&path.to_string_lossy()).as_ptr(),
            GENERIC_WRITE,
            0,
            &attributes,
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            ptr::null_mut(),
        );
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        File::from(OwnedHandle::from_raw_handle(handle))
    };
    file.write_all(content)
}

fn attributes(access: &Local) -> SECURITY_ATTRIBUTES {
    SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: access.0,
        bInheritHandle: 0,
    }
}

/// 把当前程序装成这个用户的采集组件，旧的先删掉。要管理员
pub fn install(sid: &str) -> io::Result<()> {
    remove(sid)?;
    let run = || {
        let program = program(sid)?;
        let dir = program.parent().ok_or(io::ErrorKind::InvalidInput)?;
        for dir in [&root()?, &home(sid)?, dir] {
            lock_dir(dir)?;
        }
        // 定义也放在这里，别的程序没法在登记前换掉
        let file = dir.join("task.xml");
        let text: Vec<u8> = std::iter::once(0xFEFF)
            .chain(definition(sid, &program).encode_utf16())
            .flat_map(u16::to_le_bytes)
            .collect();
        lock_file(&file, &text)?;
        schtasks(&[
            "/create",
            "/f",
            "/tn",
            &task(sid),
            "/xml",
            &file.to_string_lossy(),
        ])?;
        fs::remove_file(&file)?;
        // 有没有装好看的是它，所以最后才放
        lock_file(&program, &fs::read(std::env::current_exe()?)?)
    };
    run().inspect_err(|_| {
        let _ = remove(sid);
    })
}

/// 停掉并删除这个用户的采集组件，没装过也算成功。要管理员
pub fn remove(sid: &str) -> io::Result<()> {
    let (home, task) = (home(sid)?, task(sid));
    let _ = schtasks(&["/end", "/tn", &task]);
    if schtasks(&["/query", "/tn", &task]).is_ok() {
        schtasks(&["/delete", "/f", "/tn", &task])?;
    }
    // 刚停掉时文件还占着
    let end = Instant::now() + Duration::from_secs(10);
    while home.exists() {
        match fs::remove_dir_all(&home) {
            Err(error) if Instant::now() >= end => return Err(error),
            Err(_) => thread::sleep(Duration::from_millis(200)),
            Ok(()) => {}
        }
    }
    // 别的用户也没装时才删得掉
    let _ = fs::remove_dir(root()?);
    Ok(())
}

// ---- 桌面端这边 ----

/// 采集不了的原因
#[derive(Debug)]
pub enum Problem {
    /// 计划任务没有启动，可能被删掉或禁用了
    Start,
    /// 连不上，或者没有回答
    Connect(io::Error),
    /// 管道不是组件开的
    Stranger,
}

/// 连着的采集组件
pub struct Feed(Pipe);

fn pipe_name(sid: &str) -> String {
    format!(r"\\.\pipe\ioswitch-collector-{VERSION}-{sid}")
}

impl Feed {
    /// 启动组件并连上，要先装好。`since` 之后没记到的从 Windows 的历史里补
    pub fn open(since: Option<u64>) -> Result<Self, Problem> {
        let sid = process::user_sid().map_err(Problem::Connect)?;
        let start = || schtasks(&["/run", "/tn", &task(&sid)]).map_err(|_| Problem::Start);
        let feed = Self::connect(&pipe_name(&sid), start, Duration::from_secs(20))?;
        match system_owned(feed.0.raw()) {
            Ok(true) => {}
            _ => return Err(Problem::Stranger),
        }
        send(&feed.0, &Hello { since }).map_err(Problem::Connect)?;
        Ok(feed)
    }

    /// 没在运行时先启动。上一次的正要退出时启动不了新的，所以隔一会儿再启动一次
    fn connect(
        name: &str,
        start: impl Fn() -> Result<(), Problem>,
        limit: Duration,
    ) -> Result<Self, Problem> {
        const AGAIN: Duration = Duration::from_secs(4);
        let end = Instant::now() + limit;
        let mut started: Option<Instant> = None;
        loop {
            match pipe::connect_with(name, CLIENT, Wait::until(end)) {
                Ok(pipe) => return Ok(Self(pipe)),
                Err(error) if error.kind() != io::ErrorKind::NotFound || Instant::now() >= end => {
                    return Err(Problem::Connect(error));
                }
                Err(_) => {}
            }
            if started.is_none_or(|at| at.elapsed() >= AGAIN) {
                start()?;
                started = Some(Instant::now());
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    /// 等下一条消息。组件隔几秒就会说一声，等了很久都没有就是卡住了
    pub fn next(&self) -> io::Result<Message> {
        receive(&self.0, Wait::up_to(BEAT * 10))
    }
}

/// 管道是系统或管理员开的。普通程序开不出这样的管道
fn system_owned(pipe: HANDLE) -> io::Result<bool> {
    let mut owner: PSID = ptr::null_mut();
    let mut found = ptr::null_mut();
    // SAFETY: 输出指针有效，属主指向的描述符活到比较完
    unsafe {
        check(GetSecurityInfo(
            pipe,
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut found,
        ))?;
        let _found = Local(found);
        for known in ["S-1-5-18", "S-1-5-32-544"] {
            if EqualSid(owner, fence::sid(known)?.0) != 0 {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

// ---- 组件这边 ----

/// 由计划任务运行，直到没有桌面端连着
pub fn run(sid: &str) -> io::Result<()> {
    if !valid(sid) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    drop_privileges()?;
    let access = format!("O:SYG:SYD:P(A;;GA;;;SY)(A;;{CLIENT:#x};;;{sid})");
    let listener = Listener::bind_for(&pipe_name(sid), &access)?;
    let mut end = Instant::now() + FIRST;
    while Instant::now() < end {
        if let Ok(pipe) = listener.accept(Wait::until(end)) {
            let _ = serve(&pipe, sid);
            end = Instant::now() + AGAIN;
        }
    }
    Ok(())
}

/// 去掉系统身份带着的全部特权。读拦截记录只要身份，不要特权
fn drop_privileges() -> io::Result<()> {
    let mut token = ptr::null_mut();
    // SAFETY: 伪句柄不用关闭，输出指针有效，成功后句柄交给 OwnedHandle
    let token = unsafe {
        let access = TOKEN_QUERY | TOKEN_ADJUST_PRIVILEGES;
        if OpenProcessToken(GetCurrentProcess(), access, &mut token) == 0 {
            return Err(io::Error::last_os_error());
        }
        OwnedHandle::from_raw_handle(token)
    };
    let mut size = 0;
    // SAFETY: 第一次只查询长度，第二次的缓冲区按 usize 对齐、长度不小于 size；个数由系统如实写好
    unsafe {
        let raw = token.as_raw_handle();
        GetTokenInformation(raw, TokenPrivileges, ptr::null_mut(), 0, &mut size);
        let mut buffer = vec![0usize; (size as usize).div_ceil(size_of::<usize>())];
        let all = buffer.as_mut_ptr().cast::<TOKEN_PRIVILEGES>();
        if GetTokenInformation(raw, TokenPrivileges, all.cast(), size, &mut size) == 0 {
            return Err(io::Error::last_os_error());
        }
        let first = (&raw mut (*all).Privileges).cast::<LUID_AND_ATTRIBUTES>();
        for at in 0..(*all).PrivilegeCount as usize {
            (*first.add(at)).Attributes = SE_PRIVILEGE_REMOVED;
        }
        if AdjustTokenPrivileges(raw, 0, all, 0, ptr::null_mut(), ptr::null_mut()) == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

fn serve(pipe: &Pipe, sid: &str) -> io::Result<()> {
    let hello: Hello = receive(pipe, Wait::up_to(HELLO))?;
    let failed = |error: io::Error| {
        let code = error.raw_os_error().unwrap_or(0);
        send(pipe, &Message::Failed(code))
    };
    let engine = match Engine::open() {
        Ok(engine) => engine,
        Err(error) => return failed(error),
    };
    match collecting(&engine) {
        Ok(true) => {}
        Ok(false) => return send(pipe, &Message::Off),
        Err(error) => return failed(error),
    }
    let live = match Who::new(sid).and_then(|who| Live::start(&engine, who)) {
        Ok(live) => live,
        Err(error) => return failed(error),
    };
    // 按事件自己的时间分成两段，同一次拦截不会既从历史里来、又从实时里来
    let until = now();
    let (mut events, history) = match hello.since {
        None => (vec![], History::None),
        Some(since) => {
            thread::sleep(SETTLE);
            match history(&engine, &Who::new(sid)?, since, until) {
                Ok((events, true)) => (events, History::Complete),
                Ok((events, false)) => (events, History::Partial),
                Err(_) => (vec![], History::Failed),
            }
        }
    };
    send(pipe, &Message::Ready { until, history })?;
    let mut guards = HashMap::new();
    let mut said = Instant::now();
    loop {
        let found = merge(events.drain(..), |event| {
            // 扫描端口的程序会让别的防火墙规则也拦下很多，不让它一直涨
            if guards.len() >= QUEUE {
                guards.clear();
            }
            *guards
                .entry(event.filter)
                .or_insert_with(|| engine.guard(event.filter))
        });
        for part in found.chunks(BATCH) {
            send(pipe, &Message::Blocked(part.to_vec()))?;
            said = Instant::now();
        }
        match live.lost.swap(0, Ordering::Relaxed) {
            0 => {}
            lost => send(pipe, &Message::Lost(lost))?,
        }
        if said.elapsed() >= BEAT {
            send(pipe, &Message::Alive)?;
            said = Instant::now();
        }
        gather(&live.events, &mut events)?;
        events.retain(|event| event.at > until);
    }
}

/// 等到有了，再等一小会儿，把一样的凑在一起
fn gather(from: &Receiver<Event>, into: &mut Vec<Event>) -> io::Result<()> {
    let mut wait = BEAT;
    let mut end = None;
    while into.len() < QUEUE {
        match from.recv_timeout(wait) {
            Ok(event) => into.push(event),
            Err(RecvTimeoutError::Timeout) => break,
            Err(RecvTimeoutError::Disconnected) => return Err(io::ErrorKind::BrokenPipe.into()),
        }
        let end = *end.get_or_insert_with(|| Instant::now() + GATHER);
        wait = end.saturating_duration_since(Instant::now());
        if wait.is_zero() {
            break;
        }
    }
    Ok(())
}

/// 系统报的一次拦截，还不知道是不是我们的规则拦的
#[derive(Clone, Debug)]
struct Event {
    at: u64,
    filter: u64,
    program: Option<String>,
    address: IpAddr,
    port: Option<u16>,
    protocol: Option<u8>,
    /// 系统服务发的，不是这个用户的程序
    system: bool,
}

/// IOSwitch 自己为了检查断网保护连的
fn self_test(event: &Event) -> bool {
    let own = event.program.as_deref() == Some("ioswitch.exe");
    own && event.port == Some(443) && fence::OUTSIDE.contains(&event.address)
}

/// 只留下我们的规则拦的，一样的合成一条
fn merge(
    events: impl Iterator<Item = Event>,
    mut guard: impl FnMut(&Event) -> Option<Guard>,
) -> Vec<Blocked> {
    let mut found: Vec<Blocked> = vec![];
    let mut known = HashMap::new();
    for event in events {
        if self_test(&event) {
            continue;
        }
        let Some(guard) = guard(&event) else {
            continue;
        };
        // Cowork 的后台服务不是用户自己的，别的系统服务的事不说
        if event.system && guard != Guard::Cowork {
            continue;
        }
        let kind = (
            guard,
            event.program.clone(),
            event.address,
            event.port,
            event.protocol,
        );
        let at = *known.entry(kind).or_insert_with(|| {
            found.push(Blocked {
                at: event.at,
                guard,
                program: event.program,
                address: event.address,
                port: event.port,
                protocol: event.protocol,
                count: 0,
            });
            found.len() - 1
        });
        let same = &mut found[at];
        same.count += 1;
        same.at = same.at.max(event.at);
    }
    found
}

/// 报谁的
struct Who {
    user: Local,
    system: Local,
}

impl Who {
    fn new(sid: &str) -> io::Result<Self> {
        Ok(Self {
            user: fence::sid(sid)?,
            system: fence::sid("S-1-5-18")?,
        })
    }

    /// 读出一次拦截。不是拦截、不是这个用户的、没写明连哪里的没有
    ///
    /// # Safety
    /// `event` 是系统给的，里面的指针都有效
    unsafe fn read(&self, event: &FWPM_NET_EVENT3) -> Option<Event> {
        let header = &event.header;
        let has = |flag: u32| header.flags & flag != 0;
        let needed = [
            FWPM_NET_EVENT_FLAG_USER_ID_SET,
            FWPM_NET_EVENT_FLAG_IP_VERSION_SET,
            FWPM_NET_EVENT_FLAG_REMOTE_ADDR_SET,
        ];
        if event.r#type != FWPM_NET_EVENT_TYPE_CLASSIFY_DROP || !needed.into_iter().all(has) {
            return None;
        }
        // SAFETY: 标志写明了哪些字段有，类型写明了联合里是哪一个
        unsafe {
            let user = header.userId.cast();
            let system = EqualSid(user, self.system.0) != 0;
            if !system && EqualSid(user, self.user.0) == 0 {
                return None;
            }
            let address = match header.ipVersion {
                FWP_IP_VERSION_V6 => {
                    Ipv6Addr::from(header.Anonymous2.remoteAddrV6.byteArray16).into()
                }
                _ => Ipv4Addr::from(header.Anonymous2.remoteAddrV4).into(),
            };
            let program = has(FWPM_NET_EVENT_FLAG_APP_ID_SET).then(|| {
                let (data, size) = (header.appId.data.cast::<u16>(), header.appId.size / 2);
                let path: Vec<_> = (0..size as usize)
                    .map(|at| data.add(at).read_unaligned())
                    .collect();
                file_name(&path)
            });
            Some(Event {
                at: ticks(header.timeStamp),
                filter: (*event.Anonymous.classifyDrop).filterId,
                program: program.flatten(),
                address,
                port: has(FWPM_NET_EVENT_FLAG_REMOTE_PORT_SET).then_some(header.remotePort),
                protocol: has(FWPM_NET_EVENT_FLAG_IP_PROTOCOL_SET).then_some(header.ipProtocol),
                system,
            })
        }
    }
}

/// 路径里有用户名，只要最后的文件名。系统进程没有路径，只有名字
fn file_name(path: &[u16]) -> Option<String> {
    let text = String::from_utf16_lossy(path);
    let name = text.trim_end_matches('\0').rsplit('\\').next()?;
    (!name.is_empty()).then(|| name.chars().take(NAME).collect())
}

/// Windows 有没有在记拦截
fn collecting(engine: &Engine) -> io::Result<bool> {
    let mut value = ptr::null_mut();
    // SAFETY: 得到的值由 FwpmFreeMemory0 释放，类型对得上才读
    unsafe {
        check(FwpmEngineGetOption0(
            engine.0,
            FWPM_ENGINE_COLLECT_NET_EVENTS,
            &mut value,
        ))?;
        let on = (*value).r#type == FWP_UINT32 && (*value).Anonymous.uint32 != 0;
        FwpmFreeMemory0((&raw mut value).cast());
        Ok(on)
    }
}

/// 系统的线程往里放，来不及时只计数
struct Inbox {
    who: Who,
    events: SyncSender<Event>,
    lost: AtomicU64,
}

// SAFETY: SID 建好后只读
unsafe impl Sync for Inbox {}

/// 实时的拦截记录
struct Live<'a> {
    engine: &'a Engine,
    handle: HANDLE,
    events: Receiver<Event>,
    lost: &'static AtomicU64,
}

impl<'a> Live<'a> {
    fn start(engine: &'a Engine, who: Who) -> io::Result<Self> {
        let (sender, events) = mpsc::sync_channel(QUEUE);
        // 取消订阅时，系统的线程可能还在用它，所以不释放。只有桌面端重新连上时才会再有一份
        let inbox: &'static Inbox = Box::leak(Box::new(Inbox {
            who,
            events: sender,
            lost: AtomicU64::new(0),
        }));
        let mut every = FWPM_NET_EVENT_ENUM_TEMPLATE0::default();
        let subscription = FWPM_NET_EVENT_SUBSCRIPTION0 {
            enumTemplate: &mut every,
            ..Default::default()
        };
        let mut handle = ptr::null_mut();
        // SAFETY: 结构体活到调用结束，交给回调的数据一直有效
        check(unsafe {
            FwpmNetEventSubscribe2(
                engine.0,
                &subscription,
                Some(arrived),
                (&raw const *inbox).cast(),
                &mut handle,
            )
        })?;
        Ok(Self {
            engine,
            handle,
            events,
            lost: &inbox.lost,
        })
    }
}

impl Drop for Live<'_> {
    fn drop(&mut self) {
        // SAFETY: 句柄由订阅得到，只取消一次
        unsafe { FwpmNetEventUnsubscribe0(self.engine.0, self.handle) };
    }
}

unsafe extern "system" fn arrived(context: *mut core::ffi::c_void, event: *const FWPM_NET_EVENT3) {
    // SAFETY: 订阅时给的是 Inbox，一直有效；事件在回调期间有效
    unsafe {
        let inbox = &*context.cast::<Inbox>();
        if let Some(event) = event.as_ref().and_then(|event| inbox.who.read(event))
            && inbox.events.try_send(event).is_err()
        {
            inbox.lost.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Windows 还留着的、晚于 `after` 到 `until` 为止的拦截，和有没有缺。
/// 开机之前的不要：规则编号每次开机都重新排，对不上是哪一条
fn history(engine: &Engine, who: &Who, after: u64, until: u64) -> io::Result<(Vec<Event>, bool)> {
    // SAFETY: 无参数
    let boot = now().saturating_sub(unsafe { GetTickCount64() } * 10_000);
    let mut events = vec![];
    // 还有更早的，说明这之后的都没有丢
    let mut whole = false;
    let mut list = ptr::null_mut();
    // SAFETY: 枚举得到的数组由 FwpmFreeMemory0 释放，枚举句柄用完关闭
    unsafe {
        check(FwpmNetEventCreateEnumHandle0(
            engine.0,
            ptr::null(),
            &mut list,
        ))?;
        let result = loop {
            let (mut found, mut count) = (ptr::null_mut(), 0);
            let code = FwpmNetEventEnum3(engine.0, list, 256, &mut found, &mut count);
            if code != 0 || count == 0 {
                break check(code);
            }
            for event in std::slice::from_raw_parts(found, count as usize) {
                let at = ticks((**event).header.timeStamp);
                whole |= at <= after;
                if at > after.max(boot) && at <= until {
                    events.extend(who.read(&**event));
                }
            }
            FwpmFreeMemory0((&raw mut found).cast());
        };
        FwpmNetEventDestroyEnumHandle0(engine.0, list);
        result?;
    }
    events.sort_by_key(|event| event.at);
    Ok((events, whole && after >= boot))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(program: &str, address: &str, port: u16) -> Event {
        Event {
            at: 1,
            filter: 7,
            program: Some(program.into()),
            address: address.parse().unwrap(),
            port: Some(port),
            protocol: Some(6),
            system: false,
        }
    }

    /// 一样的合成一条，次数不丢；自检、别的规则和别的系统服务的都不报
    #[test]
    fn only_our_blocks_are_reported_and_same_ones_are_merged() {
        let direct = event("curl.exe", "192.0.2.9", 80);
        let later = Event {
            at: 5,
            ..direct.clone()
        };
        let foreign = Event {
            filter: 8,
            ..direct.clone()
        };
        let service = Event {
            system: true,
            ..direct.clone()
        };
        let cowork = Event {
            filter: 9,
            system: true,
            ..event("cowork-svc.exe", "192.0.2.9", 443)
        };
        let events = [
            direct.clone(),
            event("curl.exe", "2001:db8::9", 80),
            later,
            direct,
            foreign,
            service,
            cowork,
            event("ioswitch.exe", "192.0.2.1", 443),
            event("ioswitch.exe", "2001:db8::1", 443),
            // 别的程序连同一个地址不是自检
            event("curl.exe", "192.0.2.1", 443),
        ];
        let found = merge(events.into_iter(), |event| match event.filter {
            7 => Some(Guard::Direct),
            9 => Some(Guard::Cowork),
            _ => None,
        });
        let shown: Vec<_> = found
            .iter()
            .map(|it| (it.address.to_string(), it.count, it.at))
            .collect();
        let expected = [
            ("192.0.2.9", 3, 5),
            ("2001:db8::9", 1, 1),
            ("192.0.2.9", 1, 1),
            ("192.0.2.1", 1, 1),
        ];
        assert_eq!(
            shown,
            expected.map(|(address, count, at)| (address.to_string(), count, at))
        );
        assert_eq!(found[2].guard, Guard::Cowork);
    }

    #[test]
    fn only_the_file_name_is_kept() {
        let name = |path: &str| file_name(&wide(path));
        assert_eq!(
            name(r"\device\harddiskvolume3\users\private\some app.exe").as_deref(),
            Some("some app.exe")
        );
        assert_eq!(name("System").as_deref(), Some("System"));
        assert_eq!(name(""), None);
        assert_eq!(name(&"a".repeat(500)).unwrap().len(), NAME);
    }

    /// 一条消息装得下最多的那么多项
    #[test]
    fn a_full_batch_fits_in_one_message() {
        let blocked = Blocked {
            at: u64::MAX,
            guard: Guard::ClaudeProgram,
            program: Some("程".repeat(NAME)),
            address: IpAddr::from([0xffff_u16; 8]),
            port: Some(u16::MAX),
            protocol: Some(u8::MAX),
            count: u64::MAX,
        };
        let message = Message::Blocked(vec![blocked; BATCH]);
        let text = serde_json::to_vec(&message).unwrap();
        assert!(text.len() < crate::protocol::MAX_FRAME, "{}", text.len());
        assert_eq!(serde_json::from_slice::<Message>(&text).unwrap(), message);
    }

    /// 要放进路径和访问控制的，只收真的用户编号
    #[test]
    fn only_a_real_sid_is_accepted() {
        assert!(valid(&process::user_sid().unwrap()));
        for bad in ["", "BA", "S-1-", r"S-1-5\..\..", "S-1-5-18)(A;;GA;;;WD"] {
            assert!(!valid(bad), "{bad}");
            assert!(home(bad).is_err() && run(bad).is_err());
        }
        // 普通程序开的管道，桌面端不认
        let name = format!("{}-own-{}", pipe_name("test"), std::process::id());
        let _listener = Listener::bind(&name).unwrap();
        let start = || Err(Problem::Start);
        let feed = Feed::connect(&name, start, Duration::from_secs(5)).unwrap();
        let elevated = process::current_elevated();
        assert!(elevated || !system_owned(feed.0.raw()).unwrap());
        let gone = Feed::connect(&format!("{name}-gone"), start, Duration::from_secs(5));
        assert!(matches!(gone, Err(Problem::Start)));
    }

    #[test]
    fn windows_time_becomes_system_time() {
        let apart = time(now()).duration_since(SystemTime::now());
        let apart = apart.unwrap_or_else(|error| error.duration());
        assert!(apart < Duration::from_secs(5), "{apart:?}");
    }

    // DIAG-BEGIN
    unsafe fn describe(engine: &Engine, who: &Who, event: &FWPM_NET_EVENT3) -> String {
        use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
        unsafe {
            let header = &event.header;
            let mut user = String::from("none");
            if header.flags & FWPM_NET_EVENT_FLAG_USER_ID_SET != 0 && !header.userId.is_null() {
                let mut text = ptr::null_mut();
                ConvertSidToStringSidW(header.userId.cast(), &mut text);
                let len = (0..).take_while(|i| *text.add(*i) != 0).count();
                user = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
            }
            let drop = event.r#type == FWPM_NET_EVENT_TYPE_CLASSIFY_DROP;
            let filter = drop.then(|| (*event.Anonymous.classifyDrop).filterId);
            let size = header.appId.size as usize / 2;
            let app = (size > 0 && !header.appId.data.is_null()).then(|| {
                let data = header.appId.data.cast::<u16>();
                let path: Vec<_> = (0..size).map(|at| data.add(at).read_unaligned()).collect();
                file_name(&path)
            });
            format!(
                "at={} type={} flags={:#x} ver={} proto={} port={} user={user} filter={filter:?} guard={:?} app={app:?} read={}",
                ticks(header.timeStamp),
                event.r#type,
                header.flags,
                header.ipVersion,
                header.ipProtocol,
                header.remotePort,
                filter.and_then(|id| engine.guard(id)),
                who.read(event).is_some(),
            )
        }
    }

    struct Raw {
        engine: Engine,
        who: Who,
        seen: std::sync::Mutex<Vec<String>>,
    }

    unsafe extern "system" fn raw(context: *mut core::ffi::c_void, event: *const FWPM_NET_EVENT3) {
        unsafe {
            let own = &*context.cast::<Raw>();
            let text = describe(&own.engine, &own.who, &*event);
            own.seen.lock().unwrap().push(text);
        }
    }

    #[test]
    #[ignore = "临时诊断"]
    fn system_zone_diag() {
        let sid = process::user_sid().unwrap();
        let curl = |port: u16| {
            let env: Vec<_> = std::env::vars_os().collect();
            let url = format!("http://192.0.2.9:{port}/");
            let args = ["--noproxy", "*", "--max-time", "4", &url].map(Into::into);
            let program = Path::new(r"C:\Windows\System32\curl.exe");
            let mut child = process::spawn_detached(program, &args, &env).unwrap();
            child.resume().unwrap();
            child.process.wait(Some(Duration::from_secs(10))).unwrap()
        };
        let mut out = vec![format!("user {sid} fence {:?}", fence::installed())];
        let engine = Engine::open().unwrap();
        out.push(format!("collecting {:?}", collecting(&engine)));
        let began = now();
        for zero in [true, false] {
            let own: &'static Raw = Box::leak(Box::new(Raw {
                engine: Engine::open().unwrap(),
                who: Who::new(&sid).unwrap(),
                seen: Default::default(),
            }));
            let mut every = FWPM_NET_EVENT_ENUM_TEMPLATE0::default();
            let subscription = FWPM_NET_EVENT_SUBSCRIPTION0 {
                enumTemplate: if zero { &mut every } else { ptr::null_mut() },
                ..Default::default()
            };
            let mut handle = ptr::null_mut();
            let code = unsafe {
                let own = (&raw const *own).cast();
                FwpmNetEventSubscribe2(engine.0, &subscription, Some(raw), own, &mut handle)
            };
            let exit = curl(if zero { 8101 } else { 8102 });
            thread::sleep(Duration::from_secs(4));
            let seen = own.seen.lock().unwrap();
            out.push(format!(
                "template {zero} code {code:#x} curl {exit:?} live {}",
                seen.len()
            ));
            out.extend(seen.iter().rev().take(15).cloned());
        }
        let who = Who::new(&sid).unwrap();
        let live = Live::start(&engine, Who::new(&sid).unwrap()).unwrap();
        out.push(format!("drop {:?}", drop_privileges()));
        let engine2 = Engine::open();
        out.push(format!("open again {}", engine2.is_ok()));
        let after = Live::start(engine2.as_ref().unwrap(), Who::new(&sid).unwrap()).unwrap();
        curl(8103);
        thread::sleep(Duration::from_secs(4));
        out.push(format!(
            "live before {:?}",
            live.events.try_iter().collect::<Vec<_>>()
        ));
        out.push(format!(
            "live after {:?}",
            after.events.try_iter().collect::<Vec<_>>()
        ));
        unsafe {
            let mut list = ptr::null_mut();
            let code = FwpmNetEventCreateEnumHandle0(engine.0, ptr::null(), &mut list);
            out.push(format!("enum {code:#x}"));
            let mut all = 0;
            loop {
                let (mut found, mut count) = (ptr::null_mut(), 0);
                let code = FwpmNetEventEnum3(engine.0, list, 256, &mut found, &mut count);
                if code != 0 || count == 0 {
                    out.push(format!("end {code:#x} all {all}"));
                    break;
                }
                all += count;
                for event in std::slice::from_raw_parts(found, count as usize) {
                    let port = (**event).header.remotePort;
                    if ticks((**event).header.timeStamp) > began && (8100..8110).contains(&port) {
                        out.push(format!("history {}", describe(&engine, &who, &**event)));
                    }
                }
            }
        }
        panic!("\n{}", out.join("\n"));
    }
    // DIAG-END
}
