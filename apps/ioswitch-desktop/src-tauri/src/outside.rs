//! 从开始菜单、任务栏或链接打开的 ChatGPT。它用的是另一份数据，也不走档案线路，窗口又长得一样，
//! 所以有 GPT 账号时不让它打开，免得误用。只认主程序，外面的 `codex` 不管。
//!
//! 刚启动就停住，窗口还没出来。看着它之前就开着的可能在跑任务，不动。

use std::{collections::HashSet, sync::Arc, thread, time::Duration};

use ioswitch_terminal::{
    fence, links,
    process::{self, Process},
};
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
    // 刚创建时参数可能还没写好
    let args = (0..20).find_map(|_| {
        links::arguments(&process).or_else(|| {
            thread::sleep(Duration::from_millis(1));
            None
        })
    })?;
    let child = args.iter().any(|arg| arg.starts_with("--type="));
    (!child).then_some(process)
}

impl Core {
    /// 没有 GPT 账号时不管，那多半是用户自己日常用的
    fn guards_chatgpt(&self) -> bool {
        let inner = lock(&self.inner);
        let mut accounts = inner.saved.profiles.iter().flat_map(|item| &item.accounts);
        !inner.saved.chatgpt_free && accounts.any(|account| account.kind == Platform::Gpt)
    }

    pub fn set_guard_chatgpt(&self, on: bool) -> Result<(), String> {
        lock(&self.inner).edit(&self.profiles_file, |saved| {
            saved.chatgpt_free = !on;
            Ok(())
        })
    }

    pub fn watch_outside(self: &Arc<Self>) {
        let guard = self.manager.settings().desktop.guard.clone();
        if guard == Guard::Off {
            return;
        }
        let core = Arc::downgrade(self);
        thread::spawn(move || {
            let mut known: Option<HashSet<u32>> = None;
            // 之前就开着的。它还在时再点一次，只是回到原来的窗口
            let mut kept: Vec<Process> = vec![];
            loop {
                thread::sleep(LOOK);
                let Some(core) = core.upgrade() else {
                    return;
                };
                if !core.guards_chatgpt() {
                    known = None;
                    kept.clear();
                    continue;
                }
                let Ok(all) = process::pids() else {
                    continue;
                };
                let all: HashSet<u32> = all.into_iter().collect();
                let old = known.replace(all.clone());
                let fresh = all
                    .iter()
                    .filter(|pid| old.as_ref().is_none_or(|old| !old.contains(pid)));
                let found: Vec<_> = fresh.filter_map(|pid| outside(*pid, &guard)).collect();
                kept.retain(Process::alive);
                if old.is_none() {
                    kept = found;
                } else if kept.is_empty() && !found.is_empty() && core.guards_chatgpt() {
                    // 忙的时候找一遍要很久，用户可能刚关掉开关才打开的，动手前再看一次
                    found.into_iter().for_each(links::stop_new);
                    core.tell_outside();
                }
            }
        });
    }

    /// 不说一声的话，用户会以为 ChatGPT 坏了
    fn tell_outside(&self) {
        {
            let mut inner = lock(&self.inner);
            inner.web_seq += 1;
            inner.outside = Some(inner.web_seq);
        }
        self.show();
    }
}

#[tauri::command]
pub fn set_guard_chatgpt(core: State<'_, Arc<Core>>, on: bool) -> Result<(), String> {
    core.set_guard_chatgpt(on)
}
