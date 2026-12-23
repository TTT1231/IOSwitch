//! `cli/claude/claude.exe`：也是 ioswitch.exe 的副本。Claude Code 的设置里写了别的代理时，
//! 加上参数让它走档案，再启动用户原来的 claude。参数怎么算见 `ioswitch_terminal::claude`。

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    process::ExitCode,
};

use ioswitch_terminal::{
    claude::{self, NAME},
    env::profile_port,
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
    let home = std::env::var_os("USERPROFILE").unwrap_or_default();
    let program = claude::find(
        &std::env::var_os("PATH").unwrap_or_default(),
        &home,
        own.parent().unwrap_or(Path::new(".")),
    )
    .ok_or("没有找到 claude，请先安装 Claude Code")?;
    // 用户在这个终端里去掉了代理时，和别的程序一样不管
    let args = match profile_port(&variable("http_proxy")) {
        Some(port) if other_proxy(&args, Path::new(&home)) => with_profile(args, port),
        _ => args,
    };
    start(&program, &args)
}

/// 设置文件或命令里给的设置提到了代理
fn other_proxy(args: &[OsString], home: &Path) -> bool {
    let config = match variable("CLAUDE_CONFIG_DIR") {
        dir if dir.is_empty() => home.join(".claude"),
        dir => PathBuf::from(dir),
    };
    let cwd = std::env::current_dir().unwrap_or_default();
    let read = |path: &Path| std::fs::read_to_string(path).unwrap_or_default();
    claude::settings(&config, &cwd)
        .iter()
        .any(|file| claude::mentions_proxy(&read(file)))
        || args.iter().any(|arg| {
            let text = arg.to_string_lossy();
            let file = text.strip_prefix("--settings=").unwrap_or(&text);
            claude::mentions_proxy(&text)
                || (file.ends_with(".json") && claude::mentions_proxy(&read(Path::new(file))))
        })
}

fn with_profile(args: Vec<OsString>, port: u16) -> Vec<OsString> {
    if claude::unsupported(&args) {
        eprintln!(
            "IOSwitch：Claude Code 的 settings.json 里写了代理，这条命令会用它，不走档案。要走档案请删掉 env 里的代理"
        );
        return args;
    }
    claude::plan(&args, port, |file| std::fs::read_to_string(file).ok()).unwrap_or(args)
}
