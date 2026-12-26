//! 终端里的程序要打开网页：都交给 IOSwitch。外部网页用账号网页版打开，走档案节点；
//! 本机网页和文件用系统默认浏览器，不能从这里启动，会带上终端的断网标记。

use std::{process::ExitCode, time::Duration};

use ioswitch_terminal::{
    env, links,
    pipe::Wait,
    protocol::{Reply, Request},
};

use crate::client;

pub fn accepts(target: &str) -> bool {
    links::host(target).is_some() || links::is_file(target)
}

/// 交给桌面端，返回没能打开的原因
pub fn hand_over(url: String, connection: Option<String>) -> Result<(), String> {
    let request = Request::Open { url, connection };
    match client::open()
        .and_then(|desktop| desktop.ask(&request, Wait::up_to(Duration::from_secs(15))))
    {
        Ok(Reply::Opened) => Ok(()),
        Ok(Reply::Failed(failure)) => Err(failure.message),
        Ok(_) => Err(client::INVALID_REPLY.into()),
        Err(error) => Err(error.message()),
    }
}

pub fn run(target: &str) -> ExitCode {
    match hand_over(target.into(), std::env::var(env::CONNECTION).ok()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::from(1)
        }
    }
}
