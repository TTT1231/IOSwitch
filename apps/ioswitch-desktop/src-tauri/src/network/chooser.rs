//! Windows 弹的「你要如何打开」。应用请 Windows 打开网页时，默认浏览器没选过，或者之后又装了新的浏览器，
//! Windows 就先问一次。选择框由系统启动，不在应用的作业里，选好的浏览器又由它启动，应用的作业都看不到。
//!
//! 选择框一出现就把它放进一个只收通知、不结束进程的作业，它启动浏览器时照样拦下。

use std::{
    collections::HashSet,
    io,
    time::{Duration, Instant},
};

use ioswitch_terminal::{
    fence, links,
    process::{Job, Process},
};
use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

use super::{Linker, Manager, lock, window};

const PROGRAM: &str = "OpenWith.exe";
/// 选择框退出后再看多久，它最后启动的浏览器可能还没处理完
const AFTER: Duration = Duration::from_secs(2);

#[derive(Clone, Copy)]
struct Front {
    window: isize,
    pid: u32,
}

/// 正看着的选择框
struct Held {
    process: Process,
    gone: Option<Instant>,
    _watch: links::Watch,
    _job: Job,
}

/// 看着整台电脑新弹出的选择框，只管从 IOSwitch 打开的程序弹的
#[derive(Default)]
pub(crate) struct Choosers {
    known: Option<HashSet<u32>>,
    /// 最近在前台的窗口，不算选择框自己
    front: Option<Front>,
    held: Vec<Held>,
}

impl Choosers {
    /// `all` 是现在的全部进程，隔几十毫秒调用一次。用户选浏览器至少要一两秒，来得及
    pub fn look(&mut self, manager: &Manager, all: &HashSet<u32>) {
        self.held.retain_mut(|held| {
            held.process.alive() || held.gone.get_or_insert_with(Instant::now).elapsed() < AFTER
        });
        // SAFETY: 没有参数，没有前台窗口时返回空
        let window = unsafe { GetForegroundWindow() } as isize;
        if window != 0 && self.front.is_none_or(|front| front.window != window) {
            let pid = window::owner(window);
            let asking = Process::open_query(pid).is_ok_and(|process| is_chooser(&process));
            if !asking {
                self.front = Some(Front { window, pid });
            }
        }
        let Some(old) = self.known.replace(all.clone()) else {
            return;
        };
        for pid in all.difference(&old) {
            // 拿着句柄，核对之后进程号不会被别的程序用
            let Some(_found) = Process::open_query(*pid).ok().filter(is_chooser) else {
                continue;
            };
            let Ok(process) = Process::open_for_job(*pid) else {
                continue;
            };
            let Some(linker) = manager.linker_for(&process, self.front) else {
                continue;
            };
            match hold(&process, linker) {
                Ok((job, watch)) => self.held.push(Held {
                    process,
                    gone: None,
                    _watch: watch,
                    _job: job,
                }),
                // 看不住就不让选，不然网页会绕过档案打开
                Err(_) => process.kill(0),
            }
        }
    }
}

fn is_chooser(process: &Process) -> bool {
    process.image().is_ok_and(|image| {
        image
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case(PROGRAM))
    })
}

fn hold(process: &Process, linker: Linker) -> io::Result<(Job, links::Watch)> {
    let job = Job::new()?;
    job.release()?;
    let default = links::default_browser();
    let watch = links::watch_new(&job, move |pid| {
        if let Some(url) = links::intercept_chosen(pid, default.as_deref()) {
            linker(&url);
        }
    })?;
    job.assign(process)?;
    Ok((job, watch))
}

impl Manager {
    /// 这个选择框里选好的网页交给谁，不是从 IOSwitch 打开的程序弹的返回空。
    ///
    /// 商店应用弹的选择框不带断网标记，例如 ChatGPT，只能看弹出时前台是谁的窗口
    fn linker_for(&self, chooser: &Process, front: Option<Front>) -> Option<Linker> {
        let front_process = front.and_then(|front| Process::open_query(front.pid).ok());
        if let Some(process) = &front_process {
            let inner = lock(&self.0.inner);
            let mut apps = inner.session.iter().flat_map(|session| &session.children);
            let own = apps.find_map(|app| {
                let desktop = app.desktop.as_ref()?;
                let inside = app.job.contains(process).unwrap_or(false);
                inside.then(|| desktop.link.clone())
            });
            if own.is_some() {
                return own;
            }
        }
        let marked = |process: &Process| fence::marked(process).unwrap_or(false);
        let ours = marked(chooser)
            || front_process.as_ref().is_some_and(marked)
            || front.is_some_and(|front| window::managed(front.window));
        // 分不出是哪个应用的，和终端里的一样请用户选账号
        ours.then(|| lock(&self.0.linker).clone()).flatten()
    }
}
