//! 账号网页版的受管浏览器。
//!
//! 1. 登记实例和作业，用同一个浏览器、同一个目录和同样的代理，在后台打开核对页。
//! 2. 浏览器自己查出口、语言、时区和 WebRTC，交回结果后退出。
//! 3. 出口和档案一致才正常打开账号网站。没通过就结束作业，窗口始终不出现。
//! 4. 最后一个窗口关掉后，结束留下的后台进程和从浏览器里打开的程序。
//!
//! 等待期间不持有流程锁。停档、切档会丢掉会话，启动随即取消。

use std::{
    ffi::OsString,
    io,
    net::Ipv4Addr,
    os::windows::io::AsHandle,
    path::{Path, PathBuf},
    sync::{Arc, Weak, atomic::Ordering},
    thread,
    time::{Duration, Instant},
};

use ioswitch_log::{Event, Id, Level, Operation, Value};
use ioswitch_terminal::{
    links,
    process::{Suspended, spawn_detached},
    webrtc,
};
use serde::Serialize;

use super::{
    Error, Kind, ManagedChild, RunningApp, Shared, Stage, Status, desktop,
    instance::Ticket,
    ipcheck::IpCheck,
    journal,
    lifecycle::Tag,
    lock, next_instance,
    process::{self, Job},
    profile_env,
};
use crate::accounts::Platform;
use crate::browser::{
    self, Browser,
    check::{Checked, Page, Plan, Report},
    files::{Language, UserData},
    locale, window,
};

const CHANGED: &str = "档案已停止或切换，网页版没有打开";
const UNKNOWN_EXIT: &str = "查不到出口 IP";
const SLOW: &str = "核对超时，请重试";
const OTHER_EXIT: &str = "出口 IP 与档案不一致";
const UNGUARDED: &str = "WebRTC 防护未开启";
/// 核对期间档案的出口又变了，最多重新核对这么多轮
const ROUNDS: usize = 4;
/// 核对页交回结果后，浏览器通常一秒内退出
const EXIT_WAIT: Duration = Duration::from_secs(5);
const WATCH: Duration = Duration::from_millis(250);
/// 账号正在打开时，终端里来的网页最多等这么久
const LINK_WAIT: Duration = Duration::from_secs(60);
/// Edge 的扩展提示在窗口出现几秒后弹出，机器忙时更久
const NOTICE: Duration = Duration::from_secs(30);
const NOTICE_WATCH: Duration = Duration::from_millis(50);
/// 桌面应用里点开的网页，等浏览器窗口出来、带到前面最多花这么久
const RAISE: Duration = Duration::from_secs(10);
/// 这么久看不到窗口才算关了，避开浏览器自己重启的间隙
const GONE: Duration = Duration::from_secs(1);

/// 要打开的网页版
pub struct Launch {
    /// 账号编号，同一个账号只开一个实例
    pub account: String,
    /// 按哪个平台的条件看节点
    pub platform: Platform,
    /// 窗口上显示的名称，例如「GPT · 主账号」
    pub label: String,
    pub browser: Browser,
    pub program: PathBuf,
    /// 账号自己的目录
    pub dir: PathBuf,
    /// 终端里来的网页，已经打开时也要在原窗口里打开它。没有就打开新标签页
    pub link: Option<String>,
    pub follow_language: bool,
    pub webrtc: bool,
}

/// 登记的浏览器实例多出来的内容
pub(super) struct Web {
    pub account: String,
    pub platform: Platform,
    pub browser: Browser,
    pub check: Option<Checked>,
    /// 看着它里面点开的 Antigravity，丢弃后就不看了
    apps: Option<links::Watch>,
}

/// 登记启动的结果
enum Reserved<'a> {
    New(Ticket<'a>, u16),
    /// 已经开着，带着它的作业和代理端口
    Open(Arc<Job>, u16),
    /// 另一次打开还没结束，或者正在关闭
    Busy,
}

/// 界面上看到的一个网页版
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct WebState {
    pub account: String,
    pub browser: Browser,
    /// 核对通过、窗口已经打开。否则还在核对
    pub open: bool,
    /// 这次打开时的检查结果
    pub check: Option<Checked>,
}

/// 去掉 Windows 的兼容性标记，从安装程序里启动 IOSwitch 时会带上。
/// Edge 看到它会马上退出，核对拿不到结果
pub(super) fn without_compat(mut env: Vec<(OsString, OsString)>) -> Vec<(OsString, OsString)> {
    env.retain(|(name, _)| !name.eq_ignore_ascii_case("__COMPAT_LAYER"));
    env
}

/// 菜单语言只能用启动参数指定
fn with_menu(args: &[OsString], menu: Option<&str>) -> Vec<OsString> {
    let menu = menu.map(|menu| format!("--lang={menu}").into());
    args.iter().cloned().chain(menu).collect()
}

fn problem(message: &str) -> Error {
    Error::Command(message.into())
}

/// 作业里的浏览器进程。从浏览器打开的其他程序不算
fn browser_pids(job: &Job, program: &Path) -> Vec<u32> {
    let name = program.file_name().map(|name| name.to_string_lossy());
    let same = |pid: &u32| {
        process::process_name(*pid)
            .zip(name.as_deref())
            .is_some_and(|(found, name)| found.eq_ignore_ascii_case(name))
    };
    job.pids().into_iter().filter(same).collect()
}

/// 请作业里的窗口自己关闭，到时间还没退出的直接结束
pub(super) fn close(jobs: &[Arc<Job>], limit: Duration) {
    for job in jobs {
        window::close(&job.pids());
    }
    wait_empty(jobs, limit);
}

/// 等作业里的程序都退出，到时间还没退的直接结束
pub(super) fn wait_empty(jobs: &[Arc<Job>], limit: Duration) {
    let end = Instant::now() + limit;
    while Instant::now() < end && jobs.iter().any(|job| !job.pids().is_empty()) {
        thread::sleep(Duration::from_millis(50));
    }
    for job in jobs {
        job.stop();
    }
}

/// 按出口地区定下的网页语言和时区，查不到的留空
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Environment {
    pub language: Option<&'static str>,
    pub timezone: Option<String>,
}

impl Environment {
    /// 检查结果里还没有这个出口的地区时为空
    pub fn of(check: &IpCheck, exit: Ipv4Addr) -> Option<Self> {
        if check.exit != exit {
            return None;
        }
        let host = check
            .items
            .first()?
            .hosts
            .iter()
            .find(|host| host.ip == exit)?;
        let country = host.country.as_deref()?;
        Some(Self {
            language: locale::language(country),
            timezone: host
                .timezone
                .clone()
                .or_else(|| locale::timezone(country).map(str::to_owned)),
        })
    }
}

fn unopened(launch: &Launch) -> Error {
    problem(&format!("{} 没能打开，请重试", launch.browser.name()))
}

/// 是哪个浏览器、哪个账号。只写账号的编号
fn about(launch: &Launch, event: Event) -> Event {
    event
        .detail("browser", launch.browser.name())
        .detail("account", Id::parse(&launch.account))
}

impl Shared {
    pub(super) fn open_browser(self: &Arc<Self>, launch: &Launch, tag: &Tag) -> Result<(), Error> {
        let end = Instant::now() + LINK_WAIT;
        let (ticket, proxy_port) = loop {
            match self.reserve_browser(launch, tag)? {
                Reserved::New(ticket, port) => break (ticket, port),
                Reserved::Open(job, port) if launch.link.is_some() => {
                    return self.add_page(&job, launch, port);
                }
                Reserved::Open(job, _) => {
                    window::focus(&browser_pids(&job, &launch.program));
                    return Ok(());
                }
                // 正在打开的不重复启动。终端里来的网页等它打开，不能丢
                Reserved::Busy if launch.link.is_none() => return Ok(()),
                Reserved::Busy if Instant::now() >= end => {
                    return Err(self.broken(launch, "still_opening", None));
                }
                Reserved::Busy => thread::sleep(Duration::from_millis(100)),
            }
        };
        self.check_fence()?;
        // 放在写 Chrome 的策略之前，节点不能用时不弹管理员确认
        self.check_node(launch.platform, &|| ticket.current())?;
        let options = &self.settings.browser;
        if launch.webrtc && launch.browser == Browser::Chrome {
            let before = options.policy.state().ok();
            match options.policy.enable() {
                Ok(webrtc::State::Guarded) => {
                    if before == Some(webrtc::State::Missing) {
                        self.chrome_policy.store(true, Ordering::Relaxed);
                    }
                }
                Ok(_) => return Err(problem("Chrome 的 WebRTC 设置被其他策略占用")),
                Err(_) => return Err(problem(UNGUARDED)),
            }
        }
        let data = UserData::new(&launch.dir, launch.browser);
        // 有启动参数兜底，扩展被停用时核对也会通过，所以在打开前查，停用了就重新装上
        if launch.webrtc && launch.browser == Browser::Edge && data.extension_off() {
            let _ = data.renew_extension();
        }
        let extension =
            (launch.webrtc && launch.browser == Browser::Edge).then(|| data.extension());
        if let Some(dir) = &extension {
            browser::write_extension(dir).map_err(|_| problem(UNGUARDED))?;
        }
        let args = browser::args(&data, proxy_port, extension.as_deref(), launch.webrtc);
        let mut rechecked = false;
        let mut fresh = false;
        for _ in 0..ROUNDS {
            let exit = self.exit(&ticket)?;
            let Environment { language, timezone } =
                self.environment(&ticket, exit).unwrap_or_default();
            // 浏览器启动时读 Windows 的时区，要先改好
            self.follow_zone();
            let (report, first, menu) =
                self.check_browser(&ticket, launch, &data, &args, language, timezone.as_deref())?;
            fresh |= first;
            let measured = report.exit().ok_or_else(|| {
                self.record_check(launch, report.exit_problem(), |event| event);
                problem(UNKNOWN_EXIT)
            })?;
            if measured != exit {
                let differs = || {
                    let ip = |ip: Ipv4Addr| Value::ip(ip.into());
                    self.record_check(launch, "exit_differs", |event| {
                        event
                            .detail("expected_ip", ip(exit))
                            .detail("actual_ip", ip(measured))
                    });
                    problem(OTHER_EXIT)
                };
                if rechecked {
                    return Err(differs());
                }
                // 订阅刚更新时，档案可能还没确认新的出口，先让它立即重查一次
                match self.recheck_exit(&|| ticket.current()) {
                    Some(true) => {}
                    Some(false) => return Err(problem(UNKNOWN_EXIT)),
                    None => return Err(problem(CHANGED)),
                }
                if self.exit(&ticket)? != measured {
                    return Err(differs());
                }
                rechecked = true;
                // 换了出口，节点的条件要重新看
                self.check_node(launch.platform, &|| ticket.current())?;
                continue;
            }
            if launch.webrtc && report.guarded != Some(true) {
                self.record_check(launch, "webrtc_unguarded", |event| {
                    event.detail("webrtc_guarded", report.guarded)
                });
                if extension.is_some() {
                    let _ = data.renew_extension();
                }
                return Err(problem(UNGUARDED));
            }
            if fresh && data.signed_in() {
                let _ = data.clear();
                return Err(problem("Edge 自动登录了微软账号，网页版没有打开"));
            }
            let checked = report.compare(exit, language, launch.follow_language);
            let args = with_menu(&args, menu.as_deref());
            if self.show_browser(&ticket, launch, &args, exit, checked)? {
                self.watch_browser(&ticket, launch, extension.is_some());
                self.raise_browser(launch, &ticket.job());
                return Ok(());
            }
        }
        Err(problem(OTHER_EXIT))
    }

    /// 在已经开着的窗口里新开标签页：同一个目录再启动一次，浏览器会转交给原来的。
    /// 照样带上代理参数，它恰好关掉时也不会直连
    fn add_page(
        self: &Arc<Self>,
        job: &Arc<Job>,
        launch: &Launch,
        proxy_port: u16,
    ) -> Result<(), Error> {
        let data = UserData::new(&launch.dir, launch.browser);
        let extension =
            (launch.webrtc && launch.browser == Browser::Edge).then(|| data.extension());
        let mut args = browser::args(&data, proxy_port, extension.as_deref(), launch.webrtc);
        args.extend(self.settings.browser.args.iter().cloned());
        args.extend(launch.link.iter().map(OsString::from));
        let env = without_compat(std::env::vars_os().collect());
        job.start(|| spawn_detached(&launch.program, &args, &env))
            .map_err(|error| self.broken(launch, "add_page", Some(&error)))?;
        window::focus(&browser_pids(job, &launch.program));
        self.raise_browser(launch, job);
        Ok(())
    }

    /// 从桌面应用里点开的网页，前台是它，浏览器会开在它后面，要带到前面。
    /// 用户已经切到别的窗口就不抢
    fn raise_browser(self: &Arc<Self>, launch: &Launch, job: &Arc<Job>) {
        if launch.link.is_none() || !self.in_desktop(&launch.account) {
            return;
        }
        let shared: Weak<Self> = Arc::downgrade(self);
        let (account, program) = (launch.account.clone(), launch.program.clone());
        let job = job.clone();
        thread::spawn(move || {
            let end = Instant::now() + RAISE;
            while Instant::now() < end {
                let waiting = shared
                    .upgrade()
                    .is_some_and(|shared| shared.in_desktop(&account));
                if !waiting {
                    return;
                }
                let pids = browser_pids(&job, &program);
                if window::open(&pids) {
                    window::take_front(&pids);
                }
                thread::sleep(Duration::from_millis(50));
            }
        });
    }

    /// 用户正在用这个账号的桌面应用
    fn in_desktop(&self, account: &str) -> bool {
        let job = {
            let inner = lock(&self.inner);
            inner.session.as_ref().and_then(|session| {
                let mut apps = session.children.iter();
                let own = apps.find(|app| {
                    app.desktop
                        .as_ref()
                        .is_some_and(|desktop| desktop.account == account)
                })?;
                Some(own.job.clone())
            })
        };
        job.is_some_and(|job| job.pids().contains(&window::front()))
    }

    /// 登记这次启动。同一个账号只开一个实例
    fn reserve_browser(&self, launch: &Launch, tag: &Tag) -> Result<Reserved<'_>, Error> {
        let _flow = lock(&self.flow);
        let mut inner = lock(&self.inner);
        let running = inner.state.status == Status::Running;
        let Some(session) = inner.session.as_mut().filter(|_| running) else {
            return Err(problem("当前没有激活的档案"));
        };
        let same = |app: &&RunningApp| {
            app.web
                .as_ref()
                .is_some_and(|web| web.account == launch.account)
        };
        if let Some(app) = session.children.iter().find(same) {
            let open = app.stage == Stage::Running
                && window::open(&browser_pids(&app.job, &launch.program));
            return Ok(if open {
                Reserved::Open(app.job.clone(), session.endpoint.proxy_port)
            } else {
                Reserved::Busy
            });
        }
        let job = session
            .apps
            .reserve()
            .map_err(|error| self.broken(launch, "reserve", Some(&error)))?;
        let id = next_instance();
        session.fenced = true;
        session.children.push(RunningApp {
            id,
            tag: tag.within(&session.profile),
            name: format!("{} 网页版", launch.label),
            kind: Kind::Browser,
            stage: Stage::Starting,
            child: None,
            job: job.clone(),
            window: None,
            web: Some(Web {
                account: launch.account.clone(),
                platform: launch.platform,
                browser: launch.browser,
                check: None,
                apps: None,
            }),
            desktop: None,
        });
        let port = session.endpoint.proxy_port;
        let ticket = Ticket::new(self, session.run_id.clone(), id, job);
        inner.refresh_apps();
        Ok(Reserved::New(ticket, port))
    }

    /// 界面上都说没能打开，停在哪一步、系统报了什么错写在日志里
    fn broken(&self, launch: &Launch, stage: &'static str, error: Option<&io::Error>) -> Error {
        let failed = journal::event(
            Level::Error,
            "web",
            "web_open_failed",
            "A browser could not be opened",
        );
        let failed = error.into_iter().fold(failed, Event::error);
        self.settings
            .log
            .record(about(launch, failed).detail("stage", stage));
        unopened(launch)
    }

    /// 核对没通过的原因写进日志。`more` 补上这种原因才有的细节
    fn record_check(&self, launch: &Launch, code: &'static str, more: impl FnOnce(Event) -> Event) {
        let failed = journal::event(
            Level::Warn,
            "web",
            "web_check_failed",
            "A browser was not opened because its check did not pass",
        );
        self.settings
            .log
            .record(more(about(launch, failed).code(code)));
    }

    /// 档案现在确认的出口
    fn exit(&self, ticket: &Ticket<'_>) -> Result<Ipv4Addr, Error> {
        if !ticket.current() {
            return Err(problem(CHANGED));
        }
        lock(&self.inner)
            .state
            .exit_ip
            .ok_or_else(|| problem(UNKNOWN_EXIT))
    }

    /// 按出口定下的语言和时区。激活后几秒内还在查，等一会儿；查不到就不匹配语言
    fn environment(&self, ticket: &Ticket<'_>, exit: Ipv4Addr) -> Option<Environment> {
        let end = Instant::now() + self.settings.browser.region;
        loop {
            {
                let inner = lock(&self.inner);
                let check = inner.state.ip_check.as_ref()?;
                if let Some(found) = Environment::of(check, exit) {
                    return Some(found);
                }
                let done = check.items.first()?.status != super::ipcheck::Status::Checking;
                if check.exit == exit && done {
                    return None;
                }
            }
            if Instant::now() >= end || !ticket.current() {
                return None;
            }
            thread::sleep(Duration::from_millis(50));
        }
    }

    /// 用档案的环境启动浏览器，带上断网标记
    fn command(
        &self,
        ticket: &Ticket<'_>,
        launch: &Launch,
        args: &[OsString],
        last: impl IntoIterator<Item = OsString>,
    ) -> Option<impl FnOnce() -> io::Result<Suspended>> {
        let endpoint = lock(&self.inner)
            .session
            .as_ref()
            .filter(|session| session.run_id == ticket.run)?
            .endpoint;
        let env = without_compat(profile_env(endpoint, &self.settings));
        let own = self.settings.browser.args.iter();
        let args: Vec<_> = args.iter().chain(own).cloned().chain(last).collect();
        let program = launch.program.clone();
        Some(move || spawn_detached(&program, &args, &env))
    }

    /// 后台核对一次。返回核对页交回的结果、是不是全新的目录，以及菜单用的语言
    fn check_browser(
        &self,
        ticket: &Ticket<'_>,
        launch: &Launch,
        data: &UserData,
        args: &[OsString],
        language: Option<&'static str>,
        timezone: Option<&str>,
    ) -> Result<(Report, bool, Option<String>), Error> {
        let options = &self.settings.browser;
        let wanted = match language {
            _ if !launch.follow_language => Language::Own,
            Some(language) => Language::Follow(language),
            None => Language::Unknown,
        };
        let unusable = |_| problem("浏览器数据目录不能用，请重试");
        let before = data.before_check(&launch.label, wanted).map_err(unusable)?;
        let fresh = before.fresh;
        let menu = before.menu.clone();
        let args = with_menu(args, menu.as_deref());
        let expected = language.filter(|_| launch.follow_language && before.untouched);
        let result = self.run_check(
            ticket,
            launch,
            &args,
            &Plan {
                exit_url: &self.settings.exit_url,
                request: options.request,
                language: expected,
                timezone,
                // 给交回结果留出时间
                webrtc: launch
                    .webrtc
                    .then(|| options.check.saturating_sub(Duration::from_secs(4))),
            },
        );
        // 浏览器全部退出后才能改它的文件
        ticket.job().stop();
        let restored = data.after_check(before).map_err(unusable);
        let report = result?;
        restored?;
        let renewed = ticket.renew_job();
        if !renewed.map_err(|error| self.broken(launch, "renew_job", Some(&error)))? {
            return Err(problem(CHANGED));
        }
        Ok((report, fresh, menu))
    }

    fn run_check(
        &self,
        ticket: &Ticket<'_>,
        launch: &Launch,
        args: &[OsString],
        plan: &Plan<'_>,
    ) -> Result<Report, Error> {
        let page =
            Page::open(plan).map_err(|error| self.broken(launch, "check_page", Some(&error)))?;
        let command = self
            .command(
                ticket,
                launch,
                args,
                [
                    "--headless=new".into(),
                    // 核对没有画面。不加的话，页面第一次用 WebRTC 要先找显卡的视频编码器，卡住约 1 秒
                    "--disable-gpu".into(),
                    page.url().into(),
                ],
            )
            .ok_or_else(|| problem(CHANGED))?;
        // 在锁里启动：停档已经结束作业时，不会再往里放进程
        let child = ticket
            .with(|_| ticket.job().start(command))
            .ok_or_else(|| problem(CHANGED))?
            .map_err(|error| self.broken(launch, "check_start", Some(&error)))?;
        let began = Instant::now();
        let end = began + self.settings.browser.check;
        let report = loop {
            if let Some(report) = page.wait(Duration::from_millis(50)) {
                break report;
            }
            if !ticket.current() {
                return Err(problem(CHANGED));
            }
            let running = child.alive();
            if Instant::now() >= end || !running {
                // 退出前可能刚好交回了结果
                if let Some(report) = page.wait(Duration::from_millis(200)) {
                    break report;
                }
                // 还在运行时没有退出码
                let code = child.wait(Some(Duration::ZERO)).ok().flatten();
                let details = |event| {
                    let event = page.progress().describe(event);
                    event.duration(began.elapsed()).detail("exit_code", code)
                };
                return Err(if running {
                    self.record_check(launch, "browser_too_slow", details);
                    problem(SLOW)
                } else {
                    self.record_check(launch, "browser_exited", details);
                    unopened(launch)
                });
            }
        };
        let end = Instant::now() + EXIT_WAIT;
        while Instant::now() < end && child.alive() && ticket.current() {
            thread::sleep(Duration::from_millis(20));
        }
        Ok(report)
    }

    /// 正常打开窗口。不给网址，浏览器自己打开新标签页。在同一把锁里核对运行编号和出口，出口变了返回假，要重新核对
    fn show_browser(
        &self,
        ticket: &Ticket<'_>,
        launch: &Launch,
        args: &[OsString],
        exit: Ipv4Addr,
        checked: Checked,
    ) -> Result<bool, Error> {
        let name = (launch.browser == Browser::Chrome)
            .then(|| format!("--window-name={}", launch.label).into());
        let last = name
            .into_iter()
            .chain(launch.link.iter().map(OsString::from));
        let command = self
            .command(ticket, launch, args, last)
            .ok_or_else(|| problem(CHANGED))?;
        // 要在作业里有进程之前看着。看不了也照常打开
        let linker = lock(&self.app_linker).clone();
        let apps = linker.and_then(|linker| {
            let account = launch.account.clone();
            let apps = [
                (Platform::Gemini, desktop::Guard::Antigravity),
                (Platform::Claude, desktop::Guard::Claude),
            ];
            let found = move |pid| {
                for (platform, app) in &apps {
                    let link = desktop::scheme(*platform);
                    if let Some(url) = links::intercept_app(pid, |image| app.matches(image), link) {
                        return linker(&account, *platform, &url);
                    }
                }
            };
            links::watch_new(ticket.job().as_handle(), found).ok()
        });
        let mut inner = lock(&self.inner);
        let known = inner.state.exit_ip;
        let app = inner
            .session
            .as_mut()
            .filter(|session| session.run_id == ticket.run)
            .and_then(|session| session.children.iter_mut().find(|app| app.id == ticket.id))
            .ok_or_else(|| problem(CHANGED))?;
        if known != Some(exit) {
            return Ok(false);
        }
        let child = ticket
            .job()
            .start(command)
            .map_err(|error| self.broken(launch, "window_start", Some(&error)))?;
        app.child = Some(ManagedChild::Handle(child));
        app.open(&self.settings.log);
        if let Some(web) = &mut app.web {
            web.check = Some(checked);
            web.apps = apps;
        }
        ticket.finish();
        inner.refresh_apps();
        Ok(true)
    }

    /// 等最后一个窗口关掉，再清理这个实例。加载了自带扩展时，顺便关掉 Edge 的提示
    fn watch_browser(self: &Arc<Self>, ticket: &Ticket<'_>, launch: &Launch, extension: bool) {
        let shared: Weak<Self> = Arc::downgrade(self);
        let (run, id, job) = (ticket.run.clone(), ticket.id, ticket.job().clone());
        let program = launch.program.clone();
        thread::spawn(move || {
            let mut seen = false;
            let mut closed: Option<Instant> = None;
            let mut notice = extension.then(|| Instant::now() + NOTICE);
            loop {
                // 提示几秒后才出来，这段时间看得勤一点，免得用户看到
                thread::sleep(if notice.is_some() {
                    NOTICE_WATCH
                } else {
                    WATCH
                });
                let Some(shared) = shared.upgrade() else {
                    return;
                };
                let registered = lock(&shared.inner).session.as_ref().is_some_and(|session| {
                    session.run_id == run && session.children.iter().any(|app| app.id == id)
                });
                if !registered {
                    return;
                }
                let pids = browser_pids(&job, &program);
                if notice.is_some_and(|end| window::dismiss_notice(&pids) || Instant::now() >= end)
                {
                    notice = None;
                }
                let open = window::open(&pids);
                seen |= open;
                if open || (!seen && !pids.is_empty()) {
                    closed = None;
                    continue;
                }
                if closed.get_or_insert_with(Instant::now).elapsed() < GONE {
                    continue;
                }
                let _operation = Operation::new("background").enter();
                close(std::slice::from_ref(&job), shared.settings.browser.close);
                shared.forget_app(&run, id, "window_closed");
                return;
            }
        });
    }

    /// 这一个关掉了，`why` 是为什么
    pub(super) fn forget_app(&self, run: &str, id: u64, why: &'static str) {
        let mut inner = lock(&self.inner);
        if let Some(session) = inner
            .session
            .as_mut()
            .filter(|session| session.run_id == run)
        {
            if let Some(app) = session.children.iter_mut().find(|app| app.id == id) {
                app.close(&self.settings.log, why);
                let job = app.job.clone();
                session.apps.forget(&job);
            }
            session.children.retain(|app| app.id != id);
        }
        inner.refresh_apps();
    }

    /// 正常关闭一个账号的浏览器。还在核对的直接取消，窗口还没出现过
    pub(super) fn close_browser(&self, account: &str) {
        let found = {
            let inner = lock(&self.inner);
            inner.session.as_ref().and_then(|session| {
                let app = session
                    .children
                    .iter()
                    .find(|app| app.web.as_ref().is_some_and(|web| web.account == account))?;
                Some((session.run_id.clone(), app.id, app.stage, app.job.clone()))
            })
        };
        let Some((run, id, stage, job)) = found else {
            return;
        };
        if stage == Stage::Running {
            close(&[job], self.settings.browser.close);
        }
        self.forget_app(&run, id, "closed_by_ioswitch");
    }
}
