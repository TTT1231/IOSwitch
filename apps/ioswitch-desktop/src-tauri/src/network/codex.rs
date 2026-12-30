//! 让官方的 `codex` 查账号和额度。它自己管登录，IOSwitch 只拿到结果。
//!
//! 和终端里的 `codex` 一样带断网标记、走档案线路，打开前的检查也一样。查完就结束。

use std::{
    ffi::OsString,
    io::{self, BufRead as _, BufReader, Write as _},
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use ioswitch_terminal::{
    env,
    process::{Suspended, spawn_piped},
};
use serde_json::{Value, json};

use super::{Endpoint, Error, Shared, Status, lock, not_active, process::Aside, profile_env};
use crate::accounts::Platform;

/// 第一次要迁移数据库，网络慢时也更久
const LIMIT: Duration = Duration::from_secs(30);

pub struct Answer {
    /// `account/read` 的结果，没登录时里面是空的
    pub account: Value,
    /// `account/rateLimits/read` 的结果
    pub limits: Result<Value, String>,
}

fn failed(message: &str) -> Error {
    Error::Command(message.into())
}

/// ChatGPT 自带的优先，它和这份数据的版本总是对得上；没装 ChatGPT 时用 PATH 里的
fn find() -> Option<(PathBuf, Vec<OsString>)> {
    let bundled = || {
        let bin = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join(r"OpenAI\Codex\bin");
        let files = std::fs::read_dir(bin).ok()?.flatten();
        let files = files.map(|entry| entry.path().join("codex.exe"));
        let files = files.filter_map(|file| Some((file.metadata().ok()?.modified().ok()?, file)));
        Some((files.max()?.1, vec![]))
    };
    let installed = || {
        if let Some(file) = ioswitch_terminal::account::Tool::Codex.installed() {
            return Some((file, vec![]));
        }
        let path = std::env::var_os("PATH")?;
        std::env::split_paths(&path).find_map(|dir| {
            let program = dir.join("codex.exe");
            if program.is_file() {
                return Some((program, vec![]));
            }
            let script = dir.join("codex.cmd");
            let cmd = PathBuf::from(std::env::var_os("SystemRoot")?).join(r"System32\cmd.exe");
            let args = ["/d".into(), "/c".into(), script.clone().into()];
            script.is_file().then(|| (cmd, args.into()))
        })
    };
    bundled().or_else(installed)
}

impl Shared {
    /// 正在运行的线路
    pub(super) fn endpoint(&self) -> Option<Endpoint> {
        let inner = lock(&self.inner);
        let session = inner.session.as_ref();
        session
            .filter(|_| inner.state.status == Status::Running)
            .map(|session| session.endpoint)
    }

    /// 在 `at` 这条线路上临时运行一个程序。在锁里启动：档案已经停了就不再启动
    pub(super) fn run_aside(
        &self,
        at: Endpoint,
        program: impl FnOnce() -> io::Result<Suspended>,
    ) -> Result<io::Result<Aside>, Error> {
        let mut inner = lock(&self.inner);
        let session = inner.session.as_mut();
        let session = session.filter(|session| session.endpoint == at);
        Ok(session.ok_or_else(not_active)?.apps.aside(program))
    }

    pub(super) fn ask_codex(&self, home: &Path) -> Result<Answer, Error> {
        let (program, mut args) = self
            .settings
            .codex
            .clone()
            .or_else(find)
            .ok_or_else(|| failed("没有找到 Codex，请先安装 ChatGPT 或 Codex CLI"))?;
        args.push("app-server".into());
        self.check_fence()?;
        self.confirm_exit()?;
        let running = || self.endpoint();
        self.check_node(Platform::Gpt, &|| running().is_some())?;
        let at = running().ok_or_else(not_active)?;
        let mut vars = profile_env(at, &self.settings);
        let home = home.to_string_lossy().into_owned();
        env::overlay(&mut vars, &[(env::CODEX_HOME.into(), home)]);

        let broken = |_| failed("没能运行 Codex，请稍后再试");
        let (child, mut input, output) = spawn_piped(&program, &args, &vars).map_err(broken)?;
        let _aside = self.run_aside(at, || Ok(child))?.map_err(broken)?;
        let (send, lines) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(output).lines().map_while(Result::ok) {
                let Ok(reply) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                if send.send(reply).is_err() {
                    return;
                }
            }
        });
        let end = Instant::now() + LIMIT;
        let mut ask =
            |id: u32, method: &str, params: Value| -> Result<Result<Value, String>, Error> {
                let line = json!({ "id": id, "method": method, "params": params });
                writeln!(input, "{line}").map_err(broken)?;
                loop {
                    let left = end.saturating_duration_since(Instant::now());
                    let mut reply = lines
                        .recv_timeout(left)
                        .map_err(|_| failed("Codex 没有回应，请稍后再试"))?;
                    // 中间会夹着通知，和它反过来问的
                    if reply["id"] != id || reply.get("method").is_some() {
                        continue;
                    }
                    if let Some(error) = reply.get("error") {
                        return Ok(Err(error["message"].as_str().unwrap_or_default().into()));
                    }
                    if id == 1 {
                        // 打完招呼要再说一声，它不回这一条
                        writeln!(input, r#"{{"method":"initialized"}}"#).map_err(broken)?;
                    }
                    return Ok(Ok(reply["result"].take()));
                }
            };
        let client = json!({ "name": "ioswitch", "title": "IOSwitch", "version": env!("CARGO_PKG_VERSION") });
        self.while_running(at, || {
            ask(1, "initialize", json!({ "clientInfo": client }))?
                .map_err(|_| failed("Codex 版本太旧，请更新"))?;
            let account = ask(2, "account/read", json!({ "refreshToken": false }))?
                .map_err(|_| failed("没有查到账号，请稍后再试"))?;
            let limits = if account["account"].is_null() {
                Err(String::new())
            } else {
                ask(3, "account/rateLimits/read", Value::Null)?
            };
            Ok(Answer { account, limits })
        })
    }
}
