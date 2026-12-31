//! `ioswitch __close`：更新和卸载前，安装程序用临时目录里的维护副本关掉 IOSwitch 和它打开的程序。
//! 终端、子 Shell 和网页版按断网保护的标记认，不看是谁启动的、桌面端还在不在；
//! 安装目录里的程序按确切路径认。
//!
//! - `list <安装目录> <INI 文件> install|uninstall`：查开着哪些，把要显示的文字写进文件
//! - `run <安装目录>`：全部关掉，确认都退出了才算成功

use std::{
    ffi::OsString,
    io,
    path::{Path, PathBuf},
    process::ExitCode,
    thread,
    time::{Duration, Instant},
};

use ioswitch_terminal::{
    fence,
    process::{self, Entry, Process},
    protocol::QUIT_EVENT,
};
use windows_sys::Win32::{
    Foundation::CloseHandle,
    System::Threading::{EVENT_MODIFY_STATE, OpenEventW, SetEvent},
};

/// 开着终端或网页版，或者有没能关掉的。静默安装也用它当退出码
const OPEN: u8 = 3;
/// 只有 IOSwitch 自己在运行
const DESKTOP: u8 = 4;

/// 桌面端正常退出：先让网页版的浏览器保存好数据
const QUIT_WAIT: Duration = Duration::from_secs(30);
/// 子 Shell 关掉后，`ioswitch -c` 自己退出，回到原来的终端
const GRACE: Duration = Duration::from_secs(5);
const LIMIT: Duration = Duration::from_secs(15);

const DESKTOP_EXE: &str = "ioswitch-desktop.exe";
/// 安装目录里会运行的程序，除了卸载程序
const INSTALLED: [&str; 11] = [
    DESKTOP_EXE,
    "mihomo.exe",
    r"cli\ioswitch.exe",
    r"cli\ssh\ssh.exe",
    r"cli\ssh\scp.exe",
    r"cli\ssh\sftp.exe",
    r"cli\ssh\curl.exe",
    r"cli\claude\claude.exe",
    r"cli\codex\codex.exe",
    r"cli\agy\agy.exe",
    r"cli\code\code.exe",
];

#[derive(Default)]
struct Found {
    /// 带标记的：终端、子 Shell、网页版，和它们启动的全部程序
    marked: Vec<(Entry, Process)>,
    desktop: Vec<Process>,
    /// 安装目录里的其他程序
    others: Vec<(&'static str, Process)>,
}

impl Found {
    fn is_empty(&self) -> bool {
        self.marked.is_empty() && self.desktop.is_empty() && self.others.is_empty()
    }
}

/// 测试构建只管安装目录里的程序，免得关掉开发机上正在用的终端
fn in_scope(process: &Process, dir: &Path) -> bool {
    if !cfg!(debug_assertions) || std::env::var_os("IOSWITCH_CLOSE_ALL").is_some() {
        return true;
    }
    let normal = |path: PathBuf| path.canonicalize().unwrap_or(path);
    process
        .image()
        .is_ok_and(|image| normal(image).starts_with(normal(dir.to_owned())))
}

fn scan(dir: &Path) -> io::Result<Found> {
    let mut found = Found::default();
    for entry in process::snapshot()? {
        if entry.pid == std::process::id() {
            continue;
        }
        // 权限更高的打不开，只能查路径，结束不了
        let Ok(process) = Process::open(entry.pid).or_else(|_| Process::open_query(entry.pid))
        else {
            continue;
        };
        if !process.alive() {
            continue;
        }
        let installed = INSTALLED.into_iter().find(|name| {
            let path = dir.join(name);
            process::same_name(&path, Path::new(&entry.name))
                && process
                    .image()
                    .is_ok_and(|image| process::same_file(&image, &path))
        });
        if fence::marked(&process).unwrap_or(false) && in_scope(&process, dir) {
            found.marked.push((entry, process));
        } else if installed == Some(DESKTOP_EXE) {
            found.desktop.push(process);
        } else if let Some(name) = installed {
            found.others.push((name, process));
        }
    }
    Ok(found)
}

/// 请桌面端退出，和从托盘退出一样，不再问一次
fn ask_quit() -> bool {
    let mut name = QUIT_EVENT.to_owned();
    // 测试构建不碰正在用的 IOSwitch：退出事件按会话共享，单独的桌面也挡不住。
    // 桌面界面验收用自己的名字，其余测试只直接结束安装目录里的副本
    if cfg!(debug_assertions) && std::env::var_os("IOSWITCH_CLOSE_ALL").is_none() {
        let Ok(run) = std::env::var("IOSWITCH_E2E_RUN") else {
            return false;
        };
        name = format!("{name}-{run}");
    }
    let name: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    // SAFETY: 名称以 0 结尾，句柄用完关闭
    unsafe {
        let event = OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr());
        if event.is_null() {
            return false;
        }
        let sent = SetEvent(event) != 0;
        CloseHandle(event);
        sent
    }
}

/// 全部关掉。返回是否都退出了
fn close(dir: &Path) -> io::Result<bool> {
    let desktop = scan(dir)?.desktop;
    if !desktop.is_empty() && ask_quit() {
        let end = Instant::now() + QUIT_WAIT;
        for process in desktop {
            process.wait(Some(end.saturating_duration_since(Instant::now())))?;
        }
    }
    let start = Instant::now();
    let mut clear = 0;
    loop {
        let found = scan(dir)?;
        if found.is_empty() {
            // 查的时候刚启动的可能不在快照里，再查一次
            clear += 1;
            if clear == 2 {
                return Ok(true);
            }
        } else {
            clear = 0;
            if start.elapsed() > LIMIT {
                return Ok(false);
            }
        }
        let late = start.elapsed() > GRACE;
        let marked = found.marked.iter().map(|(_, process)| process);
        let others = found.others.iter().map(|(_, process)| process);
        for process in marked.chain(&found.desktop).chain(others.filter(|_| late)) {
            process.kill(1);
        }
        thread::sleep(Duration::from_millis(100));
    }
}

/// 还有程序要靠断网保护，不能删规则：带标记的，或者电脑上别的用户、别处的 IOSwitch 还在运行。
/// 别的用户的程序可能查不了标记，所以也看名字
pub fn needed() -> io::Result<bool> {
    let own = std::process::id();
    let parent = process::parent_of(own)?;
    Ok(process::snapshot()?.iter().any(|entry| {
        if entry.pid == own || Some(entry.pid) == parent {
            return false;
        }
        ["ioswitch.exe", DESKTOP_EXE]
            .iter()
            .any(|name| entry.name.eq_ignore_ascii_case(name))
            || Process::open_query(entry.pid)
                .and_then(|process| fence::marked(&process))
                .unwrap_or(false)
    }))
}

fn is_browser(entry: &Entry) -> bool {
    ["msedge.exe", "chrome.exe"]
        .iter()
        .any(|name| entry.name.eq_ignore_ascii_case(name))
}

/// 有没有终端、有没有网页版。终端里启动的浏览器算终端的，浏览器自己的辅助程序算网页版的
fn kinds(marked: &[&Entry]) -> (bool, bool) {
    let mut kinds = (false, false);
    for entry in marked {
        let parent = marked.iter().find(|other| other.pid == entry.parent);
        match parent {
            Some(_) => {}
            None if is_browser(entry) => kinds.1 = true,
            None => kinds.0 = true,
        }
    }
    kinds
}

/// 确认框的正文
fn body(desktop: bool, (terminal, web): (bool, bool)) -> String {
    let what = match (terminal, web) {
        (true, true) => "终端和网页版",
        (true, false) => "终端",
        (false, true) => "网页版",
        (false, false) => return "会退出 IOSwitch。".into(),
    };
    let quit = if desktop { "退出 IOSwitch，" } else { "" };
    format!("会{quit}关闭全部{what}，没保存的内容会丢失。")
}

fn list(dir: &Path, file: &Path, mode: &str) -> io::Result<u8> {
    let title = match mode {
        "uninstall" => "卸载 IOSwitch",
        _ => "更新 IOSwitch",
    };
    let mut code = 0;
    let mut text = String::new();
    let mut failed = "有程序关不掉，请手动关闭 IOSwitch、终端和网页版后重试。";
    // 从终端或网页版里打开的安装程序也带着标记，会把自己关掉
    if fence::marked(&Process::current())? {
        code = 1;
        failed = "安装程序是从 IOSwitch 的终端或网页版里打开的，请关掉它，在文件夹里重新打开。";
    } else {
        let found = scan(dir)?;
        let entries: Vec<_> = found.marked.iter().map(|(entry, _)| entry).collect();
        let (mut terminal, web) = kinds(&entries);
        // 以管理员身份运行的子 Shell 查不到标记，但看得到 ioswitch -c
        terminal |= found.others.iter().any(|(name, _)| *name != "mihomo.exe");
        if !found.is_empty() {
            code = if terminal || web { OPEN } else { DESKTOP };
            text = body(!found.desktop.is_empty(), (terminal, web));
        }
    }
    // NSIS 用系统的 INI 接口读，带 BOM 的 UTF-16 才不乱码
    let ini = format!("\u{feff}[close]\r\ntitle={title}\r\nbody={text}\r\nfailed={failed}\r\n");
    std::fs::write(
        file,
        ini.encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>(),
    )?;
    Ok(code)
}

pub fn run(args: &[OsString]) -> ExitCode {
    let text = |at: usize| args.get(at).and_then(|arg| arg.to_str());
    let result = match (text(0), args.get(1), args.get(2), text(3)) {
        (Some("list"), Some(dir), Some(file), Some(mode)) => {
            list(Path::new(dir), Path::new(file), mode)
        }
        (Some("run"), Some(dir), None, None) => {
            close(Path::new(dir)).map(|closed| if closed { 0 } else { OPEN })
        }
        _ => return ExitCode::from(2),
    };
    match result {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            eprintln!("{error}");
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(pid: u32, parent: u32, name: &str) -> Entry {
        Entry {
            pid,
            parent,
            name: name.into(),
        }
    }

    #[test]
    fn terminals_and_web_pages_are_told_apart() {
        let shell = entry(10, 1, "pwsh.exe");
        let node = entry(11, 10, "node.exe");
        let inner = entry(12, 11, "chrome.exe");
        let web = entry(20, 2, "msedge.exe");
        let helper = entry(21, 20, "identity_helper.exe");
        assert_eq!(kinds(&[]), (false, false));
        assert_eq!(kinds(&[&shell, &node, &inner]), (true, false));
        assert_eq!(kinds(&[&web, &helper]), (false, true));
        assert_eq!(kinds(&[&web, &node]), (true, true), "父进程退出了也算");
    }

    #[test]
    fn prompt_names_only_what_is_open() {
        assert_eq!(body(true, (false, false)), "会退出 IOSwitch。");
        assert_eq!(
            body(true, (true, true)),
            "会退出 IOSwitch，关闭全部终端和网页版，没保存的内容会丢失。"
        );
        assert_eq!(
            body(false, (true, false)),
            "会关闭全部终端，没保存的内容会丢失。"
        );
    }
}
