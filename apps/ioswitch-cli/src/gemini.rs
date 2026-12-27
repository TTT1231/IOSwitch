//! `cli/gemini/gemini.exe`：也是 ioswitch.exe 的副本。账号还在才启动用户原来的 gemini，
//! 为什么见 `ioswitch_terminal::gemini`。

use std::{ffi::OsString, path::Path, process::ExitCode};

use ioswitch_terminal::gemini::{self, NAME};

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
    if gemini::homeless(std::env::var_os(gemini::HOME).as_deref()) {
        return Err(
            "没有默认的 Gemini 账号。在 IOSwitch 里添加一个，或把已有的设为默认 CLI 账号，再重新打开终端"
                .into(),
        );
    }
    let own = std::env::current_exe().map_err(|error| error.to_string())?;
    let path = std::env::var_os("PATH").unwrap_or_default();
    let (program, mut all) = gemini::find(&path, own.parent().unwrap_or(Path::new(".")))
        .ok_or("没有找到 gemini，请先安装 Gemini CLI")?;
    all.extend(args);
    start(&program, &all)
}
