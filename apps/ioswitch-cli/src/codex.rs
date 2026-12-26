//! `cli/codex/codex.exe`：也是 ioswitch.exe 的副本。换成 Codex 的沙箱能启动的 PowerShell，
//! 再启动用户原来的 codex。怎么选见 `ioswitch_terminal::codex`。

use std::{ffi::OsString, path::Path, process::ExitCode};

use ioswitch_terminal::codex::{self, NAME};

use crate::ssh::start;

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
    let env: Vec<_> = std::env::vars_os().collect();
    let path = std::env::var_os("PATH").unwrap_or_default();
    let (program, mut all) = codex::find(&path, own.parent().unwrap_or(Path::new(".")))
        .ok_or("没有找到 codex，请先安装 Codex CLI")?;
    all.extend(args);
    if let Some(path) = codex::path(&env) {
        // SAFETY: 这时还没有别的线程
        unsafe { std::env::set_var("PATH", path) };
    }
    start(&program, &all)
}
