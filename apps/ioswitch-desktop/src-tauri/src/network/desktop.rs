//! 账号的桌面应用：ChatGPT、Claude 和 Antigravity。
//!
//! 每个账号用自己的窗口数据和登录、对话，各有一个作业，可以同时开。打开前的检查和网页版一样，
//! 只能经档案代理联网。它点开的外部网页由 `link` 接住，不会落到日常浏览器。
//!
//! ChatGPT 和 Claude 点 × 只是收到托盘，主进程还在就算在运行。Antigravity 默认点 × 就退出。

use std::{
    ffi::OsString,
    io,
    net::Ipv4Addr,
    os::windows::io::AsHandle,
    path::{Path, PathBuf},
    sync::{Arc, Weak},
    thread,
    time::{Duration, Instant},
};

use ioswitch_terminal::{
    claude, cowork, env, links,
    process::{Process, Suspended, same_file, spawn_app},
    remote::{self, Way, is_antigravity, is_claude},
    webrtc,
};
use serde::Serialize;

use super::{
    Endpoint, Error, Kind, Linker, RunningApp, Shared, Stage, Status, browser, instance::Ticket,
    lock, next_instance, policy, process::Job, profile_env,
};
use crate::{accounts::Platform, browser::window};

/// 第一次打开要解压组件，机器忙时更久
const WINDOW: Duration = Duration::from_secs(60);
/// 再启动一次，原来的窗口出来后它自己马上退出
const SHOW: Duration = Duration::from_secs(10);
const WATCH: Duration = Duration::from_millis(250);
/// 应用运行时一直占着数据目录里的这个文件，退出就没了
const HELD: &str = "lockfile";
/// 窗口出来以后，最多等多久看到它占着
const HOLD: Duration = Duration::from_secs(5);
/// 隔多久看一次「Claude防护」还在不在
const LOOK: Duration = Duration::from_secs(1);
/// Antigravity 的安装程序最多等多久
const UPDATE: Duration = Duration::from_secs(5 * 60);

/// 商店里的 ChatGPT 注册的启动别名。包目录里的程序不能直接启动
const ALIAS: &str = r"Microsoft\WindowsApps\OpenAI.Codex_2p2nqsd0c76g0\chatgpt-desktop.exe";
/// Antigravity 默认装在这里，它点开的链接也以这个开头
const ANTIGRAVITY: &str = r"Programs\antigravity\Antigravity.exe";
/// 商店安装包装的 Claude 注册的启动别名
const CLAUDE_ALIAS: &str = r"Microsoft\WindowsApps\Claude_pzs8sxrjxfjjc\claude-desktop.exe";
/// 另一种安装包装在这里，每个版本一个文件夹。外面的 `claude.exe` 启动完它就退出，不能用
const CLAUDE_FOLDER: &str = "AnthropicClaude";
/// Antigravity 把下载好的新版本放在这个文件夹里
const UPDATER: &str = r"\antigravity-updater\";

#[derive(Clone)]
pub struct Options {
    /// 测试用别的程序代替。为空时用电脑上装的
    pub program: Option<PathBuf>,
    /// 额外的启动参数，只用于测试
    pub args: Vec<OsString>,
    /// 正常退出最多等多久，之后直接结束
    pub close: Duration,
    /// 拦哪些不从 IOSwitch 打开的。测试默认不拦，免得关掉电脑上开着的
    pub guard: Guard,
    /// Cowork 虚拟机的文件放在哪，测试用。为空时看 Claude 是怎么装的
    pub cowork: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Guard {
    Off,
    /// 商店里的 ChatGPT
    Store,
    Antigravity,
    Claude,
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
            Self::Antigravity => is_antigravity(image),
            Self::Claude => is_claude(image),
            Self::Program(own) => same_file(image, own),
        }
    }
}

/// 版本最新的那个
fn installed_claude(folder: &Path) -> Option<PathBuf> {
    let version = |name: &str| -> Option<Vec<u32>> {
        let parts = name.strip_prefix("app-")?.split('.');
        parts.map(|part| part.parse().ok()).collect()
    };
    std::fs::read_dir(folder)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let program = entry.path().join("claude.exe");
            let version = version(&entry.file_name().to_string_lossy())?;
            program.is_file().then_some((version, program))
        })
        .max()
        .map(|(_, program)| program)
}

/// 网页里点「打开应用」时，链接以什么开头
pub(crate) fn scheme(platform: Platform) -> &'static str {
    match platform {
        Platform::Gpt => "codex:",
        Platform::Claude => "claude:",
        Platform::Gemini => "antigravity:",
    }
}

/// 用户可能装在别处，按文件名认
impl Default for Options {
    fn default() -> Self {
        Self {
            program: None,
            args: vec![],
            close: Duration::from_secs(5),
            guard: Guard::Off,
            cowork: None,
        }
    }
}

impl Options {
    /// 没装时为空。别名是一种链接，不能用 `is_file` 查
    pub fn find(&self, platform: Platform) -> Option<PathBuf> {
        let usual = |path: &str| {
            let path = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join(path);
            path.symlink_metadata().is_ok().then_some(path)
        };
        let installed = || match platform {
            Platform::Gpt => usual(ALIAS),
            // 装在别处时，看系统里登记它的链接用哪个程序打开
            Platform::Gemini => usual(ANTIGRAVITY).or_else(|| {
                links::handler(scheme(platform).trim_end_matches(':'))
                    .filter(|path| is_antigravity(path) && path.is_file())
            }),
            Platform::Claude => usual(CLAUDE_ALIAS).or_else(|| {
                let local = PathBuf::from(std::env::var_os("LOCALAPPDATA")?);
                installed_claude(&local.join(CLAUDE_FOLDER))
            }),
        };
        self.program.clone().or_else(installed)
    }

    /// `program` 的 Cowork 虚拟机文件要放在哪
    pub(crate) fn cowork(&self, program: &Path) -> Option<PathBuf> {
        let store = program.to_string_lossy().to_lowercase();
        let usual = match store.contains(r"\windowsapps\") {
            true => cowork::store(),
            false => cowork::own(),
        };
        self.cowork.clone().or(usual)
    }

    /// 可能放过 Cowork 虚拟机文件的地方
    pub(crate) fn coworks(&self) -> Vec<PathBuf> {
        match &self.cowork {
            Some(place) => vec![place.clone()],
            None => [cowork::store(), cowork::own()]
                .into_iter()
                .flatten()
                .collect(),
        }
    }
}

/// 要打开的桌面应用
pub struct Launch {
    /// 账号编号，同一个账号只开一个
    pub account: String,
    /// 例如「GPT · 主账号」
    pub label: String,
    /// 按哪个平台的条件看节点
    pub platform: Platform,
    /// 应用的名字，例如「ChatGPT」
    pub app: &'static str,
    pub program: PathBuf,
    /// 窗口自己的数据目录
    pub data: PathBuf,
    /// 让它用这个账号的数据要设的变量
    pub vars: Vec<(String, String)>,
    /// 从网页里点开它时带的链接
    pub url: Option<String>,
    /// 接住它点开的外部网页
    pub link: Linker,
    /// 它要直接在用户目录里干活，已经结束那次会话。只有 Claude 会读到用户原来的数据
    pub at_home: Option<Arc<dyn Fn() + Send + Sync>>,
    /// 用着的时候「Claude防护」没了，已经关掉它。只有 Claude 要靠它：Cowork 的虚拟机由
    /// Claude 的后台服务代为联网，断网标记管不到
    pub unguarded: Option<Arc<dyn Fn() + Send + Sync>>,
    /// 拦下了它自带的 SSH 或 WSL 功能
    pub remote: Arc<dyn Fn(Way) + Send + Sync>,
}

/// 登记的实例多出来的内容
pub(super) struct Desktop {
    pub account: String,
    pub platform: Platform,
    /// 接住它点开的外部网页
    pub link: Linker,
    /// 丢弃后就不再拦浏览器
    links: Option<links::Watch>,
}

/// 界面上看到的一个桌面应用。`open` 为假时还在打开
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

impl Launch {
    fn changed(&self) -> Error {
        problem(&format!("档案已停止或切换，{} 没有打开", self.app))
    }

    fn broken(&self) -> Error {
        problem(&format!("{} 没能打开，请重试", self.app))
    }
}

/// 界面的请求不读代理变量，要用参数。入口和它启动的程序一样，能访问局域网
fn args(folder: &Path, proxy_port: u16, language: Option<&str>) -> Vec<OsString> {
    let mut data = OsString::from("--user-data-dir=");
    data.push(folder);
    let mut args = vec![
        data,
        format!("--proxy-server=http://{}:{proxy_port}", Ipv4Addr::LOCALHOST).into(),
        "--disable-quic".into(),
        format!("--webrtc-ip-handling-policy={}", webrtc::VALUE).into(),
    ];
    // 电脑上没装这种显示语言时，改了 Windows 的也读不到，要直接告诉它
    args.extend(language.map(|language| format!("--lang={language}").into()));
    args
}

impl Shared {
    pub(super) fn open_desktop(self: &Arc<Self>, launch: &Launch) -> Result<(), Error> {
        let (ticket, at) = match self.reserve_desktop(launch)? {
            Reserved::New(ticket, at) => (ticket, at),
            Reserved::Open(job, at) => return self.show_desktop(launch, &job, at),
            Reserved::Busy => return Ok(()),
        };
        if launch.unguarded.is_some() && !self.settings.claude_guarded() {
            return Err(problem("请先在设置里打开「Claude防护」"));
        }
        self.check_fence()?;
        self.confirm_exit()?;
        self.check_node(launch.platform, &|| ticket.current())?;
        // 它启动时读 Windows 的时区和语言，要先改好
        let language = self.language();
        self.follow_zone();
        let (link, at_home) = (launch.link.clone(), launch.at_home.clone());
        let (remote, program) = (launch.remote.clone(), launch.program.clone());
        let claude = launch.platform == Platform::Claude;
        let default = links::default_browser();
        // 要在作业里有进程之前看着
        let watch = links::watch_new(ticket.job().as_handle(), move |pid| {
            if let Some(url) = links::intercept(pid, default.as_deref()) {
                link(&url);
            } else if let Some(at_home) = &at_home
                && let Some(process) = working_at_home(pid)
            {
                links::stop_new(process);
                at_home();
            } else if let Some(found) = remote::find(pid, claude, |image| {
                remote::is_app(image) || same_file(image, &program)
            }) {
                remote(found.way);
                found.stop();
            }
        })
        .map_err(|_| launch.broken())?;
        // 它只在启动时读一次，所以到最后才看
        if launch.platform == Platform::Claude {
            policy::check((self.settings.claude_policy)()).map_err(problem)?;
        }
        let command = self.desktop_command(launch, at, language);
        // 在锁里启动：停档已经结束作业时，不会再往里放进程
        let child = ticket
            .with(|app| {
                if let Some(desktop) = &mut app.desktop {
                    desktop.links = Some(watch);
                }
                ticket.job().start(command)
            })
            .ok_or_else(|| launch.changed())?
            .map_err(|_| launch.broken())?;
        let end = Instant::now() + WINDOW;
        while !window::open(&ticket.job().pids()) {
            if !ticket.current() {
                return Err(launch.changed());
            }
            if !child.alive() || Instant::now() >= end {
                return Err(launch.broken());
            }
            thread::sleep(Duration::from_millis(50));
        }
        // 更新后可能不认指定的数据目录了，不报错，直接用默认的，登录就会混在一起
        let end = Instant::now() + HOLD;
        while !in_use(&launch.data) {
            if !ticket.current() {
                return Err(launch.changed());
            }
            if Instant::now() >= end {
                return Err(problem(&format!(
                    "{} 没有用这个账号的数据，已关闭。请更新 IOSwitch 后再试",
                    launch.app
                )));
            }
            thread::sleep(Duration::from_millis(50));
        }
        ticket.set_root(child);
        if !ticket.commit() {
            return Err(launch.changed());
        }
        self.watch_desktop(&ticket, launch.unguarded.clone());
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
        let job = session.apps.reserve().map_err(|_| launch.broken())?;
        let id = next_instance();
        session.fenced = true;
        session.children.push(RunningApp {
            id,
            name: format!("{} {}", launch.label, launch.app),
            kind: Kind::Desktop,
            stage: Stage::Starting,
            child: None,
            job: job.clone(),
            window: None,
            web: None,
            desktop: Some(Desktop {
                account: launch.account.clone(),
                platform: launch.platform,
                link: launch.link.clone(),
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
        language: Option<&str>,
    ) -> impl FnOnce() -> io::Result<Suspended> + use<> {
        let mut vars = browser::without_compat(profile_env(at, &self.settings));
        env::overlay(&mut vars, &launch.vars);
        let program = launch.program.clone();
        let mut args = args(&launch.data, at.proxy_port, language);
        let own = &self.settings.desktop_of(launch.platform).args;
        args.extend(own.iter().cloned());
        if let Some(url) = &launch.url {
            // Windows 打开 Claude 的链接时也这样写
            args.extend((launch.platform == Platform::Claude).then(|| "--".into()));
            args.push(url.into());
        }
        let local = launch.platform == Platform::Claude;
        let local = local.then(|| launch.vars.iter().find(|(name, _)| name == "LOCALAPPDATA"));
        let local = local.flatten().map(|(_, dir)| PathBuf::from(dir));
        move || {
            if let Some(local) = local {
                crate::claude::pin_proxy(&local, at.proxy_port)?;
            }
            spawn_app(&program, &args, &vars)
        }
    }

    /// 已经开着的，再启动一次就会回到原来的窗口，收在托盘里的也会出来。
    /// 原来的恰好退出时，新启动的会变成主进程，放在单独的作业里结束掉
    fn show_desktop(&self, launch: &Launch, job: &Job, at: Endpoint) -> Result<(), Error> {
        let again = self
            .run_aside(at, self.desktop_command(launch, at, None))?
            .map_err(|_| launch.broken())?;
        let done = again.process.wait(Some(SHOW));
        drop(again);
        window::focus(&job.pids());
        match done {
            Ok(Some(_)) => Ok(()),
            _ => Err(launch.broken()),
        }
    }

    /// 主进程退出后，把它留下的也结束掉。给了 `unguarded` 的，「Claude防护」没了也马上关
    fn watch_desktop(
        self: &Arc<Self>,
        ticket: &Ticket<'_>,
        unguarded: Option<Arc<dyn Fn() + Send + Sync>>,
    ) {
        let shared: Weak<Self> = Arc::downgrade(self);
        let (run, id, job) = (ticket.run.clone(), ticket.id, ticket.job());
        thread::spawn(move || {
            let mut update: Option<Instant> = None;
            let (mut look, mut bare) = (Instant::now(), false);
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
                if alive {
                    if let Some(tell) = &unguarded
                        && Instant::now() >= look
                    {
                        look = Instant::now() + LOOK;
                        let gone = !shared.settings.claude_guarded();
                        // 关掉会丢没保存的内容，连续两次都没有才算数
                        if gone && bare {
                            job.stop();
                            shared.forget_app(&run, id);
                            return tell();
                        }
                        bare = gone;
                    }
                    continue;
                }
                // 用户点了更新：它先启动安装程序再退出。装到一半结束掉，它就打不开了
                let end = *update.get_or_insert_with(|| Instant::now() + UPDATE);
                if !updating(&job) || Instant::now() >= end {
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

/// 有程序正在用这个数据目录
fn in_use(data: &Path) -> bool {
    const SHARING_VIOLATION: i32 = 32;
    // 它允许别人读，要按写来打开才看得出占着。不会改动内容
    let opened = std::fs::File::options().write(true).open(data.join(HELD));
    opened.is_err_and(|error| error.raw_os_error() == Some(SHARING_VIOLATION))
}

/// Claude 的 Code 页打开了用户目录，它启动的 Claude Code 会把用户原来的 `.claude` 当成项目的配置
fn working_at_home(pid: u32) -> Option<Process> {
    let process = links::open_new(pid).ok()?;
    let named = process.image().is_ok_and(|image| {
        image
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("claude.exe"))
    });
    let home = PathBuf::from(std::env::var_os("USERPROFILE")?);
    (named
        && claude::reads_project(&links::first_arguments(&process)?)
        && claude::at_home(&links::folder(pid)?, &home))
    .then_some(process)
}

/// 作业里有 Antigravity 的安装程序在运行
fn updating(job: &Job) -> bool {
    job.pids().into_iter().any(|pid| {
        Process::open_query(pid)
            .and_then(|process| process.image())
            .is_ok_and(|image| image.to_string_lossy().to_lowercase().contains(UPDATER))
    })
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

        let guarded = |path: &str| Guard::Claude.matches(Path::new(path));
        assert!(guarded(
            r"C:\Program Files\WindowsApps\Claude_19.39161.7.0_x64__pzs8sxrjxfjjc\app\Claude.exe"
        ));
        assert!(guarded(
            r"C:\Users\me\AppData\Local\AnthropicClaude\app-1.2.3\claude.exe"
        ));
        for other in [
            r"C:\Users\me\.local\bin\claude.exe",
            r"C:\Users\me\AppData\Local\AnthropicClaude\claude.exe",
            r"C:\Users\me\AppData\Local\AnthropicClaude\app-1.2.3\resources\bin\claude.exe",
            r"C:\Program Files\WindowsApps\Claude_1_x64__pzs8sxrjxfjjc\app\resources\claude.exe",
        ] {
            assert!(!guarded(other), "{other}");
        }

        let guarded = |path: &str| Guard::Antigravity.matches(Path::new(path));
        assert!(guarded(r"D:\soft\antigravity\Antigravity.exe"));
        for other in [
            r"D:\soft\antigravity\Uninstall Antigravity.exe",
            r"D:\soft\antigravity\resources\bin\language_server.exe",
            r"D:\soft\Antigravity IDE\Antigravity IDE.exe",
        ] {
            assert!(!guarded(other), "{other}");
        }
    }

    #[test]
    fn apps_are_told_the_exit_language() {
        let has = |language| {
            let args = args(Path::new("data"), 7890, language);
            args.into_iter()
                .find(|arg| arg.to_string_lossy().starts_with("--lang"))
        };
        assert_eq!(has(Some("en-US")), Some("--lang=en-US".into()));
        assert_eq!(has(None), None);
    }

    #[test]
    fn the_newest_claude_is_opened() {
        let dir = std::env::temp_dir().join(format!("ioswitch-claude-app-{}", std::process::id()));
        for name in ["app-1.9.0", "app-1.10.2", "app-old"] {
            std::fs::create_dir_all(dir.join(name)).unwrap();
            std::fs::write(dir.join(name).join("claude.exe"), "").unwrap();
        }
        // 更新到一半，新版本还没放好
        std::fs::create_dir_all(dir.join("app-2.0.0")).unwrap();
        let newest = dir.join(r"app-1.10.2\claude.exe");
        assert_eq!(installed_claude(&dir), Some(newest));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
