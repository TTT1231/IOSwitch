//! `cli/agy/agy.exe`：也是 ioswitch.exe 的副本。加上默认账号的数据目录，再启动用户原来的 agy，
//! 为什么见 `ioswitch_terminal::agy`。

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    process::ExitCode,
};

use ioswitch_terminal::agy::{self, NAME};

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
    let var = |name: &str| std::env::var_os(name).unwrap_or_default();
    let mut all = vec![];
    // Antigravity 的终端里没有，它的用户目录已经是账号的
    let home = PathBuf::from(var(agy::HOME));
    if !home.as_os_str().is_empty() {
        if !home.is_dir() {
            return Err(
                "没有默认的 Gemini 账号。在 IOSwitch 里添加一个，或把已有的设为默认 CLI 账号，再重新打开终端"
                    .into(),
            );
        }
        all.push(agy::data(&home.join(agy::FOLDER)));
        // SAFETY: 这时还没有别的线程
        unsafe { std::env::set_var(agy::FILES, "true") };
    }
    let skip = own.parent().unwrap_or(Path::new("."));
    let program = agy::find(&var("PATH"), &var("LOCALAPPDATA"), skip)
        .ok_or("没有找到 agy，请先安装 Antigravity CLI")?;
    all.extend(args);
    start(&program, &all)
}
