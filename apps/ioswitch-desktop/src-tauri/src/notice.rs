//! 收在托盘时出了危险，在屏幕右下角弹窗告诉用户。这里决定弹不弹、弹哪条、留多久，窗口在 `popup.rs`。

use std::{
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, RecvTimeoutError, Sender},
    },
    thread,
    time::{Duration, Instant},
};

use ioswitch_log::{Event, Level, Safety};
use ioswitch_terminal::{fence, remote::Way};
use serde::Serialize;

use crate::{
    accounts::Platform,
    app::{Core, lock},
    network::{Alert, Cause, journal},
};

/// 弹着的时候多久看一次鼠标
const GLANCE: Duration = Duration::from_millis(30);
/// 等全屏的程序退出时多久看一次
const LOOK: Duration = Duration::from_millis(500);
/// 多久看一次「Claude防护」还在不在
const GUARD: Duration = Duration::from_secs(1);

/// 弹窗里的字在 `notice.ts`
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "scene", rename_all = "lowercase")]
pub enum Notice {
    /// 应用已全部关闭
    Closed { cause: Cause },
    /// 要全部关闭，有的没关掉
    Left,
    /// 防护没了，关掉了 Claude 桌面应用
    App,
    /// 防护没了，当时没开 Claude 桌面应用
    Bare,
    /// 节点连不上
    Cut,
    /// 节点不适合这些平台了
    Unfit { platforms: Vec<Platform> },
    /// 节点恢复了
    Back,
    /// 拦下了桌面应用自带的 SSH 或 WSL 功能
    Remote { platform: Platform, wsl: bool },
}

/// 点了弹窗打开哪一页，和界面的 `Page` 一致
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Page {
    Profiles,
    Protection,
}

impl Notice {
    /// 多久后自己收起。严重的一直留着，等用户点掉
    fn stay(&self) -> Option<Duration> {
        match self {
            Self::Closed { .. } | Self::Left | Self::App | Self::Bare => None,
            Self::Cut | Self::Unfit { .. } | Self::Remote { .. } => Some(Duration::from_secs(8)),
            Self::Back => Some(Duration::from_secs(5)),
        }
    }

    fn severe(&self) -> bool {
        self.stay().is_none()
    }

    /// IOSwitch 窗口开着时也弹：用户正看着那个应用
    fn elsewhere(&self) -> bool {
        matches!(self, Self::Remote { .. })
    }

    /// 全屏时也马上弹：要用户现在就动手
    fn urgent(&self) -> bool {
        matches!(self, Self::Left | Self::Bare)
    }

    pub(crate) fn page(&self) -> Page {
        match self {
            Self::App
            | Self::Bare
            | Self::Closed {
                cause: Cause::Fence,
            } => Page::Protection,
            _ => Page::Profiles,
        }
    }
}

/// 弹着的一条。`id` 每弹一次都换新的，用来认出过期的点击
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Card {
    pub id: u64,
    #[serde(flatten)]
    pub notice: Notice,
}

/// 弹窗要用到的窗口操作。测试里换成假的，不在桌面上弹
pub trait Screen: Send {
    /// IOSwitch 窗口开着，没收在托盘，也没最小化
    fn watching(&self) -> bool;
    /// 别的程序正在全屏，或者锁屏了，弹了也看不到
    fn busy(&self) -> bool;
    /// 鼠标停在弹窗上
    fn hovered(&self) -> bool;
    fn show(&self, card: &Card);
    fn hide(&self);
    /// 打开 IOSwitch，到这一页
    fn go(&self, page: Page);
}

enum Message {
    Raise(Notice),
    /// 弹窗画出来了，从现在起算停留的时间
    Ready(u64),
    /// 点了弹窗
    Open(u64),
    /// 点了 ×
    Close(u64),
}

#[derive(Default)]
pub(crate) struct Board {
    inbox: OnceLock<Sender<Message>>,
    card: Mutex<Option<Card>>,
    /// 这次防护没了已经说过，防护回来后再算新的一次
    guard_told: AtomicBool,
}

impl Board {
    fn send(&self, message: Message) {
        if let Some(inbox) = self.inbox.get() {
            let _ = inbox.send(message);
        }
    }

    fn raise(&self, notice: Notice) {
        self.send(Message::Raise(notice));
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Act {
    Show(Card),
    Hide,
    Go(Page),
}

/// 弹出来的，和到什么时候收起
struct Shown {
    card: Card,
    until: Option<Instant>,
}

/// 同时只有一条
#[derive(Default)]
struct Desk {
    last: u64,
    shown: Option<Shown>,
    /// 等全屏的程序退出后再弹
    held: Option<Notice>,
    /// 弹过「节点连不上」，恢复时才说
    cut: bool,
}

impl Desk {
    fn put(&mut self, notice: Notice, now: Instant) -> Act {
        self.last += 1;
        self.held = None;
        self.cut |= notice == Notice::Cut;
        let until = notice.stay().map(|stay| now + stay);
        let card = Card {
            id: self.last,
            notice,
        };
        self.shown = Some(Shown {
            card: card.clone(),
            until,
        });
        Act::Show(card)
    }

    fn raise(&mut self, notice: Notice, screen: &dyn Screen, now: Instant) -> Option<Act> {
        match notice {
            // 还没弹出来就恢复了，两条都不用说
            Notice::Back => {
                self.held.take_if(|held| *held == Notice::Cut);
                if !std::mem::take(&mut self.cut) {
                    return None;
                }
            }
            Notice::Cut | Notice::Closed { .. } | Notice::Left => self.cut = false,
            _ => {}
        }
        // 窗口里都看得到
        if screen.watching() && !notice.elsewhere() {
            return None;
        }
        let mut current = self.shown.iter().map(|shown| &shown.card.notice);
        if !notice.severe() && current.any(Notice::severe) {
            return None;
        }
        let held = self.held.as_ref();
        if !notice.severe() && held.is_some_and(Notice::severe) {
            return None;
        }
        // 几个账号的 Claude 桌面应用一起关掉的，是同一件事
        let mut current = self.shown.iter().map(|shown| &shown.card.notice);
        if notice == Notice::App && current.any(|at| *at == notice) {
            return None;
        }
        if !notice.urgent() && screen.busy() {
            self.held = Some(notice);
            return None;
        }
        Some(self.put(notice, now))
    }

    fn tick(&mut self, screen: &dyn Screen, now: Instant) -> Option<Act> {
        if let Some(notice) = self.held.take()
            && (notice.elsewhere() || !screen.watching())
        {
            if !screen.busy() {
                return Some(self.put(notice, now));
            }
            self.held = Some(notice);
        }
        let hovered = self.shown.is_some() && screen.hovered();
        let shown = self.shown.as_mut()?;
        let (stay, until) = (shown.card.notice.stay()?, shown.until?);
        if hovered {
            shown.until = Some(now + stay);
        } else if now >= until {
            self.shown = None;
            return Some(Act::Hide);
        }
        None
    }

    /// 弹窗正是这一条，不是已经换掉的
    fn is(&self, id: u64) -> bool {
        self.shown.as_ref().is_some_and(|shown| shown.card.id == id)
    }

    fn on(&mut self, message: Message, screen: &dyn Screen, now: Instant) -> Vec<Act> {
        match message {
            Message::Raise(notice) => self.raise(notice, screen, now).into_iter().collect(),
            Message::Ready(id) if self.is(id) => {
                if let Some(shown) = &mut self.shown {
                    shown.until = shown.card.notice.stay().map(|stay| now + stay);
                }
                vec![]
            }
            Message::Open(id) if self.is(id) => {
                let page = self.shown.take().map(|shown| shown.card.notice.page());
                page.map(Act::Go).into_iter().chain([Act::Hide]).collect()
            }
            Message::Close(id) if self.is(id) => {
                self.shown = None;
                vec![Act::Hide]
            }
            _ => vec![],
        }
    }

    /// 多久后要再看一次。没有要看的就一直等
    fn next(&self) -> Option<Duration> {
        match (&self.shown, &self.held) {
            (Some(_), _) => Some(GLANCE),
            (None, Some(_)) => Some(LOOK),
            (None, None) => None,
        }
    }
}

impl Core {
    /// 从现在起，收在托盘时出了事就弹窗
    pub fn watch_notices(self: &Arc<Self>, screen: Box<dyn Screen>) {
        let (send, inbox) = mpsc::channel();
        if self.notices.inbox.set(send).is_err() {
            return;
        }
        let core = Arc::downgrade(self);
        self.manager.set_alarm(Arc::new(move |alert| {
            if let Some(core) = core.upgrade() {
                core.notices.raise(match alert {
                    Alert::Stopped { left: true, .. } => Notice::Left,
                    Alert::Stopped { cause, .. } => Notice::Closed { cause },
                    Alert::Cut => Notice::Cut,
                    Alert::Back => Notice::Back,
                    Alert::Unfit(platforms) => Notice::Unfit { platforms },
                });
            }
        }));
        self.watch_guard();
        let core = Arc::downgrade(self);
        thread::spawn(move || {
            let screen = &*screen;
            let mut desk = Desk::default();
            loop {
                let message = match desk.next() {
                    Some(wait) => match inbox.recv_timeout(wait) {
                        Err(RecvTimeoutError::Disconnected) => return,
                        got => got.ok(),
                    },
                    None => match inbox.recv() {
                        Err(_) => return,
                        got => got.ok(),
                    },
                };
                let now = Instant::now();
                let mut acts = vec![];
                if let Some(message) = message {
                    acts = desk.on(message, screen, now);
                }
                acts.extend(desk.tick(screen, now));
                for act in acts {
                    let Some(core) = core.upgrade() else {
                        return;
                    };
                    *lock(&core.notices.card) = desk.shown.as_ref().map(|shown| shown.card.clone());
                    drop(core);
                    match act {
                        Act::Show(card) => screen.show(&card),
                        Act::Hide => screen.hide(),
                        Act::Go(page) => screen.go(page),
                    }
                }
            }
        });
    }

    /// 弹窗画好了，返回现在这条
    pub fn notice_ready(&self) -> Option<Card> {
        let card = lock(&self.notices.card).clone();
        if let Some(card) = &card {
            self.notices.send(Message::Ready(card.id));
        }
        card
    }

    pub fn open_notice(&self, id: u64) {
        self.notices.send(Message::Open(id));
    }

    pub fn close_notice(&self, id: u64) {
        self.notices.send(Message::Close(id));
    }

    /// 「Claude防护」没了，已经关掉 Claude 桌面应用
    pub(crate) fn raise_app_closed(&self) {
        let closed = journal::security(
            Level::Error,
            "claude_guard",
            "claude_closed_unprotected",
            "Claude was closed because the Claude guard was lost",
        );
        let log = &self.manager.settings().log;
        log.record(closed.safety(Safety::ProtectionError));
        self.notices.guard_told.store(true, Ordering::SeqCst);
        self.notices.raise(Notice::App);
    }

    pub(crate) fn raise_remote(&self, platform: Platform, way: Way) {
        let wsl = way == Way::Wsl;
        self.notices.raise(Notice::Remote { platform, wsl });
    }

    /// 没开 Claude 桌面应用时，只有这里看着「Claude防护」。用户自己关掉的不说
    fn watch_guard(self: &Arc<Self>) {
        let core = Arc::downgrade(self);
        thread::spawn(move || {
            let (mut on, mut gone) = (false, 0);
            let mut known = None;
            loop {
                thread::sleep(GUARD);
                let Some(core) = core.upgrade() else {
                    return;
                };
                let told = &core.notices.guard_told;
                let guard = (core.manager.settings().claude_guard)();
                let now = (fence::installed().ok(), guard);
                if known.replace(now) != Some(now) {
                    core.manager.settings().log.record(protection(now));
                }
                match guard {
                    Some(now) => {
                        (on, gone) = (now, 0);
                        told.store(false, Ordering::SeqCst);
                    }
                    // 开着的话会被关掉，由那边说
                    None if on && core.claude_open() => gone = 0,
                    None if on => {
                        // 连续两次都没有才算数
                        gone += 1;
                        if gone == 2 {
                            on = false;
                            if !told.swap(true, Ordering::SeqCst) {
                                core.notices.raise(Notice::Bare);
                            }
                        }
                    }
                    None => {}
                }
            }
        });
    }
}

/// 装着哪些防护。刚打开时和变了时各写一条
fn protection((fence, claude): (Option<bool>, Option<bool>)) -> Event {
    let fine = fence == Some(true) && claude.is_some();
    let level = if fine { Level::Info } else { Level::Warn };
    let state = |on| match on {
        Some(true) => "on",
        Some(false) => "off",
        None => "not_installed",
    };
    journal::security(
        level,
        "protection",
        "protection_state",
        "The state of the installed protections",
    )
    .detail("fence_installed", fence)
    .detail("claude_guard", state(claude))
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    #[derive(Default)]
    struct Fake {
        watching: Cell<bool>,
        busy: Cell<bool>,
        hovered: Cell<bool>,
    }

    impl Screen for Fake {
        fn watching(&self) -> bool {
            self.watching.get()
        }
        fn busy(&self) -> bool {
            self.busy.get()
        }
        fn hovered(&self) -> bool {
            self.hovered.get()
        }
        fn show(&self, _: &Card) {}
        fn hide(&self) {}
        fn go(&self, _: Page) {}
    }

    struct Test {
        desk: Desk,
        screen: Fake,
        now: Instant,
    }

    const CLOSED: Notice = Notice::Closed { cause: Cause::Exit };

    fn unfit() -> Notice {
        Notice::Unfit {
            platforms: vec![Platform::Claude],
        }
    }

    impl Test {
        fn new() -> Self {
            Self {
                desk: Desk::default(),
                screen: Fake::default(),
                now: Instant::now(),
            }
        }

        /// 有没有弹出来
        fn raise(&mut self, notice: Notice) -> bool {
            let acts = self
                .desk
                .on(Message::Raise(notice.clone()), &self.screen, self.now);
            assert!(acts.len() < 2);
            acts.iter()
                .any(|act| matches!(act, Act::Show(card) if card.notice == notice))
        }

        fn shown(&self) -> Option<&Notice> {
            self.desk.shown.as_ref().map(|shown| &shown.card.notice)
        }

        fn after(&mut self, millis: u64) -> Option<Act> {
            self.now += Duration::from_millis(millis);
            self.desk.tick(&self.screen, self.now)
        }

        fn id(&self) -> u64 {
            self.desk.shown.as_ref().unwrap().card.id
        }
    }

    #[test]
    fn severe_ones_stay_and_the_others_leave_on_time() {
        for (notice, stay) in [(Notice::Cut, 8000), (unfit(), 8000), (Notice::Back, 5000)] {
            let mut test = Test::new();
            test.desk.cut = true;
            assert!(test.raise(notice));
            assert_eq!(test.after(stay - 1), None);
            assert_eq!(test.after(1), Some(Act::Hide));
            assert_eq!(test.shown(), None);
        }
        for notice in [CLOSED, Notice::Left, Notice::App, Notice::Bare] {
            let mut test = Test::new();
            assert!(test.raise(notice.clone()));
            assert_eq!(test.after(24 * 60 * 60 * 1000), None);
            assert_eq!(test.shown(), Some(&notice));
        }
    }

    #[test]
    fn the_time_counts_from_when_it_is_drawn_and_not_while_hovered() {
        let mut test = Test::new();
        test.raise(Notice::Cut);
        test.after(3000);
        let ready = Message::Ready(test.id());
        test.desk.on(ready, &test.screen, test.now);
        assert_eq!(test.after(7999), None);
        test.screen.hovered.set(true);
        assert_eq!(test.after(60_000), None);
        test.screen.hovered.set(false);
        assert_eq!(test.after(7999), None);
        assert_eq!(test.after(1), Some(Act::Hide));
    }

    #[test]
    fn only_one_is_shown_and_light_ones_do_not_replace_severe_ones() {
        let mut test = Test::new();
        assert!(test.raise(unfit()) && test.raise(Notice::Cut) && test.raise(CLOSED));
        assert!(!test.raise(Notice::Cut) && !test.raise(unfit()));
        assert_eq!(test.shown(), Some(&CLOSED));
        assert!(test.raise(Notice::Bare));
        // 点掉以后轻的又能弹了
        let close = Message::Close(test.id());
        assert_eq!(test.desk.on(close, &test.screen, test.now), [Act::Hide]);
        assert!(test.raise(Notice::Cut));
    }

    /// 用户正看着那个应用，IOSwitch 的窗口开着也要弹
    #[test]
    fn a_stopped_ssh_is_told_over_the_open_window() {
        let mut test = Test::new();
        test.screen.watching.set(true);
        let stopped = Notice::Remote {
            platform: Platform::Gpt,
            wsl: false,
        };
        assert!(!test.raise(Notice::Cut) && test.raise(stopped));
        assert_eq!(test.after(8000), Some(Act::Hide));
    }

    #[test]
    fn claude_apps_closed_together_are_told_once() {
        let mut test = Test::new();
        assert!(test.raise(Notice::App) && !test.raise(Notice::App));
    }

    #[test]
    fn recovery_is_told_only_after_the_outage_was() {
        let mut test = Test::new();
        assert!(!test.raise(Notice::Back));
        assert!(test.raise(Notice::Cut) && test.raise(Notice::Back));
        assert!(!test.raise(Notice::Back));

        // 出事时窗口开着，没弹过
        test.screen.watching.set(true);
        assert!(!test.raise(Notice::Cut));
        test.screen.watching.set(false);
        assert!(!test.raise(Notice::Back));

        // 严重的还没点掉，断线没弹出来
        assert!(test.raise(Notice::Bare));
        assert!(!test.raise(Notice::Cut) && !test.raise(Notice::Back));

        // 断线以后全部关闭了，就没有恢复可说
        let mut test = Test::new();
        assert!(test.raise(Notice::Cut) && test.raise(CLOSED));
        assert!(!test.raise(Notice::Back));
        assert_eq!(test.shown(), Some(&CLOSED));
    }

    #[test]
    fn nothing_pops_up_while_the_window_is_open() {
        let mut test = Test::new();
        test.screen.watching.set(true);
        for notice in [
            CLOSED,
            Notice::Left,
            Notice::App,
            Notice::Bare,
            Notice::Cut,
            unfit(),
        ] {
            assert!(!test.raise(notice));
        }
        test.screen.watching.set(false);
        assert_eq!(test.after(1000), None, "窗口收起来以后也不补弹");
    }

    #[test]
    fn full_screen_programs_are_not_disturbed() {
        let mut test = Test::new();
        test.screen.busy.set(true);
        for notice in [Notice::Cut, unfit(), CLOSED, Notice::App] {
            assert!(!test.raise(notice));
            assert_eq!(test.after(60_000), None);
        }
        assert!(!test.raise(Notice::Cut), "轻的不能换掉等着的严重的");
        test.screen.busy.set(false);
        assert!(matches!(test.after(500), Some(Act::Show(card)) if card.notice == Notice::App));

        test.screen.busy.set(true);
        assert!(test.raise(Notice::Left) && test.raise(Notice::Bare));
    }

    #[test]
    fn what_waited_is_dropped_when_it_no_longer_matters() {
        let mut test = Test::new();
        test.screen.busy.set(true);
        test.raise(Notice::Cut);
        assert!(!test.raise(Notice::Back));
        test.screen.busy.set(false);
        assert_eq!(test.after(500), None, "全屏时断了又恢复，不用说");

        // 等的时候用户自己打开了 IOSwitch，已经看到了
        test.screen.busy.set(true);
        test.raise(CLOSED);
        test.screen.watching.set(true);
        assert_eq!(test.after(500), None);
        test.screen.watching.set(false);
        test.screen.busy.set(false);
        assert_eq!(test.after(500), None);
    }

    #[test]
    fn a_click_opens_the_page_that_can_fix_it() {
        let fence = Notice::Closed {
            cause: Cause::Fence,
        };
        for (notice, page) in [
            (CLOSED, Page::Profiles),
            (fence, Page::Protection),
            (Notice::Left, Page::Profiles),
            (Notice::App, Page::Protection),
            (Notice::Bare, Page::Protection),
            (Notice::Cut, Page::Profiles),
            (unfit(), Page::Profiles),
            (Notice::Back, Page::Profiles),
        ] {
            let mut test = Test::new();
            test.desk.cut = true;
            assert!(test.raise(notice));
            let id = test.id();
            let acts = test.desk.on(Message::Open(id - 1), &test.screen, test.now);
            assert_eq!(acts, [], "点的是已经换掉的");
            let acts = test.desk.on(Message::Open(id), &test.screen, test.now);
            assert_eq!(acts, [Act::Go(page), Act::Hide]);
            assert_eq!(test.shown(), None);
        }
    }
}
