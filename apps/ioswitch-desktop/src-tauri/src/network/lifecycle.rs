//! 一个受管的应用从打开到关掉，写进日志的样子。打开、关掉和出问题时带着同一个编号，
//! 才说得出影响了哪一个、它开了多久、为什么关。

use std::{
    sync::{Arc, OnceLock},
    time::Instant,
};

use ioswitch_log::{Event, Id, Level, Log, Operation, Outcome, Value};

use super::{Error, Inner, Kind, ManagedChild, Manager, RunningApp, Stage, journal, lock};
use super::{browser, desktop, reason::Reason};
use crate::accounts::Platform;
use ioswitch_terminal::{process::Process, protocol::Shell};

/// 日志里说的是哪个应用。账号只写编号
#[derive(Clone)]
pub(super) struct Tag {
    id: Id,
    kind: Kind,
    /// 哪种终端、哪个浏览器或桌面应用
    app: Option<&'static str>,
    platform: Option<Platform>,
    account: Option<String>,
    /// 在哪个档案里
    pub profile: Option<String>,
    began: Instant,
    /// 打开成功的时间。和登记的实例共用
    opened: Arc<OnceLock<Instant>>,
}

impl Tag {
    pub fn new(kind: Kind) -> Self {
        Self {
            id: Id::random(),
            kind,
            app: None,
            platform: None,
            account: None,
            profile: None,
            began: Instant::now(),
            opened: Arc::default(),
        }
    }

    pub fn terminal(shell: Shell) -> Self {
        Self {
            app: Some(shell.title()),
            ..Self::new(Kind::Terminal)
        }
    }

    pub fn browser(launch: &browser::Launch) -> Self {
        Self {
            app: Some(launch.browser.name()),
            platform: Some(launch.platform),
            account: Some(launch.account.clone()),
            ..Self::new(Kind::Browser)
        }
    }

    pub fn desktop(launch: &desktop::Launch) -> Self {
        Self {
            app: Some(launch.app),
            platform: Some(launch.platform),
            account: Some(launch.account.clone()),
            ..Self::new(Kind::Desktop)
        }
    }

    /// 登记在这个档案里
    pub fn within(&self, profile: &str) -> Self {
        Self {
            profile: Some(profile.into()),
            ..self.clone()
        }
    }

    fn items(&self) -> Vec<(&'static str, Value)> {
        let account = self.account.as_deref().and_then(Id::parse);
        let items = [
            ("kind", Some(self.kind.code().into())),
            ("app", self.app.map(Value::from)),
            ("platform", self.platform.map(|it| it.name().into())),
            ("account", account.map(Value::from)),
        ];
        let known = items.into_iter();
        known
            .filter_map(|(name, value)| Some((name, value?)))
            .collect()
    }

    pub fn about(&self, event: Event) -> Event {
        let event = match &self.profile {
            Some(profile) => journal::of(event, profile),
            None => event,
        };
        let event = event.application(&self.id);
        let items = self.items().into_iter();
        items.fold(event, |event, (name, value)| event.detail(name, value))
    }

    /// 放在受影响的名单里
    fn value(&self) -> Value {
        let id = ("application_id", Value::from(self.id.clone()));
        Value::object(self.items().into_iter().chain([id]))
    }

    /// 平常的没打开只记一条，程序自己没做成的连同前后的细节一起存
    fn failed(&self, log: &Log, error: &Error) {
        let reason = Reason::of(&error.to_string());
        let level = if reason.odd {
            Level::Error
        } else {
            Level::Warn
        };
        let failed = journal::runtime(
            level,
            "app",
            "app_open_failed",
            "A managed app was not opened",
        );
        let failed = reason
            .describe(self.about(failed))
            .outcome(Outcome::Failed)
            .duration(self.began.elapsed());
        match reason.odd {
            true => {
                log.incident(failed);
            }
            false => log.record(failed),
        }
    }

    /// `why` 是为什么关，`left` 是有程序没关掉
    pub fn closed(&self, why: &'static str, left: bool) -> Event {
        let (level, outcome) = match left {
            true => (Level::Error, Outcome::Failed),
            false => (Level::Info, Outcome::Success),
        };
        let closed = journal::runtime(level, "app", "app_closed", "A managed app was closed");
        let closed = self.about(closed).outcome(outcome).detail("reason", why);
        match self.opened.get() {
            Some(opened) => closed.duration(opened.elapsed()),
            None => closed,
        }
    }
}

/// 应用自己崩溃的退出码。窗口被关掉、按了 Ctrl+C 的不算
fn crashed(code: i64) -> bool {
    const CONTROL_C: i64 = 0xC000_013A;
    (0xC000_0000..=0xFFFF_FFFF).contains(&code) && code != CONTROL_C
}

impl RunningApp {
    /// 打开成功
    pub(super) fn open(&mut self, log: &Log) {
        self.stage = Stage::Running;
        let _ = self.tag.opened.set(Instant::now());
        let opened = journal::runtime(Level::Info, "app", "app_opened", "A managed app was opened");
        let opened = self.tag.about(opened).outcome(Outcome::Success);
        log.record(opened.duration(self.tag.began.elapsed()));
    }

    /// 关掉了一个，别的还开着。没打开成功的由打开的那边说
    pub(super) fn close(&mut self, log: &Log, why: &'static str) {
        if self.tag.opened.get().is_none() {
            return;
        }
        let code = self.child.as_mut().and_then(ManagedChild::exit_code);
        let closed = self.tag.closed(why, false).detail("exit_code", code);
        log.record(match code.filter(|code| crashed(*code)) {
            Some(code) => closed
                .level(Level::Warn)
                .code(Value::hex(code as u64))
                .detail("reason", "crashed"),
            None => closed,
        });
    }

    fn is(&self, tag: &Tag) -> bool {
        self.tag.kind == tag.kind && self.tag.account == tag.account && tag.account.is_some()
    }
}

impl Inner {
    /// 现在开着的应用，出问题时说影响了谁
    pub(super) fn affected(&self) -> Value {
        let apps = self.session.iter().flat_map(|session| &session.children);
        let open = apps.filter(|app| app.stage == Stage::Running);
        Value::list(open.map(|app| app.tag.value()))
    }
}

impl Manager {
    /// 打开一个应用，从头到尾算一次操作
    pub(super) fn opening<T>(
        &self,
        mut tag: Tag,
        open: impl FnOnce(&Tag) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let _operation = Operation::join("background").enter();
        tag.profile = lock(&self.0.inner)
            .session
            .as_ref()
            .map(|it| it.profile.clone());
        let result = open(&tag);
        let log = &self.0.settings.log;
        match &result {
            Err(error) => tag.failed(log, error),
            // 原来就开着，或者另一次打开还没结束
            Ok(_) if tag.opened.get().is_none() => {
                let shown = journal::runtime(
                    Level::Info,
                    "app",
                    "app_shown",
                    "A managed app that was already open was shown",
                );
                let inner = lock(&self.0.inner);
                let mut apps = inner.session.iter().flat_map(|session| &session.children);
                let old = apps.find(|app| app.is(&tag)).map(|app| &app.tag);
                log.record(old.unwrap_or(&tag).about(shown).outcome(Outcome::Success));
            }
            Ok(_) => {}
        }
        result
    }

    /// 这个进程属于哪个应用，写进说到它的日志里
    pub(crate) fn about_process(&self, process: &Process, event: Event) -> Event {
        match self.0.tag_of(process) {
            Some(tag) => tag.about(event),
            None => event,
        }
    }
}

impl super::Shared {
    /// 在哪个应用的作业里
    pub(super) fn tag_of(&self, process: &Process) -> Option<Tag> {
        let inner = lock(&self.inner);
        let mut apps = inner.session.as_ref()?.children.iter();
        let own = apps.find(|app| app.job.contains(process).unwrap_or(false))?;
        Some(own.tag.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_a_window_is_not_a_crash() {
        for (code, expected) in [
            (0, false),
            (1, false),
            (0xC000_013A, false),
            (0xC000_0005, true),
            (0xC000_0409, true),
        ] {
            assert_eq!(crashed(code), expected, "{code:#x}");
        }
    }

    /// 打开、关掉和受影响的名单用同一个编号，不写账号叫什么
    #[test]
    fn an_app_keeps_its_number_from_start_to_end() {
        let tag = Tag {
            app: Some("ChatGPT"),
            platform: Some(Platform::Gpt),
            account: Some("1a2b3c4d".into()),
            ..Tag::new(Kind::Desktop)
        };
        let tag = tag.within("1767-1");
        let closed = format!("{:?}", tag.closed("profile_stopped", true));
        let listed = format!("{:?}", tag.value());
        for shown in [&closed, &listed] {
            for part in [tag.id.as_str(), "ChatGPT", "GPT", "1a2b3c4d", "desktop"] {
                assert!(shown.contains(part), "{part}：{shown}");
            }
        }
        for part in ["1767-1", "profile_stopped", "Failed"] {
            assert!(closed.contains(part), "{part}：{closed}");
        }
    }
}
