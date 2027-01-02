//! Windows 和终端的时区跟随出口。出口的时区由激活后的检查查到，查不到就不改。

use std::{
    io,
    net::Ipv4Addr,
    thread,
    time::{Duration, Instant},
};

use ioswitch_log::{Event, Level, Outcome, Value};
use ioswitch_terminal::zone::{Clock as _, System, windows_key};

use super::{Manager, Shared, browser::Environment, ipcheck, journal, lock};

/// 改了 Windows 的时区。`now` 是改完以后真正的时区，用户自己改过的会保留，不一定是想要的那个
#[track_caller]
pub(crate) fn changed(name: &'static str, why: &'static str, result: &io::Result<()>) -> Event {
    let level = if result.is_ok() {
        Level::Info
    } else {
        Level::Error
    };
    let now = System.get().map(|now| now.key).unwrap_or_default();
    let event = journal::runtime(level, "timezone", name, "Windows time zone was changed")
        .detail("reason", why)
        .detail("now", Value::zone(&now));
    match result {
        Ok(()) => event.outcome(Outcome::Success),
        Err(error) => event.outcome(Outcome::Failed).error(error),
    }
}

#[derive(Default)]
pub(super) struct Zone {
    /// 用户开着「时区跟随出口」
    on: bool,
    /// 哪个出口在哪个时区。重新检查没查到时沿用
    found: Option<(Ipv4Addr, String)>,
    /// 最近一次没能改 Windows 的时区
    failed: bool,
}

impl Shared {
    /// 按最新的检查结果换时区，返回出口的时区
    pub(super) fn follow_zone(&self) -> Option<String> {
        let mut zone = lock(&self.zone);
        if !zone.on {
            return None;
        }
        // 拿着时区的锁再看档案还在不在，停止之后才查到的结果不会再改时区
        let (exit, name, done) = {
            let inner = lock(&self.inner);
            inner.session.as_ref()?;
            let exit = inner.state.exit_ip?;
            let check = inner.state.ip_check.as_ref()?;
            (
                exit,
                Environment::of(check, exit).and_then(|found| found.timezone),
                check.exit == exit && check.status != ipcheck::Status::Checking,
            )
        };
        let same_exit = zone.found.as_ref().is_some_and(|(ip, _)| *ip == exit);
        match name {
            Some(name) => {
                let next = Some((exit, name));
                if zone.found != next {
                    zone.found = next;
                    self.apply_zone(&mut zone);
                }
            }
            // 换了出口又查不到，不能留着上一个节点的时区
            None if done && !same_exit => {
                let _ = self.restore_zone(&mut zone);
            }
            None => {}
        }
        zone.found
            .as_ref()
            .filter(|(ip, _)| *ip == exit)
            .map(|(_, name)| name.clone())
    }

    /// 把 Windows 换成查到的时区
    fn apply_zone(&self, zone: &mut Zone) {
        let applied = self.settings.zone.as_ref().zip(zone.found.as_ref());
        zone.failed = applied.is_some_and(|(keeper, (_, name))| {
            let result = keeper.apply(name);
            let changed = changed("timezone_applied", "follow_exit", &result);
            let key = windows_key(name);
            let wanted = Value::zone(key.as_deref().unwrap_or_default());
            self.settings.log.record(changed.detail("wanted", wanted));
            result.is_err()
        });
    }

    /// Windows 现在的时区和出口的一不一样。没开跟随、没在运行或还没查到出口的时区时为空
    fn zone_matches(&self, zone: &Zone) -> Option<bool> {
        let exit = {
            let inner = lock(&self.inner);
            inner.session.as_ref()?;
            inner.state.exit_ip?
        };
        let (_, name) = zone
            .found
            .as_ref()
            .filter(|(ip, _)| zone.on && *ip == exit)?;
        self.settings.zone.as_ref()?.matches(name)
    }

    /// 换回原来的时区
    fn restore_zone(&self, zone: &mut Zone) -> io::Result<()> {
        if zone.found.take().is_none() {
            return Ok(());
        }
        let restored = match &self.settings.zone {
            Some(keeper) => {
                let result = keeper.restore();
                let changed = changed("timezone_restored", "no_longer_followed", &result);
                self.settings.log.record(changed);
                result
            }
            None => Ok(()),
        };
        zone.failed = restored.is_err();
        restored
    }

    /// 档案停了
    pub(super) fn release_zone(&self) {
        let _ = self.restore_zone(&mut lock(&self.zone));
    }

    /// 终端的 `TZ` 设成什么，没开跟随或查不到时不动。激活后几秒内还在查，等一会儿。
    ///
    /// Windows 已经是出口的时区时是空的，也就是清掉 `TZ`：Git、Python 和 Git Bash 的 `date`
    /// 不认 `Asia/Tokyo`，会当成 UTC；它们认的 `JST-9`，Node.js 又不认。都不设才都对。
    /// Windows 没改成或用户又改过时才设，至少 Claude Code 是对的
    pub(super) fn timezone(&self) -> Option<String> {
        let run = self.run_id();
        let end = Instant::now() + self.settings.browser.region;
        loop {
            let found = self.follow_zone();
            let waiting = lock(&self.zone).on
                && self.run_id() == run
                && lock(&self.inner)
                    .state
                    .ip_check
                    .as_ref()
                    .is_some_and(|check| check.status == ipcheck::Status::Checking);
            if found.is_some() || !waiting || Instant::now() >= end {
                let keeper = self.settings.zone.as_ref();
                return found.map(|name| match keeper.is_some_and(|keeper| keeper.is(&name)) {
                    true => String::new(),
                    false => name,
                });
            }
            thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Manager {
    /// 时区跟不跟随出口。档案正在运行时马上改或复原
    pub fn follow_timezone(&self, on: bool) -> io::Result<()> {
        {
            let mut zone = lock(&self.0.zone);
            zone.on = on;
            if !on {
                return self.0.restore_zone(&mut zone);
            }
            // 上次没改成的，从头再来一次
            if zone.failed {
                zone.found = None;
                zone.failed =
                    (self.0.settings.zone.as_ref()).is_some_and(|keeper| keeper.restore().is_err());
            } else if self.0.zone_matches(&zone) == Some(false) {
                // 中途被改掉了，用户又要跟随
                self.0.apply_zone(&mut zone);
            }
        }
        self.0.follow_zone();
        match self.timezone_failed() {
            true => Err(io::ErrorKind::PermissionDenied.into()),
            false => Ok(()),
        }
    }

    pub fn timezone_failed(&self) -> bool {
        lock(&self.0.zone).failed
    }

    pub fn timezone_matches(&self) -> Option<bool> {
        self.0.zone_matches(&lock(&self.0.zone))
    }

    pub fn timezone(&self) -> Option<String> {
        self.0.timezone()
    }
}
