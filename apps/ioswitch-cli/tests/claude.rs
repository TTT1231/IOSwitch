//! `cli/claude`：真实的 ioswitch.exe 副本启动一个假的 claude，看它收到什么参数。
//! 主目录换成空的，不读用户自己的 Claude Code 设置和登录。账号由扮演的桌面端给
#![cfg(windows)]

use std::{
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use clean_env as _;
use desktop::Desktop;
use ioswitch_terminal::{
    account::Account,
    protocol::{self, Reply, Request},
};

#[path = "support/desktop.rs"]
mod desktop;

const NO_WINDOW: u32 = 0x0800_0000;
const PROXY: &str = "http://127.0.0.1:7890";

struct World(PathBuf, Desktop);

impl Drop for World {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl World {
    /// 路径带空格和中文。假的 claude 和 npm 装的一样是 cmd 脚本，把参数写成 JSON
    fn new() -> Self {
        let root =
            std::env::temp_dir().join(format!("ioswitch claude 测试 {}", protocol::ticket()));
        let dir = root.join(r"account\.claude");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(root.join("home")).unwrap();
        let desktop = Desktop::new(move |request| {
            matches!(request, Request::Account { .. }).then(|| Reply::Account {
                account: Account {
                    id: "a".into(),
                    name: "一号".into(),
                    dir: dir.clone(),
                },
                changed: false,
            })
        });
        let world = Self(root, desktop);
        world.write(
            "npm/claude.cmd",
            "@node \"%~dp0echo.mjs\" %*\r\n@exit /b %errorlevel%\r\n",
        );
        world.write(
            "npm/echo.mjs",
            "console.log(JSON.stringify([process.env.CLAUDE_CONFIG_DIR, process.cwd(), ...process.argv.slice(2)])); process.exitCode = 3;",
        );
        world.write("work/a.txt", "");
        let made = Command::new(env!("CARGO_BIN_EXE_ioswitch"))
            .arg("__shims")
            .arg(world.0.join(r"cli\ssh"))
            .status()
            .unwrap();
        assert!(made.success());
        world
    }

    fn write(&self, file: &str, text: &str) {
        let path = self.0.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn run(&self, args: &[&str]) -> Output {
        self.run_in("work", args)
    }

    fn run_in(&self, cwd: &str, args: &[&str]) -> Output {
        let own = self.0.join(r"cli\claude");
        let rest = std::env::var_os("PATH").unwrap_or_default();
        let dirs = [own.clone(), self.0.join("npm")];
        let path = std::env::join_paths(dirs.into_iter().chain(std::env::split_paths(&rest)));
        Command::new(own.join("claude.exe"))
            .args(args)
            .env("PATH", path.unwrap())
            .env("USERPROFILE", self.0.join("home"))
            .env("CLAUDE_CONFIG_DIR", self.0.join(r"home\.claude"))
            .env("IOSWITCH_PIPE", &self.1.name)
            .env("IOSWITCH_DESKTOP", std::env::current_exe().unwrap())
            .env_remove("IOSWITCH_CLAUDE_ACCOUNT")
            .env_remove("IOSWITCH_VSCODE")
            .env("http_proxy", PROXY)
            .current_dir(self.0.join(cwd))
            .creation_flags(NO_WINDOW)
            .output()
            .unwrap()
    }

    /// 假的 claude 收到的参数，它的退出码要原样传回来
    fn received(&self, args: &[&str]) -> Vec<String> {
        self.received_in("work", args).1
    }

    /// 在哪个文件夹里运行的，和参数。用的都是账号的数据
    fn received_in(&self, cwd: &str, args: &[&str]) -> (String, Vec<String>) {
        let output = self.run_in(cwd, args);
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        assert_eq!(output.status.code(), Some(3), "{output:?}");
        let mut got: Vec<String> =
            serde_json::from_str(&text).unwrap_or_else(|error| panic!("{error}：{text}"));
        let dir = self.0.join(r"account\.claude");
        assert_eq!(got.remove(0), dir.to_string_lossy());
        let cwd = Path::new(&got.remove(0)).file_name().unwrap().to_owned();
        (cwd.to_string_lossy().into_owned(), got)
    }
}

fn proxy_in(settings: &str) -> String {
    let settings: serde_json::Value = serde_json::from_str(settings).unwrap();
    settings["env"]["HTTPS_PROXY"].as_str().unwrap().into()
}

/// 设置里没有代理时什么都不加；用户或项目的设置里有，就用参数盖过去。
/// 上级目录里的 Claude Code 不读，临时目录的上级就是真实的主目录，也不能去读
#[test]
fn settings_with_another_proxy_are_overridden() {
    let world = World::new();
    let args = ["-p", "两个 词", "a\"b"];
    assert_eq!(world.received(&args), args);

    let other = r#"{"env":{"HTTPS_PROXY":"http://10.0.0.1:1"}}"#;
    world.write(".claude/settings.json", other);
    assert_eq!(world.received(&args), args);
    // 用户原来的不读
    world.write("home/.claude/settings.json", other);
    assert_eq!(world.received(&args), args);
    for file in [
        "account/.claude/settings.json",
        "work/.claude/settings.json",
        "work/.claude/settings.local.json",
    ] {
        world.write(file, other);
        let got = world.received(&args);
        assert_eq!(got[0], "--settings", "{file}");
        assert_eq!(proxy_in(&got[1]), PROXY, "{file}");
        assert_eq!(got[2..], args, "{file}");
        std::fs::remove_file(world.0.join(file)).unwrap();
    }

    world.write(
        "work/mine.json",
        r#"{"model":"opus","env":{"http_proxy":"x"}}"#,
    );
    let got = world.received(&["--settings", "mine.json", "-p", "x"]);
    assert_eq!(proxy_in(&got[1]), PROXY);
    assert!(got[1].contains("opus"));
}

/// 只认写在第一个的子命令不能加参数，要说明它不走档案
#[test]
fn commands_that_cannot_be_overridden_are_reported() {
    let world = World::new();
    world.write(
        "account/.claude/settings.json",
        r#"{"env":{"HTTPS_PROXY":"http://10.0.0.1:1"}}"#,
    );
    assert_eq!(world.received(&["remote-control"]), ["remote-control"]);
    let output = world.run(&["remote-control"]);
    let shown = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(shown.contains("不走档案"), "{shown}");
}

/// 在用户目录里打开：项目的配置换到账号自己的位置，用户原来的设置不看也不碰；看后台会话的换个文件夹运行，
/// 会另外启动后台服务的不让开
#[test]
fn the_user_folder_is_opened_without_its_settings() {
    let world = World::new();
    let other = r#"{"env":{"HTTPS_PROXY":"http://10.0.0.1:1"}}"#;
    world.write("home/.claude/settings.json", other);
    let root = world.0.join(r"account\.claude\ioswitch\home");
    let root = root.to_string_lossy().into_owned();
    let (cwd, got) = world.received_in("home", &["-p", "x"]);
    assert_eq!(cwd, "home");
    assert_eq!(got, ["--project-config-root", &root, "-p", "x"]);
    // 换过去的那份里写了代理，照样要盖过去
    world.write(
        "account/.claude/ioswitch/home/.claude/settings.local.json",
        other,
    );
    let (_, got) = world.received_in("home", &["-p", "x"]);
    assert_eq!(got[2], "--settings");
    assert_eq!(proxy_in(&got[3]), PROXY);

    assert_eq!(
        world.received_in("home", &["attach", "x"]),
        (".claude".into(), vec!["attach".into(), "x".into()])
    );
    for args in [&["--bg", "x"][..], &["remote-control"]] {
        let output = world.run_in("home", args);
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        let shown = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(shown.contains("先进到项目文件夹"), "{shown}");
        assert!(output.stdout.is_empty());
    }
    std::fs::create_dir_all(world.0.join("home/proj")).unwrap();
    assert_eq!(world.received_in("home/proj", &["--bg"]).1, ["--bg"]);
}

/// 用户目录里原来的 `.claude` 没有账号信息，就和别的项目一样，后台会话照常开
#[test]
fn a_user_folder_without_an_account_is_not_restricted() {
    let world = World::new();
    let bg = || world.received_in("home", &["--bg", "x"]);
    let same = ("home".to_owned(), vec!["--bg".to_owned(), "x".to_owned()]);
    assert_eq!(bg(), same);
    world.write("home/.claude/skills/a/SKILL.md", "");
    assert_eq!(bg(), same);
    world.write(
        "home/.claude/settings.json",
        r#"{"hooks":{},"permissions":{"allow":["Bash(ls)"]}}"#,
    );
    assert_eq!(bg(), same);
    // 平常的会话选了不再询问，还是记在账号自己的数据里
    let (_, got) = world.received_in("home", &["-p", "x"]);
    assert_eq!(got[0], "--project-config-root");
    // 在外面登录过
    world.write("home/.claude/.credentials.json", "{}");
    let output = world.run_in("home", &["--bg", "x"]);
    assert_eq!(output.status.code(), Some(1));
}

/// 卸载了 Claude Code 但终端还开着
#[test]
fn a_missing_claude_is_explained() {
    let world = World::new();
    let own = world.0.join(r"cli\claude");
    let output = Command::new(own.join("claude.exe"))
        .env("PATH", &own)
        .env("USERPROFILE", Path::new(r"C:\ioswitch-none"))
        .creation_flags(NO_WINDOW)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("没有找到 claude"));
}
