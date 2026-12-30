//! `cli/codex/codex.exe`：也是 ioswitch.exe 的副本。换成默认账号的数据，和 Codex 的沙箱能启动的
//! PowerShell，再启动用户原来的 codex。PowerShell 怎么选见 `ioswitch_terminal::codex`。

use std::{ffi::OsString, path::Path, process::ExitCode};

use ioswitch_terminal::{
    account::Tool,
    codex::{self, NAME},
    env::{CODEX_HOME, profile_port},
    tools,
};

use crate::{
    account,
    ssh::{start, variable},
};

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
    let path = std::env::var_os("PATH").unwrap_or_default();
    let (program, mut all) = Tool::Codex
        .installed()
        .map(|p| (p, vec![]))
        .or_else(|| codex::find(&path, own.parent().unwrap_or(Path::new("."))))
        .ok_or("没有找到 codex")?;
    all.extend(args);
    let opened = std::env::var_os(CODEX_HOME);
    let account = account::ask(Tool::Codex)?;
    if opened.as_deref() != Some(account.dir.as_os_str())
        && let Some(port) = profile_port(&variable("http_proxy"))
        && let Some(text) = tools::text(&tools::codex(&account.dir, port))
    {
        eprintln!("{text}");
    }
    account::begin(Tool::Codex, &account);
    let env: Vec<_> = std::env::vars_os().collect();
    if let Some(path) = codex::path(&env) {
        // SAFETY: 这时还没有别的线程
        unsafe { std::env::set_var("PATH", path) };
    }
    start(&program, &all)
}
