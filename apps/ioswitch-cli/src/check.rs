//! `ioswitch __check <profile|final>`：启动脚本里的检查程序。
//! 把脚本执行后实际导出的代理设置报告给本次启动的等待方，按回复打印提醒，
//! 用退出码告诉脚本能不能进入交互。它只报告，不替 Shell 修改环境

use std::{ffi::OsString, process::ExitCode};

use ioswitch_terminal::{
    check::notes_text,
    env,
    pipe::{self, Wait},
    protocol::{Launch, LaunchReply, Stage},
};

use crate::client::verify_peer;

const EXPIRED: &str = "这次终端启动请求已失效";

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
            Ok(())
        }
        Ok(LaunchReply::Deny { message }) => Err(message),
        Ok(_) => Err(EXPIRED.into()),
        Err(_) => Err("启动已取消".into()),
    }
}
