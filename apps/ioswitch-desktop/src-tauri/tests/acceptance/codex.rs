//! 每个 GPT 账号自己的 Codex 数据，和档案的默认 CLI 账号。终端是真的，`codex` 不用装。
//! 「IOSwitch 以外的终端」写到测试用的注册表键里，不动电脑的环境变量。

use std::process::{Command, Stdio};

use ioswitch_desktop_lib::{accounts::Platform, app::Core, browser::Browser, network::Shell};
use ioswitch_terminal::codex::Outside;

use super::terminal_cli::{
    bash, bash_home, cmd, desktop, read_when_ready, shell_app, type_into, windows_powershell,
    without_proxies,
};
use super::*;

const NOWHERE: &str = "no-default-codex-account";

fn add(core: &Core, profile: &str, name: &str) -> String {
    core.add_account(profile, Platform::Gpt, name, Browser::Edge)
        .unwrap()
}

fn import(world: &World, core: &Core) -> String {
    let file = world.dir.join("airport.yaml");
    let nodes = [node("出口", "socks5", world.port("socks"))];
    fs::write(&file, proxies(&nodes)).unwrap();
    import_file(core, &file)
}

fn cli_of(core: &Core, profile: &str) -> Option<String> {
    let profiles = core.snapshot().profiles;
    let found = profiles.into_iter().find(|item| item.id == profile);
    found.unwrap().cli
}

/// 用完连里面的一起删
struct TestKey(String);

impl TestKey {
    fn install(world: &mut World) -> Self {
        let key = Self(format!(
            r"Software\IOSwitch-test-codex-{}",
            std::process::id()
        ));
        world.settings.codex = Some(Outside::testing(&key.0));
        key
    }

    fn reg(&self, args: &[&str]) -> std::process::Output {
        let key = format!(r"HKCU\{}\Environment", self.0);
        Command::new("reg.exe")
            .arg(args[0])
            .arg(key)
            .args(&args[1..])
            .output()
            .unwrap()
    }

    /// 像用户自己在系统设置里改一样
    fn user_sets(&self, value: &str) {
        let args = ["add", "/v", "CODEX_HOME", "/d", value, "/f"];
        assert!(self.reg(&args).status.success());
    }

    fn holds(&self, value: &Path) -> bool {
        let shown = self.reg(&["query", "/v", "CODEX_HOME"]).stdout;
        String::from_utf8_lossy(&shown).contains(&*value.to_string_lossy())
    }

    fn empty(&self) -> bool {
        !self.reg(&["query", "/v", "CODEX_HOME"]).status.success()
    }
}

impl Drop for TestKey {
    fn drop(&mut self) {
        let _ = Command::new("reg.exe")
            .args(["delete", &format!(r"HKCU\{}", self.0), "/f"])
            .output();
    }
}

/// 三种受管终端、只执行一条命令的终端和 `ioswitch -c` 都用默认账号的目录。电脑原来设的、
/// 启动脚本又改的都不算；没有默认账号时指向不存在的目录；换了默认账号，新终端用新的
#[test]
fn codex_in_every_terminal_uses_the_default_account() {
    let mut world = World::new();
    let own = world.dir.join("own-codex");
    fs::create_dir_all(&own).unwrap();
    // SAFETY: nextest 每个用例一个进程，设置时还没有别的线程读环境
    unsafe {
        std::env::set_var("CODEX_HOME", &own);
        std::env::set_var("CODEX_SQLITE_HOME", &own);
    }
    let (desktop, a, b) = desktop(&mut world);
    let core: &Core = &desktop.core;
    bash_home(
        &world,
        "export CODEX_HOME=/c/other\nexport CODEX_SQLITE_HOME=/c/other\n",
    );
    let home = |id: &str| world.dir.join("browsers").join(id).join("codex-home");
    let file = |name: &str| world.dir.join(format!("{name}.txt"));
    let to_cmd = |name: &str| {
        format!(
            "echo %CODEX_HOME%[%CODEX_SQLITE_HOME%%IOSWITCH_CODEX%]> \"{}\"",
            file(name).display()
        )
    };
    let same = |shown: &str, dir: &Path, name: &str| {
        let shown = shown.trim().trim_start_matches('\u{feff}');
        // 命令行里没有的变量，Cmd 原样显示；脚本和别的 Shell 里是空的
        let left = "[%CODEX_SQLITE_HOME%%IOSWITCH_CODEX%]";
        let shown = shown.strip_suffix(left).or(shown.strip_suffix("[]"));
        assert_eq!(shown, Some(&*dir.to_string_lossy()), "{name}");
    };
    let open = |shell, program, name: &str, line: &str| {
        let app = shell_app(name, program, &world.dir);
        let network = core.network();
        let pid = network.launch_terminal(&app, shell, None, None).unwrap();
        type_into(pid, line);
        read_when_ready(&file(name), |shown| shown.contains(']'))
    };
    let plain = |name: &str| {
        let mut child =
            without_proxies(Command::new(&desktop.cli).arg("-c").current_dir(&world.dir))
                .env("ComSpec", cmd())
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
        let mut input = child.stdin.take().unwrap();
        write!(input, "{}\r\nexit\r\n", to_cmd(name)).unwrap();
        let shown = read_when_ready(&file(name), |shown| shown.contains(']'));
        drop(input);
        child.wait().unwrap();
        shown
    };

    let nowhere = world.dir.join(NOWHERE);
    same(
        &open(Shell::Cmd, cmd(), "none", &to_cmd("none")),
        &nowhere,
        "没有默认账号",
    );
    same(&plain("none-plain"), &nowhere, "没有默认账号的 ioswitch -c");
    assert!(!nowhere.exists());

    let first = add(core, &a, "一号");
    let second = add(core, &a, "二号");
    add(core, &b, "别的档案");
    assert_eq!(
        cli_of(core, &a).as_ref(),
        Some(&first),
        "第一个没有成为默认"
    );
    let shown = open(Shell::Cmd, cmd(), "cmd", &to_cmd("cmd"));
    same(&shown, &home(&first), "Cmd");
    let config = fs::read_to_string(home(&first).join("config.toml")).unwrap();
    assert!(config.contains("mcp_oauth_credentials_store = \"file\""));
    // 在用户目录里运行时，原来的 `.codex` 不当成项目配置
    let user = std::env::var("USERPROFILE").unwrap().replace('\\', r"\\");
    let untrusted = format!("[projects.\"{user}\"]\ntrust_level = \"untrusted\"");
    assert!(config.contains(&untrusted), "{config}");
    assert!(!home(&second).exists(), "没用到的账号不用建");
    // 用户改过的配置不动
    fs::write(home(&first).join("config.toml"), "model = \"x\"\n").unwrap();

    let unix = file("bash").display().to_string().replace('\\', "/");
    let line = format!("echo \"$CODEX_HOME[$CODEX_SQLITE_HOME$IOSWITCH_CODEX]\" > '{unix}'");
    same(
        &open(Shell::Bash, bash(), "bash", &line),
        &home(&first),
        "Git Bash",
    );
    let line = format!(
        "\"$env:CODEX_HOME[$env:CODEX_SQLITE_HOME$env:IOSWITCH_CODEX]\" | Set-Content -Encoding UTF8 -LiteralPath '{}'",
        file("powershell").display()
    );
    let shown = open(Shell::PowerShell, windows_powershell(), "powershell", &line);
    same(&shown, &home(&first), "PowerShell");
    same(&plain("plain"), &home(&first), "ioswitch -c");
    let script = world.dir.join("once.cmd");
    // 桌面端等它报到完才算打开，留一会儿
    fs::write(
        &script,
        format!("@{}\r\n@ping -n 3 127.0.0.1 >nul\r\n", to_cmd("once")),
    )
    .unwrap();
    let mut once = shell_app("once", cmd(), &world.dir);
    once.args = vec!["/c".into(), script.display().to_string()];
    let network = core.network();
    network
        .launch_terminal(&once, Shell::Cmd, None, None)
        .unwrap();
    let shown = read_when_ready(&file("once"), |shown| shown.contains(']'));
    same(&shown, &home(&first), "只执行一条命令");
    let config = fs::read_to_string(home(&first).join("config.toml")).unwrap();
    assert_eq!(config, "model = \"x\"\n");

    core.set_cli_account(&a, &second).unwrap();
    same(&plain("second"), &home(&second), "换了默认账号");
    // 删掉默认账号后不自动换别的，也不再建它的目录
    core.remove_account(&a, &second, None).unwrap();
    assert_eq!(cli_of(core, &a), None);
    same(&plain("removed"), &nowhere, "默认账号删掉以后");
    assert!(!home(&second).exists() && !nowhere.exists());
    assert_eq!(fs::read_dir(&own).unwrap().count(), 0, "动了原来的目录");
}

/// 只有 GPT 账号能当默认，删除时可以指定接替的。数据被占用时账号、数据和默认都不变
#[test]
fn codex_default_account_changes_and_removal() {
    let world = World::new();
    let core = world.open();
    let proxy = import(&world, &core);
    let profile = core.create_profile("工作", &proxy, "出口").unwrap();
    let claude = core
        .add_account(&profile, Platform::Claude, "别家", Browser::Edge)
        .unwrap();
    assert_eq!(cli_of(&core, &profile), None);
    assert!(core.set_cli_account(&profile, &claude).is_err());
    let first = add(&core, &profile, "一号");
    let second = add(&core, &profile, "二号");
    let home = core.codex_home(&profile);
    assert!(home.join("config.toml").is_file());
    let held = fs::File::create(home.join("state.sqlite")).unwrap();
    let error = core
        .remove_account(&profile, &first, Some(&second))
        .unwrap_err();
    assert!(error.contains("正在使用"), "{error}");
    let disk = world.dir.join("disk");
    let error = core.set_browsers_dir(Some(&disk)).unwrap_err();
    assert!(error.contains("正在使用"), "{error}");
    assert_eq!(cli_of(&core, &profile).as_ref(), Some(&first));
    assert_eq!(core.codex_home(&profile), home);
    assert!(home.join("state.sqlite").exists());
    drop(held);

    assert!(
        core.remove_account(&profile, &first, Some(&claude))
            .is_err()
    );
    core.remove_account(&profile, &first, Some(&second))
        .unwrap();
    assert!(!home.exists());
    assert_eq!(cli_of(&core, &profile).as_ref(), Some(&second));
    // 默认还在时，新加的不抢
    let third = add(&core, &profile, "三号");
    core.remove_account(&profile, &third, Some(&claude))
        .unwrap();
    assert_eq!(cli_of(&core, &profile).as_ref(), Some(&second));

    // 搬走以后，对话跟着过去，新终端用新位置
    let old = core.codex_home(&profile);
    fs::create_dir_all(old.join("sessions")).unwrap();
    fs::write(old.join("sessions/a.jsonl"), "对话").unwrap();
    core.set_browsers_dir(Some(&disk)).unwrap();
    let moved = core.codex_home(&profile);
    assert!(moved.starts_with(&disk) && moved.join("sessions/a.jsonl").exists() && !old.exists());
    // 硬盘拔了不在原处新建空的
    let gone = world.dir.join("unplugged");
    fs::rename(&disk, &gone).unwrap();
    assert_eq!(core.codex_home(&profile), moved);
    assert!(!disk.exists());
}

/// 勾选「同时用于 IOSwitch 以外的终端」后，跟着默认账号和存放位置走；取消、删账号、删档案都恢复原样；
/// 用户后来自己改的不覆盖
#[test]
fn codex_outside_follows_the_default_and_is_restored() {
    let mut world = World::new();
    let key = TestKey::install(&mut world);
    let core = world.open();
    let proxy = import(&world, &core);
    let profile = core.create_profile("工作", &proxy, "出口").unwrap();
    assert!(core.set_cli_outside(&profile, true).is_err(), "还没有账号");
    let first = add(&core, &profile, "一号");
    let second = add(&core, &profile, "二号");
    let third = add(&core, &profile, "三号");
    let used = || core.snapshot().cli_outside;
    let mine = Path::new(r"D:\mine\.codex");
    key.user_sets(&mine.to_string_lossy());
    assert_eq!(used(), None);

    core.set_cli_outside(&profile, true).unwrap();
    let home = core.codex_home(&profile);
    assert!(key.holds(&home) && home.is_dir());
    assert_eq!(used().as_ref(), Some(&first));
    core.set_cli_account(&profile, &second).unwrap();
    assert!(key.holds(&core.codex_home(&profile)));
    assert_eq!(used().as_ref(), Some(&second));
    core.set_browsers_dir(Some(&world.dir.join("disk")))
        .unwrap();
    assert!(key.holds(&core.codex_home(&profile)));
    core.set_browsers_dir(None).unwrap();
    core.remove_account(&profile, &second, Some(&third))
        .unwrap();
    assert!(key.holds(&core.codex_home(&profile)));
    // 删的不是在用的，不影响
    core.remove_account(&profile, &first, None).unwrap();
    assert_eq!(used().as_ref(), Some(&third));
    core.set_cli_outside(&profile, false).unwrap();
    assert!(key.holds(mine) && used().is_none());

    core.set_cli_outside(&profile, true).unwrap();
    core.remove_account(&profile, &third, None).unwrap();
    assert!(key.holds(mine));

    add(&core, &profile, "四号");
    core.set_cli_outside(&profile, true).unwrap();
    let later = Path::new(r"D:\later\.codex");
    key.user_sets(&later.to_string_lossy());
    assert_eq!(used(), None, "用户改过就不算在用");
    core.delete_profile(&profile).unwrap();
    assert!(key.holds(later));

    assert!(
        key.reg(&["delete", "/v", "CODEX_HOME", "/f"])
            .status
            .success()
    );
    let profile = core.create_profile("另一个", &proxy, "出口").unwrap();
    add(&core, &profile, "一号");
    core.set_cli_outside(&profile, true).unwrap();
    assert!(!key.empty());
    core.delete_profile(&profile).unwrap();
    assert!(key.empty(), "原来没有，删掉档案后也不该有");
}
