//! 从开始菜单、任务栏或链接打开的 ChatGPT 和 Antigravity。它们用的是另一份数据，也不走档案线路，
//! 窗口又长得一样，所以有对应的账号时不让打开，免得误用。只认主程序，外面的 `codex`、`gemini` 不管。
//!
//! 刚启动就停住，窗口还没出来。看着它之前就开着的可能在跑任务，不动。

use std::{collections::HashSet, sync::Arc, thread, time::Duration};

use ioswitch_terminal::{
    fence, links,
    process::{self, Process},
};
use serde::Serialize;
use tauri::State;

use crate::{
    accounts::Platform,
    app::{Core, lock},
    network::Guard,
};

const LOOK: Duration = Duration::from_millis(50);

/// 是从外面打开的主进程。从 IOSwitch 打开的都有断网标记，创建时就带着
fn outside(pid: u32, guard: &Guard) -> Option<Process> {
    let process = links::open_new(pid).ok()?;
    if !guard.matches(&process.image().ok()?) || fence::marked(&process).unwrap_or(true) {
        return None;
    }
    let args = links::first_arguments(&process)?;
    let child = args.iter().any(|arg| arg.starts_with("--type="));
    (!child).then_some(process)
}

/// 看着一个应用
struct Look {
    kind: Platform,
    guard: Guard,
    known: Option<HashSet<u32>>,
    /// 之前就开着的。它还在时再点一次，只是回到原来的窗口
    kept: Vec<Process>,
}

impl Look {
    /// `all` 是现在的全部进程。返回真是拦下了，要说一声
    fn once(&mut self, core: &Core, all: &HashSet<u32>) -> bool {
        if !core.guards(self.kind) {
            self.known = None;
            self.kept.clear();
            return false;
        }
        let old = self.known.replace(all.clone());
        let fresh = all
            .iter()
            .filter(|pid| old.as_ref().is_none_or(|old| !old.contains(pid)));
        let found: Vec<_> = fresh.filter_map(|pid| outside(*pid, &self.guard)).collect();
        self.kept.retain(Process::alive);
        if old.is_none() {
            self.kept = found;
            return false;
        }
        // 忙的时候找一遍要很久，用户可能刚关掉开关才打开的，动手前再看一次
        if !self.kept.is_empty() || found.is_empty() || !core.guards(self.kind) {
            return false;
        }
        found.into_iter().for_each(links::stop_new);
        true
    }
}

/// 最近一次拦下的，`seq` 递增，界面凭它判断提示过没有
#[derive(Clone, Copy, Debug, Serialize)]
pub struct Outside {
    pub seq: u64,
    pub kind: Platform,
}

impl Core {
    /// 没有这个平台的账号时不管，那多半是用户自己日常用的
    fn guards(&self, kind: Platform) -> bool {
        let inner = lock(&self.inner);
        let mut accounts = inner.saved.profiles.iter().flat_map(|item| &item.accounts);
        inner.saved.guards(kind) && accounts.any(|account| account.kind == kind)
    }

    pub fn set_guard_app(&self, kind: Platform, on: bool) -> Result<(), String> {
        lock(&self.inner).edit(&self.profiles_file, |saved| {
            match kind {
                Platform::Gpt => saved.chatgpt_free = !on,
                Platform::Gemini => saved.antigravity_free = !on,
                Platform::Claude => {}
            }
            Ok(())
        })
    }

    pub fn watch_outside(self: &Arc<Self>) {
        let look = |kind| {
            let guard = self.manager.settings().desktop_of(kind).guard.clone();
            (guard != Guard::Off).then_some(Look {
                kind,
                guard,
                known: None,
                kept: vec![],
            })
        };
        let mut looks: Vec<_> = [Platform::Gpt, Platform::Gemini]
            .into_iter()
            .filter_map(look)
            .collect();
        if looks.is_empty() {
            return;
        }
        let core = Arc::downgrade(self);
        thread::spawn(move || {
            loop {
                thread::sleep(LOOK);
                let Some(core) = core.upgrade() else {
                    return;
                };
                let Ok(all) = process::pids() else {
                    continue;
                };
                let all: HashSet<u32> = all.into_iter().collect();
                for look in &mut looks {
                    if look.once(&core, &all) {
                        core.tell_outside(look.kind);
                    }
                }
            }
        });
    }

    /// 不说一声的话，用户会以为它坏了
    pub(crate) fn tell_outside(&self, kind: Platform) {
        {
            let mut inner = lock(&self.inner);
            inner.web_seq += 1;
            let seq = inner.web_seq;
            inner.outside = Some(Outside { seq, kind });
        }
        self.show();
    }
}

#[tauri::command]
pub fn set_guard_app(core: State<'_, Arc<Core>>, kind: Platform, on: bool) -> Result<(), String> {
    core.set_guard_app(kind, on)
}
