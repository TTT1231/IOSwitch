//! 受管终端的启动保护。桌面端的「终端」菜单和 `ioswitch -c --managed` 都走这里：
//!
//! 1. 先建好本实例的作业和一次性管道，再让窗口运行 `ioswitch __helper`。
//! 2. 助手报到：核实它是同版 ioswitch.exe、同一会话和权限，确认它在作业里。
//! 3. 助手以档案环境创建挂起的 Shell，放进桌面端给它的作业；核实 Shell 是助手创建的、
//!    也在作业里，才让助手恢复它。
//! 4. 用户启动脚本执行完，检查程序报告两次：先提醒冲突，Shell 修正后再核对。
//! 5. 最终确认：运行编号没变、实例没被取消，才算打开成功。
//!
//! 等待窗口和脚本时不持有流程锁。停档、切档会丢掉会话和它的作业，等待随即取消；
//! 任何一步失败都只结束本次实例的作业，不影响其他终端。

use std::{
    ffi::OsString,
    fs, io,
    os::windows::process::CommandExt,
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use super::{
    App, Error, Host, Kind, RunningApp, Shared, Stage as AppStage, instance::Ticket,
    lifecycle::Tag, lock, next_instance, protect, window,
};
use crate::accounts::Platform;
use ioswitch_terminal::{
    account,
    check::{self, EXPIRED},
    env, fence,
    pipe::{self, Listener, Pipe, Wait},
    process::{self as terminal_process, Process},
    protocol::{self, Launch, LaunchReply, Shell, Stage, StartPlan},
    shell::{self, Context},
};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

/// 窗口第一次打开要初始化，慢的机器上需要十几秒
const HELLO: Duration = Duration::from_secs(20);
/// 用户启动脚本最多执行这么久，超时按卡住处理
const SCRIPTS: Duration = Duration::from_secs(120);
const REPLY: Duration = Duration::from_secs(10);

const CHANGED: &str = "档案已停止或切换，终端没有打开，请重试";

/// 现在的时间，和进程创建时间一样用 FILETIME：1601 年起的 100 纳秒数
pub(super) fn now() -> u64 {
    const UNIX_TO_FILETIME: u64 = 11_644_473_600;
    let since_unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    (since_unix.as_secs() + UNIX_TO_FILETIME) * 10_000_000
        + u64::from(since_unix.subsec_nanos() / 100)
}

fn verify_peer(pipe: &Pipe, program: &Path, since: u64) -> io::Result<Process> {
    let pid = pipe.client_pid()?;
    // 先只用查询权限核对权限级别：以管理员身份运行的进程，普通权限连加入作业的权限都拿不到
    let elevated = Process::open_query(pid).and_then(|peer| peer.elevated());
    if elevated.unwrap_or(true) != terminal_process::current_elevated() {
        return Err(io::Error::other("终端和 IOSwitch 的权限不同"));
    }
    let peer = Process::open_for_job(pid)?;
    let image = peer.image()?;
    if !terminal_process::same_file(&image, program) {
        return Err(io::Error::other("对方不是同版的 ioswitch.exe"));
    }
    if peer.session()? != terminal_process::current_session() {
        return Err(io::Error::other("对方不在当前登录会话"));
    }
    if peer.created()? < since {
        return Err(io::Error::other("对方早于本次启动"));
    }
    Ok(peer)
}

impl Shared {
    pub(super) fn launch_terminal(
        &self,
        app: &App,
        shell: Shell,
        host: Option<&Host>,
        badge: Option<&str>,
        tag: &Tag,
    ) -> Result<u32, Error> {
        let failed = |message: &str| Error::App(format!("{}：{message}", app.name));
        let cli = self
            .settings
            .cli
            .clone()
            .filter(|cli| cli.is_file())
            .ok_or_else(|| failed("缺少 ioswitch.exe，请重新安装 IOSwitch"))?;
        self.check_fence()?;
        self.confirm_exit()?;
        // 受管终端是给 Claude Code 用的，和 Claude 网页版条件相同
        let run = self.run_id();
        self.check_node(Platform::Claude, &|| self.run_id() == run)?;
        let language = self.language();
        let zone = self.timezone();
        let token = protocol::ticket();
        if token.is_empty() {
            return Err(failed("无法生成随机数"));
        }
        let report = pipe::launch_name(&token).map_err(|error| failed(&error.to_string()))?;
        let listener = Listener::bind(&report).map_err(|error| failed(&error.to_string()))?;
        let since = now();
        let (ticket, port, profile) = {
            let _flow = lock(&self.flow);
            let mut inner = lock(&self.inner);
            let session = inner
                .session
                .as_mut()
                .ok_or_else(|| Error::App("当前没有激活的档案".into()))?;
            let job = session
                .apps
                .reserve()
                .map_err(|error| failed(&error.to_string()))?;
            let id = next_instance();
            session.fenced = true;
            session.children.push(RunningApp {
                id,
                tag: tag.within(&session.profile),
                name: app.name.clone(),
                kind: Kind::Terminal,
                stage: AppStage::Starting,
                child: None,
                job: job.clone(),
                window: None,
                web: None,
                desktop: None,
            });
            let ticket = Ticket::new(self, session.run_id.clone(), id, job);
            (ticket, session.endpoint.proxy_port, session.profile.clone())
        };
        let homes = lock(&self.homes).clone();
        let homes = homes.and_then(|find| find(&profile));
        let cancelled = || !ticket.current();

        // 打开窗口，让它运行助手。控制台窗口由桌面直接创建，助手一开始就在作业里
        let helper_args = vec!["__helper".to_string(), report.clone(), token.clone()];
        let linker = lock(&self.linker).clone();
        let shared = host.is_some_and(|host| window::is_shared(&host.program));
        let before = if shared { window::all() } else { vec![] };
        let _launcher = match host {
            None => {
                let env: Vec<(OsString, OsString)> = std::env::vars_os().collect();
                ticket
                    .job()
                    .spawn_console(&cli, &helper_args, &env, None, self.settings.hide_console)
                    .map_err(|error| failed(&format!("打不开终端窗口（{error}）")))?;
                None
            }
            Some(host) => {
                let mut line = vec![cli.as_os_str().to_owned()];
                line.extend(helper_args.iter().map(OsString::from));
                // 不给窗口程序档案代理，只有助手创建的 Shell 才有
                let mut command = Command::new(&host.program);
                command
                    .args(host.args(line))
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());
                let opened = match linker.clone().filter(|_| !shared) {
                    Some(linker) => window::open(&mut command, CREATE_NO_WINDOW, linker)
                        .map(|(launcher, guard)| (launcher, Some(guard))),
                    None => command
                        .creation_flags(CREATE_NO_WINDOW)
                        .spawn()
                        .map(|launcher| (launcher, None)),
                };
                let (launcher, guard) = opened.map_err(|error| {
                    failed(&format!(
                        "打不开终端程序 {}（{error}）",
                        host.program.display()
                    ))
                })?;
                ticket.with(|app| app.window = guard);
                // 有的终端程序本身就是窗口，会一直运行，不等它退出
                Some(launcher)
            }
        };

        let waiting = |error: io::Error, timeout: &str| {
            if cancelled() {
                Error::App(CHANGED.into())
            } else if error.kind() == io::ErrorKind::TimedOut {
                failed(timeout)
            } else {
                failed(&error.to_string())
            }
        };
        let helper_pipe = listener
            .accept(Wait::up_to(HELLO).or_cancel(&cancelled))
            .map_err(|error| waiting(error, "没有等到终端打开"))?;
        let helper = verify_peer(&helper_pipe, &cli, since)
            .map_err(|error| failed(&format!("无法接管终端窗口：{error}")))?;
        ticket
            .job()
            .enroll(&helper)
            .map_err(|error| failed(&format!("无法接管终端窗口：{error}")))?;
        match helper_pipe.receive::<Launch>(Wait::up_to(REPLY).or_cancel(&cancelled)) {
            Ok(Launch::Hello { ticket: reported }) if reported == token => {}
            _ => {
                let _ = helper_pipe.send(&LaunchReply::Deny {
                    message: EXPIRED.into(),
                });
                return Err(failed(EXPIRED));
            }
        }
        if shared
            && let Some(linker) = linker.clone()
            && let Ok(Some(owner)) = terminal_process::parent_of(helper.id())
        {
            let title = host.and_then(Host::title);
            let guard = window::follow(owner, &before, title, linker);
            ticket.with(|app| app.window = Some(guard));
        }
        let job = ticket
            .job()
            .share_shell(&helper, linker, &cli)
            .map_err(|error| failed(&format!("无法接管终端窗口：{error}")))?;
        let helper_created = helper.created().unwrap_or(since);
        let helper_pid = helper.id();
        ticket.set_root(helper);

        // 交给助手的启动计划。只执行一条命令的 Shell 不进入交互，不加启动脚本
        let scripted = shell::scripted(shell, &app.args);
        let plan = if scripted {
            StartPlan {
                program: app.program.clone(),
                args: app.args.clone(),
                raw: None,
                cwd: app.cwd.clone(),
                proxy_port: port,
                extra: zone
                    .map(|zone| ("TZ".into(), zone))
                    .into_iter()
                    .chain(language.map(|language| ("LANG".into(), shell::lang(language))))
                    .chain(homes.iter().flat_map(|homes| {
                        [
                            (env::CODEX_HOME, &homes.codex),
                            (env::CLAUDE_HOME, &homes.claude),
                        ]
                        .map(|(name, home)| (name.into(), home.to_string_lossy().into_owned()))
                    }))
                    .chain([(account::TERMINAL.into(), token.clone())])
                    .collect(),
                later: self.settings.later.clone(),
                job,
            }
        } else {
            // 启动脚本放在只有当前用户能改的临时目录，下次启动时整个清空
            let temp = self.settings.temp_dir.join("terminal");
            if shell == Shell::Bash {
                protect(&temp)?;
            }
            let launch = shell::launch(
                shell,
                &Context {
                    port,
                    check: &cli,
                    report: &report,
                    ticket: &token,
                    badge: badge.unwrap_or_default(),
                    cwd: app.cwd.as_deref(),
                    zone: zone.as_deref(),
                    language,
                    codex: homes.as_ref().map(|homes| &*homes.codex),
                    claude: homes.as_ref().map(|homes| &*homes.claude),
                    later: self.settings.later.as_deref(),
                    temp: &temp,
                },
            );
            if let Some((path, text)) = &launch.rc {
                *lock(&ticket.rc) = Some(path.clone());
                fs::write(path, text).map_err(|error| failed(&error.to_string()))?;
            }
            StartPlan {
                program: app.program.clone(),
                args: launch.args,
                raw: launch.raw,
                cwd: app.cwd.clone(),
                proxy_port: port,
                extra: launch.extra,
                later: self.settings.later.clone(),
                job,
            }
        };
        helper_pipe
            .send(&LaunchReply::Start(plan))
            .map_err(|error| failed(&error.to_string()))?;

        // 核实挂起的 Shell：助手创建的、就是选的程序、在本实例的作业里、带着断网标记
        let shell_process =
            match helper_pipe.receive::<Launch>(Wait::up_to(REPLY).or_cancel(&cancelled)) {
                Ok(Launch::Spawned {
                    ticket: reported,
                    pid,
                }) if reported == token => {
                    Process::open(pid).map_err(|error| failed(&error.to_string()))?
                }
                _ => return Err(failed("终端没有启动 Shell")),
            };
        let deny = |message: &str| {
            let _ = helper_pipe.send(&LaunchReply::Deny {
                message: message.into(),
            });
            Error::App(message.into())
        };
        let image = shell_process
            .image()
            .map_err(|error| failed(&error.to_string()))?;
        let genuine = terminal_process::same_name(&image, &app.program)
            && terminal_process::parent_of(shell_process.id())
                .ok()
                .flatten()
                == Some(helper_pid)
            && shell_process.created().unwrap_or(0) >= helper_created
            && ticket.job().contains(&shell_process).unwrap_or(false)
            && fence::marked(&shell_process).unwrap_or(false);
        if !genuine {
            return Err(deny(&format!(
                "{}：无法确认终端在 IOSwitch 管理下",
                app.name
            )));
        }
        helper_pipe
            .send(&LaunchReply::Resume)
            .map_err(|error| failed(&error.to_string()))?;

        let checker = if scripted {
            None
        } else {
            Some(self.review(
                &listener,
                &ticket,
                &shell_process,
                &cli,
                &token,
                port,
                &failed,
            )?)
        };
        if !ticket.commit() {
            if let Some(checker) = &checker {
                let _ = checker.send(&LaunchReply::Deny {
                    message: CHANGED.into(),
                });
            }
            return Err(Error::App(CHANGED.into()));
        }
        if let Some(checker) = &checker {
            let _ = checker.send(&LaunchReply::Continue { notes: vec![] });
        }
        let _ = helper_pipe.send(&LaunchReply::Released);
        Ok(shell_process.id())
    }

    /// 等启动脚本里的检查程序报告两次。返回第二次报告的管道，最终确认后再回复它
    #[allow(clippy::too_many_arguments)]
    fn review(
        &self,
        listener: &Listener,
        ticket: &Ticket,
        shell: &Process,
        cli: &Path,
        token: &str,
        port: u16,
        failed: &dyn Fn(&str) -> Error,
    ) -> Result<Pipe, Error> {
        let deadline = Instant::now() + SCRIPTS;
        let stop = || !ticket.current() || !shell.alive();
        loop {
            let checker = listener
                .accept(Wait::until(deadline).or_cancel(&stop))
                .map_err(|error| {
                    if !ticket.current() {
                        Error::App(CHANGED.into())
                    } else if !shell.alive() {
                        // 退出码能分清是检查没通过、启动脚本自己退出，还是程序没启动起来
                        let code = match shell.wait(Some(Duration::ZERO)) {
                            Ok(Some(code)) if code > 0xFFFF => format!("（退出码 {code:#X}）"),
                            Ok(Some(code)) => format!("（退出码 {code}）"),
                            _ => String::new(),
                        };
                        failed(&format!("终端在启动脚本执行完之前退出了{code}"))
                    } else if error.kind() == io::ErrorKind::TimedOut {
                        failed("启动脚本执行太久，终端没有打开")
                    } else {
                        failed(&error.to_string())
                    }
                })?;
            // 只认本实例作业里的同版 ioswitch.exe
            let trusted = checker
                .client_pid()
                .and_then(Process::open_query)
                .is_ok_and(|peer| {
                    peer.image()
                        .is_ok_and(|image| terminal_process::same_file(&image, cli))
                        && ticket.job().contains(&peer).unwrap_or(false)
                });
            if !trusted {
                continue;
            }
            let Ok(Launch::Check {
                ticket: reported,
                stage,
                env,
                ..
            }) = checker.receive::<Launch>(Wait::up_to(REPLY).or_cancel(&stop))
            else {
                continue;
            };
            if reported != token {
                let _ = checker.send(&LaunchReply::Deny {
                    message: EXPIRED.into(),
                });
                continue;
            }
            let reply = check::review(stage, &env, port);
            if stage == Stage::Profile {
                let _ = checker.send(&reply);
                continue;
            }
            if let LaunchReply::Deny { message } = &reply {
                let _ = checker.send(&reply);
                return Err(Error::App(message.clone()));
            }
            return Ok(checker);
        }
    }
}
