//! `cli/claude`：真实的 ioswitch.exe 副本启动一个假的 claude，看它收到什么参数。
//! 主目录换成空的，不读用户自己的 Claude Code 设置和登录
#![cfg(windows)]

use std::{
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use clean_env as _;
use ioswitch_terminal::protocol;

const NO_WINDOW: u32 = 0x0800_0000;
const PROXY: &str = "http://127.0.0.1:7890";

struct World(PathBuf);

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
        let world = Self(root);
        world.write(
            "npm/claude.cmd",
            "@node \"%~dp0echo.mjs\" %*\r\n@exit /b %errorlevel%\r\n",
        );
        world.write(
            "npm/echo.mjs",
            "console.log(JSON.stringify(process.argv.slice(2))); process.exitCode = 3;",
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
        let own = self.0.join(r"cli\claude");
        let rest = std::env::var_os("PATH").unwrap_or_default();
        let dirs = [own.clone(), self.0.join("npm")];
        let path = std::env::join_paths(dirs.into_iter().chain(std::env::split_paths(&rest)));
        Command::new(own.join("claude.exe"))
            .args(args)
            .env("PATH", path.unwrap())
            .env("USERPROFILE", self.0.join("home"))
            .env_remove("CLAUDE_CONFIG_DIR")
            .env("http_proxy", PROXY)
            .current_dir(self.0.join("work"))
            .creation_flags(NO_WINDOW)
            .output()
            .unwrap()
    }

    /// 假的 claude 收到的参数，它的退出码要原样传回来
    fn received(&self, args: &[&str]) -> Vec<String> {
        let output = self.run(args);
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        assert_eq!(output.status.code(), Some(3), "{output:?}");
        serde_json::from_str(&text).unwrap_or_else(|error| panic!("{error}：{text}"))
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
    for file in [
        "home/.claude/settings.json",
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
        "home/.claude/settings.json",
        r#"{"env":{"HTTPS_PROXY":"http://10.0.0.1:1"}}"#,
    );
    let output = world.run(&["remote-control"]);
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        r#"["remote-control"]"#
    );
    let shown = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(shown.contains("不走档案"), "{shown}");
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
