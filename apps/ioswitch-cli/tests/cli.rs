//! 真实的 ioswitch.exe 子进程：分别捕获两条输出流和退出码。
//! 需要桌面端的用例由测试进程在隔离的管道名上扮演桌面端，回复固定的档案信息；
//! 子 Shell 都是真实的 Cmd、PowerShell 和 Git Bash。
#![cfg(windows)]

use std::{
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

use clean_env as _;
use desktop::Desktop;
use ioswitch_terminal::{
    pipe::{self, Listener, Wait},
    protocol::{
        self, Code, Connected, ConnectionStatus, CoreState, Failure, LineState, Mode, Prepared,
        ProfileStatus, Reply, Request, Shell, Status, Unfenced, Validity,
    },
};

#[path = "support/desktop.rs"]
mod desktop;

const PORT: u16 = 47890;
/// 会删断网保护的用例不能同时跑
static FENCE: Mutex<()> = Mutex::new(());

/// 控制台程序不开窗口，测试时不打扰正在用电脑的人
fn quiet(program: impl AsRef<std::ffi::OsStr>) -> Command {
    use std::os::windows::process::CommandExt;
    let mut command = Command::new(program);
    // 进入终端时会查 Codex 的配置，不读用户自己的
    command
        .creation_flags(0x0800_0000)
        .env("CODEX_HOME", r"C:\ioswitch-none");
    command
}

/// 桌面端写的日志，命令行读得出来：先看出过什么问题，再照编号看经过。IOSwitch 没开也能查
#[test]
fn log_written_by_the_desktop_can_be_queried() {
    use ioswitch_log::{Category, Event, Level, Log, Operation, Options, Outcome};
    let logs = temp_dir("log").join("logs");
    let ask = |args: &[&str]| {
        let env = [("IOSWITCH_LOGS", logs.to_str().unwrap())];
        let output = run(&[&["log"], args].concat(), None, "", &env);
        let text = |bytes: &[u8]| String::from_utf8(bytes.to_vec()).unwrap();
        (
            output.status.code(),
            text(&output.stdout),
            text(&output.stderr),
        )
    };
    let (code, out, error) = ask(&[]);
    assert_eq!((code, out.as_str()), (Some(1), ""));
    assert!(error.contains("还没有日志"), "{error}");

    let log = Log::start(Options::new(&logs));
    {
        let _operation = Operation::new("window").enter();
        let event = |level, name| Event::new(Category::Runtime, level, "app", name, "Test");
        log.record(event(Level::Warn, "node_refused").detail("unmet", "dns_region"));
        let failed = event(Level::Warn, "app_open_failed").outcome(Outcome::Failed);
        log.record(failed.code("node_risky").detail("kind", "browser"));
    }
    assert!(log.close(Duration::from_secs(20)));
    let (code, out, error) = ask(&[]);
    assert_eq!((code, error.as_str()), (Some(0), ""), "{out}");
    for part in [
        "问题 1 个",
        "app_open_failed（node_risky）",
        "unmet=dns_region",
    ] {
        assert!(out.contains(part), "没有「{part}」：{out}");
    }
    let (_, next) = out.split_once("ioswitch log show ").unwrap();
    let id = next.lines().next().unwrap();
    let (code, out, _) = ask(&["show", id]);
    assert_eq!(code, Some(0));
    assert!(
        out.contains("用户在界面上点的") && out.contains("node_refused"),
        "{out}"
    );
    let (_, out, _) = ask(&["list", "--json", "--since", "5m"]);
    let found: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(found["records"].as_array().unwrap().len(), 2);

    assert_eq!(ask(&["show"]).0, Some(2));
    assert!(ask(&["-h"]).1.contains("ioswitch log show"));
}

/// 自己崩溃时写进桌面端的日志，说得出是哪个程序、在哪里。还没有日志文件夹时不去建
#[test]
fn a_crash_is_written_to_the_desktop_log() {
    use windows_sys::Win32::System::Diagnostics::Debug::{SEM_NOGPFAULTERRORBOX, SetErrorMode};
    // 子进程继承它，不弹「已停止工作」
    // SAFETY: 只改本进程的设置
    unsafe { SetErrorMode(SEM_NOGPFAULTERRORBOX) };
    let dir = temp_dir("crash");
    let logs = dir.join("logs");
    let crash = |how: &str| {
        let env = [("IOSWITCH_LOGS", logs.to_str().unwrap())];
        let output = run(&["__crash", how], None, "", &env);
        assert!(!output.status.success());
    };
    crash("panic");
    assert!(!logs.exists());
    std::fs::create_dir(&logs).unwrap();
    crash("panic");
    crash("exception");
    let files = std::fs::read_dir(logs.join("crash")).unwrap();
    let all: String = files
        .map(|file| std::fs::read_to_string(file.unwrap().path()).unwrap())
        .collect();
    let lines: Vec<serde_json::Value> = all
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines.len(), 2, "{all}");
    for (line, (event, code)) in lines
        .iter()
        .zip([("panic", "panic"), ("exception", "0xC0000005")])
    {
        assert_eq!(line["event"], event);
        assert_eq!(line["component"], "cli");
        assert_eq!(line["error_code"], code);
        assert_eq!(line["details"]["program"], "ioswitch.exe");
    }
    let at = lines[0]["details"]["location"].as_str().unwrap();
    assert!(at.starts_with("src/main.rs:"), "{at}");
    assert_eq!(lines[1]["details"]["module"], "ioswitch.exe");
    let _ = std::fs::remove_dir_all(dir);
}

/// 安装时旁边有 `ssh` 目录，缺了不开终端，先生成一次
fn cli() -> &'static str {
    static SHIMS: std::sync::Once = std::sync::Once::new();
    let cli = env!("CARGO_BIN_EXE_ioswitch");
    SHIMS.call_once(|| {
        let made = quiet(cli)
            .arg("__shims")
            .arg(ioswitch_terminal::ssh::dir(Path::new(cli)))
            .status()
            .unwrap();
        assert!(made.success());
    });
    cli
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// 运行 ioswitch，`pipe` 是扮演桌面端的管道。输入写进标准输入
fn run(args: &[&str], pipe: Option<&str>, input: &str, env: &[(&str, &str)]) -> Output {
    run_in(quiet(cli()), args, pipe, input, env)
}

fn run_in(
    mut command: Command,
    args: &[&str],
    pipe: Option<&str>,
    input: &str,
    env: &[(&str, &str)],
) -> Output {
    command.args(args);
    // 不受开发机上真实桌面端和代理设置的影响
    command.env(
        "IOSWITCH_PIPE",
        pipe.map_or_else(
            || format!(r"\\.\pipe\ioswitch-test-none-{}", protocol::ticket()),
            String::from,
        ),
    );
    command.env("IOSWITCH_DESKTOP", std::env::current_exe().unwrap());
    for name in [
        "http_proxy",
        "https_proxy",
        "all_proxy",
        "no_proxy",
        "IOSWITCH_CONNECTION",
        "NODE_USE_ENV_PROXY",
    ] {
        command.env_remove(name);
    }
    command.envs(env.iter().copied());
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    wait_output(child, Duration::from_secs(60))
}

fn wait_output(child: std::process::Child, limit: Duration) -> Output {
    let pid = child.id();
    let done = Arc::new(Mutex::new(false));
    let flag = done.clone();
    let killer = thread::spawn(move || {
        let end = Instant::now() + limit;
        while Instant::now() < end {
            if *flag.lock().unwrap() {
                return;
            }
            thread::sleep(Duration::from_millis(100));
        }
        let _ = quiet("taskkill")
            .args(["/F", "/T", "/PID", &pid.to_string()])
            .output();
    });
    let output = child.wait_with_output().unwrap();
    *done.lock().unwrap() = true;
    killer.join().unwrap();
    output
}

fn profile() -> ProfileStatus {
    ProfileStatus {
        name: "档案 A".into(),
        node: "US01".into(),
        core: CoreState::Running,
        line: LineState::Normal,
        proxy_port: Some(PORT),
        error: None,
    }
}

fn status() -> Status {
    Status {
        version: "0.1.0".into(),
        resuming: false,
        profile: Some(profile()),
        caller_managed: false,
        connection: None,
    }
}

fn prepared() -> Reply {
    Reply::Prepared(Prepared {
        profile: "档案 A".into(),
        node: "US01".into(),
        proxy_port: PORT,
        marker: protocol::marker("p1", "r1"),
        timezone: Some("Asia/Tokyo".into()),
        language: Some("ja-JP".into()),
        codex: r"C:\账号\.codex".into(),
        claude: r"C:\账号\.claude".into(),
        later: None,
    })
}

fn plain_desktop() -> Desktop {
    Desktop::new(|request| match request {
        Request::Connect {
            mode: Mode::Plain, ..
        } => Some(prepared()),
        Request::Commit => Some(Reply::Connected(Connected {
            profile: "档案 A".into(),
            node: "US01".into(),
        })),
        _ => None,
    })
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ioswitch-cli-{tag}-{}", protocol::ticket()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn help_and_version_work_without_desktop() {
    let help = run(&["-h"], None, "", &[]);
    assert!(help.status.success());
    let shown = text(&help.stdout);
    for command in [
        "ioswitch -c",
        "ioswitch -c --managed",
        "ioswitch -s",
        "ioswitch -v",
        "ioswitch -h",
    ] {
        assert!(shown.contains(command), "帮助缺少 {command}：{shown}");
    }
    assert!(help.stderr.is_empty());
    let version = run(&["-v"], None, "", &[]);
    assert!(version.status.success());
    assert_eq!(
        text(&version.stdout).trim(),
        format!("ioswitch {}", env!("CARGO_PKG_VERSION"))
    );
    assert!(version.stderr.is_empty());
    assert_eq!(
        text(&run(&["--version"], None, "", &[]).stdout),
        text(&version.stdout)
    );
}

#[test]
fn wrong_usage_fails_on_stderr_without_handshake() {
    let desktop = Desktop::new(|_| Some(Reply::Status(status())));
    for args in [
        &["--managed"][..],
        &["-c", "-s"],
        &["--bogus"],
        &["run"],
        &["-s", "--managed"],
    ] {
        let output = run(args, Some(&desktop.name), "", &[]);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
        assert!(text(&output.stderr).contains("ioswitch -h"), "{args:?}");
    }
    assert!(
        desktop.seen().is_empty(),
        "参数错误不应握手：{:?}",
        desktop.seen()
    );
}

#[test]
fn status_without_desktop_says_so_and_fails() {
    for args in [&["-s"][..], &["--status"], &[]] {
        let output = run(args, None, "", &[]);
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert!(
            text(&output.stdout).contains("桌面端      未连接"),
            "{args:?}"
        );
        assert!(
            text(&output.stderr).contains("请先打开 IOSwitch"),
            "{args:?}"
        );
    }
    assert!(
        text(&run(&[], None, "", &[]).stdout).contains("ioswitch -h"),
        "无参数时带简要帮助"
    );
}

#[test]
fn status_entries_agree_and_send_the_connection_marker() {
    let desktop = Desktop::new(|request| match request {
        Request::Status {
            connection: Some(_),
        } => Some(Reply::Status(Status {
            profile: Some(ProfileStatus {
                name: "档案 B".into(),
                ..profile()
            }),
            connection: Some(ConnectionStatus {
                profile: Some("档案 A".into()),
                validity: Validity::OtherProfile,
            }),
            ..status()
        })),
        Request::Status { connection: None } => Some(Reply::Status(status())),
        _ => None,
    });
    let short = run(&["-s"], Some(&desktop.name), "", &[]);
    let long = run(&["--status"], Some(&desktop.name), "", &[]);
    assert!(short.status.success() && long.status.success());
    assert_eq!(text(&short.stdout), text(&long.stdout));
    assert!(text(&short.stdout).contains("代理配置    未配置"));
    let proxy = format!("http://127.0.0.1:{PORT}");
    let matched = run(
        &["-s"],
        Some(&desktop.name),
        "",
        &[
            ("http_proxy", &proxy),
            ("https_proxy", &proxy),
            ("no_proxy", "localhost,127.0.0.1"),
            ("NODE_USE_ENV_PROXY", "1"),
        ],
    );
    assert!(matched.status.success());
    let shown = text(&matched.stdout);
    assert!(shown.contains("代理配置    已匹配"), "{shown}");
    assert!(
        shown.contains("受管状态    未受管"),
        "手动配置相同代理也不算受管"
    );
    assert!(shown.contains("断线保护    未启用"));
    let stale = run(
        &["-s"],
        Some(&desktop.name),
        "",
        &[("IOSWITCH_CONNECTION", &protocol::marker("p1", "r1"))],
    );
    assert!(stale.status.success());
    assert!(text(&stale.stdout).contains("连接状态    与当前档案不匹配"));
    assert!(text(&stale.stderr).contains("exit"));
    assert!(desktop.seen().contains(&Request::Status {
        connection: Some(protocol::marker("p1", "r1"))
    }));
}

#[test]
fn plain_connection_enters_cmd_and_returns_its_exit_code() {
    let desktop = plain_desktop();
    let dir = temp_dir("cmd");
    let output = run(
        &["-c"],
        Some(&desktop.name),
        "echo [%http_proxy%][%https_proxy%][%NODE_USE_ENV_PROXY%][%all_proxy%][%IOSWITCH_CONNECTION%][%IOSWITCH_TICKET%]\r\ncd\r\nexit 3\r\n",
        &[
            ("ALL_PROXY", "socks5://wrong.invalid:1"),
            ("HTTPS_PROXY", "http://wrong.invalid:2"),
        ],
    );
    let (out, err) = (text(&output.stdout), text(&output.stderr));
    assert_eq!(output.status.code(), Some(3), "{out}\n{err}");
    let proxy = format!("http://127.0.0.1:{PORT}");
    assert!(
        out.contains(&format!(
            "[{proxy}][{proxy}][1][%all_proxy%][v1:p1:r1][%IOSWITCH_TICKET%]"
        )),
        "子 Shell 的代理不对：{out}"
    );
    assert!(out.contains("(IOSwitch) "), "提示符没有标识：{out}");
    assert!(err.contains("没有认出当前的 Shell，改用 Cmd"));
    // Windows 的变量名不分大小写，提示里用环境里实际的写法
    let lower = err.to_lowercase();
    assert!(lower.contains("all_proxy 可能盖过档案代理"), "{err}");
    assert!(lower.contains("https_proxy 指向其他代理"), "{err}");
    assert_eq!(
        err.matches("已连接 IOSwitch · 档案 A · 节点 US01").count(),
        1,
        "{err}"
    );
    assert_eq!(err.matches("警告  请勿手动").count(), 1);
    assert!(err.trim_end().ends_with("已退出代理环境"), "{err}");
    assert!(!out.contains("已连接"), "提醒不能写进标准输出");
    let seen = desktop.seen();
    assert!(matches!(
        seen[0],
        Request::Connect {
            mode: Mode::Plain,
            shell: Shell::Cmd,
            ..
        }
    ));
    assert_eq!(seen[1], Request::Commit);
    let _ = std::fs::remove_dir_all(dir);
}

/// 真的装上、删掉规则：开着的子 Shell 自己关掉，没有规则时进不去
#[test]
#[ignore = "会删掉这台电脑的断网保护，要管理员，只在用完就销毁的机器上跑"]
fn fence_removed_midway_closes_the_plain_connection() {
    use ioswitch_terminal::fence;
    let _alone = FENCE.lock().unwrap_or_else(|error| error.into_inner());
    fence::install().unwrap();
    assert!(fence::installed().unwrap());
    let desktop = plain_desktop();
    let dir = temp_dir("fence");
    let marker = dir.join("ready.txt");
    let input = format!(
        "echo x > \"{}\"\r\nping -n 60 127.0.0.1 > nul\r\n",
        marker.display()
    );
    let output = thread::scope(|scope| {
        let running = scope.spawn(|| run(&["-c"], Some(&desktop.name), &input, &[]));
        let end = Instant::now() + Duration::from_secs(20);
        while !marker.exists() {
            assert!(Instant::now() < end, "没有进入子 Shell");
            thread::sleep(Duration::from_millis(50));
        }
        fence::remove().unwrap();
        assert!(!fence::present() && !fence::installed().unwrap());
        running.join().unwrap()
    });
    let err = text(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{err}");
    assert!(err.contains("断网保护失效，已关闭代理环境"), "{err}");

    let output = run(&["-c"], Some(&desktop.name), "exit 0\r\n", &[]);
    let err = text(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{err}");
    assert!(err.contains("没有连接：还没有安装断网保护"), "{err}");
    // 两次都告诉桌面端，由它写进日志
    for opened in [true, false] {
        let why = Unfenced::Missing;
        let told = Request::Unfenced { why, opened };
        assert!(desktop.seen().contains(&told), "{:?}", desktop.seen());
    }
    fence::install().unwrap();
    let _ = std::fs::remove_dir_all(dir);
}

/// 规则都在，但试连真的连了出去：子 Shell 开着时自己发现、自己关掉
#[test]
#[ignore = "会给这台电脑加 IP 地址，要管理员，只在用完就销毁的机器上跑"]
fn fence_that_lets_through_closes_the_plain_connection() {
    use ioswitch_terminal::fence;
    let _alone = FENCE.lock().unwrap_or_else(|error| error.into_inner());
    fence::install().unwrap();
    // 试连的目标配成这台电脑自己的地址，规则按访问本机放行，就等于没拦住
    let address = |command: &str| {
        let script = format!(
            "{command} -InterfaceIndex 1 -PolicyStore ActiveStore -IPAddress 192.0.2.1 -ErrorAction Stop"
        );
        let output = quiet("powershell")
            .args(["-NoProfile", "-Command", &script])
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", text(&output.stderr));
    };
    let desktop = plain_desktop();
    let dir = temp_dir("leak");
    let marker = dir.join("ready.txt");
    let input = format!(
        "echo x > \"{}\"\r\nping -n 60 127.0.0.1 > nul\r\n",
        marker.display()
    );
    let env = [("IOSWITCH_PROBE_EVERY", "500")];
    let output = thread::scope(|scope| {
        let running = scope.spawn(|| run(&["-c"], Some(&desktop.name), &input, &env));
        let end = Instant::now() + Duration::from_secs(20);
        while !marker.exists() {
            assert!(Instant::now() < end, "没有进入子 Shell");
            thread::sleep(Duration::from_millis(50));
        }
        // 拦得住时试连几次都不关
        thread::sleep(Duration::from_secs(4));
        assert!(!running.is_finished(), "拦得住却关掉了");
        address("New-NetIPAddress -PrefixLength 32");
        running.join().unwrap()
    });
    address("Remove-NetIPAddress -Confirm:$false");
    let err = text(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{err}");
    assert!(
        err.contains("断网保护失效，已关闭代理环境：断网保护没有生效"),
        "{err}"
    );
    let told = Request::Unfenced {
        why: Unfenced::Open,
        opened: true,
    };
    assert!(desktop.seen().contains(&told), "{:?}", desktop.seen());
    assert!(fence::installed().unwrap());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn plain_connection_fails_cleanly_when_profile_changes_before_commit() {
    let desktop = Desktop::new(|request| match request {
        Request::Connect { .. } => Some(prepared()),
        Request::Commit => Some(Reply::Failed(Failure::new(
            Code::Changed,
            "档案已切换，没有连接，请重试",
        ))),
        _ => None,
    });
    let dir = temp_dir("changed");
    let marker = dir.join("ran.txt");
    let output = run(
        &["-c"],
        Some(&desktop.name),
        &format!("echo x > \"{}\"\r\nexit 0\r\n", marker.display()),
        &[],
    );
    let err = text(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{err}");
    assert!(err.contains("档案已切换，没有连接，请重试"));
    assert!(!err.contains("已连接 IOSwitch"));
    thread::sleep(Duration::from_millis(500));
    assert!(!marker.exists(), "放行前不能执行输入的命令");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn stale_connection_and_managed_terminal_do_not_nest() {
    let stale = Desktop::new(|_| {
        Some(Reply::Failed(Failure::new(
            Code::Stale,
            "原连接已失效，请先输入 exit 返回原终端，再执行 ioswitch -c",
        )))
    });
    let output = run(
        &["-c"],
        Some(&stale.name),
        "",
        &[("IOSWITCH_CONNECTION", "v1:p1:old")],
    );
    assert_eq!(output.status.code(), Some(1));
    assert!(text(&output.stderr).contains("请先输入 exit"));
    assert!(matches!(
        &stale.seen()[0],
        Request::Connect { connection: Some(marker), .. } if marker == "v1:p1:old"
    ));

    let managed = Desktop::new(|_| {
        Some(Reply::Already(Status {
            caller_managed: true,
            ..status()
        }))
    });
    let output = run(&["-c"], Some(&managed.name), "", &[]);
    assert_eq!(output.status.code(), Some(0));
    assert!(text(&output.stderr).contains("当前终端已受管"));
    assert_eq!(managed.seen().len(), 1, "不应提交连接");
}

#[test]
fn managed_connection_relays_the_desktop_decision() {
    let desktop = Desktop::new(|request| match request {
        Request::Connect {
            mode: Mode::Managed,
            ..
        } => Some(Reply::Connected(Connected {
            profile: "档案 A".into(),
            node: "US01".into(),
        })),
        _ => None,
    });
    let output = run(&["-c", "--managed"], Some(&desktop.name), "", &[]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert!(text(&output.stderr).contains("已打开受管终端 · 档案 A · 节点 US01"));
    assert!(output.stdout.is_empty());
    let cwd = std::env::current_dir().unwrap();
    assert!(
        matches!(&desktop.seen()[0], Request::Connect { mode: Mode::Managed, cwd: sent, .. } if *sent == cwd)
    );

    let refused = Desktop::new(|_| {
        Some(Reply::Failed(Failure::new(
            Code::NoProfile,
            "请先在 IOSwitch 里激活档案",
        )))
    });
    let output = run(&["--connect", "--managed"], Some(&refused.name), "", &[]);
    assert_eq!(output.status.code(), Some(1));
    assert!(text(&output.stderr).contains("请先在 IOSwitch 里激活档案"));
}

fn pwsh() -> PathBuf {
    let alias = PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap())
        .join(r"Microsoft\WindowsApps\pwsh.exe");
    if std::fs::symlink_metadata(&alias).is_ok() {
        return alias;
    }
    PathBuf::from("pwsh.exe")
}

/// 从 PATH 里的 git.exe 往上找 Git for Windows 的 bin\bash.exe
fn git_bash() -> PathBuf {
    let paths = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&paths)
        .map(|dir| dir.join("git.exe"))
        .filter(|git| git.is_file())
        .flat_map(|git| {
            git.ancestors()
                .skip(1)
                .take(3)
                .map(Path::to_owned)
                .collect::<Vec<_>>()
        })
        .chain([PathBuf::from(r"C:\Program Files\Git")])
        .map(|root| root.join(r"bin\bash.exe"))
        .find(|bash| bash.is_file())
        .expect("需要 Git Bash")
}

#[test]
fn plain_connection_follows_powershell() {
    let desktop = plain_desktop();
    let mut command = quiet(pwsh());
    command
        .args(["-NoLogo", "-NoProfile", "-Command"])
        .arg(format!("& '{}' -c; exit $LASTEXITCODE", cli()));
    let output = run_in(
        command,
        &[],
        Some(&desktop.name),
        "Write-Output \"[$env:http_proxy][$env:IOSWITCH_CONNECTION][$env:IOSWITCH_TICKET]\"\nexit 4\n",
        &[],
    );
    let (out, err) = (text(&output.stdout), text(&output.stderr));
    assert_eq!(output.status.code(), Some(4), "{out}\n{err}");
    assert!(
        out.contains(&format!("[http://127.0.0.1:{PORT}][v1:p1:r1][]")),
        "{out}"
    );
    assert!(matches!(
        desktop.seen()[0],
        Request::Connect {
            shell: Shell::PowerShell,
            ..
        }
    ));
    assert!(err.contains("已连接 IOSwitch"), "{err}");
}

#[test]
fn plain_connection_follows_git_bash() {
    let desktop = plain_desktop();
    // 别的用例同时也在用启动文件，放在自己的临时目录里才分得清
    let temp = temp_dir("rc");
    std::fs::write(temp.join(".bash_profile"), "echo \"rc=$IOSWITCH_RC\"\n").unwrap();
    let own = temp.to_str().unwrap();
    let mut command = quiet(git_bash());
    let cli = cli().replace('\\', "/");
    command.args(["-c", &format!("'{cli}' -c")]);
    let output = run_in(
        command,
        &[],
        Some(&desktop.name),
        "echo \"[$http_proxy][$HTTPS_PROXY][$IOSWITCH_CONNECTION][$IOSWITCH_TICKET]\"\nexit 5\n",
        &[
            ("HTTPS_PROXY", "http://wrong.invalid:9"),
            ("HOME", own),
            ("TMP", own),
            ("TEMP", own),
        ],
    );
    let (out, err) = (text(&output.stdout), text(&output.stderr));
    assert_eq!(output.status.code(), Some(5), "{out}\n{err}");
    assert!(
        out.contains(&format!("[http://127.0.0.1:{PORT}][][v1:p1:r1][]")),
        "{out}"
    );
    assert!(matches!(
        desktop.seen()[0],
        Request::Connect {
            shell: Shell::Bash,
            ..
        }
    ));
    let place = format!("rc={}/ioswitch-", own.replace('\\', "/"));
    assert!(out.contains(&place), "启动文件不在 {place}：{out}");
    let leftovers: Vec<_> = std::fs::read_dir(&temp)
        .unwrap()
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|kind| kind == "sh"))
        .collect();
    assert!(leftovers.is_empty(), "启动文件没有清理：{leftovers:?}");
    let _ = std::fs::remove_dir_all(temp);
}

#[test]
fn internal_entries_refuse_foreign_pipes() {
    let output = quiet(cli())
        .args(["__helper", r"\\.\pipe\someone-else", "t"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(text(&output.stderr).contains("已失效"));
    let output = quiet(cli())
        .args(["__check", "final"])
        .env("IOSWITCH_REPORT", r"\\.\pipe\someone-else")
        .env("IOSWITCH_TICKET", "t")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
}

/// Git Bash 用临时 HOME 放用户配置
fn bash_with_home(desktop: &Desktop, profile: &str, input: &str) -> Output {
    let home = temp_dir("home");
    std::fs::write(home.join(".bash_profile"), profile).unwrap();
    let mut command = quiet(git_bash());
    let cli = cli().replace('\\', "/");
    command.args(["-c", &format!("'{cli}' -c")]);
    let output = run_in(
        command,
        &[],
        Some(&desktop.name),
        input,
        &[("HOME", home.to_str().unwrap())],
    );
    let _ = std::fs::remove_dir_all(home);
    output
}

#[test]
fn startup_script_exiting_early_is_a_failed_connection() {
    let desktop = plain_desktop();
    let output = bash_with_home(&desktop, "exit 0\n", "echo should-not-run\nexit 0\n");
    let (out, err) = (text(&output.stdout), text(&output.stderr));
    assert_eq!(output.status.code(), Some(1), "{out}\n{err}");
    assert!(err.contains("子 Shell 在完成检查前退出，没有连接"), "{err}");
    assert!(!err.contains("已连接 IOSwitch"));
    assert!(!out.contains("should-not-run"));
    assert_eq!(
        desktop.seen().len(),
        2,
        "只有握手和取消：{:?}",
        desktop.seen()
    );
    assert_eq!(desktop.seen()[1], Request::Cancel);
}

#[test]
fn startup_script_changes_are_reported_fixed_and_user_setup_kept() {
    let desktop = plain_desktop();
    let profile = "export http_proxy=http://10.0.0.1:1\nexport NO_PROXY='*'\nPS1='mine$ '\nhello() { echo hi-from-profile; }\nalias ll='echo ll-alias'\n";
    let output = bash_with_home(
        &desktop,
        profile,
        "echo \"[$http_proxy][$NO_PROXY][$no_proxy]\"\nhello\nll\nprintf '[%s]' \"$PS1\"\nexit 0\n",
    );
    let (out, err) = (text(&output.stdout), text(&output.stderr));
    assert_eq!(output.status.code(), Some(0), "{out}\n{err}");
    assert!(
        err.contains("启动脚本改动了代理设置，已在本终端恢复为档案代理"),
        "{err}"
    );
    assert!(err.contains("http_proxy 指向其他代理"), "{err}");
    assert!(err.contains("NO_PROXY 有额外的绕过范围"), "{err}");
    assert!(
        out.contains(&format!("[http://127.0.0.1:{PORT}][][localhost,127.0.0.1]")),
        "{out}"
    );
    assert!(out.contains("hi-from-profile"), "{out}");
    assert!(out.contains("ll-alias"), "{out}");
    assert!(out.contains("[(IOSwitch) mine$ ]"), "{out}");
}

/// 会影响证书的只提醒、不改，也不显示值；盖过账号登录的清掉
#[test]
fn leftover_variables_are_named_and_logins_cleared() {
    let desktop = plain_desktop();
    let profile = "export NODE_TLS_REJECT_UNAUTHORIZED=0 SSL_CERT_FILE=/my-secret.pem\nexport NODE_OPTIONS=--max-old-space-size=4096\nexport CODEX_ACCESS_TOKEN=x CLAUDE_CODE_USE_MANTLE=x\n";
    let output = bash_with_home(
        &desktop,
        profile,
        "echo \"[$NODE_TLS_REJECT_UNAUTHORIZED][$NODE_OPTIONS][$CODEX_ACCESS_TOKEN$CLAUDE_CODE_USE_MANTLE]\"\nexit 0\n",
    );
    let (out, err) = (text(&output.stdout), text(&output.stderr));
    assert_eq!(output.status.code(), Some(0), "{out}\n{err}");
    for name in ["NODE_TLS_REJECT_UNAUTHORIZED", "SSL_CERT_FILE"] {
        let line = format!("{name}（启动配置或打开终端的程序设的）");
        assert_eq!(err.matches(&line).count(), 1, "{err}");
    }
    assert!(!err.contains("NODE_OPTIONS（"), "{err}");
    assert!(!err.contains("my-secret"), "{err}");
    assert!(out.contains("[0][--max-old-space-size=4096][]"), "{out}");
}

/// 临时的安装目录：真实的命令行，其他程序用 Cmd 的副本代替
fn install_dir(tag: &str) -> PathBuf {
    let dir = temp_dir(tag);
    let cmd = std::env::var_os("ComSpec").unwrap();
    for name in ["ioswitch-desktop.exe", "cmd.exe", "other.exe"] {
        std::fs::copy(&cmd, dir.join(name)).unwrap();
    }
    // 测试构建只关这个目录里的程序，终端里运行的 ping 也用副本
    let ping = Path::new(&cmd).with_file_name("ping.exe");
    std::fs::copy(ping, dir.join("ping.exe")).unwrap();
    let copy = dir.join(r"cli\ioswitch.exe");
    std::fs::create_dir_all(dir.join("cli")).unwrap();
    std::fs::copy(cli(), &copy).unwrap();
    let made = quiet(&copy)
        .arg("__shims")
        .arg(dir.join(r"cli\ssh"))
        .status()
        .unwrap();
    assert!(made.success());
    dir
}

fn read_ini(file: &Path) -> String {
    let bytes = std::fs::read(file).unwrap();
    let wide: Vec<u16> = bytes
        .as_chunks()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .collect();
    String::from_utf16(&wide).unwrap()
}

/// 查开着哪些，返回退出码和要显示的文字
fn list_open(dir: &Path, all: bool) -> (Option<i32>, String) {
    let file = dir.join("close.ini");
    let mut command = quiet(cli());
    command.args(["__close", "list"]).args([dir, &file]);
    if all {
        command.env("IOSWITCH_CLOSE_ALL", "1");
    }
    let output = command.arg("uninstall").output().unwrap();
    (output.status.code(), read_ini(&file))
}

fn close_all(dir: &Path, all: bool) -> Option<i32> {
    let mut command = quiet(cli());
    if all {
        command.env("IOSWITCH_CLOSE_ALL", "1");
    }
    let output = command.args(["__close", "run"]).arg(dir).output().unwrap();
    output.status.code()
}

fn paused(program: PathBuf) -> std::process::Child {
    quiet(program)
        .args(["/d", "/c", "pause"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap()
}

/// 带标记、启动它的程序已经不管的进程，例如脱离作业的
fn stray(program: &Path, args: &[&str]) -> ioswitch_terminal::process::Process {
    let env: Vec<_> = std::env::vars_os().collect();
    let args: Vec<_> = args.iter().map(Into::into).collect();
    let mut child = ioswitch_terminal::process::spawn_detached(program, &args, &env).unwrap();
    child.resume().unwrap();
    child.process.try_clone().unwrap()
}

/// 在安装目录的 Cmd 里执行 `ioswitch -c`，进入子 Shell 后运行 `during`，返回子 Shell 的输出
fn while_connected(dir: &Path, during: impl FnOnce()) -> Output {
    let desktop = plain_desktop();
    let marker = dir.join("ready.txt");
    let input = format!(
        "echo x > \"{}\"\r\n.\\ping.exe -n 60 127.0.0.1 > nul\r\n",
        marker.display()
    );
    thread::scope(|scope| {
        let running = scope.spawn(|| {
            let mut shell = quiet(dir.join("cmd.exe"));
            shell.current_dir(dir);
            run_in(
                shell,
                &["/d", "/c", r"cli\ioswitch.exe -c"],
                Some(&desktop.name),
                &input,
                &[],
            )
        });
        let end = Instant::now() + Duration::from_secs(20);
        while !marker.exists() {
            assert!(Instant::now() < end, "没有进入子 Shell");
            thread::sleep(Duration::from_millis(50));
        }
        during();
        running.join().unwrap()
    })
}

/// 更新和卸载前：列出开着的，全部关掉，不碰别的程序
#[test]
fn close_ends_ioswitch_and_everything_it_opened() {
    let dir = install_dir("close");
    assert_eq!(list_open(&dir, false).0, Some(0));

    // 没有退出事件的桌面端直接结束；同一目录里没有标记的程序不归它管
    let mut desktop = paused(dir.join("ioswitch-desktop.exe"));
    let mut other = paused(dir.join("other.exe"));
    let (code, shown) = list_open(&dir, false);
    assert_eq!(code, Some(4), "{shown}");
    assert!(shown.contains("title=卸载 IOSwitch\r\n"), "{shown}");
    assert!(shown.contains("body=会退出 IOSwitch。\r\n"), "{shown}");

    let left = stray(&dir.join("ping.exe"), &["-n", "60", "127.0.0.1"]);
    let output = while_connected(&dir, || {
        let (code, shown) = list_open(&dir, false);
        assert_eq!(code, Some(3), "{shown}");
        assert!(
            shown.contains("body=会退出 IOSwitch，关闭全部终端，没保存的内容会丢失。"),
            "{shown}"
        );
        assert!(left.alive(), "只查不关");
        assert_eq!(close_all(&dir, false), Some(0));
        assert!(!left.alive());
    });
    // ioswitch -c 自己退出，回到原来的终端
    assert!(text(&output.stderr).trim_end().ends_with("已退出代理环境"));
    assert!(desktop.try_wait().unwrap().is_some());
    assert!(other.try_wait().unwrap().is_none(), "关掉了别的程序");
    assert_eq!(list_open(&dir, false).0, Some(0));
    other.kill().unwrap();
    other.wait().unwrap();
    let _ = std::fs::remove_dir_all(dir);
}

/// 放下调试权限，启动的程序也没有。CI 的管理员带着它，能结束任何程序，模拟不出关不掉
fn drop_debug_privilege() {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::{
        Security::{
            AdjustTokenPrivileges, LUID_AND_ATTRIBUTES, LookupPrivilegeValueW, SE_DEBUG_NAME,
            TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES,
        },
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };
    let mut token = std::ptr::null_mut();
    let mut privileges = TOKEN_PRIVILEGES {
        PrivilegeCount: 1,
        Privileges: [LUID_AND_ATTRIBUTES::default()],
    };
    // SAFETY: 输出指针有效，令牌句柄交给 OwnedHandle；属性是 0，只会关掉这一个权限
    unsafe {
        assert!(OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES, &mut token) != 0);
        let token = OwnedHandle::from_raw_handle(token);
        let luid = &mut privileges.Privileges[0].Luid;
        assert!(LookupPrivilegeValueW(std::ptr::null(), SE_DEBUG_NAME, luid) != 0);
        // 本来就没有这个权限时也返回成功
        assert!(
            AdjustTokenPrivileges(
                token.as_raw_handle(),
                0,
                &privileges,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            ) != 0
        );
    }
}

/// 有一个关不掉就算失败，安装程序据此中止
#[test]
fn close_fails_when_something_stays_open() {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Security::{
        Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1},
        DACL_SECURITY_INFORMATION, SetKernelObjectSecurity,
    };
    drop_debug_privilege();
    let dir = install_dir("stuck");
    let mut desktop = paused(dir.join("ioswitch-desktop.exe"));
    // 只许查询和等待，不许结束，和以管理员身份运行的一样
    let access: Vec<u16> = "D:(A;;0x101000;;;WD)\0".encode_utf16().collect();
    let mut descriptor = std::ptr::null_mut();
    // SAFETY: 文字以 0 结尾；描述符很小，随测试进程一起释放
    unsafe {
        assert!(
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                access.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                std::ptr::null_mut(),
            ) != 0
        );
        assert!(
            SetKernelObjectSecurity(
                desktop.as_raw_handle(),
                DACL_SECURITY_INFORMATION,
                descriptor
            ) != 0
        );
    }
    assert_eq!(list_open(&dir, false).0, Some(4));
    assert_eq!(close_all(&dir, false), Some(3));
    assert!(desktop.try_wait().unwrap().is_none());
    desktop.kill().unwrap();
    desktop.wait().unwrap();
    assert_eq!(close_all(&dir, false), Some(0));
    let _ = std::fs::remove_dir_all(dir);
}

/// 安装程序自己带着标记时不关，不然会连自己一起结束
#[test]
fn close_refuses_an_installer_opened_from_a_terminal() {
    let dir = install_dir("inside");
    let file = dir.join("close.ini");
    let asked = stray(
        Path::new(cli()),
        &[
            "__close",
            "list",
            dir.to_str().unwrap(),
            file.to_str().unwrap(),
            "install",
        ],
    );
    assert_eq!(asked.wait(Some(Duration::from_secs(20))).unwrap(), Some(1));
    let shown = read_ini(&file);
    assert!(shown.contains("title=更新 IOSwitch\r\n"), "{shown}");
    assert!(shown.contains("failed=安装程序是从 IOSwitch 的终端或网页版里打开的"));
    let _ = std::fs::remove_dir_all(dir);
}

/// 按卸载的顺序走一遍：开着时不删规则；全部关掉、一个带标记的都不剩，才删得掉。
/// 会关掉这台电脑上全部带标记的程序
#[test]
#[ignore = "会关掉全部终端和网页版、删掉断网保护，要管理员，只在用完就销毁的机器上跑"]
fn fence_is_only_removed_after_everything_is_closed() {
    use ioswitch_terminal::{fence, process};
    let _alone = FENCE.lock().unwrap_or_else(|error| error.into_inner());
    let marked = || {
        process::snapshot()
            .unwrap()
            .into_iter()
            .filter(|entry| {
                process::Process::open_query(entry.pid)
                    .and_then(|process| fence::marked(&process))
                    .unwrap_or(false)
            })
            .map(|entry| entry.name)
            .collect::<Vec<_>>()
    };
    let cleanup = || quiet(cli()).arg("__cleanup").status().unwrap().success();
    fence::install().unwrap();
    let dir = install_dir("uninstall");
    let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
    let left = stray(&system.join("ping.exe"), &["-n", "60", "127.0.0.1"]);
    let edge = PathBuf::from(std::env::var_os("ProgramFiles(x86)").unwrap())
        .join(r"Microsoft\Edge\Application\msedge.exe");
    let data = format!("--user-data-dir={}", dir.join("edge").display());
    let web = stray(&edge, &["--headless=new", &data, "about:blank"]);
    while_connected(&dir, || {
        let (code, shown) = list_open(&dir, true);
        assert_eq!(code, Some(3), "{shown}");
        assert!(shown.contains("body=会关闭全部终端和网页版"), "{shown}");
        assert!(!cleanup(), "还开着就删了规则");
        assert!(fence::installed().unwrap());
        assert_eq!(close_all(&dir, true), Some(0));
        assert_eq!(marked(), Vec::<String>::new());
        assert!(!left.alive() && !web.alive());
        assert!(cleanup());
        assert!(!fence::present());
    });
    fence::install().unwrap();
    let _ = std::fs::remove_dir_all(dir);
}

/// 让 `program` 连这些地址，TCP 和 UDP 都试，返回 TCP 报的错误：0 是连上了，-1 是没有回应。
/// `program` 是 PowerShell 的副本，名字随便取。`parent` 是由哪个副本启动它
fn tries(program: &Path, parent: Option<&Path>, at: &[std::net::SocketAddr]) -> Vec<i32> {
    let list: Vec<_> = at
        .iter()
        .map(|at| format!("@('{}', {})", at.ip(), at.port()))
        .collect();
    let script = format!(
        "foreach ($at in @({})) {{ $ip = [Net.IPAddress]$at[0]; \
         $udp = New-Object Net.Sockets.Socket $ip.AddressFamily, Dgram, Udp; \
         $udp.Connect($ip, $at[1]); try {{ [void]$udp.Send([byte[]]1) }} catch {{ }}; \
         $tcp = New-Object Net.Sockets.Socket $ip.AddressFamily, Stream, Tcp; \
         try {{ $wait = $tcp.BeginConnect($ip, $at[1], $null, $null); \
         if ($wait.AsyncWaitHandle.WaitOne(800)) {{ $tcp.EndConnect($wait); 0 }} else {{ -1 }} }} \
         catch {{ $_.Exception.GetBaseException().NativeErrorCode }} }}",
        list.join(", ")
    );
    let mut command = quiet(parent.unwrap_or(program));
    command.args(["-NoProfile", "-Command"]);
    match parent {
        Some(_) => command
            .arg("& $env:INNER -NoProfile -Command $env:SCRIPT")
            .env("INNER", program)
            .env("SCRIPT", &script),
        None => command.arg(&script),
    };
    let output = command.output().unwrap();
    let shown = text(&output.stdout);
    let found: Vec<_> = shown.lines().map(|line| line.parse().unwrap()).collect();
    assert_eq!(found.len(), at.len(), "{shown}{}", text(&output.stderr));
    found
}

/// Windows 记下的、发往这个端口时被拦的 UDP 有几个。被拦时发送的程序不报错，只能看这里
fn udp_dropped(dir: &Path, port: u16) -> usize {
    let file = dir.join(format!("{port}.xml"));
    let done = quiet("netsh")
        .args(["wfp", "show", "netevents", "protocol=17"])
        .arg(format!("remoteport={port}"))
        .arg(format!("file={}", file.display()))
        .output()
        .unwrap();
    let events = std::fs::read(&file).unwrap_or_else(|_| panic!("{}", text(&done.stdout)));
    text(&events).matches("CLASSIFY_DROP</type>").count()
}

/// 没有标记的普通程序也连不上 Claude 的官方地址，TCP、UDP 和 IPv6 都一样，别的地址照常。
/// 外部启动的 Claude 程序连本机代理端口在内的所有连接都拦，受管启动的放行本机、拦截外网，
/// Cowork 后台服务放行本机、拦截外网，它启动的程序照常；日常浏览器策略同步启停。关掉后更新 IOSwitch 不会又打开。只建立连接，不发送内容
#[test]
#[ignore = "会真的去连 Claude、改这台电脑的断网保护和路由，要管理员，只在用完就销毁的机器上跑"]
fn fence_stops_every_program_from_reaching_claude_directly() {
    use ioswitch_terminal::{claude_policy, fence};
    use std::net::{IpAddr, SocketAddr, TcpStream, UdpSocket};
    const REFUSED: Option<i32> = Some(10013);
    let _alone = FENCE.lock().unwrap_or_else(|error| error.into_inner());
    let run = |args: &[&str]| {
        let mut command = quiet(cli());
        assert!(
            command
                .arg("__fence")
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    };
    let at = |ip: &str| SocketAddr::new(ip.parse::<IpAddr>().unwrap(), 443);
    let tcp = |ip: &str| {
        TcpStream::connect_timeout(&at(ip), Duration::from_millis(800))
            .err()
            .and_then(|error| error.raw_os_error())
    };
    // UDP 被拦时 Windows 不一定报错，要看对方收没收到
    let udp = |ip: &str| {
        let Ok(other) = UdpSocket::bind(SocketAddr::new(ip.parse().unwrap(), 0)) else {
            return false;
        };
        other
            .set_read_timeout(Some(Duration::from_millis(500)))
            .unwrap();
        let own = if ip.contains(':') {
            "[::]:0"
        } else {
            "0.0.0.0:0"
        };
        let socket = UdpSocket::bind(own).unwrap();
        let _ = socket.send_to(b"x", other.local_addr().unwrap());
        other.recv(&mut [0; 8]).is_ok()
    };
    // 收 UDP 的地址，临时配在这台机器上，不会发给 Claude。最后两个在 Claude 的地址段外面
    let here = [
        "160.79.104.10",
        "153.61.224.1",
        "2607:6bc0::10",
        "160.79.106.1",
        "2607:6bc0:1::1",
    ];
    let (claude, others) = here.split_at(3);
    // 连 TCP 的地址，都不在这台机器上
    let inside = [
        "160.79.104.0",
        "160.79.105.255",
        "153.61.224.2",
        "153.61.227.255",
        "2607:6bc0:0:ffff::1",
    ];
    let outside = [
        "192.0.2.1",
        "160.79.106.2",
        "153.61.228.1",
        "2607:6bc0:1::2",
    ];

    // 名字和位置照着真的来：官方命令装的、npm 装的、两种桌面应用、Cowork
    let dir = temp_dir("claude");
    let copy = |name: &str| {
        let path = dir.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::copy(windows_powershell(), &path).unwrap();
        path
    };
    let programs = [
        r".local\bin\claude.exe",
        r"node_modules\@anthropic-ai\claude-code\bin\claude.exe",
        r"AnthropicClaude\Update.exe",
        r"Claude_1.2.3.0_x64__pzs8sxrjxfjjc\app\Claude.exe",
        r"Claude_1.2.3.0_x64__pzs8sxrjxfjjc\app\resources\cowork-svc.exe",
    ]
    .map(copy);
    let git = copy("git.exe");
    let alike = copy("notclaude.exe");
    // 每次用不同的端口，拦截记录才分得开
    let away = |port| outside.map(|ip| SocketAddr::new(ip.parse().unwrap(), port));
    let free = |program: &Path, parent: Option<&Path>, port| {
        let found = tries(program, parent, &away(port));
        !found.contains(&10013) && udp_dropped(&dir, port) == 0
    };
    let local = ["127.0.0.1:0", "[::1]:0"].map(|at| std::net::TcpListener::bind(at).unwrap());
    let local = local.each_ref().map(|it| it.local_addr().unwrap());

    fence::remove().unwrap();
    // GitHub 的机器没有 IPv6，直接连报的是没有路由，看不出规则管不管用。加一条走不通的路由。
    // 机器可能有几块网卡，有的没有绑定 TCP/IP，加不了地址，所以取默认路由用的那块
    let script = format!(
        "$way = Get-NetRoute -DestinationPrefix 0.0.0.0/0 | \
         Sort-Object {{ $_.RouteMetric + $_.InterfaceMetric }} | Select-Object -First 1; \
         $card = Get-NetAdapter -InterfaceIndex $way.InterfaceIndex; \
         Enable-NetAdapterBinding -Name $card.Name -ComponentID ms_tcpip6; \
         $at = @{{ InterfaceIndex = $card.ifIndex; PolicyStore = 'ActiveStore' }}; \
         New-NetIPAddress @at -IPAddress 2001:db8::2 -PrefixLength 64; \
         New-NetRoute @at -DestinationPrefix 2607:6bc0::/47 -NextHop fe80::1; \
         foreach ($ip in '{}') {{ New-NetIPAddress -InterfaceIndex 1 -PolicyStore ActiveStore \
         -IPAddress $ip -PrefixLength $(if ($ip -match ':') {{ 128 }} else {{ 32 }}) }}",
        here.join("','")
    );
    let made = quiet("powershell")
        .args(["-NoProfile", "-Command", &script])
        .output()
        .unwrap();
    // 装之前都通，后面连不上才算是拦下的。新地址要过一两秒才能用
    let ready = || {
        inside
            .iter()
            .all(|ip| ![REFUSED, Some(10051)].contains(&tcp(ip)))
            && here.iter().all(|ip| udp(ip))
    };
    let end = Instant::now() + Duration::from_secs(30);
    while !ready() {
        let shown = [text(&made.stdout), text(&made.stderr)].concat();
        assert!(Instant::now() < end, "地址和路由没有加上：{shown}");
        thread::sleep(Duration::from_millis(500));
    }
    run(&["install"]);
    assert_eq!(fence::claude_blocked(), None, "没说要拦也拦了");
    assert!(free(&programs[0], None, 40001), "没装就连不上");

    run(&["install", "claude"]);
    assert_eq!(fence::claude_blocked(), Some(true));
    assert!(claude_policy::ready().unwrap());
    assert!(fence::installed().unwrap());
    for ip in inside {
        assert_eq!(tcp(ip), REFUSED, "{ip}");
    }
    for ip in claude {
        assert!(!udp(ip), "UDP 没有拦住 {ip}");
    }
    for ip in outside {
        assert_ne!(tcp(ip), REFUSED, "误伤了 {ip}");
    }
    for ip in others {
        assert!(udp(ip), "UDP 误伤了 {ip}");
    }
    let local_pairs = [
        ("127.0.0.1", local[0].port()),
        ("::1", local[1].port()),
        ("192.0.2.1", 443),
    ];
    for (program, port) in programs.iter().zip(40002..) {
        let shown = program.display();
        let is_cowork = program
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("cowork-svc.exe"));
        assert_eq!(tries(program, None, &away(port)), [10013; 4], "{shown}");
        let end = Instant::now() + Duration::from_secs(5);
        while udp_dropped(&dir, port) < outside.len() {
            assert!(Instant::now() < end, "{shown} 的 UDP 没有拦住");
            thread::sleep(Duration::from_millis(200));
        }
        if is_cowork {
            assert_eq!(tries(program, None, &local), [0; 2], "{shown} 连不上本机");
        } else {
            assert_eq!(
                tries(program, None, &local),
                [10013; 2],
                "外部 {shown} 仍能连本机代理端口"
            );
            // 从 IOSwitch 启动（带标记）的可以连本机代理，但连不上外网
            assert_eq!(
                tries_marked(program, &dir, &local_pairs),
                [0, 0, 10013],
                "受管 {shown} 本机放行或外网拦截不对"
            );
        }
    }
    assert!(free(&alike, None, 40010), "误伤了名字像的");
    let parent = Some(&*programs[0]);
    assert!(free(&git, parent, 40011), "误伤了 Claude 启动的程序");

    run(&["claude", "off"]);
    run(&["install", "claude"]);
    assert_eq!(fence::claude_blocked(), Some(false), "用户关掉了又被打开");
    assert!(!claude_policy::present(), "关掉后浏览器策略未清理");
    assert_ne!(tcp("160.79.104.0"), REFUSED);
    assert!(udp("160.79.104.10"));
    assert!(free(&programs[0], None, 40012), "关掉后还拦着");
    assert_eq!(tries(&programs[0], None, &local), [0; 2], "关掉后还拦本机");
    assert!(fence::installed().unwrap(), "断网保护也被关掉了");

    run(&["claude", "on"]);
    assert!(claude_policy::ready().unwrap());
    assert_eq!(tcp("160.79.104.0"), REFUSED);
    assert!(!udp("160.79.104.10"));
    fence::remove().unwrap();
    assert!(!fence::present() && !claude_policy::present() && fence::claude_blocked().is_none());
    fence::install().unwrap();
    let _ = std::fs::remove_dir_all(dir);
}

/// 装上采集组件，由计划任务启动，报出 Windows 拦下的：程序、目标和次数都对，不归我们管的不报。
/// 没连着时拦下的，下次连上时补，不重复也不漏。卸载时一起删掉。目标都是文档专用的地址
#[test]
#[ignore = "会在 Program Files 和计划任务里装采集组件，要管理员，只在用完就销毁的机器上跑"]
fn fence_collector_reports_what_windows_blocked() {
    use ioswitch_terminal::{
        collector::{self, Blocked, Feed, Guard, History, Message},
        fence, process,
    };
    let _alone = FENCE.lock().unwrap_or_else(|error| error.into_inner());
    let run = |args: &[&str]| {
        let done = quiet(cli()).args(args).status().unwrap();
        assert!(done.success(), "{args:?}");
    };
    let user = process::user_sid().unwrap();
    let task = || {
        let name = format!("IOSwitch Collector {user}");
        let args = ["/query", "/tn", &name];
        quiet("schtasks").args(args).output().unwrap().status
    };
    let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
    let curl = |port: u16| {
        let url = format!("http://192.0.2.9:{port}/");
        let args = ["--noproxy", "*", "--max-time", "5", &url];
        let done = stray(&system.join("curl.exe"), &args);
        assert_eq!(done.wait(Some(Duration::from_secs(20))).unwrap(), Some(7));
    };
    let start = |since| {
        let feed = Feed::open(since).unwrap();
        match feed.next().unwrap() {
            Message::Ready { until, history } => (feed, until, history),
            other => panic!("{other:?}"),
        }
    };
    // 一直收到出现这个端口为止
    let until_port = |feed: &Feed, port: u16| {
        let end = Instant::now() + Duration::from_secs(20);
        let mut all: Vec<Blocked> = vec![];
        while all.iter().all(|it| it.port != Some(port)) {
            assert!(Instant::now() < end, "没有报端口 {port}：{all:?}");
            match feed.next().unwrap() {
                Message::Blocked(found) => all.extend(found),
                Message::Alive => {}
                other => panic!("{other:?}"),
            }
        }
        all
    };
    let count = |all: &[Blocked], port: u16| {
        let same = all.iter().filter(|it| it.port == Some(port));
        same.map(|it| it.count).sum::<u64>()
    };

    fence::remove().unwrap();
    collector::remove(&user).unwrap();
    run(&["__fence", "install"]);
    assert!(!collector::installed(), "没说要装也装了");
    run(&["__fence", "install", "collector"]);
    assert!(fence::installed().unwrap() && collector::installed());
    assert!(task().success());
    // 从 PowerShell 7 里启动时加载不了 Get-Acl
    let script = format!(
        r#"Get-ChildItem -Recurse "$env:ProgramFiles\IOSwitch Collector\{user}" -File | ForEach-Object {{ $_.Name; [IO.File]::GetAccessControl($_.FullName).GetSecurityDescriptorSddlForm('Owner, Group, Access') }}"#
    );
    let shown = quiet(windows_powershell())
        .args(["-NoProfile", "-Command", &script])
        .output()
        .unwrap();
    let shown = text(&shown.stdout);
    let (name, access) = shown.trim().split_once("\r\n").expect(&shown);
    let (owner, aces) = access.split_once('(').expect(&shown);
    let mut aces: Vec<_> = aces.split('(').collect();
    aces.sort_unstable();
    assert_eq!(name, "ioswitch-collector.exe", "{shown}");
    // 属主随时能改权限，所以也要是管理员。P 是不继承上一级的
    assert!(owner.starts_with("O:BAG:BAD:P"), "{shown}");
    assert_eq!(
        aces,
        ["A;;0x1200a9;;;AU)", "A;;FA;;;BA)", "A;;FA;;;SY)"],
        "只有管理员能改"
    );

    let (feed, _, history) = start(None);
    assert_eq!(history, History::None);
    // 自检和没有标记的程序都不算
    stray(Path::new(cli()), &["__fence", "probe"])
        .wait(Some(Duration::from_secs(20)))
        .unwrap();
    let _ = quiet(system.join("curl.exe"))
        .args([
            "--noproxy",
            "*",
            "--max-time",
            "1",
            "http://192.0.2.9:8080/",
        ])
        .output()
        .unwrap();
    (0..3).for_each(|_| curl(8081));
    let args = ["-timeout=1", "example.com", "192.0.2.53"];
    stray(&system.join("nslookup.exe"), &args)
        .wait(Some(Duration::from_secs(30)))
        .unwrap();
    curl(8082);
    let all = until_port(&feed, 8082);
    assert_eq!((count(&all, 8080), count(&all, 8081)), (0, 3), "{all:?}");
    let tested = ["192.0.2.1", "2001:db8::1"];
    let own = |it: &Blocked| tested.contains(&&*it.address.to_string());
    assert!(!all.iter().any(own), "自检也报了：{all:?}");
    let own = all.iter().find(|it| it.port == Some(8081)).unwrap();
    assert_eq!(own.program.as_deref(), Some("curl.exe"));
    assert_eq!(own.address.to_string(), "192.0.2.9");
    assert_eq!((own.guard, own.protocol), (Guard::Direct, Some(6)));
    let apart = std::time::SystemTime::now()
        .duration_since(collector::time(own.at))
        .unwrap();
    assert!(apart < Duration::from_secs(60), "{apart:?}");
    let dns = all.iter().find(|it| it.port == Some(53)).unwrap();
    assert_eq!(dns.program.as_deref(), Some("nslookup.exe"));
    assert_eq!(dns.protocol, Some(17));

    // 没连着的时候
    let last = all.iter().map(|it| it.at).max();
    drop(feed);
    (0..2).for_each(|_| curl(8083));
    let (feed, _, history) = start(last);
    assert!(
        [History::Complete, History::Partial].contains(&history),
        "{history:?}"
    );
    curl(8084);
    let all = until_port(&feed, 8084);
    let seen = [8081, 8082, 8083, 8084].map(|port| count(&all, port));
    assert_eq!(seen, [0, 0, 2, 1], "{all:?}");
    drop(feed);

    run(&["__cleanup"]);
    assert!(!collector::present_for(&user) && !task().success());
    assert!(!fence::present());
    collector::remove(&user).unwrap();
    fence::install().unwrap();
}

/// 从 IOSwitch 打开的程序去连这些地址，报的错误。10013 是被拦
fn tries_marked(program: &Path, dir: &Path, at: &[(&str, u16)]) -> Vec<i32> {
    let file = dir.join(format!("{}.txt", protocol::ticket()));
    let list: Vec<_> = at
        .iter()
        .map(|(ip, port)| format!("@('{ip}', {port})"))
        .collect();
    let script = format!(
        "$all = foreach ($at in @({})) {{ $ip = [Net.IPAddress]$at[0]; \
         $tcp = New-Object Net.Sockets.Socket $ip.AddressFamily, Stream, Tcp; \
         try {{ $wait = $tcp.BeginConnect($ip, $at[1], $null, $null); \
         if ($wait.AsyncWaitHandle.WaitOne(800)) {{ $tcp.EndConnect($wait); 0 }} else {{ -1 }} }} \
         catch {{ $_.Exception.GetBaseException().NativeErrorCode }} }}; \
         [IO.File]::WriteAllLines('{}', [string[]]$all)",
        list.join(", "),
        file.display()
    );
    let done = stray(program, &["-NoProfile", "-Command", &script]);
    assert_eq!(done.wait(Some(Duration::from_secs(40))).unwrap(), Some(0));
    let shown = std::fs::read_to_string(file).unwrap();
    shown.lines().map(|line| line.parse().unwrap()).collect()
}

/// 局域网默认连不上，信任了哪台才能连哪台，DNS 除外；重装断网保护时留着。
/// SSH 和桌面应用的主程序信任了也不能自己连，本机的照常
#[test]
#[ignore = "会改这台电脑的断网保护，要管理员，只在用完就销毁的机器上跑"]
fn fence_lets_only_trusted_devices_through() {
    use ioswitch_terminal::fence;
    let _alone = FENCE.lock().unwrap_or_else(|error| error.into_inner());
    let run = |args: &[&str]| {
        let done = quiet(cli()).arg("__fence").args(args).status().unwrap();
        assert!(done.success(), "{args:?}");
    };
    let dir = temp_dir("lan");
    let copy = |name: &str| {
        let path = dir.join(name);
        std::fs::copy(windows_powershell(), &path).unwrap();
        path
    };
    let local = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = local.local_addr().unwrap().port();
    let at = [
        ("192.168.77.5", 22),
        ("192.168.77.5", 53),
        ("192.168.77.6", 22),
        ("192.168.78.9", 22),
        ("127.0.0.1", port),
    ];
    let blocked = |program: &Path| {
        let found = tries_marked(program, &dir, &at);
        assert_eq!(found[4], 0, "{} 连不上本机", program.display());
        [0, 1, 2, 3].map(|at| found[at] == 10013)
    };
    let tool = copy("mysql.exe");
    let device = "192.168.77.5".parse().unwrap();
    fence::remove().unwrap();
    run(&["install"]);
    assert_eq!(blocked(&tool), [true; 4]);
    assert!(!fence::trusted(device).unwrap());

    run(&["trust", "192.168.77.5"]);
    assert!(fence::trusted(device).unwrap() && fence::installed().unwrap());
    let one = [false, true, true, true];
    assert_eq!(blocked(&tool), one);
    for name in ["ssh.exe", "ChatGPT.exe", "Antigravity.exe"] {
        assert_eq!(blocked(&copy(name)), [true; 4], "{name}");
    }
    // 规则换了新版的，等于重装一次
    fence::install().unwrap();
    assert_eq!(blocked(&tool), one);

    run(&["trust", "192.168.78.0/24"]);
    assert_eq!(blocked(&tool), [false, true, true, false]);
    run(&["distrust", "192.168.77.5"]);
    assert_eq!(blocked(&tool), [true, true, true, false]);
    fence::remove().unwrap();
    run(&["install", "192.168.77.5"]);
    assert_eq!(blocked(&tool), one);
    run(&["distrust", "192.168.77.5"]);
    let _ = std::fs::remove_dir_all(dir);
}

/// 扮演等待方：收检查程序的两次报告，按共用规则回复。返回收到的阶段和提醒
fn serve_checks(
    listener: Listener,
    ticket: String,
) -> thread::JoinHandle<Vec<(protocol::Stage, Vec<ioswitch_terminal::env::Issue>)>> {
    use ioswitch_terminal::{check, process::Process, protocol::Launch};
    thread::spawn(move || {
        let mut seen = vec![];
        while let Ok(pipe) = listener.accept(Wait::up_to(Duration::from_secs(60))) {
            let from_cli = pipe
                .client_pid()
                .and_then(Process::open_query)
                .and_then(|peer| peer.image())
                .is_ok_and(|image| ioswitch_terminal::process::same_file(&image, Path::new(cli())));
            assert!(from_cli, "报告不是 ioswitch.exe 发来的");
            let Ok(Launch::Check {
                ticket: reported,
                stage,
                env,
                ..
            }) = pipe.receive::<Launch>(Wait::up_to(Duration::from_secs(10)))
            else {
                continue;
            };
            assert_eq!(reported, ticket);
            let reply = check::review(stage, &env, PORT);
            if let protocol::LaunchReply::Continue { notes } = &reply {
                seen.push((stage, notes.clone()));
            }
            pipe.send(&reply).unwrap();
            if stage == protocol::Stage::Final {
                break;
            }
        }
        seen
    })
}

fn windows_powershell() -> PathBuf {
    PathBuf::from(std::env::var_os("SystemRoot").unwrap())
        .join(r"System32\WindowsPowerShell\v1.0\powershell.exe")
}

/// PowerShell 的启动脚本按原生顺序加载四个 Profile，只加载一次，加载在全局作用域；
/// 一个 Profile 报错不影响其他的；第一个 Profile 的第一行就拿到档案代理，加载前不改
/// $ErrorActionPreference；Profile 改的代理被提醒并修正，提示符标识包住 Profile 设的提示符。
/// 用临时目录里的四个文件代替真实路径，不改用户自己的配置
#[test]
fn powershell_profiles_load_in_native_order_before_the_prompt() {
    use ioswitch_terminal::{env as proxy_env, protocol::Stage, shell};
    for program in [windows_powershell(), pwsh()] {
        let dir = temp_dir("profiles");
        let file = |name: &str| dir.join(name);
        let quoted = |path: PathBuf| format!("'{}'", path.display());
        let names = ["all-all", "all-host", "user-all", "user-host"];
        let order = file("order.txt");
        let first = file("first.txt");
        let out = file("out.txt");
        let bodies = [
            format!(
                "$env:http_proxy | Set-Content -LiteralPath {first}\n$ErrorActionPreference | Add-Content -LiteralPath {first}\n'all-all' | Add-Content -LiteralPath {order}\n$env:http_proxy = 'http://10.0.0.1:1'\n",
                first = quoted(first.clone()),
                order = quoted(order.clone())
            ),
            format!(
                "'all-host' | Add-Content -LiteralPath {}\nthrow 'broken profile'\n",
                quoted(order.clone())
            ),
            format!(
                "'user-all' | Add-Content -LiteralPath {}\nfunction hello {{ 'hi-from-profile' }}\nSet-Alias ll hello\n",
                quoted(order.clone())
            ),
            format!(
                "'user-host' | Add-Content -LiteralPath {}\nfunction prompt {{ 'mine> ' }}\n",
                quoted(order.clone())
            ),
        ];
        let paths: Vec<String> = names
            .iter()
            .zip(&bodies)
            .map(|(name, body)| {
                let path = file(&format!("{name}.ps1"));
                std::fs::write(&path, body).unwrap();
                quoted(path)
            })
            .collect();
        let expressions: Vec<&str> = paths.iter().map(String::as_str).collect();
        let script = shell::powershell_script(PORT, &expressions);
        let ticket = protocol::ticket();
        let report = pipe::launch_name(&ticket).unwrap();
        let waiter = serve_checks(Listener::bind(&report).unwrap(), ticket.clone());
        let mut environment = proxy_env::build(std::env::vars_os(), PORT);
        shell::finish_env(
            Shell::PowerShell,
            &mut environment,
            &shell::extra(
                Shell::PowerShell,
                Path::new(cli()),
                &report,
                &ticket,
                "US01",
                Some(&dir),
                None,
            ),
        );
        let lines = [
            "hello",
            "ll",
            "(prompt)",
            "$env:http_proxy",
            "[string](Test-Path Env:IOSWITCH_TICKET)",
        ]
        .map(|line| {
            format!(
                "{line} | Out-File -Append -Encoding utf8 -LiteralPath {}\n",
                quoted(out.clone())
            )
        })
        .concat()
            + "exit 0\n";
        let mut command = quiet(&program);
        command
            .args(["-NoLogo", "-NoProfile", "-NoExit", "-EncodedCommand"])
            .arg(shell::encode_command(&script))
            .env_clear()
            .envs(environment);
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(lines.as_bytes())
            .unwrap();
        let output = wait_output(child, Duration::from_secs(60));
        let who = program.display();
        let all = format!("{}\n{}", text(&output.stdout), text(&output.stderr));
        assert_eq!(output.status.code(), Some(0), "{who}：{all}");
        let read = |path: &Path| std::fs::read_to_string(path).unwrap_or_default();
        let loaded: Vec<String> = read(&order)
            .lines()
            .map(|l| l.trim_start_matches('\u{feff}').trim().to_string())
            .collect();
        assert_eq!(loaded, names, "{who} 的加载顺序或次数不对");
        let first_seen = read(&first);
        assert!(
            first_seen.contains(&proxy_env::proxy_url(PORT)),
            "{who} 的 Profile 第一行没拿到档案代理：{first_seen}"
        );
        assert!(
            first_seen.contains("Continue"),
            "{who} 加载前改了 $ErrorActionPreference"
        );
        assert!(
            all.contains("broken profile"),
            "{who} 没有报告出错的 Profile：{all}"
        );
        let stages = waiter.join().unwrap();
        assert_eq!(stages.len(), 2, "{who} 没有两次复核");
        assert_eq!(stages[0].0, Stage::Profile);
        assert_eq!(stages[1].0, Stage::Final, "{who} 没有完成最终复核");
        assert!(stages[1].1.is_empty(), "{who} 最终复核仍有提醒");
        assert!(
            stages[0].1.iter().any(|note| note.name == "http_proxy"),
            "{who} 没有提醒 Profile 改了代理"
        );
        let shown = read(&out);
        assert_eq!(
            shown.matches("hi-from-profile").count(),
            2,
            "{who} 的函数或别名丢了：{shown}"
        );
        assert!(shown.contains("US01 mine> "), "{who} 的提示符：{shown}");
        assert!(
            shown.contains(&proxy_env::proxy_url(PORT)),
            "{who} 的代理没修正：{shown}"
        );
        assert!(
            shown.contains("False"),
            "{who} 放行后还留着内部变量：{shown}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// 正式启动用的四个 `$PROFILE` 表达式在两种 PowerShell 里都能解析成路径。只读，不建文件
#[test]
fn real_powershell_profile_paths_resolve() {
    use ioswitch_terminal::shell::POWERSHELL_PROFILES;
    for program in [windows_powershell(), pwsh()] {
        let output = quiet(&program)
            .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command"])
            .arg(POWERSHELL_PROFILES.join("; "))
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", text(&output.stderr));
        let shown = text(&output.stdout);
        let paths: Vec<&str> = shown
            .lines()
            .filter(|line| !line.trim().is_empty())
            .collect();
        assert_eq!(paths.len(), 4, "{}：{shown}", program.display());
        assert_eq!(
            paths.iter().collect::<std::collections::HashSet<_>>().len(),
            4,
            "{shown}"
        );
        for pair in paths.as_chunks::<2>().0 {
            assert!(Path::new(pair[0]).ends_with("profile.ps1"), "{shown}");
            assert!(
                Path::new(pair[1]).ends_with("Microsoft.PowerShell_profile.ps1"),
                "{shown}"
            );
            assert_eq!(Path::new(pair[0]).parent(), Path::new(pair[1]).parent());
        }
    }
}

/// Git Bash 默认的提示符用 `\n` 转义分成几行：标识加在输入命令的那一行，标题和用户名那行不动
#[test]
fn git_bash_badge_goes_on_the_input_line_of_a_multi_line_prompt() {
    let desktop = plain_desktop();
    let profile = r"PS1='\[\033]0;title\007\]\n\u@\h \w\n$ '".to_string() + "\n";
    let output = bash_with_home(&desktop, &profile, "printf '[%s]' \"$PS1\"\nexit 0\n");
    let out = text(&output.stdout);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    assert!(
        out.contains(r"[\[\033]0;title\007\]\n\u@\h \w\n(IOSwitch) $ ]"),
        "标识没有加在输入行：{out}"
    );
}
