//! 受管终端的窗口里点击的链接。浏览器由窗口程序启动，不在 Shell 的作业里，要另外拦：
//!
//! - 窗口程序由我们启动、只管自己的窗口时，把它放进一个只收通知、不结束进程的作业。
//! - Windows Terminal 的所有窗口共用一个进程，用户自己的窗口也在里面，不能放进作业。
//!   所以只在受管终端的窗口在前台、按着 Ctrl 点击时，去找它刚启动的浏览器。

use std::{
    io,
    path::Path,
    process::{Child, Command},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

use ioswitch_terminal::{links, process::Job};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM},
    UI::{
        Input::KeyboardAndMouse::{
            GetAsyncKeyState, VIRTUAL_KEY, VK_CONTROL, VK_LBUTTON, VK_RBUTTON, VK_RETURN,
        },
        WindowsAndMessaging::{
            EnumWindows, GetClassNameW, GetForegroundWindow, GetWindowTextW,
            GetWindowThreadProcessId,
        },
    },
};

use super::{Linker, lock, process};

/// 多久看一次按键。浏览器从启动到联网实测要 110 毫秒以上
const GLANCE: Duration = Duration::from_millis(30);
/// 点击之后多久找一次浏览器
const CHASE: Duration = Duration::from_millis(8);
/// 点击之后找多久。电脑忙时浏览器启动得慢
const CHASE_FOR: Duration = Duration::from_secs(3);

/// 丢弃后不再拦截，不影响窗口
pub(super) enum Guard {
    Own { _watch: links::Watch, _job: Job },
    Shared(Arc<Terminal>),
}

impl Drop for Guard {
    fn drop(&mut self) {
        if let Self::Shared(terminal) = self {
            lock(&WATCHED)
                .terminals
                .retain(|kept| !Arc::ptr_eq(kept, terminal));
        }
    }
}

/// Windows Terminal 里的一个受管终端
pub(super) struct Terminal {
    /// Windows Terminal 的进程
    host: u32,
    /// 打开时新建的窗口
    windows: Vec<isize>,
    /// 固定的标签页标题。标签页可能被拖到别的窗口里
    title: Option<String>,
    linker: Linker,
}

impl Terminal {
    fn shows_in(&self, window: isize) -> bool {
        self.windows.contains(&window)
            || (owner(window) == self.host
                && self.title.is_some()
                && self.title == Some(text(window, GetWindowTextW)))
    }
}

#[derive(Default)]
struct Watched {
    terminals: Vec<Arc<Terminal>>,
    running: bool,
}

static WATCHED: Mutex<Watched> = Mutex::new(Watched {
    terminals: vec![],
    running: false,
});

/// 所有窗口共用一个进程的终端程序
pub(super) fn is_shared(program: &Path) -> bool {
    program.file_stem().is_some_and(|name| {
        ["wt", "wtd", "windowsterminal"]
            .iter()
            .any(|shared| name.eq_ignore_ascii_case(shared))
    })
}

/// 启动只管自己窗口的终端程序，从第一个子进程起就盯着
pub(super) fn open(
    command: &mut Command,
    flags: u32,
    linker: Linker,
) -> io::Result<(Child, Guard)> {
    let job = Job::new()?;
    job.release()?;
    // Shell 里启动的浏览器两边都会收到通知，同一个网址短时间内只问用户一次
    let watch = links::watch(&job, move |url| linker(&url))?;
    let child = process::spawn_watched(command, flags, &job)?;
    Ok((
        child,
        Guard::Own {
            _watch: watch,
            _job: job,
        },
    ))
}

/// 盯着 Windows Terminal 里新打开的受管终端。`before` 是打开之前就有的窗口
pub(super) fn follow(host: u32, before: &[isize], title: Option<&str>, linker: Linker) -> Guard {
    let own: Vec<isize> = all().into_iter().filter(|at| owner(*at) == host).collect();
    let fresh: Vec<isize> = own
        .iter()
        .filter(|at| !before.contains(at))
        .copied()
        .collect();
    let terminal = Arc::new(Terminal {
        host,
        // 用户自己填的参数可能开在已有的窗口里，分不出是哪个，都算
        windows: if fresh.is_empty() { own } else { fresh },
        title: title.map(Into::into),
        linker,
    });
    let mut watched = lock(&WATCHED);
    watched.terminals.push(terminal.clone());
    if !watched.running {
        watched.running = thread::Builder::new()
            .name("ioswitch-clicks".into())
            .spawn(watch)
            .is_ok();
    }
    Guard::Shared(terminal)
}

fn watch() {
    let default = links::default_browser();
    let mut chase: Option<(Arc<Terminal>, u64, Instant)> = None;
    let mut handled = vec![];
    loop {
        let terminals = {
            let mut watched = lock(&WATCHED);
            if watched.terminals.is_empty() {
                watched.running = false;
                return;
            }
            watched.terminals.clone()
        };
        if let Some(terminal) = clicked(&terminals) {
            // 发现点击时浏览器可能已经启动了
            let since = super::terminal::now().saturating_sub(10_000_000);
            chase = Some((terminal, since, Instant::now() + CHASE_FOR));
        }
        let Some((terminal, since, _)) = chase.as_ref().filter(|(_, _, end)| Instant::now() < *end)
        else {
            chase = None;
            handled.clear();
            thread::sleep(GLANCE);
            continue;
        };
        for pid in process::children_since(terminal.host, *since).unwrap_or_default() {
            if handled.contains(&pid) {
                continue;
            }
            handled.push(pid);
            if let Some(url) = links::intercept(pid, default.as_deref()) {
                (terminal.linker)(&url);
            }
        }
        thread::sleep(CHASE);
    }
}

/// 在哪个受管终端的窗口里按着 Ctrl 点击或按了回车
fn clicked(terminals: &[Arc<Terminal>]) -> Option<Arc<Terminal>> {
    // SAFETY: 没有参数，没有前台窗口时返回空
    let front = unsafe { GetForegroundWindow() } as isize;
    let terminal = terminals.iter().find(|terminal| terminal.shows_in(front))?;
    // 不为 0 是正按着，或上次查询之后按过。按键是物理位置，用户可能交换了左右键
    // SAFETY: 只查询按键
    let pressed = |key: VIRTUAL_KEY| unsafe { GetAsyncKeyState(key.into()) } != 0;
    let opens = [VK_LBUTTON, VK_RBUTTON, VK_RETURN]
        .map(pressed)
        .contains(&true);
    (pressed(VK_CONTROL) && opens).then(|| terminal.clone())
}

/// 是 Windows Terminal 里受管终端的窗口
pub(super) fn managed(window: isize) -> bool {
    let watched = lock(&WATCHED);
    watched.terminals.iter().any(|item| item.shows_in(window))
}

pub(super) fn owner(window: isize) -> u32 {
    let mut pid = 0;
    // SAFETY: 输出指针有效，窗口已经关闭时返回 0
    unsafe { GetWindowThreadProcessId(window as HWND, &mut pid) };
    pid
}

fn text(window: isize, read: unsafe extern "system" fn(HWND, *mut u16, i32) -> i32) -> String {
    let mut buffer = [0u16; 512];
    // SAFETY: 缓冲区长度如实传入
    let len = unsafe { read(window as HWND, buffer.as_mut_ptr(), buffer.len() as i32) };
    String::from_utf16_lossy(&buffer[..len.max(0) as usize])
}

/// 现在的 Windows Terminal 窗口
pub(super) fn all() -> Vec<isize> {
    unsafe extern "system" fn each(window: HWND, found: LPARAM) -> i32 {
        if text(window as isize, GetClassNameW) == "CASCADIA_HOSTING_WINDOW_CLASS" {
            // SAFETY: found 指向调用方的 Vec，只在 EnumWindows 期间使用
            unsafe { (*(found as *mut Vec<isize>)).push(window as isize) };
        }
        1
    }
    let mut found: Vec<isize> = vec![];
    // SAFETY: 回调只在本次调用期间使用 found
    unsafe { EnumWindows(Some(each), &raw mut found as LPARAM) };
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_windows_terminal_shares_its_process() {
        for shared in [r"C:\a\wt.exe", "WT.EXE", r"C:\b\WindowsTerminal.exe"] {
            assert!(is_shared(Path::new(shared)), "{shared}");
        }
        for own in [
            "wezterm-gui.exe",
            "alacritty.exe",
            "mintty.exe",
            "conhost.exe",
        ] {
            assert!(!is_shared(Path::new(own)), "{own}");
        }
    }
}
