//! `cli/agy/agy.exe`：也是 ioswitch.exe 的副本。加上默认账号的数据目录，再启动用户原来的 agy，
//! 为什么见 `ioswitch_terminal::agy`。

use std::{ffi::OsString, path::Path, process::ExitCode};

use ioswitch_terminal::{
    account::Tool,
    agy::{self, NAME},
};

use crate::{account, ssh::start};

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
    let program = Tool::Agy
        .installed()
        .or_else(|| agy::find(&var("PATH"), &var("LOCALAPPDATA"), skip))
        .ok_or("没有找到 agy")?;
    let account = account::ask(Tool::Agy)?;
    account::begin(Tool::Agy, &account);
    let mut all = vec![agy::data(&account.dir)];
    all.extend(args);
    start(&program, &all)
}
