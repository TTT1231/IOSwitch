//! 桌面应用自带的 SSH 和 WSL 功能会把 AI 放到别的机器或 WSL 里跑，在那边登录账号，
//! 用的是那边的网络。IOSwitch 管不到那边，所以不让用。
//!
//! 只看是谁启动的，不看连哪里：应用的主程序直接启动的是自带的功能。AI 跑命令和用户在终端里敲的，
//! 中间隔着 AI 的程序或 Shell，照常能用。

use std::{ffi::OsString, path::Path, thread, time::Duration};

use crate::{
    links,
    process::{Process, resume},
    ssh,
};

/// 结束前等启动它的程序走完创建步骤，免得对方报错
const SETTLE: Duration = Duration::from_millis(200);
/// Claude 桌面应用有时隔着它自己的小程序启动 ssh
const HELPER: &str = "claude-ssh-";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Way {
    Ssh,
    Wsl,
}

/// 命令行的 Claude Code 也叫 `claude.exe`，要看它在哪
pub fn is_claude(image: &Path) -> bool {
    let path = image.to_string_lossy().to_lowercase();
    let store = path.contains(r"\windowsapps\claude_") && path.ends_with(r"\app\claude.exe");
    let own = path.rsplit_once(r"\anthropicclaude\app-");
    store
        || own.is_some_and(|(_, rest)| {
            rest.ends_with(r"\claude.exe") && rest.matches('\\').count() == 1
        })
}

pub fn is_antigravity(image: &Path) -> bool {
    named(image, "Antigravity.exe")
}

/// 三个桌面应用的主程序
pub fn is_app(image: &Path) -> bool {
    named(image, "ChatGPT.exe") || is_antigravity(image) || is_claude(image)
}

fn named(image: &Path, name: &str) -> bool {
    image
        .file_name()
        .is_some_and(|own| own.eq_ignore_ascii_case(name))
}

fn way(image: &Path) -> Option<Way> {
    if named(image, "wsl.exe") {
        return Some(Way::Wsl);
    }
    let ssh = ssh::NAMES
        .iter()
        .any(|name| named(image, &format!("{name}.exe")));
    ssh.then_some(Way::Ssh)
}

/// 只看配置、版本和装了哪些系统，不会在那边运行什么
fn harmless(way: Way, args: &[String]) -> bool {
    match way {
        Way::Ssh => {
            let args: Vec<OsString> = args.iter().map(Into::into).collect();
            ssh::offline(&args)
        }
        Way::Wsl => args.first().is_some_and(|arg| {
            ["-l", "--list", "--status", "-v", "--version", "--help"].contains(&&**arg)
        }),
    }
}

/// `process` 是不是应用的主程序直接启动的
pub fn started_by(process: &Process, app: impl Fn(&Path) -> bool) -> bool {
    let mut parent = process.parent();
    while let Some(from) = parent {
        let Ok(image) = from.image() else {
            return false;
        };
        let name = image.file_name().unwrap_or_default().to_string_lossy();
        if !name.to_ascii_lowercase().starts_with(HELPER) {
            return app(&image);
        }
        parent = from.parent();
    }
    false
}

/// 刚启动、已经停住的
pub struct Remote {
    process: Process,
    pub way: Way,
    /// `cli/ssh` 里的，它自己会拒绝，应用里能看到原因
    own: bool,
    /// Claude 绕过 `cli/ssh` 直接跑 `ssh -G` 时，不能马上结束：非超时退出会让进程内 ssh2
    /// 退回裸主机直连。保持挂起直到超时，它会按超时中止而不建 TCP 连接
    stall: bool,
}

fn claude_config(args: &[String]) -> bool {
    let args: Vec<OsString> = args.iter().map(Into::into).collect();
    ssh::config_eval(&args)
}

/// 新进程是应用自带的 SSH 或 WSL 功能，就停住它。
/// `claude` 为真时按 Claude 桌面应用处理：它自带进程内 SSH，连前会先跑 `ssh -G`
pub fn find(pid: u32, claude: bool, app: impl Fn(&Path) -> bool) -> Option<Remote> {
    let process = links::open_new(pid).ok()?;
    let image = process.image().ok()?;
    let way = way(&image)?;
    if !started_by(&process, app) {
        return None;
    }
    let own = image.parent().is_some_and(ssh::is_dir);
    if !own {
        // 先停住再看参数，它启动后几十毫秒就会联网
        links::pause(&process);
    }
    let args = links::first_arguments(&process);
    if claude && named(&image, "ssh.exe") && args.as_deref().is_some_and(claude_config) {
        return Some(Remote {
            process,
            way,
            own,
            stall: !own,
        });
    }
    if args.as_deref().is_some_and(|args| harmless(way, args)) {
        if !own {
            (0..links::PAUSES).for_each(|_| resume(&process));
        }
        return None;
    }
    Some(Remote {
        process,
        way,
        own,
        stall: false,
    })
}

impl Remote {
    pub fn stop(self) {
        if self.own || self.stall {
            return;
        }
        thread::spawn(move || {
            thread::sleep(SETTLE);
            self.process.kill(255);
        });
    }
}

#[cfg(test)]
mod tests {
    use std::{
        net::TcpListener,
        os::windows::{io::AsHandle, process::CommandExt},
        path::PathBuf,
        process::{Command, Stdio},
        sync::{Arc, Mutex},
        time::Instant,
    };

    use super::*;
    use crate::process::Job;

    #[test]
    fn apps_are_told_from_command_line_tools() {
        for (path, app) in [
            (
                r"C:\Program Files\WindowsApps\OpenAI.Codex_1_x64__a\app\ChatGPT.exe",
                true,
            ),
            (
                r"C:\Program Files\WindowsApps\OpenAI.Codex_1_x64__a\app\resources\codex.exe",
                false,
            ),
            (
                r"C:\Program Files\WindowsApps\Claude_1_x64__a\app\Claude.exe",
                true,
            ),
            (
                r"C:\Users\me\AppData\Local\AnthropicClaude\app-1.2.3\claude.exe",
                true,
            ),
            (
                r"C:\Users\me\AppData\Local\AnthropicClaude\app-1.2.3\resources\x\claude.exe",
                false,
            ),
            (r"C:\Users\me\.local\bin\claude.exe", false),
            (
                r"C:\Users\me\AppData\Local\Programs\antigravity\Antigravity.exe",
                true,
            ),
            (r"C:\Windows\System32\cmd.exe", false),
        ] {
            assert_eq!(is_app(Path::new(path)), app, "{path}");
        }
    }

    #[test]
    fn only_looking_is_harmless() {
        for (way, line, free) in [
            (Way::Ssh, "-G mac", true),
            (Way::Ssh, "-V", true),
            (Way::Ssh, "-T -o BatchMode=yes mac codex app-server", false),
            (Way::Ssh, "mac grep -G x", false),
            (Way::Wsl, "--list --verbose", true),
            (Way::Wsl, "--status", true),
            (Way::Wsl, "-d Ubuntu -- ls -l", false),
            (Way::Wsl, "", false),
        ] {
            let args: Vec<String> = line.split_whitespace().map(Into::into).collect();
            assert_eq!(harmless(way, &args), free, "{line}");
        }
    }

    /// 应用自己启动的来不及连上；隔着 Shell 的、只看配置的照常。只连本机自己开的端口
    #[test]
    fn ssh_started_by_the_app_itself_never_connects() {
        let root = PathBuf::from(std::env::var_os("SystemRoot").unwrap());
        let ssh = root.join(r"System32\OpenSSH\ssh.exe");
        let dir = std::env::temp_dir().join(format!("ioswitch-remote-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // 换个名字的 Cmd 当成应用
        let app = dir.join("ChatGPT.exe");
        std::fs::copy(root.join(r"System32\cmd.exe"), &app).unwrap();
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        server.set_nonblocking(true).unwrap();
        let port = server.local_addr().unwrap().port();
        let connect = format!(
            "{} -F NUL -T -o BatchMode=yes -o ConnectTimeout=3 -p {port} x@127.0.0.1",
            ssh.display()
        );
        let run = |line: String| {
            let job = Job::new().unwrap();
            let found = Arc::new(Mutex::new(vec![]));
            let seen = found.clone();
            let watch = links::watch_new(job.as_handle(), move |pid| {
                if let Some(remote) = find(pid, false, is_app) {
                    seen.lock().unwrap().push(remote.way);
                    remote.stop();
                }
            })
            .unwrap();
            // 等放进作业再开始
            let mut child = Command::new(&app)
                .raw_arg(format!("/d /q /c \"set /p x= & {line}\""))
                .creation_flags(0x0800_0000)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            job.assign(&Process::open_for_job(child.id()).unwrap())
                .unwrap();
            drop(child.stdin.take());
            let end = Instant::now() + Duration::from_secs(20);
            while child.try_wait().unwrap().is_none() {
                assert!(Instant::now() < end, "没有结束：{line}");
                thread::sleep(Duration::from_millis(10));
            }
            drop(watch);
            // 对方只要连过，这里就有
            let connected = server.accept().is_ok();
            while server.accept().is_ok() {}
            let found = found.lock().unwrap().clone();
            (connected, found)
        };
        for _ in 0..10 {
            assert_eq!(run(connect.clone()), (false, vec![Way::Ssh]));
        }
        assert_eq!(run(format!("cmd /d /c {connect}")), (true, vec![]));
        let look = format!("{} -F NUL -G mac", ssh.display());
        assert_eq!(run(look), (false, vec![]));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Claude 绕过 `cli/ssh` 直接跑 `ssh -G` 时，不能直接杀（非超时退出会退回裸主机直连），
    /// 要保持挂起且不输出真实配置；能力探测、版本查询和本机 CLI 子分支不受影响
    #[test]
    fn claude_bypassed_ssh_config_eval_is_stalled() {
        let root = PathBuf::from(std::env::var_os("SystemRoot").unwrap());
        let ssh = root.join(r"System32\OpenSSH\ssh.exe");
        let dir =
            std::env::temp_dir().join(format!("ioswitch-claude-stall-{}", std::process::id()));
        let app = dir.join(r"AnthropicClaude\app-1.0.0\claude.exe");
        let cli = dir.join(r"code\claude.exe");
        std::fs::create_dir_all(app.parent().unwrap()).unwrap();
        std::fs::create_dir_all(cli.parent().unwrap()).unwrap();
        std::fs::copy(root.join(r"System32\cmd.exe"), &app).unwrap();
        std::fs::copy(root.join(r"System32\cmd.exe"), &cli).unwrap();

        let run = |line: String, limit: Duration| {
            let job = Job::new().unwrap();
            let found = Arc::new(Mutex::new(vec![]));
            let seen = found.clone();
            let watch = links::watch_new(job.as_handle(), move |pid| {
                if let Some(remote) = find(pid, true, is_app) {
                    seen.lock().unwrap().push(remote.way);
                    remote.stop();
                }
            })
            .unwrap();
            // 带上 --type=test：开发机若开着 IOSwitch 的 Claude 外部拦截，不会把测试用的假进程当成外部启动拦掉
            let script = dir.join("run.cmd");
            std::fs::write(&script, format!("@set /p x=>nul 2>nul\r\n@{line}\r\n")).unwrap();
            let mut child = Command::new(&app)
                .args(["/d", "/q", "/c"])
                .arg(&script)
                .arg("--type=test")
                .creation_flags(0x0800_0000)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            job.assign(&Process::open_for_job(child.id()).unwrap())
                .unwrap();
            drop(child.stdin.take());
            let end = Instant::now() + limit;
            let exited = loop {
                if child.try_wait().unwrap().is_some() {
                    break true;
                }
                if Instant::now() >= end {
                    break false;
                }
                thread::sleep(Duration::from_millis(10));
            };
            drop(job);
            let _ = child.kill();
            let output = child.wait_with_output().unwrap();
            drop(watch);
            let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
            let found = found.lock().unwrap().clone();
            (exited, stdout, found)
        };

        // 绕过 cli/ssh 查主机配置：保持挂起（超时前不退出、不吐真实配置），同时触发拦截通知
        let eval = format!("{} -G -- 127.0.0.1", ssh.display());
        let (exited, stdout, found) = run(eval, Duration::from_millis(600));
        assert!(!exited, "绕过 cli/ssh 的 ssh -G 提前退出了：{stdout}");
        assert!(stdout.trim().is_empty(), "吐出了真实配置：{stdout}");
        assert_eq!(found, vec![Way::Ssh]);

        // 带 -F NUL 的能力探测照常完成
        let probe = format!(
            "{} -F NUL -o RemoteCommand=none -G -- localhost",
            ssh.display()
        );
        let (exited, stdout, found) = run(probe, Duration::from_secs(10));
        assert!(exited);
        assert!(stdout.contains("hostname localhost"), "{stdout}");
        assert!(found.is_empty());

        // 本机 Claude Code CLI（不是桌面应用主程序）查配置照常完成
        let local_cli = format!(
            "\"{}\" /d /q /c \"{} -G -- 127.0.0.1\"",
            cli.display(),
            ssh.display()
        );
        let (exited, stdout, found) = run(local_cli, Duration::from_secs(10));
        assert!(exited);
        assert!(stdout.contains("hostname 127.0.0.1"), "{stdout}");
        assert!(found.is_empty());

        let _ = std::fs::remove_dir_all(dir);
    }
}
