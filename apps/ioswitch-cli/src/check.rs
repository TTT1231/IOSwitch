//! `ioswitch __check <profile|final>`：启动脚本里的检查程序。
//! 把脚本执行后实际导出的代理设置报告给本次启动的等待方，按回复打印提醒，
//! 用退出码告诉脚本能不能进入交互。它只报告，不替 Shell 修改环境

use std::{ffi::OsString, path::PathBuf, process::ExitCode};

use ioswitch_terminal::{
    check::{EXPIRED, notes_text},
    commands, env,
    leftover::{self, Place},
    pipe::{self, Wait},
    protocol::{Launch, LaunchReply, Stage},
    tools,
    webrtc::Root,
};

use crate::{client::verify_peer, ssh::variable};

fn path_variable(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn leftovers() -> Vec<leftover::Found> {
    leftover::check(
        |name| std::env::var(name).ok(),
        |place, name| {
            let root = match place {
                Place::User => Root::User,
                Place::Machine => Root::Machine,
            };
            commands::saved_variable(root, name)
        },
    )
}

pub fn run(args: &[OsString]) -> ExitCode {
    let stage = match args.first().and_then(|arg| arg.to_str()) {
        Some("profile") => Stage::Profile,
        Some("final") => Stage::Final,
        _ => return ExitCode::from(2),
    };
    match report(stage) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::from(1)
        }
    }
}

fn report(stage: Stage) -> Result<(), String> {
    let name = std::env::var("IOSWITCH_REPORT").map_err(|_| EXPIRED.to_string())?;
    let ticket = std::env::var("IOSWITCH_TICKET").map_err(|_| EXPIRED.to_string())?;
    if !pipe::is_own_name(&name) {
        return Err(EXPIRED.into());
    }
    let pipe = pipe::connect(&name, Wait::up_to(std::time::Duration::from_secs(10)))
        .map_err(|_| EXPIRED.to_string())?;
    let server = pipe.server_pid().map_err(|error| error.to_string())?;
    verify_peer(server, None).map_err(|error| error.message())?;
    let cwd = std::env::current_dir().unwrap_or_default();
    pipe.send(&Launch::Check {
        ticket,
        stage,
        env: env::proxy_entries(std::env::vars_os()),
        cwd,
    })
    .map_err(|error| error.to_string())?;
    // 等待方负责期限，这里一直等到回复或管道断开
    match pipe.receive::<LaunchReply>(Wait::FOREVER) {
        Ok(LaunchReply::Continue { notes }) => {
            if let Some(text) = notes_text(&notes) {
                eprintln!("{text}");
            }
            // 第二次复核通过后，环境里的就是档案代理
            if stage == Stage::Final
                && let Some(port) = env::profile_port(&variable("http_proxy"))
                && let Some(text) = tools::text(&tools::check(path_variable, port))
            {
                eprintln!("{text}");
            }
            if stage == Stage::Final
                && let Some(text) = leftover::text(&leftovers())
            {
                eprintln!("{text}");
            }
            if stage == Stage::Final
                && let Some(later) = path_variable(commands::LATER)
            {
                let var = |name: &str| std::env::var_os(name).unwrap_or_default();
                let places = commands::Places {
                    path: &var("PATH"),
                    home: &var("USERPROFILE"),
                    local: &var("LOCALAPPDATA"),
                };
                commands::recheck(&later, &places);
            }
            Ok(())
        }
        Ok(LaunchReply::Deny { message }) => Err(message),
        Ok(_) => Err(EXPIRED.into()),
        Err(_) => Err("启动已取消".into()),
    }
}
