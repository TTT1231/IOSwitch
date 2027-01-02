//! `cli/powershell`：终端里再启动的 Windows PowerShell 5.1 走档案代理。只访问本机。
#![cfg(windows)]

use std::{
    ffi::OsString,
    io::{Read, Write},
    net::TcpListener,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex},
};

use clean_env as _;
use ioswitch_terminal::{commands, env, protocol};

const NO_WINDOW: u32 = 0x0800_0000;
const PS5: &str = r"WindowsPowerShell\v1.0\powershell.exe";

struct Terminal {
    root: PathBuf,
    system: PathBuf,
    env: Vec<(OsString, OsString)>,
    /// 代理收到的请求的第一行
    asked: Arc<Mutex<Vec<String>>>,
}

impl Terminal {
    /// 和受管终端一样的环境，代理对什么都回 `ok`
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("ioswitch ps5 测试 {}", protocol::ticket()));
        let ssh = root.join(r"cli\ssh");
        let made = Command::new(env!("CARGO_BIN_EXE_ioswitch"))
            .arg("__shims")
            .arg(&ssh)
            .creation_flags(NO_WINDOW)
            .status()
            .unwrap();
        assert!(made.success());

        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port();
        let asked = Arc::new(Mutex::new(vec![]));
        let seen = asked.clone();
        std::thread::spawn(move || {
            for mut socket in server.incoming().flatten() {
                let mut head = [0; 4096];
                let size = socket.read(&mut head).unwrap_or(0);
                let head = String::from_utf8_lossy(&head[..size]).into_owned();
                let line = head.lines().next().unwrap_or_default().to_string();
                seen.lock().unwrap().push(line);
                let reply = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
                let _ = socket.write_all(reply.as_bytes());
            }
        });

        let system = Path::new(&std::env::var_os("SystemRoot").unwrap()).join("System32");
        let modules = system.join(r"WindowsPowerShell\v1.0\Modules");
        let base = std::env::vars_os()
            .filter(|(key, _)| !key.eq_ignore_ascii_case("PSModulePath"))
            .chain([("PSModulePath".into(), modules.into())]);
        let mut env = env::build(base, port);
        commands::attach(&mut env, &ssh, None, &[]);
        Self {
            root,
            system,
            env,
            asked,
        }
    }

    fn run(&self, program: &str, args: &[&str]) -> String {
        let output = Command::new(self.system.join(program))
            .args(args)
            .env_clear()
            .envs(self.env.iter().map(|(key, value)| (key, value)))
            .current_dir(&self.root)
            .creation_flags(NO_WINDOW)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{args:?}：{text}\n{error}");
        text
    }

    fn asked(&self, line: &str) -> bool {
        let asked = self.asked.lock().unwrap();
        asked.iter().any(|item| item.starts_with(line))
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// 不管怎么启动、用什么命令访问，都走代理。最严的执行策略也不拦
#[test]
fn a_nested_windows_powershell_uses_the_profile() {
    let terminal = Terminal::new();
    let strict = ["-NoProfile", "-ExecutionPolicy", "Restricted", "-Command"];
    for (host, command) in [
        ("irm.test", "irm http://irm.test/"),
        (
            "iwr.test",
            "(iwr -UseBasicParsing http://iwr.test/).RawContentLength",
        ),
        (
            "client.test",
            "(New-Object Net.WebClient).DownloadString('http://client.test/')",
        ),
    ] {
        let output = terminal.run(PS5, &[&strict[..], &[command]].concat());
        assert!(
            ["ok", "2"].contains(&output.as_str()),
            "{command}：{output}"
        );
        assert!(terminal.asked(&format!("GET http://{host}/")), "{command}");
    }

    let script = terminal.root.join("install.ps1");
    std::fs::write(&script, "param($Name)\n$Name; irm http://file.test/").unwrap();
    let file = script.to_str().unwrap();
    let bypass = ["-NoProfile", "-ExecutionPolicy", "Bypass", "-File", file];
    let output = terminal.run(PS5, &[&bypass[..], &["-Name", "a b"]].concat());
    assert_eq!(output.lines().collect::<Vec<_>>(), ["a b", "ok"]);
    assert!(terminal.asked("GET http://file.test/"));

    // 安装说明里常见的写法，从 Cmd 里启动
    std::fs::write(
        terminal.root.join("install.cmd"),
        "@powershell -NoProfile -c \"irm http://cmd.test/ | Out-String\"\r\n",
    )
    .unwrap();
    assert_eq!(terminal.run("cmd.exe", &["/d", "/c", "install.cmd"]), "ok");
    assert!(terminal.asked("GET http://cmd.test/"));
}

/// 本机地址不经过代理；脚本自己设的代理不动；代理变量写得不对时命令照常能用
#[test]
fn local_addresses_and_own_settings_are_kept() {
    let mut terminal = Terminal::new();
    let run = |terminal: &Terminal, command: &str| {
        terminal.run(PS5, &["-NoProfile", "-Command", command])
    };
    let port = "(New-Object Net.WebClient).Proxy.GetProxy";
    let local = format!("{port}('http://127.0.0.1:9/').Port");
    assert_eq!(run(&terminal, &local), "9");
    let own = "[Net.WebRequest]::DefaultWebProxy = [Net.WebProxy]::new('http://127.0.0.1:1')";
    let own = format!("{own}; {port}('http://a.test/').Port");
    assert_eq!(run(&terminal, &own), "1");

    for value in ["", "127.0.0.1", "socks5://127.0.0.1:1", "http://["] {
        for (key, old) in &mut terminal.env {
            if key.eq_ignore_ascii_case("https_proxy") {
                *old = value.into();
            }
        }
        let length = run(&terminal, "(New-Object Text.StringBuilder 'abc').Length");
        assert_eq!(length, "3", "{value}");
    }
}
