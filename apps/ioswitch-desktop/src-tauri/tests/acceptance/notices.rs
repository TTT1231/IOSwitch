//! 收在托盘时出了事，该弹的弹、不该弹的不弹。窗口是假的，只记下弹了什么，不在桌面上弹。
//! 留多久、全屏、一次一条这些规则在 `notice.rs` 里测。

use ioswitch_desktop_lib::{
    accounts::Platform,
    network::{Alert, Cause},
    notice::{Card, Notice, Page, Screen},
};
use ioswitch_terminal::fence::{Fence, Problem};

use super::*;

#[derive(Default)]
struct Log {
    watching: AtomicBool,
    cards: Mutex<Vec<Card>>,
    pages: Mutex<Vec<Page>>,
    hidden: AtomicUsize,
}

struct Fake(Arc<Log>);

impl Screen for Fake {
    fn watching(&self) -> bool {
        self.0.watching.load(Ordering::SeqCst)
    }
    fn busy(&self) -> bool {
        false
    }
    fn hovered(&self) -> bool {
        false
    }
    fn show(&self, card: &Card) {
        self.0.cards.lock().unwrap().push(card.clone());
    }
    fn hide(&self) {
        self.0.hidden.fetch_add(1, Ordering::SeqCst);
    }
    fn go(&self, page: Page) {
        self.0.pages.lock().unwrap().push(page);
    }
}

pub(super) struct Notices(Arc<Log>);

impl Notices {
    pub fn watch(core: &Arc<Core>) -> Self {
        let log = Arc::new(Log::default());
        core.watch_notices(Box::new(Fake(log.clone())));
        Self(log)
    }

    pub fn all(&self) -> Vec<Notice> {
        let cards = self.0.cards.lock().unwrap();
        cards.iter().map(|card| card.notice.clone()).collect()
    }

    /// 等到弹出这些，再多等一会儿，确认没有多弹
    pub fn expect(&self, wanted: &[Notice]) {
        wait_long(|| self.all().len() >= wanted.len());
        thread::sleep(Duration::from_secs(2));
        assert_eq!(self.all(), wanted);
    }
}

const fn closed(cause: Cause) -> Notice {
    Notice::Closed { cause }
}

struct Line {
    // 先停内核和应用，再删临时目录
    core: Arc<Core>,
    notices: Notices,
    proxy: String,
    profile: String,
    world: World,
}

impl Drop for Line {
    fn drop(&mut self) {
        let _ = self.core.stop();
    }
}

impl Line {
    fn new(change: impl FnOnce(&mut World)) -> Self {
        let mut world = World::new();
        world.settings.exit_interval = Duration::from_secs(1);
        world.settings.latency_url = "http://probe.test/".into();
        change(&mut world);
        world.airport(&Self::nodes(&world));
        let core = world.open();
        let notices = Notices::watch(&core);
        let proxy = core
            .import_proxies(&[], &world.airport_url())
            .unwrap()
            .remove(0);
        let profile = core.create_profile("工作", &proxy, "甲").unwrap();
        core.activate(&profile).unwrap();
        Self {
            core,
            notices,
            proxy,
            profile,
            world,
        }
    }

    fn nodes(world: &World) -> String {
        proxies(&["甲", "乙"].map(|name| node(name, "socks5", world.port("socks"))))
    }

    fn failed(&self) -> bool {
        self.core.snapshot().manager.status == Status::Failed
    }

    fn tamper(&self) {
        let file = self
            .world
            .run_dir()
            .join("providers/profile-provider-0.yaml");
        fs::write(file, "proxies: []").unwrap();
    }
}

#[test]
fn notice_says_why_everything_was_closed() {
    type Happen = fn(&Line);
    let causes: [(Cause, Happen); 3] = [
        (Cause::Exit, |line| {
            line.world.control("exit=198.51.100.7");
        }),
        (Cause::Core, |line| {
            kill(line.core.snapshot().manager.endpoint.unwrap().core_pid);
        }),
        (Cause::Config, Line::tamper),
    ];
    thread::scope(|scope| {
        for (cause, happen) in causes {
            scope.spawn(move || {
                let line = Line::new(|_| {});
                line.core.launch("cmd").unwrap();
                happen(&line);
                line.notices.expect(&[closed(cause)]);
                assert!(line.failed());

                // 重试以后又出事，是另一件；没有开着的应用就不说
                line.world.control(&format!("exit={EXIT}"));
                line.world.airport(&Line::nodes(&line.world));
                line.core.activate(&line.profile).unwrap();
                happen(&line);
                assert!(wait(|| line.failed()));
                line.notices.expect(&[closed(cause)]);
            });
        }
    });
}

fn kill(pid: u32) {
    let done = Command::new("taskkill")
        .args(["/f", "/pid", &pid.to_string()])
        .output()
        .unwrap();
    assert!(done.status.success(), "{done:?}");
}

/// 断网保护失效也是全部关闭，点了到防护页
#[test]
fn notice_of_a_lost_fence_leads_to_the_protection_page() {
    let up = Arc::new(AtomicBool::new(true));
    let state = up.clone();
    let line = Line::new(|world| {
        world.settings.fence = Some(Fence::testing(
            move || match state.load(Ordering::SeqCst) {
                true => Ok(()),
                false => Err(Problem::Missing),
            },
            || Ok(()),
        ));
    });
    line.core.launch("cmd").unwrap();
    up.store(false, Ordering::SeqCst);
    line.notices.expect(&[closed(Cause::Fence)]);
    let card = line.core.notice_ready().unwrap();
    line.core.open_notice(card.id);
    let log = &line.notices.0;
    assert!(wait(|| log.hidden.load(Ordering::SeqCst) == 1));
    assert_eq!(*log.pages.lock().unwrap(), [Page::Protection]);
    assert_eq!(line.core.notice_ready(), None);
}

/// 有程序关不掉时，不能说已经全部关闭
#[test]
fn leftover_apps_are_not_called_closed() {
    let mut world = World::new();
    world.settings.exit_interval = Duration::from_secs(1);
    let manager = Manager::with_stopper(world.settings.clone(), Box::new(|| vec![4321]));
    let alerts = Arc::new(Mutex::new(vec![]));
    let log = alerts.clone();
    manager.set_alarm(Arc::new(move |alert| log.lock().unwrap().push(alert)));
    activate(&manager, &world.profile("A"), &[world.app("app")]);
    world.control("exit=198.51.100.7");
    assert!(wait(|| manager.state().status == Status::Failed));
    let stopped = Alert::Stopped {
        cause: Cause::Exit,
        left: true,
    };
    assert!(wait(|| *alerts.lock().unwrap() == [stopped.clone()]));
}

/// 断了说一次，恢复了再说一次。没有开着的应用时都不说
#[test]
fn notice_tells_when_the_line_breaks_and_recovers() {
    let line = Line::new(|_| {});
    let stalled = || line.core.snapshot().manager.stalled.is_some();
    let flip = |on: bool| {
        line.world
            .control(if on { "socks=on" } else { "socks=off" });
        assert!(wait_long(|| stalled() != on));
    };
    flip(false);
    flip(true);
    line.notices.expect(&[]);

    line.core.launch("cmd").unwrap();
    flip(false);
    line.notices.expect(&[Notice::Cut]);
    flip(true);
    line.notices.expect(&[Notice::Cut, Notice::Back]);
}

/// 订阅里没有这个节点了，和连不上一样说；不再在后台重复提前更新订阅
#[test]
fn notice_tells_when_the_node_is_gone() {
    let line = Line::new(|_| {});
    line.core.launch("cmd").unwrap();
    let other = proxies(&[node("乙", "socks5", line.world.port("socks"))]);
    line.world.airport(&other);
    line.core.update_proxy(&line.proxy).unwrap();
    let downloads = line.world.downloads();
    line.notices.expect(&[Notice::Cut]);
    assert_eq!(
        line.world.downloads(),
        downloads,
        "节点已不在订阅里不该重复提前更新"
    );
    line.world.airport(&Line::nodes(&line.world));
    line.core.update_proxy(&line.proxy).unwrap();
    line.notices.expect(&[Notice::Cut, Notice::Back]);
}

/// 只写开着的应用要看的平台，同一个问题只说一次。没查到的不算节点的问题
#[test]
fn notice_tells_when_the_node_no_longer_fits() {
    let line = Line::new(|world| {
        world.settings.ip_check = Some(check_plan());
        world.settings.check_age = Duration::from_secs(1);
        world.settings.check_retry = Duration::from_secs(1);
    });
    line.core.set_ipapi_key("k1").unwrap();
    line.core.recheck().unwrap();
    settled(line.core.network());
    let score = || {
        let check = line.core.network().state().ip_check.unwrap();
        check.quality.map(|quality| quality.score)
    };
    line.core.launch("cmd").unwrap();
    line.world.control("check_trace=limit&check_more=off");
    line.notices.expect(&[]);

    // 三个平台都不支持的地区，开着的只有终端，它按 Claude 的看
    line.world
        .control("check_trace=ok&check_more=on&check_loc=CN&check_score=88");
    assert!(wait_long(|| score() == Some(88)));
    let unfit = Notice::Unfit {
        platforms: vec![Platform::Claude],
    };
    line.notices.expect(std::slice::from_ref(&unfit));

    // 又合适了，再变才是新的一次
    line.world.control("check_loc=JP&check_score=6");
    assert!(wait_long(|| score() == Some(6)));
    line.world.control("check_score=88");
    line.notices.expect(&[unfit.clone(), unfit]);
}

/// 用户自己换节点、停止档案，和窗口开着的时候，都不弹
#[test]
fn notice_stays_quiet_when_the_user_does_it() {
    let line = Line::new(|_| {});
    line.core.launch("cmd").unwrap();
    line.core
        .set_line(&line.profile, &line.proxy, "乙")
        .unwrap();
    line.core.launch("cmd").unwrap();
    line.core.stop().unwrap();
    line.notices.expect(&[]);

    line.core.activate(&line.profile).unwrap();
    line.core.launch("cmd").unwrap();
    line.notices.0.watching.store(true, Ordering::SeqCst);
    line.world.control("exit=198.51.100.7");
    assert!(wait(|| line.failed()));
    line.notices.expect(&[]);
}

/// 「直连Claude防护」被别的程序删掉，没开应用也要说，一次就够。用户自己关掉的不说
#[test]
fn notice_tells_when_the_direct_guard_disappears() {
    let guard = Arc::new(Mutex::new(Some(true)));
    let mut world = World::new();
    let now = guard.clone();
    world.settings.claude_guard = Arc::new(move || *now.lock().unwrap());
    let core = world.open();
    let notices = Notices::watch(&core);
    let set = |on: Option<bool>| {
        *guard.lock().unwrap() = on;
        // 每秒看一次，连续两次没有才算
        thread::sleep(Duration::from_millis(3500));
    };
    set(Some(true));
    set(Some(false));
    set(None);
    assert_eq!(notices.all(), []);
    set(Some(true));
    set(None);
    set(None);
    assert_eq!(notices.all(), [Notice::Bare]);
    set(Some(true));
    set(None);
    assert_eq!(notices.all(), [Notice::Bare, Notice::Bare]);
}
