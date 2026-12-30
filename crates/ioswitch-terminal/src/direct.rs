//! 终端里不经过包装程序启动的 `claude`、`codex` 和 `agy`：写了完整路径，或者用 `npx`。
//! 它们不看默认账号，还可能用上用户原来的数据，所以一启动就结束，让用户直接敲。

use std::{
    fs::File, io, os::windows::io::AsRawHandle, path::Path, process::Command, ptr, thread,
    time::Duration,
};

use windows_sys::Win32::System::Console::{AttachConsole, FreeConsole, WriteConsoleW};

use crate::{
    account::{self, Tool},
    agy, commands, links,
    process::{self, Process},
};

/// `ioswitch __direct <进程> <命令>`：在那个进程的窗口里说一句。桌面端自己没有控制台
pub const COMMAND: &str = "__direct";
/// 只看版本和安装，用不到账号的数据。安装脚本会这样启动它们
pub const HARMLESS: [&str; 6] = ["--version", "-v", "-V", "--help", "-h", "install"];

/// 刚启动、已经停住的程序
pub struct Direct {
    process: Process,
    pub tool: Tool,
    /// 启动它的程序，说明写在它的窗口里
    pub parent: u32,
}

fn tool(image: &Path) -> Option<Tool> {
    let name = image.file_stem()?.to_string_lossy().to_lowercase();
    // winget 装的 codex 名字里带着平台
    if name.starts_with("codex-x86_64") || name.starts_with("codex-aarch64") {
        return Some(Tool::Codex);
    }
    Tool::ALL.into_iter().find(|tool| name == tool.name())
}

/// VS Code 插件自带的，账号由打开 VS Code 的 `cli/code` 定好了
fn bundled(tool: Tool, image: &Path) -> bool {
    let Some(plugin) = tool.plugin() else {
        return false;
    };
    let own = format!("{plugin}-");
    image
        .iter()
        .any(|part| part.to_string_lossy().to_lowercase().starts_with(&own))
}

/// 暂停新进程；确认放行时自动恢复
struct Guard(Option<Process>);

impl Guard {
    fn take(mut self) -> Process {
        self.0.take().expect("尚未取出")
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        if let Some(process) = &self.0 {
            (0..links::PAUSES).for_each(|_| process::resume(process));
        }
    }
}

/// 新进程是绕过包装程序启动的，就停住它
pub fn find(pid: u32) -> Option<Direct> {
    let process = links::open_new(pid).ok()?;
    let image = process.image().ok()?;
    let tool = tool(&image)?;
    if commands::is_own(image.parent()?) || bundled(tool, &image) {
        return None;
    }
    // 先等主线程建好再停住，避免检查参数和读环境变量时程序已经跑完或正在改自己的环境块
    links::pause(&process);
    let guard = Guard(Some(process));
    let process = guard.0.as_ref().unwrap();
    let args = links::first_arguments(process)?;
    if args.first().is_some_and(|arg| HARMLESS.contains(&&**arg)) {
        return None;
    }
    // 包装程序启动的，和它自己又启动的
    let parent = links::parent_id(process)?;
    let from = Process::open_query(parent).and_then(|parent| parent.image());
    if from.is_ok_and(|from| self::tool(&from) == Some(tool)) {
        return None;
    }
    // 读不到它的环境变量时分不清，不拦
    let [root, started] = links::first_variables(process, ["SystemRoot", account::STARTED])?;
    root?;
    let started = started.unwrap_or_default();
    let through = match tool {
        // 账号只在参数里
        Tool::Agy => args.iter().any(|arg| arg.starts_with(agy::DATA)),
        // Claude Code 会在它的 Shell 里拿自己的 exe 当 rg 用，不能只看是谁启动的
        Tool::Claude | Tool::Codex => account::has_started(&started, tool),
    };
    if through {
        return None;
    }
    Some(Direct {
        process: guard.take(),
        tool,
        parent,
    })
}

pub fn message(name: &str) -> String {
    format!("IOSwitch：请直接敲 {name}")
}

impl Direct {
    /// 先用 `say` 说明，再结束它
    pub fn refuse(self, say: impl FnOnce(u32, Tool) + Send + 'static) {
        thread::spawn(move || {
            say(self.parent, self.tool);
            // 启动它的程序还在走创建步骤时结束它，对方会报错
            thread::sleep(Duration::from_millis(100));
            // 停住之前它可能已经启动了别的，例如联网的后台进程
            let (own, since) = (self.process.id(), self.process.created().unwrap_or(0));
            let children: Vec<_> = process::snapshot()
                .unwrap_or_default()
                .into_iter()
                .filter(|child| child.parent == own)
                .filter_map(|child| Process::open(child.pid).ok())
                // 进程号会重复用，比它早的不是它启动的
                .filter(|child| child.created().is_ok_and(|at| at >= since))
                .collect();
            for child in &children {
                child.kill(1);
            }
            // 要等它们退出：它一结束，上一层就接着运行，这时文件还被占着就会出错
            for child in &children {
                let _ = child.wait(Some(Duration::from_secs(2)));
            }
            self.process.kill(1);
        });
    }
}

/// 让 `cli` 在 `pid` 的窗口里说一句
pub fn tell(cli: &Path, pid: u32, tool: Tool) {
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
    let started = Command::new(cli)
        .args([COMMAND, &pid.to_string(), tool.name()])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
    let Ok(mut child) = started else {
        return;
    };
    for _ in 0..100 {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        thread::sleep(Duration::from_millis(20));
    }
    let _ = child.kill();
}

/// 写到 `pid` 的控制台里
pub fn say(pid: u32, name: &str) -> io::Result<()> {
    // SAFETY: 不涉及指针
    unsafe {
        FreeConsole();
        if AttachConsole(pid) == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    let screen = File::options().write(true).read(true).open("CONOUT$")?;
    let text: Vec<u16> = format!("{}\r\n", message(name)).encode_utf16().collect();
    // SAFETY: 缓冲区长度如实传入，句柄在调用期间有效
    let ok = unsafe {
        WriteConsoleW(
            screen.as_raw_handle(),
            text.as_ptr(),
            text.len() as u32,
            &mut 0,
            ptr::null(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programs_are_recognised_by_name() {
        for (path, found) in [
            (r"C:\a\claude.exe", Some(Tool::Claude)),
            (r"C:\a\Codex.EXE", Some(Tool::Codex)),
            (r"C:\a\codex-x86_64-pc-windows-msvc.exe", Some(Tool::Codex)),
            (r"C:\a\codex-windows-sandbox-setup.exe", None),
            (r"C:\a\agy.exe", Some(Tool::Agy)),
            (r"C:\claude\node.exe", None),
        ] {
            assert_eq!(tool(Path::new(path)), found, "{path}");
        }
        let plugin = r"C:\x\.vscode\extensions\OpenAI.chatgpt-1.2-win32-x64\bin\codex.exe";
        assert!(bundled(Tool::Codex, Path::new(plugin)));
        assert!(!bundled(Tool::Codex, Path::new(r"C:\x\openai\codex.exe")));
        assert!(!bundled(Tool::Agy, Path::new(plugin)));
    }
}
