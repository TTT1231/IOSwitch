//! 语言跟随出口。桌面应用和终端启动时带上出口的语言；Windows 的语言只在用户要求时才改。

use std::{
    io,
    net::Ipv4Addr,
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

use ioswitch_log::{Event, Level, Outcome, Value};
use ioswitch_terminal::language::Keeper;

use super::{Manager, Shared, browser::Environment, ipcheck, journal, lock};

/// 改了 Windows 的语言。`now` 是改完以后真正排在最前的，用户自己改过的会保留
#[track_caller]
pub(crate) fn changed(
    keeper: &Keeper,
    name: &'static str,
    why: &'static str,
    result: &io::Result<()>,
) -> Event {
    let level = if result.is_ok() {
        Level::Info
    } else {
        Level::Error
    };
    let now = keeper.first().unwrap_or_default();
    let event = journal::runtime(level, "language", name, "Windows language was changed")
        .detail("reason", why)
        .detail("now", Value::symbol(&now));
    match result {
        Ok(()) => event.outcome(Outcome::Success),
        Err(error) => event.outcome(Outcome::Failed).error(error),
    }
}

#[derive(Default)]
pub(super) struct Language {
    /// 用户开着「系统语言跟随出口」
    on: bool,
    /// 哪个出口用哪种语言。重新检查没查到时沿用
    found: Option<(Ipv4Addr, &'static str)>,
    /// 最近一次没能改 Windows 的语言
    failed: bool,
}

impl Shared {
    /// 按最新的检查结果换 Windows 的语言
    pub(super) fn follow_language(&self) {
        let mut language = lock(&self.language);
        if !language.on {
            return;
        }
        // 拿着语言的锁再看档案还在不在，停止之后才查到的结果不会再改语言
        let (exit, name, done) = {
            let inner = lock(&self.inner);
            let (Some(_), Some(exit), Some(check)) =
                (&inner.session, inner.state.exit_ip, &inner.state.ip_check)
            else {
                return;
            };
            (
                exit,
                Environment::of(check, exit).and_then(|found| found.language),
                check.exit == exit && check.status != ipcheck::Status::Checking,
            )
        };
        match name {
            Some(name) if language.found != Some((exit, name)) => {
                if let Some(keeper) = &self.settings.language {
                    let result = keeper.apply(name);
                    let changed = changed(keeper, "language_applied", "follow_exit", &result);
                    let wanted = Value::symbol(name);
                    self.settings.log.record(changed.detail("wanted", wanted));
                    language.failed = result.is_err();
                }
                language.found = Some((exit, name));
            }
            // 换了出口又查不到，不能留着上一个节点的语言
            None if done && language.found.is_some_and(|(ip, _)| ip != exit) => {
                let _ = self.restore_language(&mut language);
            }
            _ => {}
        }
    }

    /// 换回原来的语言
    fn restore_language(&self, language: &mut Language) -> io::Result<()> {
        if language.found.take().is_none() {
            return Ok(());
        }
        let restored = match &self.settings.language {
            Some(keeper) => {
                let result = keeper.restore();
                let why = "no_longer_followed";
                let changed = changed(keeper, "language_restored", why, &result);
                self.settings.log.record(changed);
                result
            }
            None => Ok(()),
        };
        language.failed = restored.is_err();
        restored
    }

    /// 档案停了
    pub(super) fn release_language(&self) {
        let _ = self.restore_language(&mut lock(&self.language));
    }

    /// 出口的语言，给桌面应用和终端用，返回前 Windows 的也改好。激活后几秒内还在查，等一会儿；
    /// 没开「语言跟随出口」或查不到时为空
    pub(super) fn language(&self) -> Option<&'static str> {
        let apps = self.language_apps.load(Ordering::SeqCst);
        if !apps && !lock(&self.language).on {
            return None;
        }
        let run = self.run_id();
        let exit = lock(&self.inner).state.exit_ip?;
        let found = self.region(exit, &|| self.run_id() == run);
        self.follow_language();
        found.and_then(|found| found.language).filter(|_| apps)
    }

    /// 按出口定下的语言和时区。激活后几秒内还在查，等一会儿；查不到时为空
    pub(super) fn region(&self, exit: Ipv4Addr, current: &dyn Fn() -> bool) -> Option<Environment> {
        let end = Instant::now() + self.settings.browser.region;
        loop {
            {
                let inner = lock(&self.inner);
                let check = inner.state.ip_check.as_ref()?;
                if let Some(found) = Environment::of(check, exit) {
                    return Some(found);
                }
                let done = check.items.first()?.status != ipcheck::Status::Checking;
                if check.exit == exit && done {
                    return None;
                }
            }
            if Instant::now() >= end || !current() {
                return None;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Manager {
    /// 桌面应用和终端的语言跟不跟随出口，下次打开时生效
    pub fn follow_language(&self, on: bool) {
        self.0.language_apps.store(on, Ordering::SeqCst);
    }

    /// Windows 的语言跟不跟随出口。档案正在运行时马上改或复原
    pub fn follow_system_language(&self, on: bool) -> io::Result<()> {
        {
            let mut language = lock(&self.0.language);
            language.on = on;
            if !on {
                return self.0.restore_language(&mut language);
            }
            // 上次没改成的，从头再来一次
            if language.failed {
                language.found = None;
                language.failed = (self.0.settings.language.as_ref())
                    .is_some_and(|keeper| keeper.restore().is_err());
            }
        }
        self.0.follow_language();
        match self.system_language_failed() {
            true => Err(io::ErrorKind::PermissionDenied.into()),
            false => Ok(()),
        }
    }

    pub fn system_language_failed(&self) -> bool {
        lock(&self.0.language).failed
    }

    pub fn language(&self) -> Option<&'static str> {
        self.0.language()
    }
}
