//! 给 `ioswitch` 命令用的本地管道。只有本机当前用户、当前登录会话、同一权限级别的
//! 同版 ioswitch.exe 能连上；不开 TCP 端口。只回答状态、准备和提交连接、打开受管终端，
//! 不接受启动命令、程序路径或代理入口。

use std::{
    io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use ioswitch_log::{Event, Level, Operation, Outcome, Value};
use ioswitch_terminal::{
    commands,
    pipe::{Listener, Pipe, Wait},
    process::{self, Process},
    protocol::{
        self, Code, Connected, ConnectionStatus, CoreState, DecodeError, Failure, LineState, Mode,
        Prepared, ProfileStatus, Reply, Request, Status, Validity,
    },
    ssh,
};

use crate::{
    app::{Core, ShellId, lock},
    network::{Run, Status as NetworkStatus, journal, reason::Reason},
};

/// 同时处理的连接数
const MAX_CLIENTS: usize = 16;
/// 普通连接从握手到提交的最长时间，包括用户启动脚本
const COMMIT_WAIT: Duration = Duration::from_secs(150);
const IDLE: Duration = Duration::from_secs(30);

pub struct Options {
    /// 管道名，正式版是 [`ioswitch_terminal::pipe::default_name`]
    pub name: String,
    /// 只接受这个 ioswitch.exe 连接
    pub cli: PathBuf,
}

pub struct Server {
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Server {
    /// 先停止接单，再等监听线程退出。已经在处理的请求随档案停止失效
    pub fn stop(mut self) {
        self.halt();
    }

    fn halt(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.halt();
    }
}

pub fn start(core: Arc<Core>, options: Options) -> io::Result<Server> {
    let log = core.network().settings().log.clone();
    let listener = Listener::bind(&options.name).inspect_err(|error| {
        let failed = journal::runtime(
            Level::Error,
            "ipc",
            "pipe_unavailable",
            "The ioswitch command cannot reach IOSwitch",
        );
        log.incident(failed.error(error));
    })?;
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    let cli = Arc::new(options.cli);
    let busy = Arc::new(AtomicUsize::new(0));
    let thread = thread::Builder::new()
        .name("ioswitch-ipc".into())
        .spawn(move || {
            let stopped = || flag.load(Ordering::SeqCst);
            while !stopped() {
                let pipe = match listener.accept(Wait::FOREVER.or_cancel(&stopped)) {
                    Ok(pipe) => pipe,
                    Err(_) if stopped() => return,
                    Err(_) => {
                        thread::sleep(Duration::from_millis(100));
                        continue;
                    }
                };
                if busy.fetch_add(1, Ordering::SeqCst) >= MAX_CLIENTS {
                    busy.fetch_sub(1, Ordering::SeqCst);
                    log.repeat(refused("busy"));
                    let _ = pipe.send(&Reply::Failed(Failure::new(
                        Code::Busy,
                        "IOSwitch 正忙，请稍后重试",
                    )));
                    continue;
                }
                let (core, cli, busy, flag) =
                    (core.clone(), cli.clone(), busy.clone(), flag.clone());
                let _ = thread::Builder::new()
                    .name("ioswitch-ipc-client".into())
                    .spawn(move || {
                        handle(&core, &pipe, &cli, &flag);
                        busy.fetch_sub(1, Ordering::SeqCst);
                    });
            }
        })?;
    Ok(Server {
        stop,
        thread: Some(thread),
    })
}

#[track_caller]
fn refused(code: &'static str) -> Event {
    journal::runtime(
        Level::Warn,
        "ipc",
        "caller_refused",
        "A program was not allowed to talk to IOSwitch",
    )
    .code(code)
}

/// 命令行要做什么，做成没有，在哪个终端里。网址、目录和终端里的命令都不写
fn told(core: &Core, caller: &Process, kind: &'static str, began: Instant, reply: &Reply) {
    let code = match reply {
        Reply::Failed(failure) => Some(match failure.code {
            Code::NoProfile => "no_profile",
            Code::NoAccount => "no_account",
            Code::Starting => "starting",
            Code::Changed => "profile_changed",
            Code::Stale => "connection_stale",
            Code::Elevation => "elevation_differs",
            Code::Version => "version_differs",
            Code::Busy => "busy",
            Code::Invalid => "invalid_request",
            Code::Launch => Reason::of(&failure.message).code,
            Code::Conflict => "terminal_proxy_conflict",
            Code::Untrusted => "lan_untrusted",
        }),
        _ => None,
    };
    let level = match code {
        Some(_) => Level::Warn,
        // 每次显示提示符、运行 claude 都会问
        None if matches!(kind, "status" | "account" | "accounts") => Level::Debug,
        None => Level::Info,
    };
    let event = journal::runtime(level, "ipc", "cli_request", "ioswitch sent a request")
        .duration(began.elapsed())
        .detail("request", kind);
    let network = core.network();
    let event = match level {
        Level::Debug => event,
        _ => network.about_process(caller, event),
    };
    network.settings().log.record(match code {
        Some(code) => event.outcome(Outcome::Failed).code(code),
        None => event.outcome(Outcome::Success),
    });
}

fn name_of(request: &Request) -> &'static str {
    match request {
        Request::Status { .. } => "status",
        Request::Connect {
            mode: Mode::Plain, ..
        } => "connect",
        Request::Connect {
            mode: Mode::Managed,
            ..
        } => "connect_managed",
        Request::Open { .. } => "open_link",
        Request::Account { .. } => "account",
        Request::Accounts { .. } => "accounts",
        Request::Lan { .. } => "lan",
        Request::Unfenced { .. } => "unfenced",
        Request::Commit | Request::Cancel => "unexpected",
    }
}

fn failed(code: Code, message: &str) -> Reply {
    Reply::Failed(Failure::new(code, message))
}

/// 是同版的 ioswitch.exe，或者它的包装程序
fn known(image: &Path, cli: &Path, later: Option<&Path>) -> bool {
    process::same_file(image, cli)
        || commands::NAMES.iter().chain(&ssh::NAMES).any(|name| {
            let file = Path::new(name).join(name).with_extension("exe");
            [cli.parent(), later]
                .into_iter()
                .flatten()
                .any(|dir| process::same_file(image, &dir.join(&file)))
        })
}

fn handle(core: &Arc<Core>, pipe: &Pipe, cli: &Path, stop: &AtomicBool) {
    let Some(caller) = pipe
        .client_pid()
        .ok()
        .and_then(|pid| Process::open_query(pid).ok())
    else {
        return;
    };
    let log = &core.network().settings().log;
    if caller.session().ok() != Some(process::current_session()) {
        log.repeat(refused("other_session"));
        return;
    }
    if caller.elevated().unwrap_or(true) != process::current_elevated() {
        log.repeat(refused("elevation_differs"));
        let _ = pipe.send(&failed(
            Code::Elevation,
            "IOSwitch 和当前终端的权限不同，请都用普通权限打开后重试",
        ));
        return;
    }
    let later = core.manager.settings().later.as_deref();
    let image = caller.image();
    if !image.as_ref().is_ok_and(|image| known(image, cli, later)) {
        let program = image.map_or(Value::UNKNOWN, |image| Value::program(&image));
        log.repeat(refused("unknown_program").detail("program", program));
        return;
    }
    let stopped = || stop.load(Ordering::SeqCst);
    loop {
        let request = match receive(pipe, Wait::up_to(IDLE).or_cancel(&stopped)) {
            Ok(request) => request,
            Err(Some(failure)) => {
                let _ = pipe.send(&Reply::Failed(failure));
                return;
            }
            Err(None) => return,
        };
        let (kind, began) = (name_of(&request), Instant::now());
        let _operation = Operation::new("command_line").enter();
        let reply = match request {
            Request::Status { connection } => {
                Reply::Status(status(core, Some(&caller), connection.as_deref()))
            }
            Request::Connect {
                mode: Mode::Plain,
                connection,
                ..
            } => match prepare(core, &caller, connection.as_deref()) {
                Ok((prepared, run)) => {
                    if pipe.send(&Reply::Prepared(prepared)).is_err() {
                        return;
                    }
                    match receive(pipe, Wait::up_to(COMMIT_WAIT).or_cancel(&stopped)) {
                        Ok(Request::Commit) => commit(core, &run),
                        _ => return,
                    }
                }
                Err(reply) => *reply,
            },
            Request::Connect {
                mode: Mode::Managed,
                shell,
                cwd,
                ..
            } => managed(core, shell, cwd),
            Request::Open { url, connection } => open(core, &caller, &url, connection.as_deref()),
            Request::Account {
                tool,
                pinned,
                terminal,
                connection,
            } => match running(core, &caller, connection.as_deref()) {
                Ok(run) => {
                    let (pinned, terminal) = (pinned.as_deref(), terminal.as_deref());
                    core.use_tool(&run.profile, tool, pinned, terminal, &caller)
                        .map_or_else(
                            |message| failed(Code::NoAccount, &message),
                            |(account, changed)| Reply::Account { account, changed },
                        )
                }
                Err(reply) => *reply,
            },
            Request::Accounts { connection } => {
                match running(core, &caller, connection.as_deref()) {
                    Ok(run) => core.tool_accounts(&run.profile).map_or_else(
                        |message| failed(Code::NoAccount, &message),
                        |accounts| Reply::Accounts { accounts },
                    ),
                    Err(reply) => *reply,
                }
            }
            Request::Lan { ip, connection } => {
                match running(core, &caller, connection.as_deref()) {
                    Ok(_) => core.permit_lan(ip).map_or_else(
                        |message| failed(Code::Untrusted, &message),
                        |()| Reply::Trusted,
                    ),
                    Err(reply) => *reply,
                }
            }
            Request::Unfenced { why, opened } => {
                let unfenced = journal::unfenced(why, opened);
                // 没打开的多半是还没装
                match opened {
                    true => {
                        log.incident(unfenced);
                    }
                    false => log.record(unfenced),
                }
                Reply::Noted
            }
            Request::Commit | Request::Cancel => failed(Code::Invalid, "请求无效"),
        };
        told(core, &caller, kind, began, &reply);
        if pipe.send(&reply).is_err() {
            return;
        }
    }
}

/// 读一条请求。版本不同时回一条失败，其他错误直接断开
fn receive(pipe: &Pipe, wait: Wait) -> Result<Request, Option<Failure>> {
    let body = pipe.receive_raw(wait).map_err(|_| None)?;
    match protocol::decode::<Request>(&body) {
        Ok(request) => Ok(request),
        Err(DecodeError::Version(_)) => Err(Some(Failure::new(
            Code::Version,
            "IOSwitch 和 ioswitch 命令的版本不一致，请更新 IOSwitch",
        ))),
        Err(DecodeError::Invalid(_)) => Err(Some(Failure::new(Code::Invalid, "请求无效"))),
    }
}

/// 命令行需要的状态。不含控制端口、密钥、订阅地址和节点凭据
pub fn status(core: &Core, caller: Option<&Process>, connection: Option<&str>) -> Status {
    let state = core.manager.state();
    let run = core.manager.run();
    let inner = lock(&core.inner);
    let current = inner
        .saved
        .current
        .as_deref()
        .and_then(|id| inner.saved.profiles.iter().find(|profile| profile.id == id));
    let core_state = match state.status {
        NetworkStatus::Running => CoreState::Running,
        NetworkStatus::Starting => CoreState::Starting,
        NetworkStatus::Stopped => CoreState::Stopped,
        NetworkStatus::Failed => CoreState::Failed,
    };
    let node = inner
        .active
        .as_ref()
        .map(|line| line.node.clone())
        .or_else(|| current.map(|profile| profile.node.clone()))
        .unwrap_or_default();
    let name = state
        .profile
        .clone()
        .or_else(|| current.map(|profile| profile.name.clone()));
    let profile = name
        .filter(|_| core_state != CoreState::Stopped || current.is_some())
        .map(|name| ProfileStatus {
            name,
            node,
            core: core_state,
            line: if state.subscriptions.iter().any(|sub| sub.missing) {
                LineState::Disconnected
            } else {
                LineState::Normal
            },
            proxy_port: run.as_ref().map(|run| run.proxy_port),
            error: state.error.clone(),
        });
    let connection = connection
        .and_then(protocol::parse_marker)
        .map(|(id, run_id)| {
            let validity = match &run {
                Some(run) if run.profile == id && run.run == run_id => Validity::Current,
                Some(run) if run.profile != id => Validity::OtherProfile,
                None if current.is_some_and(|profile| profile.id != id) => Validity::OtherProfile,
                _ => Validity::Expired,
            };
            ConnectionStatus {
                profile: inner
                    .saved
                    .profiles
                    .iter()
                    .find(|profile| profile.id == id)
                    .map(|profile| profile.name.clone()),
                validity,
            }
        });
    let resuming = inner.resuming;
    drop(inner);
    Status {
        version: env!("CARGO_PKG_VERSION").into(),
        resuming,
        profile,
        caller_managed: caller.is_some_and(|caller| core.manager.owns(caller)),
        connection,
    }
}

/// 没有运行中的档案时的回复
fn not_running(status: &Status) -> Reply {
    match &status.profile {
        _ if status.resuming => failed(Code::Starting, "IOSwitch 正在启动档案，请稍后重试"),
        Some(profile) if profile.core == CoreState::Starting => {
            failed(Code::Starting, "档案正在启动，请稍后重试")
        }
        _ => failed(Code::NoProfile, "请先在 IOSwitch 里激活档案"),
    }
}

fn prepare(
    core: &Core,
    caller: &Process,
    connection: Option<&str>,
) -> Result<(Prepared, Run), Box<Reply>> {
    let status = status(core, Some(caller), connection);
    if status.caller_managed {
        return Err(Reply::Already(status).into());
    }
    if let Some(connection) = &status.connection {
        let reply = match connection.validity {
            Validity::Current => Reply::Already(status),
            _ => failed(
                Code::Stale,
                "原连接已失效，请先输入 exit 返回原终端，再执行 ioswitch -c",
            ),
        };
        return Err(reply.into());
    }
    let (Some(run), Some(profile)) = (core.manager.run(), status.profile.as_ref()) else {
        return Err(not_running(&status).into());
    };
    core.manager
        .confirm_exit()
        .map_err(|error| failed(Code::Launch, &error.to_string()))?;
    core.look_commands();
    Ok((
        Prepared {
            profile: profile.name.clone(),
            node: profile.node.clone(),
            proxy_port: run.proxy_port,
            marker: protocol::marker(&run.profile, &run.run),
            language: core.manager.language().map(str::to_owned),
            timezone: core.manager.timezone(),
            codex: core.codex_home(&run.profile),
            claude: core.claude_home(&run.profile),
            later: core.manager.settings().later.clone(),
        },
        run,
    ))
}

/// 普通连接的最终确认：档案和运行编号都没变
fn commit(core: &Core, run: &Run) -> Reply {
    if core.manager.run().as_ref() != Some(run) {
        return failed(Code::Changed, "档案已停止或切换，没有连接，请重试");
    }
    connected(status(core, None, None))
}

fn connected(status: Status) -> Reply {
    let (profile, node) = status
        .profile
        .map(|profile| (profile.name, profile.node))
        .unwrap_or_default();
    Reply::Connected(Connected { profile, node })
}

fn managed(core: &Core, shell: protocol::Shell, cwd: PathBuf) -> Reply {
    let status = status(core, None, None);
    if core.manager.run().is_none() {
        return not_running(&status);
    }
    if !cwd.is_dir() {
        return failed(Code::Invalid, &format!("目录 {} 已不存在", cwd.display()));
    }
    match core.launch_shell(ShellId::from_kind(shell), Some(cwd)) {
        Ok(_) => connected(status),
        Err(error) => failed(Code::Launch, &readable(&error)),
    }
}

/// 问账号的在哪个档案里。只认受管终端、桌面应用和仍有效的普通连接，
/// 换了档案的不能用上新档案的账号
fn running(core: &Core, caller: &Process, connection: Option<&str>) -> Result<Run, Box<Reply>> {
    let run = core.manager.run();
    if let Some(run) = &run
        && core.manager.holds(caller)
    {
        return Ok(run.clone());
    }
    let Some((profile, id)) = connection.and_then(protocol::parse_marker) else {
        return Err(failed(Code::Invalid, "请在 IOSwitch 的终端里用").into());
    };
    run.filter(|run| run.profile == profile && run.run == id)
        .ok_or_else(|| {
            failed(
                Code::Stale,
                "原连接已失效，请先输入 exit 返回原终端，再执行 ioswitch -c",
            )
            .into()
        })
}

/// 只替受管终端和仍有效的普通连接打开网页，不能让别的终端里的网页用上档案线路
fn open(core: &Arc<Core>, caller: &Process, url: &str, connection: Option<&str>) -> Reply {
    let status = status(core, Some(caller), connection);
    if !status.caller_managed {
        match status.connection.map(|connection| connection.validity) {
            Some(Validity::Current) => {}
            Some(_) => {
                return failed(
                    Code::Stale,
                    "原连接已失效，网页没有打开。请先输入 exit 返回原终端，再执行 ioswitch -c",
                );
            }
            None => return failed(Code::Invalid, "请在 IOSwitch 的终端里打开网页"),
        }
    }
    match core.open_link(url) {
        Ok(()) => Reply::Opened,
        Err(message) => failed(Code::Launch, &message),
    }
}

/// 后端报错里给命令行看的部分，和界面上的说法一致
fn readable(error: &str) -> String {
    if error.contains("没有等到终端打开") {
        return "终端没有打开，检查 IOSwitch 设置里的终端程序和参数，或换一种窗口".into();
    }
    if let Some((_, program)) = error.split_once("打不开终端程序 ") {
        let program = program.split('（').next().unwrap_or(program);
        return format!("打不开 {program}，检查 IOSwitch 设置里的终端程序");
    }
    error
        .strip_prefix("应用启动失败：")
        .unwrap_or(error)
        .to_string()
}
