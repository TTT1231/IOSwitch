//! 每个 GPT 账号自己的 Codex 数据，和档案的默认 CLI 账号。终端是真的，`codex` 不用装。

use std::process::{Command, Stdio};

use ioswitch_desktop_lib::{accounts::Platform, app::Core, browser::Browser, network::Shell};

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
        std::env::set_var("USERPROFILE", world.dir.join("home"));
    }
    fs::create_dir_all(world.dir.join(r"home\.codex")).unwrap();
    fs::write(world.dir.join(r"home\.codex\auth.json"), "{}").unwrap();
    let (desktop, a, b) = desktop(&mut world);
    let core: &Core = &desktop.core;
    bash_home(
        &world,
        "export CODEX_HOME=/c/other\nexport CODEX_SQLITE_HOME=/c/other\n",
    );
    let home = |id: &str| world.dir.join("browsers").join(id).join(".codex");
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
    let user = std::env::var("USERPROFILE").unwrap();
    let parsed: toml_edit::DocumentMut = config.parse().unwrap();
    let level = parsed["projects"][&user]["trust_level"].as_str();
    assert_eq!(level, Some("untrusted"), "{config}");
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
    assert!(config.starts_with("model = \"x\"\n"), "{config}");
    assert!(config.contains("sandbox = \"unelevated\""), "{config}");

    core.set_cli_account(&a, &second).unwrap();
    same(&plain("second"), &home(&second), "换了默认账号");
    // 删掉默认账号后不自动换别的，也不再建它的目录
    core.remove_account(&a, &second, None).unwrap();
    assert_eq!(cli_of(core, &a), None);
    same(&plain("removed"), &nowhere, "默认账号删掉以后");
    assert!(!home(&second).exists() && !nowhere.exists());
    assert_eq!(fs::read_dir(&own).unwrap().count(), 0, "动了原来的目录");
}

/// 只由同类的接替，几类账号的默认互不影响。数据被占用时账号、数据和默认都不变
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
    core.set_cli_account(&profile, &claude).unwrap();
    assert_eq!(cli_of(&core, &profile), None);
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

/// `codex` 的后台服务自己脱离了终端。停档案、换数据的位置、删账号、重新打开软件时都要关掉它，
/// 不然它一直用着旧线路，数据也删不掉
#[test]
fn codex_service_does_not_outlive_the_profile() {
    let world = World::new();
    let core = world.open();
    let proxy = import(&world, &core);
    let profile = core.create_profile("工作", &proxy, "出口").unwrap();
    let id = add(&core, &profile, "一号");
    // 编号短，整条路径才放得下
    assert!(id.len() == 8 && id.bytes().all(|b| b.is_ascii_hexdigit()));
    let ping = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join(r"System32\PING.EXE");
    let start = |dir: &Path| {
        fs::create_dir_all(dir).unwrap();
        let program = dir.join("codex.exe");
        if !program.exists() {
            fs::copy(&ping, &program).unwrap();
        }
        let mut command = Command::new(program);
        let command = command
            .args(["-n", "120", "127.0.0.1"])
            .stdout(Stdio::null());
        command.spawn().unwrap()
    };
    let inside = || {
        core.codex_home(&profile)
            .join("packages/app-server-daemon/releases/x/bin")
    };
    let mut other = start(&world.dir.join("elsewhere"));

    core.activate(&profile).unwrap();
    let mut service = [start(&inside()), start(&inside())];
    core.stop().unwrap();
    for child in &mut service {
        assert!(child.try_wait().unwrap().is_some(), "停了档案还在");
    }

    let mut service = start(&inside());
    let old = core.codex_home(&profile);
    core.set_browsers_dir(Some(&world.dir.join("disk")))
        .unwrap();
    assert!(service.try_wait().unwrap().is_some() && !old.exists());
    assert!(!inside().exists(), "复制的程序也搬过来了");
    assert!(
        core.codex_home(&profile)
            .starts_with(world.dir.join("disk").join(".ioswitch"))
    );

    // 上次被强制结束时留下的
    let mut service = start(&inside());
    let again = world.open();
    assert!(service.try_wait().unwrap().is_some(), "重新打开后还在");
    drop(again);

    let mut service = start(&inside());
    core.remove_account(&profile, &id, None).unwrap();
    assert!(service.try_wait().unwrap().is_some());
    assert!(other.try_wait().unwrap().is_none(), "关了别处的");
    other.kill().unwrap();
    other.wait().unwrap();
}
