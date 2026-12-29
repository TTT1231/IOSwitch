//! 连接桌面端：只连当前用户、当前会话的 IOSwitch 管道，核对对端是同一权限级别的桌面端。

use std::{
    io,
    path::{Path, PathBuf},
    time::Duration,
};

use ioswitch_terminal::{
    commands,
    pipe::{self, Pipe, Wait},
    process::{self, Process},
    protocol::{self, Code, DecodeError, Failure, Reply, Request},
    ssh,
};

pub const INVALID_REPLY: &str = "IOSwitch 的回复无效，请更新 IOSwitch";

/// 连不上桌面端的原因
#[derive(Debug)]
pub enum Unavailable {
    /// 桌面端没开
    NotRunning,
    /// 一方以管理员身份运行
    Elevation,
    /// 桌面端版本不同
    Version,
    Other(String),
}

impl Unavailable {
    pub fn message(&self) -> String {
        match self {
            Self::NotRunning => "IOSwitch 没有运行，请先打开 IOSwitch".into(),
            Self::Elevation => "IOSwitch 和当前终端的权限不同，请都用普通权限打开后重试".into(),
            Self::Version => "IOSwitch 和 ioswitch 命令的版本不一致，请更新 IOSwitch".into(),
            Self::Other(message) => format!("连不上 IOSwitch：{message}"),
        }
    }
}

/// 测试构建可以指定桌面端的管道和程序，正式版只连默认位置
fn overridden(key: &str) -> Option<String> {
    if cfg!(debug_assertions) {
        std::env::var(key).ok().filter(|value| !value.is_empty())
    } else {
        None
    }
}

fn pipe_name() -> io::Result<String> {
    match overridden("IOSWITCH_PIPE") {
        Some(name) => Ok(name),
        None => pipe::default_name(),
    }
}

/// 桌面端的位置：CLI 在桌面端旁边的 cli 目录里，包装程序在它的子目录或 [`commands`] 放的地方
fn expected_desktop() -> Option<PathBuf> {
    if let Some(path) = overridden("IOSWITCH_DESKTOP") {
        return Some(PathBuf::from(path));
    }
    let exe = std::env::current_exe().ok()?;
    let wrapper = commands::NAMES.iter().chain(&ssh::NAMES).any(|name| {
        exe.file_stem()
            .is_some_and(|own| own.eq_ignore_ascii_case(name))
    });
    let cli = match wrapper {
        true => commands::cli_dir(&exe)?,
        false => exe.parent()?.to_owned(),
    };
    Some(cli.parent()?.join("ioswitch-desktop.exe"))
}

/// 核对管道另一端的进程：同一登录会话、同一权限级别，必要时还要是指定的程序
pub fn verify_peer(pid: u32, program: Option<&Path>) -> Result<Process, Unavailable> {
    let peer = Process::open_query(pid).map_err(|_| Unavailable::Elevation)?;
    if peer.session().ok() != Some(process::current_session()) {
        return Err(Unavailable::Other("对方不在当前登录会话".into()));
    }
    match peer.elevated() {
        Ok(elevated) if elevated == process::current_elevated() => {}
        _ => return Err(Unavailable::Elevation),
    }
    if let Some(program) = program {
        let image = peer
            .image()
            .map_err(|error| Unavailable::Other(error.to_string()))?;
        if !process::same_file(&image, program) {
            return Err(Unavailable::Other("对方不是 IOSwitch".into()));
        }
    }
    Ok(peer)
}

pub struct Desktop {
    pipe: Pipe,
}

pub fn open() -> Result<Desktop, Unavailable> {
    let name = pipe_name().map_err(|error| Unavailable::Other(error.to_string()))?;
    let pipe = match pipe::connect(&name, Wait::up_to(Duration::from_secs(3))) {
        Ok(pipe) => pipe,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(Unavailable::NotRunning);
        }
        // 权限更高的进程创建的管道，普通权限连不上
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            return Err(Unavailable::Elevation);
        }
        Err(error) => return Err(Unavailable::Other(error.to_string())),
    };
    let server = pipe
        .server_pid()
        .map_err(|error| Unavailable::Other(error.to_string()))?;
    verify_peer(server, expected_desktop().as_deref())?;
    Ok(Desktop { pipe })
}

impl Desktop {
    pub fn ask(&self, request: &Request, wait: Wait) -> Result<Reply, Unavailable> {
        self.pipe
            .send(request)
            .map_err(|error| Unavailable::Other(error.to_string()))?;
        let body = self.pipe.receive_raw(wait).map_err(|error| {
            if error.kind() == io::ErrorKind::TimedOut {
                Unavailable::Other("未收到连接结果，请检查窗口或用 ioswitch -s 查询状态".into())
            } else {
                Unavailable::Other(error.to_string())
            }
        })?;
        match protocol::decode::<Reply>(&body) {
            Ok(Reply::Failed(Failure {
                code: Code::Version,
                ..
            }))
            | Err(DecodeError::Version(_)) => Err(Unavailable::Version),
            Ok(Reply::Failed(Failure {
                code: Code::Elevation,
                ..
            })) => Err(Unavailable::Elevation),
            Ok(reply) => Ok(reply),
            Err(DecodeError::Invalid(error)) => Err(Unavailable::Other(error)),
        }
    }

    /// 不等回复，例如取消
    pub fn tell(&self, request: &Request) {
        let _ = self.pipe.send(request);
    }
}
