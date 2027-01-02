//! 从开始菜单、任务栏或链接打开的 ChatGPT、Claude 和 Antigravity。它们用的是另一份数据，也不走档案线路，
//! 窗口又长得一样，所以有对应的账号时不让打开，免得误用。只认主程序，外面的 `codex`、`claude`、`agy` 不管。
//!
//! 刚启动就停住，窗口还没出来。看着它之前就开着的可能在跑任务，不动。

use std::{collections::HashSet, path::Path, sync::Arc, thread, time::Duration};

use ioswitch_log::{Level, Outcome, Value};
use ioswitch_terminal::{
    fence, links,
    process::{self, Process},
};
use serde::Serialize;
use tauri::State;

use crate::{
    accounts::Platform,
    app::{Core, lock},
    network::{self, Choosers, Guard, journal},
};

const LOOK: Duration = Duration::from_millis(50);
/// 关掉后等这么久还在，就是没关成
const CLOSED: Duration = Duration::from_secs(5);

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

/// 从 IOSwitch 里打开、用的却是平时那份数据的主进程，例如网页版里点了「打开 Claude」。
/// 商店应用由系统启动，不在浏览器的作业里，但标记还在，父进程也还是浏览器。
/// 返回它的父进程和带来的链接
fn astray(
    pid: u32,
    guard: &Guard,
    scheme: &str,
) -> Option<(Process, Option<Process>, Option<String>)> {
    let process = links::open_new(pid).ok()?;
    if !guard.matches(&process.image().ok()?) || !fence::marked(&process).unwrap_or(false) {
        return None;
    }
    let args = links::first_arguments(&process)?;
    // 账号自己的窗口都指定了数据目录
    let own = |arg: &String| arg.starts_with("--type=") || arg.starts_with("--user-data-dir=");
    if args.iter().any(own) {
        return None;
    }
    let link = args.into_iter().find(|arg| {
        arg.get(..scheme.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(scheme))
    });
    let parent = process::parent_of(pid).ok().flatten();
    let parent = parent.and_then(|pid| Process::open_query(pid).ok());
    Some((process, parent, link))
}

/// 关掉刚打开的应用，等它退出后写进日志。`why` 是为什么关。命令行和链接里可能有登录信息，都不写
fn stop(core: &Core, kind: Platform, process: Process, why: &'static str) {
    let log = core.network().settings().log.clone();
    let own = process.try_clone();
    links::stop_new(process);
    thread::spawn(move || {
        let name = |process: &Process| {
            let image = process.image().ok();
            image.map(|path| Value::program(Path::new(&path)))
        };
        let (mut program, mut opener, mut gone) = (None, None, Ok(None));
        if let Ok(own) = &own {
            program = name(own);
            opener = own.parent().as_ref().and_then(name);
            gone = own.wait(Some(CLOSED));
        }
        let closed = own.is_ok() && matches!(gone, Ok(Some(_)));
        let (level, outcome) = match closed {
            true => (Level::Info, Outcome::Success),
            false => (Level::Warn, Outcome::Failed),
        };
        let event = journal::security(
            level,
            "outside",
            "outside_app_closed",
            "An app opened outside IOSwitch was closed",
        );
        log.record(
            event
                .outcome(outcome)
                .code(why)
                .detail("app", kind.app())
                .detail("program", program.unwrap_or(Value::UNKNOWN))
                .detail("opened_by", opener.unwrap_or(Value::UNKNOWN)),
        );
    });
}

/// 看着一个应用
struct Look {
    kind: Platform,
    guard: Guard,
    known: Option<HashSet<u32>>,
    /// 之前就开着的。它还在时再点一次，只是回到原来的窗口
    kept: Vec<Process>,
    /// 上次看的时候拦不拦
    on: bool,
}

impl Look {
    /// `all` 是现在的全部进程。返回真是拦下了，要说一声
    fn once(&mut self, core: &Arc<Core>, all: &HashSet<u32>) -> bool {
        let on = core.guards(self.kind);
        // 网页版里点的链接要交给账号，关了开关也一样
        let links = self.kind == Platform::Claude && core.network().run().is_some();
        let started = on && !self.on;
        self.on = on;
        if !on {
            self.kept.clear();
        }
        if !on && !links {
            self.known = None;
            return false;
        }
        let old = self.known.replace(all.clone());
        let fresh: Vec<u32> = all
            .iter()
            .filter(|pid| old.as_ref().is_none_or(|old| !old.contains(pid)))
            .copied()
            .collect();
        let mut stopped = false;
        if links && old.is_some() {
            for pid in &fresh {
                stopped |= self.hand_over(core, *pid, on);
            }
        }
        if !on {
            return stopped;
        }
        let looked: Vec<u32> = match started {
            true => all.iter().copied().collect(),
            false => fresh,
        };
        let found: Vec<_> = looked
            .iter()
            .filter_map(|pid| outside(*pid, &self.guard))
            .collect();
        self.kept.retain(Process::alive);
        if started || old.is_none() {
            self.kept = found;
            return stopped;
        }
        // 忙的时候找一遍要很久，用户可能刚关掉开关才打开的，动手前再看一次
        if !self.kept.is_empty() || found.is_empty() || !core.guards(self.kind) {
            return stopped;
        }
        for process in found {
            stop(core, self.kind, process, "opened_outside");
        }
        true
    }

    /// 网页版里点的交给同一个账号的窗口。返回真是拦下了又没有账号可以交
    fn hand_over(&self, core: &Arc<Core>, pid: u32, on: bool) -> bool {
        let scheme = network::scheme(self.kind);
        let Some((process, parent, link)) = astray(pid, &self.guard, scheme) else {
            return false;
        };
        let account = parent.and_then(|parent| core.network().web_of(&parent));
        match (account, link) {
            (Some(account), Some(link)) => {
                // 别的平台的账号接不了，由 `take_app_link` 说一声
                let why = match core.holds(&account, self.kind) {
                    true => "link_given_to_account",
                    false => "opened_from_managed_app",
                };
                stop(core, self.kind, process, why);
                core.take_app_link(&account, self.kind, &link);
                false
            }
            _ if on => {
                stop(core, self.kind, process, "opened_from_managed_app");
                true
            }
            _ => false,
        }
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

    /// 这个账号是这个平台的
    pub(crate) fn holds(&self, id: &str, kind: Platform) -> bool {
        let inner = lock(&self.inner);
        let mut accounts = inner.saved.profiles.iter().flat_map(|item| &item.accounts);
        accounts.any(|account| account.id == id && account.kind == kind)
    }

    pub fn set_guard_app(&self, kind: Platform, on: bool) -> Result<(), String> {
        lock(&self.inner).edit(&self.profiles_file, |saved| {
            match kind {
                Platform::Gpt => saved.chatgpt_free = !on,
                Platform::Gemini => saved.antigravity_free = !on,
                Platform::Claude => saved.claude_free = !on,
            }
            Ok(())
        })
    }

    /// 一直看着新出现的程序：从外面打开的应用，和 Windows 弹的选择框
    pub fn watch_outside(self: &Arc<Self>) {
        let look = |kind| {
            let guard = self.manager.settings().desktop_of(kind).guard.clone();
            (guard != Guard::Off).then_some(Look {
                kind,
                guard,
                known: None,
                kept: vec![],
                on: false,
            })
        };
        let mut looks: Vec<_> = [Platform::Gpt, Platform::Claude, Platform::Gemini]
            .into_iter()
            .filter_map(look)
            .collect();
        let mut choosers = Choosers::default();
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
                choosers.look(core.network(), &all);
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
