//! 让官方的 Claude Code 登录、查账号和额度。它自己管登录，IOSwitch 只拿到结果。
//!
//! 走的是 Agent SDK 用的那套问答，不发消息，不占额度。`get_usage` 官方标着以后可能会改，
//! 真的还认不认由 `claude_real_code_answers_about_usage` 看着。登录用的是官方文档里的 `claude auth login`。

use std::{
    ffi::OsString,
    io::{self, BufRead as _, BufReader, PipeReader, PipeWriter, Write as _},
    os::windows::io::AsHandle as _,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use ioswitch_terminal::{
    account::{Account, Tool},
    claude,
    env::CLAUDE_LOGINS,
    links,
    process::{Process, spawn_piped},
};
use serde_json::{Value, json};

use super::{Error, Shared, not_active, process::Job, profile_env};
use crate::accounts::Platform;

const LIMIT: Duration = Duration::from_secs(30);
/// 在网页上点同意，可能还要先登录网页
const SIGNING: Duration = Duration::from_secs(10 * 60);
/// 不读任何设置：里面可能写着别的代理和登录，也会启动用户配的 MCP 程序。不留下对话
const ARGS: [&str; 8] = [
    "--print",
    "--input-format=stream-json",
    "--output-format=stream-json",
    "--verbose",
    "--setting-sources=",
    "--strict-mcp-config",
    "--no-session-persistence",
    "--tools=",
];

pub struct Answer {
    /// 登录的账号，没登录时没有邮箱
    pub account: Value,
    /// `get_usage` 的结果
    pub usage: Result<Value, String>,
}

fn failed(message: &str) -> Error {
    Error::Command(message.into())
}

/// `skip` 里是包装程序，不是真的
fn find(skip: &Path) -> Option<(PathBuf, Vec<OsString>)> {
    let var = |name: &str| std::env::var_os(name).unwrap_or_default();
    let program = claude::find(&var("PATH"), &var("USERPROFILE"), skip)?;
    if program.extension().is_some_and(|ext| ext == "exe") {
        return Some((program, vec![]));
    }
    let cmd = PathBuf::from(var("SystemRoot")).join(r"System32\cmd.exe");
    Some((cmd, ["/d".into(), "/c".into(), program.into()].into()))
}

/// 正在后台运行的 Claude Code。丢弃时连它启动的程序一起结束
struct Running {
    _watch: Option<links::Watch>,
    _job: Job,
    process: Process,
    input: PipeWriter,
    output: PipeReader,
}

fn broken<E>(_: E) -> Error {
    failed("没能运行 Claude Code，请稍后再试")
}

impl Shared {
    fn claude_program(&self) -> Option<(PathBuf, Vec<OsString>)> {
        let skip = self.settings.cli.as_deref().map(claude::dir);
        let own = self.settings.claude_code.clone();
        let found = own.or_else(|| find(&skip.unwrap_or_default()));
        found.filter(|(program, _)| program.is_file())
    }

    /// 电脑上装了没有
    pub(super) fn has_claude_code(&self) -> bool {
        self.claude_program().is_some()
    }

    /// 和终端里的 `claude` 一样带断网标记、走档案线路，打开前的检查也一样。
    /// `link` 接住它打开的网页
    fn run_claude(
        &self,
        home: &Path,
        own: &[&str],
        link: Option<Arc<dyn Fn(&str) + Send + Sync>>,
    ) -> Result<Running, Error> {
        let (program, mut args) = self
            .claude_program()
            .ok_or_else(|| failed("没有找到 Claude Code，请先安装"))?;
        args.extend(own.iter().map(OsString::from));
        self.check_fence()?;
        self.confirm_exit()?;
        let running = || self.endpoint();
        self.check_node(Platform::Claude, &|| running().is_some())?;
        let at = running().ok_or_else(not_active)?;
        let account = Account {
            id: String::new(),
            name: String::new(),
            dir: home.into(),
        };
        let own = Tool::Claude.vars(&account);
        let mut vars = profile_env(at, &self.settings);
        vars.retain(|(key, _)| {
            let mut taken = CLAUDE_LOGINS.iter().chain(own.iter().map(|(name, _)| name));
            !taken.any(|name| key.eq_ignore_ascii_case(name))
        });
        let own = own.into_iter();
        vars.extend(own.filter_map(|(name, value)| Some((name.into(), value?))));
        vars.push(("DISABLE_AUTOUPDATER".into(), "1".into()));

        let job = Job::new().map_err(broken)?;
        // 要在作业里有进程之前看着
        let watch = link
            .map(|link| links::watch(job.as_handle(), move |url| link(&url)))
            .transpose()
            .map_err(broken)?;
        let (child, input, output) = spawn_piped(&program, &args, &vars).map_err(broken)?;
        let process = job.start(|| Ok(child)).map_err(broken)?;
        Ok(Running {
            _watch: watch,
            _job: job,
            process,
            input,
            output,
        })
    }

    /// 让账号自己的 Claude Code 登录，用户在网页上点同意。登录成了没有，要看它写下的文件。
    /// `stop` 变成真时不等了
    pub(super) fn sign_in_claude(
        &self,
        home: &Path,
        link: Arc<dyn Fn(&str) + Send + Sync>,
        stop: &AtomicBool,
    ) -> Result<(), Error> {
        let mut running = self.run_claude(home, &["auth", "login"], Some(link))?;
        let mut output = running.output.try_clone().map_err(broken)?;
        thread::spawn(move || io::copy(&mut output, &mut io::sink()));
        let end = Instant::now() + SIGNING;
        while running.process.alive() {
            if stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            if self.endpoint().is_none() {
                return Err(failed("档案已停止或切换，没有授权"));
            }
            if Instant::now() > end {
                return Err(failed("没有等到授权，请重试"));
            }
            thread::sleep(Duration::from_millis(100));
        }
        let _ = running.input.flush();
        Ok(())
    }

    /// `home` 是账号的 Claude Code 数据目录
    pub(super) fn ask_claude(&self, home: &Path) -> Result<Answer, Error> {
        let running = self.run_claude(home, &ARGS, None)?;
        let Running {
            _watch,
            _job,
            mut input,
            output,
            ..
        } = running;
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
        let mut ask = |id: &str, request: Value| -> Result<Result<Value, String>, Error> {
            let line = json!({ "type": "control_request", "request_id": id, "request": request });
            writeln!(input, "{line}").map_err(broken)?;
            loop {
                let left = end.saturating_duration_since(Instant::now());
                let mut reply = lines
                    .recv_timeout(left)
                    .map_err(|_| failed("Claude Code 没有回应，请稍后再试"))?;
                let answer = &mut reply["response"];
                if reply_id(answer) != Some(id) {
                    continue;
                }
                return Ok(if answer["subtype"] == "success" {
                    Ok(answer["response"].take())
                } else {
                    Err(answer["error"].as_str().unwrap_or_default().into())
                });
            }
        };
        let mut hello = ask("1", json!({ "subtype": "initialize" }))?
            .map_err(|_| failed("Claude Code 版本太旧，请更新"))?;
        let usage = ask(
            "2",
            json!({ "subtype": "get_usage", "skip_behaviors": true }),
        )?;
        Ok(Answer {
            account: hello["account"].take(),
            usage,
        })
    }
}

fn reply_id(answer: &Value) -> Option<&str> {
    answer["request_id"].as_str()
}
