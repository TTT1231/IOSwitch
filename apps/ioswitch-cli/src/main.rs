//! `ioswitch`：IOSwitch 的命令行。和桌面端同版安装，不另存档案，也不启动内核。
//! 帮助、版本和状态写标准输出，错误和提醒写标准错误，不混进业务命令的输出。

mod args;
mod check;
mod claude;
mod client;
mod connect;
mod ctrl;
mod detect;
mod helper;
mod inuse;
mod lan;
mod open;
mod path;
mod ssh;
mod status;

use std::{ffi::OsString, process::ExitCode, time::Duration};

use args::Command;
#[cfg(test)]
use clean_env as _;
use ioswitch_terminal::{
    env,
    pipe::Wait,
    protocol::{Reply, Request},
};

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    if let Some(name) = ssh::invoked() {
        return ssh::run(name, &args);
    }
    if claude::invoked() {
        return claude::run(args);
    }
    // 内部入口：窗口助手、脚本后的检查、安装维护（PATH 和文件占用）。不出现在帮助里
    match args.first().and_then(|arg| arg.to_str()) {
        Some("__helper") => return helper::run(&args[1..]),
        Some("__check") => return check::run(&args[1..]),
        // 启动脚本的第一步，见 process::warm_up
        Some("__warm") => {
            let _ = ioswitch_terminal::process::warm_up();
            return ExitCode::SUCCESS;
        }
        Some("__path") => return path::run(&args[1..]),
        Some("__inuse") => return inuse::run(&args[1..]),
        // 构建时生成 cli/ssh 和旁边的 cli/claude
        Some("__shims") if args.len() == 2 => {
            return match ssh::install(std::path::Path::new(&args[1])) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("{error}");
                    ExitCode::from(1)
                }
            };
        }
        // 卸载时删掉 IOSwitch 给 Chrome 写的 WebRTC 策略
        Some("__policy") if args.len() == 2 && args[1] == "remove" => {
            return match ioswitch_terminal::webrtc::Policy::default().disable() {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => ExitCode::from(1),
            };
        }
        // 终端里的程序按 BROWSER 变量调用：ioswitch.exe <网址>
        Some(url) if args.len() == 1 && open::accepts(url) => return open::run(url),
        _ => {}
    }
    match args::parse(&args) {
        Ok(Command::Help) => {
            println!("{}", args::HELP);
            ExitCode::SUCCESS
        }
        Ok(Command::Version) => {
            println!("ioswitch {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Ok(Command::Status) => status(),
        Ok(Command::Brief) => {
            println!("{}\n", args::BRIEF);
            status()
        }
        Ok(Command::Connect { managed: false }) => connect::plain(),
        Ok(Command::Connect { managed: true }) => connect::managed(),
        Err(message) => {
            eprintln!("ioswitch：{message}\n用法见 ioswitch -h");
            ExitCode::from(2)
        }
    }
}

fn status() -> ExitCode {
    let rendered = match client::open().and_then(|desktop| {
        desktop.ask(
            &Request::Status {
                connection: std::env::var(env::CONNECTION).ok(),
            },
            Wait::up_to(Duration::from_secs(10)),
        )
    }) {
        Ok(Reply::Status(status)) => {
            let local = status
                .profile
                .as_ref()
                .and_then(|profile| profile.proxy_port)
                .map(|port| env::assess(&env::proxy_entries(std::env::vars_os()), port));
            status::render(&status, local.as_ref())
        }
        Ok(Reply::Failed(failure)) => status::unavailable(&failure.message),
        Ok(_) => status::unavailable(client::INVALID_REPLY),
        Err(error) => status::unavailable(&error.message()),
    };
    print!("{}", rendered.stdout);
    for hint in &rendered.hints {
        eprintln!("{hint}");
    }
    if rendered.ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}
