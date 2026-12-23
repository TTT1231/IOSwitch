//! 终端里的程序要打开网页：外部网页交给 IOSwitch 用账号网页版打开，走档案节点；
//! 本机网页和文件不联网，照常用系统默认浏览器。

use std::{os::windows::ffi::OsStrExt, process::ExitCode, ptr, time::Duration};

use ioswitch_terminal::{
    env, links,
    pipe::Wait,
    protocol::{Reply, Request},
};
use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};

use crate::client;

fn is_file(target: &str) -> bool {
    target
        .get(..7)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("file://"))
}

pub fn accepts(target: &str) -> bool {
    links::host(target).is_some() || is_file(target)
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
    if is_file(target) || links::is_local(target) {
        return system(target);
    }
    match hand_over(target.into(), std::env::var(env::CONNECTION).ok()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::from(1)
        }
    }
}

fn system(target: &str) -> ExitCode {
    let wide: Vec<u16> = std::ffi::OsStr::new(target)
        .encode_wide()
        .chain(Some(0))
        .collect();
    // SAFETY: 字符串以 0 结尾，其他参数为空
    let result = unsafe {
        ShellExecuteW(
            ptr::null_mut(),
            ptr::null(),
            wide.as_ptr(),
            ptr::null(),
            ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    // 大于 32 是成功
    if result as usize > 32 {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}
