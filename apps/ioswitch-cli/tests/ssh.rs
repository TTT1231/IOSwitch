//! `cli/ssh` 里的 ssh、scp、sftp，真实的 Windows OpenSSH、Git 自带的 ssh 和 Git。
//! 测试进程扮演档案代理：记下要连哪里，再扮演 SSH 服务器发一行版本号，看对方回什么。
//! 目标都是保留地址和假域名，漏掉代理时连不上，也不会连到别人的机器。
#![cfg(windows)]

use std::{
    ffi::OsString,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

use clean_env as _;
use ioswitch_terminal::{protocol, ssh};

const NO_WINDOW: u32 = 0x0800_0000;

/// 扮演代理。`seen` 是「目标 对方发来的第一行」
struct Proxy {
    port: u16,
    seen: Arc<Mutex<Vec<String>>>,
}

fn serve(stream: TcpStream, seen: &Mutex<Vec<String>>) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request = String::new();
    reader.read_line(&mut request)?;
    let mut line = String::new();
    while reader.read_line(&mut line)? > 2 {
        line.clear();
    }
    let target = request.split_whitespace().nth(1).unwrap_or("?").to_string();
    let mut stream = stream;
    // 模拟节点不放行端口：Mihomo 先答应，连不上再断开。ssh 发来的数据没人收，连接是被重置的
    stream.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")?;
    if target.starts_with("blocked.test") {
        stream.peek(&mut [0])?;
        seen.lock().unwrap().push(target);
        return Ok(());
    }
    stream.write_all(b"SSH-2.0-fake\r\n")?;
    let mut hello = String::new();
    let _ = reader.read_line(&mut hello);
    seen.lock()
        .unwrap()
        .push(format!("{target} {}", hello.trim_end()));
    Ok(())
}

impl Proxy {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        let log = seen.clone();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let log = log.clone();
                thread::spawn(move || serve(stream, &log));
            }
        });
        Self { port, seen }
    }

    /// 经过代理的目标。ssh 退出后代理才记完，等到有 `count` 个
    fn targets(&self, count: usize) -> Vec<String> {
        let end = Instant::now() + Duration::from_secs(6);
        while self.seen.lock().unwrap().len() < count && Instant::now() < end {
            thread::sleep(Duration::from_millis(20));
        }
        let mut seen: Vec<String> = self
            .seen
            .lock()
            .unwrap()
            .iter()
            .map(|line| line.split(' ').next().unwrap().to_string())
            .collect();
        seen.sort();
        seen
    }
}

fn git_root() -> PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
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
        .find(|root| root.join(r"usr\bin\ssh.exe").is_file())
        .expect("需要 Git")
}

fn windows_ssh() -> PathBuf {
    let dir = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join(r"System32\OpenSSH");
    assert!(dir.join("ssh.exe").is_file(), "需要 Windows OpenSSH");
    dir
}

/// 一套单独的 `cli/ssh` 和主目录，路径带空格和中文
struct World {
    root: PathBuf,
    proxy: Proxy,
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl World {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("ioswitch ssh 测试 {}", protocol::ticket()));
        std::fs::create_dir_all(root.join("home")).unwrap();
        let made = Command::new(env!("CARGO_BIN_EXE_ioswitch"))
            .arg("__shims")
            .arg(root.join(r"cli\ssh"))
            .status()
            .unwrap();
        assert!(made.success());
        Self {
            root,
            proxy: Proxy::start(),
        }
    }

    fn home(&self) -> PathBuf {
        self.root.join("home")
    }

    /// 用户的 SSH 配置
    fn config(&self, text: &str) -> String {
        let path = self.home().join("ssh config");
        std::fs::write(&path, text).unwrap();
        path.to_str().unwrap().into()
    }

    /// 受管终端里的环境：先是用户的 PATH，再接上代理和 SSH
    fn command(&self, program: impl Into<PathBuf>, path: &[PathBuf]) -> Command {
        let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
        let dirs = path.iter().cloned().chain([system]);
        let base = std::env::vars_os()
            .filter(|(key, _)| {
                let key = key.to_string_lossy().to_uppercase();
                !["PATH", "HOME", "USERPROFILE", "MSYSTEM", "BASH_ENV"].contains(&key.as_str())
                    && !key.starts_with("GIT_")
            })
            .chain([
                ("PATH".into(), std::env::join_paths(dirs).unwrap()),
                ("HOME".into(), self.home().into_os_string()),
                ("USERPROFILE".into(), self.home().into_os_string()),
                ("GIT_TERMINAL_PROMPT".into(), "0".into()),
            ]);
        let mut env = ioswitch_terminal::env::build(base, self.proxy.port);
        ssh::attach(&mut env, &self.root.join(r"cli\ssh"));
        let mut command = Command::new(program.into());
        command
            .env_clear()
            .envs(env)
            .current_dir(self.home())
            .creation_flags(NO_WINDOW);
        command
    }

    fn shim(&self, name: &str, path: &Path) -> Command {
        let program = self.root.join(r"cli\ssh").join(format!("{name}.exe"));
        self.command(program, &[path.to_owned()])
    }

    fn seen(&self) -> Vec<String> {
        self.proxy.seen.lock().unwrap().clone()
    }
}

/// 不读用户的钥匙和已知主机，不提问
const QUIET: [&str; 8] = [
    "-o",
    "BatchMode=yes",
    "-o",
    "StrictHostKeyChecking=no",
    "-o",
    "UserKnownHostsFile=none",
    "-o",
    "ConnectTimeout=5",
];

fn finish(command: &mut Command) -> Output {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut out = child.stdout.take().unwrap();
    let mut err = child.stderr.take().unwrap();
    let reader = thread::spawn(move || {
        let mut text = vec![];
        let _ = err.read_to_end(&mut text);
        text
    });
    let end = Instant::now() + Duration::from_secs(40);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() > end {
            let _ = child.kill();
            panic!("没有在 40 秒内结束");
        }
        thread::sleep(Duration::from_millis(50));
    };
    let mut stdout = vec![];
    let _ = out.read_to_end(&mut stdout);
    Output {
        status,
        stdout,
        stderr: reader.join().unwrap(),
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn both() -> [PathBuf; 2] {
    [windows_ssh(), git_root().join(r"usr\bin")]
}

/// 两种 ssh 都经代理连到目标，双向都通，退出码是 ssh 自己的
#[test]
fn ssh_scp_and_sftp_use_the_profile() {
    for path in both() {
        let world = World::new();
        for (name, args) in [
            ("ssh", vec!["-T", "git@ssh.test"]),
            ("scp", vec!["git@scp.test:/tmp/x", "."]),
            ("sftp", vec!["git@sftp.test"]),
        ] {
            let output = finish(world.shim(name, &path).args(QUIET).args(args));
            assert_eq!(output.status.code(), Some(255), "{path:?} {name}");
        }
        assert_eq!(
            world.proxy.targets(3),
            ["scp.test:22", "sftp.test:22", "ssh.test:22"],
            "{path:?}"
        );
        let seen = world.seen();
        assert!(
            seen.iter().all(|line| line.contains(" SSH-2.0-OpenSSH")),
            "{path:?} 对方没有收到：{seen:?}"
        );
    }
}

/// 用户配置里的别名、端口和跳板机照常生效，写了别的代理的改走档案
#[test]
fn user_config_still_applies() {
    for path in both() {
        let world = World::new();
        let config = world.config(
            "Host work\n  HostName real.test\n  Port 2222\n\
             Host inside\n  HostName 10.9.8.7\n  ProxyJump me@bastion.test:2200\n\
             Host github.com\n  ProxyCommand connect -H 127.0.0.1:1 %h %p\n",
        );
        for host in ["work", "inside", "github.com"] {
            finish(
                world
                    .shim("ssh", &path)
                    .args(QUIET)
                    .args(["-F", &config, host]),
            );
        }
        finish(
            world
                .shim("ssh", &path)
                .args(QUIET)
                .args(["-J", "hop.test", "x@10.9.8.7"]),
        );
        assert_eq!(
            world.proxy.targets(4),
            [
                "bastion.test:2200",
                "github.com:22",
                "hop.test:22",
                "real.test:2222"
            ],
            "{path:?}"
        );
    }
}

/// 本机不经过档案；去掉代理变量后和普通 ssh 一样
#[test]
fn local_hosts_are_not_sent_to_the_profile() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port().to_string();
    let hits: Arc<Mutex<usize>> = Arc::default();
    let count = hits.clone();
    thread::spawn(move || {
        for _ in listener.incoming().flatten() {
            *count.lock().unwrap() += 1;
        }
    });
    let world = World::new();
    let paths = both();
    for path in &paths {
        finish(
            world
                .shim("ssh", path)
                .args(QUIET)
                .args(["-p", &port, "127.0.0.1"]),
        );
        finish(
            world
                .shim("ssh", path)
                .env_remove("http_proxy")
                .args(QUIET)
                .args(["-p", &port, "127.0.0.1"]),
        );
    }
    assert_eq!(*hits.lock().unwrap(), 4);
    assert!(world.seen().is_empty(), "{:?}", world.seen());
}

/// 局域网的也经过入口，由内核看信不信任。没连上时说要先信任
#[test]
fn lan_hosts_go_through_the_listener() {
    for path in both() {
        let world = World::new();
        finish(world.shim("ssh", &path).args(QUIET).arg("192.168.1.9"));
        assert_eq!(world.proxy.targets(1), ["192.168.1.9:22"], "{path:?}");
    }
}

/// 桌面应用自带的 SSH 功能用不了，看配置可以；它里面的 Shell 敲的照常
#[test]
fn ssh_started_by_a_desktop_app_is_refused() {
    let world = World::new();
    let app = world.root.join("ChatGPT.exe");
    let cmd = std::env::var_os("ComSpec").unwrap();
    std::fs::copy(cmd, &app).unwrap();
    let run = |line: &str| {
        let shim = world.shim("ssh", &windows_ssh());
        let mut command = Command::new(&app);
        for (name, value) in shim.get_envs() {
            match value {
                Some(value) => command.env(name, value),
                None => command.env_remove(name),
            };
        }
        let line = line.replace("ssh", &format!("\"{}\"", shim.get_program().display()));
        command
            .raw_arg(format!("/d /q /s /c \"{line}\""))
            .creation_flags(NO_WINDOW);
        finish(&mut command)
    };
    let quiet = QUIET.join(" ");
    let output = run(&format!("ssh {quiet} mac.test codex app-server"));
    let shown = text(&output.stderr);
    assert_eq!(output.status.code(), Some(255), "{shown}");
    assert!(shown.contains("已拦下应用自带的 SSH"), "{shown}");
    assert!(world.seen().is_empty());
    let output = run("ssh -F none -G mac.test");
    assert!(text(&output.stdout).contains("hostname mac.test"));
    run(&format!("cmd /d /c ssh {quiet} mac.test"));
    assert_eq!(world.proxy.targets(1), ["mac.test:22"]);
}

/// Claude 桌面应用自带的进程内 SSH（ssh2）连接本机端口映射前会先跑 `ssh -G`：
/// 返回带拒绝 ProxyCommand 的合成配置，执行它不会触达本机监听端口；
/// 能力探测、版本查询、本机 AI 跑 SSH 和普通 localhost 服务都不受影响
#[test]
fn claude_in_process_ssh_config_eval_is_blocked_without_breaking_local_ai() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let hits: Arc<Mutex<usize>> = Arc::default();
    let count = hits.clone();
    thread::spawn(move || {
        for _ in listener.incoming().flatten() {
            *count.lock().unwrap() += 1;
        }
    });

    let world = World::new();
    let cmd = std::env::var_os("ComSpec").unwrap();
    let app = world.root.join(r"AnthropicClaude\app-1.0.0\claude.exe");
    let helper = world.root.join("claude-ssh-broker.exe");
    let code = world.root.join(r"code\claude.exe");
    for file in [&app, &helper, &code] {
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::copy(&cmd, file).unwrap();
    }
    let config = world.config(&format!(
        "Host vm-local\n  HostName 127.0.0.1\n  Port {port}\n"
    ));

    let shim_exe = world.root.join(r"cli\ssh\ssh.exe");
    let run_as = |program: &Path, script_body: &str, extra: &[(&str, &str)]| {
        let shim = world.shim("ssh", &windows_ssh());
        let script = world.root.join("run.cmd");
        std::fs::write(&script, script_body).unwrap();
        let mut command = Command::new(program);
        for (name, value) in shim.get_envs() {
            match value {
                Some(value) => command.env(name, value),
                None => command.env_remove(name),
            };
        }
        // 通过环境变量传含空格和中文的路径，避免 cmd.exe 按 OEM 代码页读 UTF-8 脚本时乱码
        command
            .env("T_SSH", &shim_exe)
            .env("T_CONFIG", &config)
            .env("T_HELPER", &helper)
            .env("T_CODE", &code);
        for (key, value) in extra {
            command.env(key, value);
        }
        // 带上 --type=test：本机若开着 IOSwitch 的 Claude 外部拦截，不会误杀测试用的假进程
        command
            .args(["/d", "/q", "/c"])
            .arg(&script)
            .arg("--type=test")
            .creation_flags(NO_WINDOW);
        finish(&mut command)
    };

    // 1. Claude 桌面应用直接查 127.0.0.1、localhost 和别名配置：返回拒绝 ProxyCommand，不暴露真实主机
    for line in [
        format!("@\"%T_SSH%\" -G -p {port} -- 127.0.0.1\r\n"),
        format!("@\"%T_SSH%\" -vvv -N -G -p {port} -- localhost\r\n"),
        "@\"%T_SSH%\" -F \"%T_CONFIG%\" -G -- vm-local\r\n".into(),
    ] {
        let output = run_as(&app, &line, &[]);
        assert!(output.status.success(), "{line}: {}", text(&output.stderr));
        assert_eq!(text(&output.stdout), ssh::BLOCKED_CONFIG, "{line}");
    }

    // 2. 经 claude-ssh-* 辅助程序查配置也一样
    let helper_script = world.root.join("helper.cmd");
    std::fs::write(&helper_script, "@\"%T_SSH%\" -G -- 127.0.0.1\r\n").unwrap();
    let helper_script_str = helper_script.to_string_lossy().into_owned();
    let via_helper = run_as(
        &app,
        "@\"%T_HELPER%\" /d /q /c \"%T_NEXT%\"\r\n",
        &[("T_NEXT", &helper_script_str)],
    );
    assert!(via_helper.status.success(), "{}", text(&via_helper.stderr));
    assert_eq!(text(&via_helper.stdout), ssh::BLOCKED_CONFIG);

    // 3. 像 Claude 的 Ta() 那样用 sh -c 执行返回的 ProxyCommand：立即以 255 退出，零连接到达本机端口
    let proxy_cmd = ssh::BLOCKED_CONFIG
        .lines()
        .find_map(|line| line.strip_prefix("proxycommand "))
        .unwrap();
    let sh = git_root().join(r"usr\bin\sh.exe");
    let ran = finish(
        Command::new(&sh)
            .args(["-c", proxy_cmd])
            .creation_flags(NO_WINDOW),
    );
    assert_eq!(ran.status.code(), Some(255));
    assert!(
        text(&ran.stderr).contains("已拦下应用自带的 SSH"),
        "{}",
        text(&ran.stderr)
    );
    assert_eq!(*hits.lock().unwrap(), 0, "被拦下前收到了本机连接");

    // 4. 客户端能力探测和版本查询照常放行
    let probe = run_as(
        &app,
        "@\"%T_SSH%\" -F NUL -o RemoteCommand=none -G -- localhost\r\n",
        &[],
    );
    assert!(probe.status.success(), "{}", text(&probe.stderr));
    assert!(text(&probe.stdout).contains("hostname localhost"));
    let version = run_as(&app, "@\"%T_SSH%\" -V\r\n", &[]);
    assert!(version.status.success(), "{}", text(&version.stderr));
    assert!(text(&version.stderr).contains("OpenSSH"));

    // 5. 本机 AI（Claude Code CLI -> cmd -> ssh）查配置和连本机端口映射都不受影响
    let quiet = QUIET.join(" ");
    let ai_shell_eval = world.root.join("ai-eval.cmd");
    std::fs::write(
        &ai_shell_eval,
        "@\"%T_SSH%\" -F \"%T_CONFIG%\" -G -- vm-local\r\n",
    )
    .unwrap();
    let ai_code_eval = world.root.join("code-eval.cmd");
    std::fs::write(&ai_code_eval, "@cmd /d /q /c \"%T_SHELL%\"\r\n").unwrap();
    let ai_eval = run_as(
        &app,
        "@\"%T_CODE%\" /d /q /c \"%T_NEXT%\"\r\n",
        &[
            ("T_NEXT", &ai_code_eval.to_string_lossy()),
            ("T_SHELL", &ai_shell_eval.to_string_lossy()),
        ],
    );
    assert!(ai_eval.status.success(), "{}", text(&ai_eval.stderr));
    let ai_out = text(&ai_eval.stdout);
    assert!(ai_out.contains("hostname 127.0.0.1"), "{ai_out}");
    assert!(!ai_out.contains("已拦下应用自带的 SSH"), "{ai_out}");

    let ai_shell_conn = world.root.join("ai-conn.cmd");
    std::fs::write(
        &ai_shell_conn,
        format!("@\"%T_SSH%\" {quiet} -p {port} 127.0.0.1\r\n"),
    )
    .unwrap();
    let ai_code_conn = world.root.join("code-conn.cmd");
    std::fs::write(&ai_code_conn, "@cmd /d /q /c \"%T_SHELL%\"\r\n").unwrap();
    let _ = run_as(
        &app,
        "@\"%T_CODE%\" /d /q /c \"%T_NEXT%\"\r\n",
        &[
            ("T_NEXT", &ai_code_conn.to_string_lossy()),
            ("T_SHELL", &ai_shell_conn.to_string_lossy()),
        ],
    );
    assert_eq!(*hits.lock().unwrap(), 1, "本机 AI 执行 SSH 被误拦了");

    // 6. 普通 localhost 服务直连不受影响
    assert!(TcpStream::connect(("127.0.0.1", port)).is_ok());
    let end = Instant::now() + Duration::from_secs(2);
    while *hits.lock().unwrap() < 2 && Instant::now() < end {
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(*hits.lock().unwrap(), 2, "普通 localhost 服务受影响了");
}

/// 连不上时说清楚原因，不改成直连
#[test]
fn failures_are_explained() {
    for path in both() {
        let world = World::new();
        let output = finish(world.shim("ssh", &path).args(QUIET).arg("blocked.test"));
        assert_eq!(output.status.code(), Some(255));
        let shown = text(&output.stderr);
        assert!(
            shown.contains("经档案线路连不上 blocked.test:22，节点可能不放行这个端口"),
            "{path:?} {shown}"
        );
        let output = finish(
            world
                .shim("ssh", &path)
                .env("http_proxy", "http://127.0.0.1:1")
                .args(QUIET)
                .arg("a.test"),
        );
        let shown = text(&output.stderr);
        assert!(shown.contains("连不上档案代理"), "{path:?} {shown}");
        assert_eq!(world.proxy.targets(1), ["blocked.test:22"]);
    }
}

/// `git@` 地址走档案，用户给 Git 指定的 ssh 和钥匙照常生效。
/// 从 Cmd 目录里的 git.exe 启动，它会把自带的 ssh 排到 PATH 最前
#[test]
fn git_uses_the_profile_and_the_users_ssh() {
    let world = World::new();
    let git = git_root().join("cmd");
    let run = |host: &str, settings: &str| {
        std::fs::write(world.home().join(".gitconfig"), settings).unwrap();
        let output = finish(
            world
                .command(git.join("git.exe"), std::slice::from_ref(&git))
                .args(["ls-remote", &format!("git@{host}:a/b.git")]),
        );
        assert!(!output.status.success());
        text(&output.stderr)
    };
    let quiet = "-o BatchMode=yes -o StrictHostKeyChecking=no -o UserKnownHostsFile=none";
    run("plain.test", "");
    let key = run(
        "key.test",
        &format!("[core]\n\tsshCommand = ssh -i ~/没有的钥匙 {quiet}\n"),
    );
    assert!(key.contains("没有的钥匙"), "没有用上指定的钥匙：{key}");
    let windows = windows_ssh().join("ssh.exe");
    run(
        "windows.test",
        &format!(
            "[core]\n\tsshCommand = '{}' {quiet}\n",
            windows.to_string_lossy().replace('\\', "/")
        ),
    );
    let refused = run("plink.test", "[core]\n\tsshCommand = plink -batch\n");
    assert!(
        refused.contains("Git 指定的 SSH 命令不能走档案代理"),
        "{refused}"
    );
    assert_eq!(
        world.proxy.targets(3),
        ["key.test:22", "plain.test:22", "windows.test:22"]
    );
    assert!(
        world
            .seen()
            .iter()
            .any(|line| line.starts_with("windows.test") && line.contains("OpenSSH_for_Windows"))
    );
}

/// Agent 常用 `bash -c` 执行命令，Git Bash 会把自带的 ssh 排到最前
#[test]
fn bash_commands_use_the_profile() {
    let world = World::new();
    let root = git_root();
    let mine = world.home().join("mine.sh");
    std::fs::write(&mine, "MINE=yes\n").unwrap();
    let quiet = QUIET.join(" ");
    for (index, (bash, login)) in [
        (r"bin\bash.exe", "-c"),
        (r"bin\bash.exe", "-lc"),
        (r"usr\bin\bash.exe", "-c"),
        (r"usr\bin\bash.exe", "-lc"),
    ]
    .into_iter()
    .enumerate()
    {
        let mut command = world.command(root.join(bash), &[root.join("cmd"), windows_ssh()]);
        command.env("IOSWITCH_BASH_ENV", OsString::from(&mine));
        // 远端命令里的路径不能被改写成 Windows 路径
        let script = format!("echo \"[$MINE]\"; ssh {quiet} bash{index}.test /usr/bin/true");
        let output = finish(command.args([login, &script]));
        assert!(text(&output.stdout).contains("[yes]"), "{bash} {login}");
        assert_eq!(output.status.code(), Some(255), "{bash} {login}");
    }
    assert_eq!(
        world.proxy.targets(4),
        [
            "bash0.test:22",
            "bash1.test:22",
            "bash2.test:22",
            "bash3.test:22"
        ]
    );

    let mut command = world.command(
        world.root.join(r"cli\ssh\ssh.exe"),
        &[root.join(r"usr\bin")],
    );
    let output = finish(command.args(["__plan", "a.test", "/usr/bin/it's here"]));
    let shown = text(&output.stdout);
    assert!(
        shown
            .trim_end()
            .ends_with(r"'a.test' '/usr/bin/it'\''s here'"),
        "{shown}"
    );
}
