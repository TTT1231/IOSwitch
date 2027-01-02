//! 运行中出了要当场告诉用户的事。这里只说发生了什么，弹不弹由 `notice.rs` 决定。

use std::sync::Arc;

use serde::Serialize;

use super::{Inner, Kind, Manager, RunningApp, Shared, Stage, journal, lock, rules};
use crate::{accounts::Platform, browser::window};

/// 全部关闭的原因
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Cause {
    /// 节点的 IP 变了
    Exit,
    /// 代理程序意外停止或失去联系
    Core,
    /// 断网保护失效
    Fence,
    /// 节点配置被改动
    Config,
}

impl Cause {
    /// 写在日志里的
    pub(super) fn code(self) -> &'static str {
        match self {
            Self::Exit => "exit_changed",
            Self::Core => "core_lost",
            Self::Fence => "fence_lost",
            Self::Config => "node_files_changed",
        }
    }
}

/// 除了恢复，都只在有应用开着时才说
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Alert {
    /// 要全部关闭。`left` 是有程序没关掉，或者没能确认都关掉了
    Stopped { cause: Cause, left: bool },
    /// 线路断了，或者节点没了
    Cut,
    /// 说过断了以后恢复了
    Back,
    /// 重查后不再适合这些平台
    Unfit(Vec<Platform>),
}

/// 调用时可能拿着内部的锁，只能记下来，不能回头问 [`Manager`]
pub type Alarm = Arc<dyn Fn(Alert) + Send + Sync>;

impl Manager {
    pub fn set_alarm(&self, alarm: Alarm) {
        *lock(&self.0.alarm) = Some(alarm);
    }
}

impl RunningApp {
    /// 按哪个平台的条件打开的。受管终端按 Claude 的
    fn platform(&self) -> Option<Platform> {
        match self.kind {
            Kind::App => None,
            Kind::Terminal => Some(Platform::Claude),
            Kind::Browser => self.web.as_ref().map(|web| web.platform),
            Kind::Desktop => self.desktop.as_ref().map(|desktop| desktop.platform),
        }
    }
}

impl Inner {
    /// 终端关了，从它打开的窗口还在，例如 VS Code。没有窗口的后台服务不算，用户不知道有它
    fn stray(&self) -> bool {
        self.session.as_ref().is_some_and(|session| {
            let used: Vec<_> = session.children.iter().map(|app| &app.job).collect();
            window::shown(&session.apps.stray(&used))
        })
    }

    /// 用户有没有开着的应用
    pub(super) fn in_use(&mut self) -> bool {
        self.refresh_apps();
        !self.state.apps.is_empty() || self.stray()
    }

    fn platforms(&mut self) -> Vec<Platform> {
        self.refresh_apps();
        let apps = self.session.iter().flat_map(|session| &session.children);
        let open = apps.filter(|app| app.stage == Stage::Running);
        let mut found: Vec<_> = open.filter_map(RunningApp::platform).collect();
        if self.stray() {
            found.push(Platform::Claude);
        }
        found
    }
}

impl Shared {
    pub(super) fn alarm(&self, alert: Alert) {
        let alarm = lock(&self.alarm).clone();
        if let Some(alarm) = alarm {
            alarm(alert);
        }
    }

    /// 换上新的检查结果以后，看节点是不是刚变得不适合开着的应用。没查到的不算，节点未必有问题
    pub(super) fn judge(&self) {
        let fresh: Vec<_> = {
            let mut inner = lock(&self.inner);
            let Some(check) = &inner.state.ip_check else {
                return;
            };
            let checked = journal::node_checked(check);
            let route = inner.session.as_ref().map(|session| &session.route);
            self.settings.log.record(match route {
                Some(route) => route.about(checked),
                None => checked,
            });
            let now: Vec<_> = [Platform::Claude, Platform::Gpt, Platform::Gemini]
                .into_iter()
                .filter(|platform| rules::unfit(*platform, check))
                .collect();
            let before = std::mem::replace(&mut inner.unfit, now.clone());
            let open = inner.platforms();
            now.into_iter()
                .filter(|platform| !before.contains(platform) && open.contains(platform))
                .collect()
        };
        if !fresh.is_empty() {
            self.alarm(Alert::Unfit(fresh));
        }
    }
}
