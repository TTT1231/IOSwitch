//! `cli/code/code.exe`：也是 ioswitch.exe 的副本。单独开一个走档案的 VS Code，
//! 为什么见 `ioswitch_terminal::vscode`。

use std::{ffi::OsString, path::Path, process::ExitCode};

use ioswitch_terminal::{
    env::profile_port,
    process::Process,
    vscode::{self, NAME},
};

use crate::ssh::{start, variable};

pub fn invoked() -> bool {
    std::env::current_exe().is_ok_and(|exe| {
        exe.file_stem()
            .is_some_and(|name| name.eq_ignore_ascii_case(NAME))
    })
}

pub fn run(args: Vec<OsString>) -> ExitCode {
    match launch(args) {
        Ok(0) => ExitCode::SUCCESS,
        Ok(code) => std::process::exit(code),
        Err(message) => {
            eprintln!("IOSwitch：{message}");
            ExitCode::from(1)
        }
    }
}

fn launch(args: Vec<OsString>) -> Result<i32, String> {
    let own = std::env::current_exe().map_err(|error| error.to_string())?;
    let var = |name: &str| std::env::var_os(name).unwrap_or_default();
    let skip = own.parent().unwrap_or(Path::new("."));
    let program = vscode::find(&var("PATH"), &var("LOCALAPPDATA"), skip)
        .ok_or("没有找到 VS Code，请先安装")?;
    if vscode::untouched(&args) {
        return start(&program, &args);
    }
    let port = profile_port(&variable("http_proxy"))
        .ok_or("这个终端的代理被改过，没有打开 VS Code。请重新打开终端")?;
    let data = vscode::data(&var("USERPROFILE"));
    if !data.is_absolute() {
        return Err("找不到用户目录，没有打开 VS Code".into());
    }
    if open(&data) {
        if !vscode::same_line(&data, port) {
            return Err("换线路前打开的 VS Code 还开着，请先关掉它再试".into());
        }
    } else {
        let node = std::env::var(vscode::NODE).unwrap_or_else(|_| vscode::PLAIN.into());
        let usual = Path::new(&var("APPDATA")).join(r"Code\User");
        let integration = vscode::integration(&program);
        vscode::prepare(&data, &usual, &node, port, integration.as_deref())
            .map_err(|error| format!("写不了 VS Code 的设置，没有打开：{error}"))?;
        let prompts = vscode::prompts(&node, &variable("PROMPT"), &variable("PROMPT_COMMAND"));
        for (name, value) in prompts {
            // SAFETY: 这时还没有别的线程
            unsafe { std::env::set_var(name, value) };
        }
    }
    let mut all = vscode::args(&data, port).to_vec();
    all.extend(args);
    start(&program, &all)
}

/// 用这个目录的 VS Code 开着。进程号可能已经给了别的程序，要看是不是它
fn open(data: &Path) -> bool {
    let process = vscode::lock(data).and_then(|pid| Process::open_query(pid).ok());
    process.is_some_and(|process| {
        process.alive()
            && process.image().is_ok_and(|image| {
                image
                    .file_name()
                    .is_some_and(|name| name.eq_ignore_ascii_case("Code.exe"))
            })
    })
}
