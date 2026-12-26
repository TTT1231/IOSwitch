//! 账号的 ChatGPT 桌面应用。
//!
//! 每个账号用自己的窗口数据和 Codex 数据，各有一个作业，可以同时开。打开前的检查和网页版一样，
//! 只能经档案代理联网。它点开的外部网页由 `link` 接住，不会落到日常浏览器。
//!
//! 点 × 只是收到托盘，主进程还在就算在运行。

use std::{
    ffi::OsString,
    io,
    os::windows::io::AsHandle,
    path::{Path, PathBuf},
    sync::{Arc, Weak},
    thread,
    time::{Duration, Instant},
};

use ioswitch_terminal::{
    env, links,
    process::{Suspended, same_file, spawn_app},
    webrtc,
};
use serde::Serialize;

use super::{
    Endpoint, Error, Kind, Linker, RunningApp, Shared, Stage, Status, browser, config::WEB_HOST,
    instance::Ticket, lock, next_instance, process::Job, profile_env,
};
use crate::{accounts::Platform, browser::window};

const CHANGED: &str = "档案已停止或切换，ChatGPT 没有打开";
const BROKEN: &str = "ChatGPT 没能打开，请重试";
/// 第一次打开要解压组件，机器忙时更久
const WINDOW: Duration = Duration::from_secs(60);
/// 再启动一次，原来的窗口出来后它自己马上退出
const SHOW: Duration = Duration::from_secs(10);
const WATCH: Duration = Duration::from_millis(250);

/// 商店里的 ChatGPT 注册的启动别名。包目录里的程序不能直接启动
const ALIAS: &str = r"Microsoft\WindowsApps\OpenAI.Codex_2p2nqsd0c76g0\chatgpt-desktop.exe";

#[derive(Clone)]
pub struct Options {
    /// 测试用别的程序代替。为空时用电脑上装的 ChatGPT
    pub program: Option<PathBuf>,
    /// 额外的启动参数，只用于测试
    pub args: Vec<OsString>,
    /// 正常退出最多等多久，之后直接结束
    pub close: Duration,
    /// 拦哪些不从 IOSwitch 打开的。测试默认不拦，免得关掉电脑上开着的
    pub guard: Guard,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Guard {
    Off,
    /// 商店里的 ChatGPT
    Store,
    /// 测试用：只认这个程序
    Program(PathBuf),
}

impl Guard {
    /// 只认主程序。同一个包里还有沙箱服务、浏览器扩展程序和 `codex.exe`，不能动
    pub fn matches(&self, image: &Path) -> bool {
        match self {
            Self::Off => false,
            Self::Store => {
                let path = image.to_string_lossy().to_lowercase();
                path.contains(r"\windowsapps\openai.codex_") && path.ends_with(r"\app\chatgpt.exe")
            }
            Self::Program(own) => same_file(image, own),
        }
    }
}

impl Default for Options {
    fn default() -> Self {
        Self {
            program: None,
            args: vec![],
            close: Duration::from_secs(5),
            guard: Guard::Off,
        }
    }
}

impl Options {
    /// 没装时为空。别名是一种链接，不能用 `is_file` 查
    pub fn find(&self) -> Option<PathBuf> {
        let installed = || {
            let path = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join(ALIAS);
            path.symlink_metadata().is_ok().then_some(path)
        };
        self.program.clone().or_else(installed)
    }
}

/// 要打开的 ChatGPT
pub struct Launch {
    /// 账号编号，同一个账号只开一个
    pub account: String,
    /// 例如「GPT · 主账号」
    pub label: String,
    pub program: PathBuf,
    /// 和终端里的 `codex` 共用的数据目录
    pub home: PathBuf,
    /// 窗口自己的数据目录
    pub data: PathBuf,
    /// 从外面打开时带的链接或文件夹，转交给它
    pub open: Vec<OsString>,
    /// 接住它点开的外部网页
    pub link: Linker,
}

/// 登记的实例多出来的内容
pub(super) struct Desktop {
    pub account: String,
    /// 丢弃后就不再拦浏览器
    links: Option<links::Watch>,
}

/// 界面上看到的一个 ChatGPT。`open` 为假时还在打开
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DesktopState {
    pub account: String,
    pub open: bool,
}

enum Reserved<'a> {
    New(Ticket<'a>, Endpoint),
    Open(Arc<Job>, Endpoint),
    /// 另一次打开还没结束
    Busy,
}

fn problem(message: &str) -> Error {
    Error::Command(message.into())
}

/// 界面的请求不读代理变量，要用参数。域名也不能由它自己查，会漏给本地网络
fn args(launch: &Launch, proxy_port: u16) -> Vec<OsString> {
    let mut data = OsString::from("--user-data-dir=");
    data.push(&launch.data);
    vec![
        data,
        format!("--proxy-server=http://{WEB_HOST}:{proxy_port}").into(),
        "--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE localhost, EXCLUDE 127.0.0.1, EXCLUDE [::1]"
            .into(),
        "--disable-quic".into(),
        format!("--webrtc-ip-handling-policy={}", webrtc::VALUE).into(),
    ]
}

impl Shared {
    pub(super) fn open_desktop(self: &Arc<Self>, launch: &Launch) -> Result<(), Error> {
        let (ticket, at) = match self.reserve_desktop(launch)? {
            Reserved::New(ticket, at) => (ticket, at),
            Reserved::Open(job, at) => return self.show_desktop(launch, &job, at),
            Reserved::Busy => return Ok(()),
        };
        self.check_fence()?;
        self.confirm_exit()?;
        self.check_node(Platform::Gpt, &|| ticket.current())?;
        // 它启动时读 Windows 的时区，要先改好
        self.follow_zone();
        let link = launch.link.clone();
        // 要在作业里有进程之前看着
        let watch = links::watch(ticket.job().as_handle(), move |url| link(&url))
            .map_err(|_| problem(BROKEN))?;
        let command = self.desktop_command(launch, at);
        // 在锁里启动：停档已经结束作业时，不会再往里放进程
        let child = ticket
            .with(|app| {
                if let Some(desktop) = &mut app.desktop {
                    desktop.links = Some(watch);
                }
                ticket.job().start(command)
            })
            .ok_or_else(|| problem(CHANGED))?
            .map_err(|_| problem(BROKEN))?;
        let end = Instant::now() + WINDOW;
        while !window::open(&ticket.job().pids()) {
            if !ticket.current() {
                return Err(problem(CHANGED));
            }
            if !child.alive() || Instant::now() >= end {
                return Err(problem(BROKEN));
            }
            thread::sleep(Duration::from_millis(50));
        }
        ticket.set_root(child);
        if !ticket.commit() {
            return Err(problem(CHANGED));
        }
        self.watch_desktop(&ticket);
        Ok(())
    }

    fn reserve_desktop(&self, launch: &Launch) -> Result<Reserved<'_>, Error> {
        let _flow = lock(&self.flow);
        let mut inner = lock(&self.inner);
        let running = inner.state.status == Status::Running;
        let Some(session) = inner.session.as_mut().filter(|_| running) else {
            return Err(problem("当前没有激活的档案"));
        };
        let at = session.endpoint;
        let same = |app: &&mut RunningApp| {
            app.desktop
                .as_ref()
                .is_some_and(|desktop| desktop.account == launch.account)
        };
        if let Some(app) = session.children.iter_mut().find(same) {
            let alive = app
                .child
                .as_mut()
                .is_some_and(super::ManagedChild::is_running);
            return Ok(if app.stage == Stage::Running && alive {
                Reserved::Open(app.job.clone(), at)
            } else {
                Reserved::Busy
            });
        }
        let job = session.apps.reserve().map_err(|_| problem(BROKEN))?;
        let id = next_instance();
        session.fenced = true;
        session.children.push(RunningApp {
            id,
            name: format!("{} ChatGPT", launch.label),
            kind: Kind::Desktop,
            stage: Stage::Starting,
            child: None,
            job: job.clone(),
            window: None,
            web: None,
            desktop: Some(Desktop {
                account: launch.account.clone(),
                links: None,
            }),
        });
        let ticket = Ticket::new(self, session.run_id.clone(), id, job);
        inner.refresh_apps();
        Ok(Reserved::New(ticket, at))
    }

    fn desktop_command(
        &self,
        launch: &Launch,
        at: Endpoint,
    ) -> impl FnOnce() -> io::Result<Suspended> + use<> {
        let mut vars = browser::without_compat(profile_env(at, self.settings.cli.as_deref()));
        let text = |path: &PathBuf| path.to_string_lossy().into_owned();
        env::overlay(
            &mut vars,
            &[
                (env::CODEX_HOME.into(), text(&launch.home)),
                ("CODEX_ELECTRON_USER_DATA_PATH".into(), text(&launch.data)),
            ],
        );
        let program = launch.program.clone();
        let mut args = args(launch, at.proxy_port);
        args.extend(self.settings.desktop.args.iter().cloned());
        args.extend(launch.open.iter().cloned());
        move || spawn_app(&program, &args, &vars)
    }

    /// 已经开着的，再启动一次就会回到原来的窗口，收在托盘里的也会出来。
    /// 原来的恰好退出时，新启动的会变成主进程，放在单独的作业里结束掉
    fn show_desktop(&self, launch: &Launch, job: &Job, at: Endpoint) -> Result<(), Error> {
        let again = Job::new().map_err(|_| problem(BROKEN))?;
        let child = again
            .start(self.desktop_command(launch, at))
            .map_err(|_| problem(BROKEN))?;
        let done = child.wait(Some(SHOW));
        again.stop();
        window::focus(&job.pids());
        match done {
            Ok(Some(_)) => Ok(()),
            _ => Err(problem(BROKEN)),
        }
    }

    /// 主进程退出后，把它留下的也结束掉
    fn watch_desktop(self: &Arc<Self>, ticket: &Ticket<'_>) {
        let shared: Weak<Self> = Arc::downgrade(self);
        let (run, id) = (ticket.run.clone(), ticket.id);
        thread::spawn(move || {
            loop {
                thread::sleep(WATCH);
                let Some(shared) = shared.upgrade() else {
                    return;
                };
                let alive = {
                    let mut inner = lock(&shared.inner);
                    let session = inner
                        .session
                        .as_mut()
                        .filter(|session| session.run_id == run);
                    let app = session
                        .and_then(|session| session.children.iter_mut().find(|app| app.id == id));
                    let Some(app) = app else {
                        return;
                    };
                    app.child
                        .as_mut()
                        .is_some_and(super::ManagedChild::is_running)
                };
                if !alive {
                    return shared.forget_app(&run, id);
                }
            }
        });
    }

    /// 请它正常退出，到时间还没退的直接结束。还在打开的直接取消
    pub(super) fn close_desktop(&self, account: &str) {
        let found = {
            let inner = lock(&self.inner);
            inner.session.as_ref().and_then(|session| {
                let app = session.children.iter().find(|app| {
                    app.desktop
                        .as_ref()
                        .is_some_and(|desktop| desktop.account == account)
                })?;
                Some((session.run_id.clone(), app.id, app.stage, app.job.clone()))
            })
        };
        let Some((run, id, stage, job)) = found else {
            return;
        };
        if stage == Stage::Running {
            quit(&[job], self.settings.desktop.close);
        }
        self.forget_app(&run, id);
    }
}

/// 请作业里的程序自己退出，到时间还没退的直接结束
pub(super) fn quit(jobs: &[Arc<Job>], limit: Duration) {
    for job in jobs {
        window::quit(&job.pids());
    }
    browser::wait_empty(jobs, limit);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_main_program_of_the_package_is_guarded() {
        let base =
            r"C:\Program Files\WindowsApps\OpenAI.Codex_26.1218.6710.0_x64__2p2nqsd0c76g0\app";
        let guarded = |rest: &str| Guard::Store.matches(&Path::new(base).join(rest));
        assert!(guarded("ChatGPT.exe"));
        for other in [
            r"resources\codex.exe",
            r"resources\codex-windows-sandbox-service.exe",
            r"resources\skydive\Skydive.exe",
        ] {
            assert!(!guarded(other), "{other}");
        }
        assert!(!Guard::Store.matches(Path::new(r"D:\tools\app\ChatGPT.exe")));
    }
}
