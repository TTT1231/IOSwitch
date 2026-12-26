//! 从开始菜单、任务栏或链接打开的 ChatGPT。它用的是另一份数据，也不走档案线路，窗口又长得一样，
//! 所以有 GPT 账号时把它关掉，请用户选账号，再从这里打开。只认主程序，外面的 `codex` 不管。
//!
//! 刚启动的直接关，窗口可能闪一下。看着它之前就开着的可能在跑任务，先问。

use std::{
    collections::HashSet,
    ffi::OsString,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use ioswitch_terminal::{
    fence, links,
    process::{self, Process},
};
use serde::Serialize;
use tauri::State;

use crate::{
    accounts::Platform,
    app::{Core, blocking, lock},
    browser::window,
    network::Guard,
};

const LOOK: Duration = Duration::from_millis(50);
/// 系统打开链接时用它带上网址
const LINK: &str = "--single-argument";

/// 等用户处理的 ChatGPT
#[derive(Serialize)]
pub struct Pending {
    /// 递增的编号，界面凭它判断提示过没有
    pub seq: u64,
    /// 一直开着，还没关，问要不要关。否则已经关掉，问用哪个账号打开
    pub running: bool,
    /// 链接里可能有一次性的参数，不交给界面
    #[serde(skip)]
    open: Vec<OsString>,
    #[serde(skip)]
    processes: Vec<Process>,
}

/// 界面上看到的
#[derive(Clone, Copy, Serialize)]
pub struct Shown {
    pub seq: u64,
    pub running: bool,
}

impl Pending {
    pub fn shown(&self) -> Shown {
        Shown {
            seq: self.seq,
            running: self.running,
        }
    }
}

/// 从外面打开的主进程和它的启动参数。从 IOSwitch 打开的都有断网标记，创建时就带着
fn outside(pid: u32, guard: &Guard) -> Option<(Process, Vec<String>)> {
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
    (!child).then_some((process, args))
}

/// 要转交给账号窗口的链接或文件夹
fn payload(args: &[String]) -> Vec<OsString> {
    if let Some(at) = args.iter().position(|arg| arg == LINK) {
        let link = args.get(at + 1);
        return link.map_or(vec![], |link| vec![LINK.into(), link.into()]);
    }
    let paths = args.iter().filter(|arg| !arg.starts_with('-'));
    paths.map(OsString::from).collect()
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
            // 用户说先不关的。它还在时再点一次，只是回到原来的窗口
            let mut kept: Vec<Process> = vec![];
            loop {
                thread::sleep(LOOK);
                let Some(core) = core.upgrade() else {
                    return;
                };
                if !core.guards_chatgpt() {
                    known = None;
                    kept.clear();
                    lock(&core.inner).outside = None;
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
                if found.is_empty() || !kept.is_empty() {
                    continue;
                }
                if old.is_none() {
                    let copies = found.iter().filter_map(|(item, _)| item.try_clone().ok());
                    kept = copies.collect();
                    let processes = found.into_iter().map(|(item, _)| item).collect();
                    core.ask_outside(true, vec![], processes);
                    continue;
                }
                for (process, args) in found {
                    links::stop_new(process);
                    core.ask_outside(false, payload(&args), vec![]);
                }
            }
        });
    }

    fn ask_outside(&self, running: bool, open: Vec<OsString>, processes: Vec<Process>) {
        {
            let mut inner = lock(&self.inner);
            inner.web_seq += 1;
            inner.outside = Some(Pending {
                seq: inner.web_seq,
                running,
                open,
                processes,
            });
        }
        self.show();
    }

    fn take_outside(&self, seq: u64) -> Option<Pending> {
        lock(&self.inner).outside.take_if(|item| item.seq == seq)
    }

    /// 用户选好了用哪个账号打开
    pub fn choose_outside(self: &Arc<Self>, seq: u64, account: &str) -> Result<(), String> {
        let open = self.take_outside(seq).map_or(vec![], |item| item.open);
        self.open_desktop_with(account, open)
    }

    /// 关掉一直开着的，和点它自己的退出一样，最多等几秒
    pub fn close_outside(&self, seq: u64) {
        let Some(pending) = self.take_outside(seq) else {
            return;
        };
        let pids: Vec<u32> = pending.processes.iter().map(Process::id).collect();
        window::quit(&pids);
        let end = Instant::now() + self.manager.settings().desktop.close;
        while Instant::now() < end && pending.processes.iter().any(Process::alive) {
            thread::sleep(Duration::from_millis(50));
        }
        for process in pending.processes {
            process.kill(0);
        }
    }

    pub fn dismiss_outside(&self, seq: u64) {
        self.take_outside(seq);
    }
}

#[tauri::command]
pub async fn choose_outside(
    core: State<'_, Arc<Core>>,
    seq: u64,
    account: String,
) -> Result<(), String> {
    blocking(core, move |core| core.choose_outside(seq, &account)).await
}

#[tauri::command]
pub async fn close_outside(core: State<'_, Arc<Core>>, seq: u64) -> Result<(), String> {
    blocking(core, move |core| {
        core.close_outside(seq);
        Ok(())
    })
    .await
}

#[tauri::command]
pub fn dismiss_outside(core: State<'_, Arc<Core>>, seq: u64) {
    core.dismiss_outside(seq);
}

#[tauri::command]
pub fn set_guard_chatgpt(core: State<'_, Arc<Core>>, on: bool) -> Result<(), String> {
    core.set_guard_chatgpt(on)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_folders_are_handed_over() {
        let given = |args: &[&str]| {
            let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
            payload(&args)
        };
        assert!(given(&[]).is_empty() && given(&["--foo", LINK]).is_empty());
        let link = "codex://threads/1";
        assert_eq!(given(&["--app-uri-handler", LINK, link]), [LINK, link]);
        assert_eq!(given(&["--open-project", r"D:\工作"]), [r"D:\工作"]);
    }
}
