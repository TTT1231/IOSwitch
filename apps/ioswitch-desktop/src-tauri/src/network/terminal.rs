//! 受管终端的启动保护。桌面端的「终端」菜单和 `ioswitch -c --managed` 都走这里：
//!
//! 1. 先建好本实例的作业和一次性管道，再让窗口运行 `ioswitch __helper`。
//! 2. 助手报到：核实它是同版 ioswitch.exe、同一会话和权限，确认它在作业里。
//! 3. 助手以档案环境创建挂起的 Shell；核实 Shell 是助手创建的、也在作业里，才让助手恢复它。
//! 4. 用户启动脚本执行完，检查程序报告两次：先提醒冲突，Shell 修正后再核对。
//! 5. 最终确认：运行编号没变、实例没被取消，才算打开成功。
//!
//! 等待窗口和脚本时不持有流程锁。停档、切档会丢掉会话和它的作业，等待随即取消；
//! 任何一步失败都只结束本次实例的作业，不影响其他终端。

use std::{
    ffi::OsString,
    fs, io,
    os::windows::{io::AsHandle, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use super::{
    App, Error, Host, Kind, ManagedChild, RunningApp, Shared, Stage as AppStage, lock,
    next_instance, process::Job, protect,
};
use ioswitch_terminal::{
    check::{self, EXPIRED},
    pipe::{self, Listener, Pipe, Wait},
    process::{self as terminal_process, Process},
    protocol::{self, Launch, LaunchReply, Shell, Stage, StartPlan},
    shell::{self, Context, STORE_POWERSHELL},
};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

/// 窗口第一次打开要初始化，慢的机器上需要十几秒
const HELLO: Duration = Duration::from_secs(20);
/// 用户启动脚本最多执行这么久，超时按卡住处理
const SCRIPTS: Duration = Duration::from_secs(120);
const REPLY: Duration = Duration::from_secs(10);

const CHANGED: &str = "档案已停止或切换，终端没有打开，请重试";

/// 现在的时间，和进程创建时间一样用 FILETIME：1601 年起的 100 纳秒数
fn now() -> u64 {
    const UNIX_TO_FILETIME: u64 = 11_644_473_600;
    let since_unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    (since_unix.as_secs() + UNIX_TO_FILETIME) * 10_000_000
        + u64::from(since_unix.subsec_nanos() / 100)
}

/// 本次启动登记的实例
struct Ticket<'a> {
    shared: &'a Shared,
    run: String,
    id: u64,
    job: Arc<Job>,
    rc: Mutex<Option<PathBuf>>,
    done: AtomicBool,
}

impl Ticket<'_> {
    /// 会话没换、实例还在
    fn current(&self) -> bool {
        let inner = lock(&self.shared.inner);
        inner.session.as_ref().is_some_and(|session| {
            session.run_id == self.run && session.children.iter().any(|app| app.id == self.id)
        })
    }

    fn set_root(&self, root: Process) {
        let mut inner = lock(&self.shared.inner);
        if let Some(app) = inner
            .session
            .as_mut()
            .filter(|session| session.run_id == self.run)
            .and_then(|session| session.children.iter_mut().find(|app| app.id == self.id))
        {
            app.child = Some(ManagedChild::Handle(root));
        }
    }

    /// 最终确认：在同一把锁里核对运行编号和实例，确认后实例转为运行中
    fn commit(&self) -> bool {
        let mut inner = lock(&self.shared.inner);
        let committed = inner
            .session
            .as_mut()
            .filter(|session| session.run_id == self.run)
            .and_then(|session| session.children.iter_mut().find(|app| app.id == self.id))
            .map(|app| app.stage = AppStage::Running)
            .is_some();
        if committed {
            self.done.store(true, Ordering::SeqCst);
            inner.refresh_apps();
        }
        committed
    }
}

impl Drop for Ticket<'_> {
    /// 没有确认成功的启动：只结束本实例的作业，撤销登记，删掉临时文件
    fn drop(&mut self) {
        if let Some(rc) = lock(&self.rc).take() {
            let _ = fs::remove_file(rc);
        }
        if self.done.load(Ordering::SeqCst) {
            return;
        }
        let mut inner = lock(&self.shared.inner);
        match inner
            .session
            .as_mut()
            .filter(|session| session.run_id == self.run)
        {
            Some(session) => {
                session.apps.forget(&self.job);
                session.children.retain(|app| app.id != self.id);
            }
            None => {
                self.job.stop();
            }
        }
    }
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
    ) -> Result<u32, Error> {
        let failed = |message: &str| Error::App(format!("{}：{message}", app.name));
        let cli = self
            .settings
            .cli
            .clone()
            .filter(|cli| cli.is_file())
            .ok_or_else(|| failed("缺少 ioswitch.exe，请重新安装 IOSwitch"))?;
        if shell == Shell::PowerShell && terminal_process::packaged(&app.program) {
            return Err(Error::App(STORE_POWERSHELL.into()));
        }
        let token = protocol::ticket();
        if token.is_empty() {
            return Err(failed("无法生成随机数"));
        }
        let report = pipe::launch_name(&token).map_err(|error| failed(&error.to_string()))?;
        let listener = Listener::bind(&report).map_err(|error| failed(&error.to_string()))?;
        let since = now();
        let (ticket, port) = {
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
            session.children.push(RunningApp {
                id,
                name: app.name.clone(),
                kind: Kind::Terminal,
                stage: AppStage::Starting,
                child: None,
                job: job.clone(),
            });
            let ticket = Ticket {
                shared: self,
                run: session.run_id.clone(),
                id,
                job,
                rc: Mutex::new(None),
                done: AtomicBool::new(false),
            };
            (ticket, session.endpoint.proxy_port)
        };
        let cancelled = || !ticket.current();

        // 打开窗口，让它运行助手。控制台窗口由桌面直接创建，助手一开始就在作业里
        let helper_args = vec!["__helper".to_string(), report.clone(), token.clone()];
        let _launcher = match host {
            None => {
                let env: Vec<(OsString, OsString)> = std::env::vars_os().collect();
                ticket
                    .job
                    .spawn_console(&cli, &helper_args, &env, None, self.settings.hide_console)
                    .map_err(|error| failed(&format!("打不开终端窗口（{error}）")))?;
                None
            }
            Some(host) => {
                let mut line = vec![cli.as_os_str().to_owned()];
                line.extend(helper_args.iter().map(OsString::from));
                // 不给窗口程序档案代理，只有助手创建的 Shell 才有
                let launcher = Command::new(&host.program)
                    .args(host.args(line))
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .creation_flags(CREATE_NO_WINDOW)
                    .spawn()
                    .map_err(|error| {
                        failed(&format!(
                            "打不开终端程序 {}（{error}）",
                            host.program.display()
                        ))
                    })?;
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
            .job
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
                extra: vec![],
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
            }
        };
        helper_pipe
            .send(&LaunchReply::Start(plan))
            .map_err(|error| failed(&error.to_string()))?;

        // 核实挂起的 Shell：助手创建的、就是选的程序、在本实例的作业里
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
        if terminal_process::packaged(&image) && shell == Shell::PowerShell {
            return Err(deny(STORE_POWERSHELL));
        }
        let genuine = terminal_process::same_name(&image, &app.program)
            && terminal_process::parent_of(shell_process.id())
                .ok()
                .flatten()
                == Some(helper_pid)
            && shell_process.created().unwrap_or(0) >= helper_created
            && shell_process
                .in_job(ticket.job.as_handle())
                .unwrap_or(false);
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
                        failed("终端在启动脚本执行完之前退出了")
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
                        && peer.in_job(ticket.job.as_handle()).unwrap_or(false)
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
