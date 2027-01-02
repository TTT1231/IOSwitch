//! 换默认账号：同一个终端里退出再敲就是新的，正在跑的不变。终端、包装程序和管道都是真的，
//! `codex` 和 `agy` 用脚本和改了名字的 Cmd 代替，把自己用的是哪份数据写进文件。
//! 每条命令写自己的：两个终端同时往一个文件里追加，Windows 只让一个打开，另一个就丢了。

use std::process::{Child, Command, Stdio};

use ioswitch_desktop_lib::{
    accounts::Platform,
    app::Core,
    browser::Browser,
    cli::{Switched, Using},
    network::Shell,
};

use super::console::screen;
use super::terminal_cli::{
    Desktop, bash, bash_home, cmd, desktop, read_when_ready, shell_app, type_into, without_proxies,
};
use super::*;

/// `wait` 等到有 `go` 文件再敲一次同一个命令，`leave` 留下一个这样的后台任务就退出
const CODEX: &str = r#"@echo off
if "%1"=="leave" (start "" /b cmd /d /c ""%~f0" wait" & exit /b 0)
>"%IOSWITCH_TEST_LOG%\codex-%1.txt" echo codex-%1 [%CODEX_HOME%][%CODEX_SQLITE_HOME%%CODEX_ACCESS_TOKEN%%CODEX_API_KEY%]
set way=%1
if not "%way:~0,4%"=="wait" exit /b 0
:loop
if not exist "%IOSWITCH_TEST_LOG%\go" (ping -n 2 127.0.0.1 >nul & goto loop)
codex nested
"#;
const CLAUDE: &str = r#"@echo off
if "%1"=="leave" (start "" /b cmd /d /c ""%~f0" wait" & exit /b 0)
>"%IOSWITCH_TEST_LOG%\claude-%1.txt" echo claude-%1 [%CLAUDE_CONFIG_DIR%][%ANTHROPIC_API_KEY%%ANTHROPIC_BASE_URL%%ANTHROPIC_PROFILE%%CLAUDE_CODE_USE_MANTLE%][%ANTHROPIC_CONFIG_DIR%]
set way=%1
if not "%way:~0,4%"=="wait" exit /b 0
:loop
if not exist "%IOSWITCH_TEST_LOG%\go" (ping -n 2 127.0.0.1 >nul & goto loop)
claude nested%way:~4%
"#;
/// `agy.exe` 是 Cmd，它的命令行里有数据目录
const AGY: &str = r#"@echo off
>"%IOSWITCH_TEST_LOG%\agy-%1.txt" echo agy-%1 [%CMDCMDLINE%]
set way=%1
if not "%way:~0,4%"=="wait" exit /b 0
:loop
if not exist "%IOSWITCH_TEST_LOG%\go" (ping -n 2 127.0.0.1 >nul & goto loop)
agy /d /c call agylog nested
"#;
/// 窗口由用例自己开，这里只看它带着哪个账号，再像里面的终端那样敲一次 `codex` 和 `code`
const CODE: &str = r#"@echo off
for %%a in (%*) do set last=%%a
>"%IOSWITCH_TEST_LOG%\code-%last%.txt" echo code-%last% [%CODEX_HOME%]
if "%last%"=="inside" exit /b 0
start "" /b cmd /d /c "%~dp0inside.cmd"
"#;
const INSIDE: &str = r#"@echo off
:loop
if not exist "%IOSWITCH_TEST_LOG%\go" (ping -n 2 127.0.0.1 >nul & goto loop)
codex plugin
code inside
"#;

/// 用户原来的数据，都不能动
const OWN: [&str; 3] = [".claude", ".codex", ".gemini"];

struct Lab {
    desktop: Desktop,
    profile: String,
    other: String,
    log: PathBuf,
    world: World,
}

impl Drop for Lab {
    fn drop(&mut self) {
        if thread::panicking() {
            let said = fs::read(self.world.dir.join("plain.log")).unwrap_or_default();
            eprintln!("ioswitch -c：{}", String::from_utf8_lossy(&said));
        }
    }
}

impl Lab {
    /// `installed` 是已经装好的
    fn new(installed: &[&str]) -> Self {
        let mut world = World::new();
        let log = world.dir.join("used");
        fs::create_dir_all(&log).unwrap();
        let home = world.dir.join("home");
        for own in OWN {
            fs::create_dir_all(home.join(own)).unwrap();
        }
        let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
        let bin = world.dir.join("bin");
        fs::create_dir_all(&bin).unwrap();
        // SAFETY: nextest 每个用例一个进程，设置时还没有别的线程读环境
        unsafe {
            std::env::set_var("PATH", std::env::join_paths([&bin, &system]).unwrap());
            std::env::set_var("USERPROFILE", &home);
            std::env::set_var("APPDATA", home.join("roaming"));
            std::env::set_var("LOCALAPPDATA", home.join("local"));
            std::env::set_var("IOSWITCH_TEST_LOG", &log);
            std::env::set_var("CODEX_HOME", home.join(".codex"));
            std::env::set_var("CODEX_SQLITE_HOME", home.join(".codex"));
            std::env::set_var("CODEX_ACCESS_TOKEN", "own-key");
            std::env::set_var("CODEX_API_KEY", "own-key");
            std::env::set_var("CLAUDE_CODE_USE_MANTLE", "own-key");
            std::env::set_var("CLAUDE_CONFIG_DIR", home.join(".claude"));
            std::env::set_var("ANTHROPIC_API_KEY", "own-key");
            std::env::set_var("ANTHROPIC_BASE_URL", "http://127.0.0.1:1");
            std::env::set_var("ANTHROPIC_PROFILE", "own-key");
            std::env::set_var("ANTHROPIC_CONFIG_DIR", home.join("own-key"));
        }
        let (desktop, profile, other) = desktop(&mut world);
        let lab = Self {
            desktop,
            profile,
            other,
            log,
            world,
        };
        installed.iter().for_each(|name| lab.install(name));
        lab
    }

    fn core(&self) -> &Core {
        &self.desktop.core
    }

    fn install(&self, name: &str) {
        let bin = self.world.dir.join("bin");
        match name {
            "codex" => fs::write(bin.join("codex.cmd"), CODEX).unwrap(),
            "claude" => fs::write(bin.join("claude.cmd"), CLAUDE).unwrap(),
            "agy" => {
                fs::write(bin.join("agylog.cmd"), AGY).unwrap();
                fs::copy(cmd(), bin.join("agy.exe")).unwrap();
            }
            _ => {
                let own = self
                    .world
                    .dir
                    .join(r"home\local\Programs\Microsoft VS Code");
                fs::create_dir_all(own.join("bin")).unwrap();
                fs::write(own.join(r"bin\code.cmd"), CODE).unwrap();
                fs::write(own.join(r"bin\inside.cmd"), INSIDE).unwrap();
                fs::copy(cmd(), own.join("Code.exe")).unwrap();
            }
        }
    }

    fn add(&self, kind: Platform, name: &str) -> String {
        self.core()
            .add_account(&self.profile, kind, name, Browser::Edge)
            .unwrap()
    }

    fn switch(&self, id: &str) -> Switched {
        self.core().set_cli_account(&self.profile, id).unwrap()
    }

    fn terminal(&self, name: &str) -> u32 {
        let app = shell_app(name, cmd(), &self.world.dir);
        let network = self.core().network();
        network
            .launch_terminal(&app, Shell::Cmd, None, None)
            .unwrap()
    }

    fn plain(&self) -> Child {
        without_proxies(
            Command::new(&self.desktop.cli)
                .arg("-c")
                .current_dir(&self.world.dir),
        )
        .env("ComSpec", cmd())
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(fs::File::create(self.world.dir.join("plain.log")).unwrap())
        .spawn()
        .unwrap()
    }

    /// 等 `mark` 这条命令写好，返回它用的数据目录里的账号编号
    fn used(&self, mark: &str) -> String {
        let file = self.log.join(format!("{mark}.txt"));
        let shown = read_when_ready(&file, |shown| shown.trim_end().ends_with(']'));
        let line = shown.trim_end();
        for own in OWN {
            assert!(
                !line.contains(&format!(r"\home\{own}")),
                "用了原来的：{line}"
            );
        }
        assert!(
            !line.contains("own-key") && !line.contains(":1]"),
            "用了原来的登录：{line}"
        );
        let root = format!("{}\\", self.world.dir.join("browsers").display());
        let id = line.split(&*root).nth(1);
        id.unwrap_or_else(|| panic!("不是账号的数据：{line}"))[..8].into()
    }

    /// 忘掉前面的，再用一样的名字
    fn clear(&self) {
        fs::remove_dir_all(&self.log).unwrap();
        fs::create_dir_all(&self.log).unwrap();
    }

    fn ran(&self, mark: &str) -> bool {
        self.log.join(format!("{mark}.txt")).exists()
    }

    /// 命令跑完以后写的一句话
    fn said(&self, name: &str) -> String {
        let file = self.world.dir.join(format!("{name}.txt"));
        read_when_ready(&file, |shown| shown.contains("[end]"))
    }

    fn go(&self) {
        fs::write(self.log.join("go"), "").unwrap();
    }
}

/// 敲一个命令，它在标准错误里说的写进 `name`
fn say(command: &str, name: &str) -> String {
    format!("{command} 2> {name}.txt & echo [end]>> {name}.txt")
}

fn nothing(sign_in: Option<&'static str>) -> Switched {
    Switched {
        using: vec![],
        sign_in,
    }
}

/// `claude`、`codex` 和 `agy` 在同一个终端里来回换，每次都是现在的默认账号；换过的说一句，没换过的不说。
/// 没登录过的说要登录。受管终端和 `ioswitch -c` 一样，只是后者不让用 `claude`。几个平台互不影响
#[test]
fn switching_takes_effect_on_the_next_command() {
    let lab = Lab::new(&["claude", "codex", "agy"]);
    let [a, b] = ["一号", "二号"].map(|name| lab.add(Platform::Gpt, name));
    let [x, y] = ["甲", "乙"].map(|name| lab.add(Platform::Gemini, name));
    let [c, d] = ["子", "丑"].map(|name| lab.add(Platform::Claude, name));
    let managed = lab.terminal("cmd");
    let mut plain = lab.plain();
    let mut input = plain.stdin.take().unwrap();
    // 等它退出：还没退出的，换账号时会算成还在用
    let mut enter = |line: &str| {
        let name = format!("plain-{}", line.replace([' ', '/'], ""));
        write!(input, "{}\r\n", say(line, &name)).unwrap();
        input.flush().unwrap();
        lab.said(&name);
    };

    type_into(managed, &say("codex 1", "first"));
    enter("codex p1");
    type_into(managed, &say("agy /d /c call agylog 1", "agy1"));
    assert_eq!([lab.used("codex-1"), lab.used("codex-p1")], [&*a, &a]);
    assert_eq!(lab.used("agy-1"), x);
    type_into(managed, &say("claude 1", "claude1"));
    assert_eq!(lab.used("claude-1"), c);
    enter("claude p1");
    assert!(!lab.ran("claude-p1"), "ioswitch -c 里也能用 claude");
    assert!(lab.said("plain-claudep1").contains("--managed"));
    // 照提示做，在里面就能打开，不用先退出
    let open = format!("@\"{}\" -c --managed\r\n", lab.desktop.cli.display());
    fs::write(lab.world.dir.join("open.cmd"), open).unwrap();
    enter("open.cmd");
    assert!(lab.said("plain-open.cmd").contains("已打开受管终端"));
    lab.said("claude1");
    assert!(!lab.said("first").contains("IOSwitch"), "没换过也说了");

    assert_eq!(lab.switch(&b), nothing(Some("codex")));
    type_into(managed, &say("codex 2", "second"));
    enter("codex p2");
    type_into(managed, &say("agy /d /c call agylog 2", "agy2"));
    assert_eq!([lab.used("codex-2"), lab.used("codex-p2")], [&*b, &b]);
    assert_eq!(lab.used("agy-2"), x, "GPT 换了，Gemini 也跟着换");
    lab.said("agy2");
    assert!(lab.said("second").contains("现在用的是 二号"));
    type_into(managed, &say("codex 3", "third"));
    assert_eq!(lab.used("codex-3"), b);
    assert!(!lab.said("third").contains("IOSwitch"), "又说了一遍");

    // 登录过的换回来不提登录
    let codex = |id: &str| lab.world.dir.join("browsers").join(id).join(".codex");
    fs::write(codex(&a).join("auth.json"), "").unwrap();
    assert_eq!(lab.switch(&a), nothing(None));
    assert_eq!(lab.switch(&y), nothing(Some("agy")));
    type_into(managed, &say("codex 4", "fourth"));
    type_into(managed, &say("agy /d /c call agylog 4", "agy4"));
    enter("agy /d /c call agylog p4");
    assert_eq!(lab.used("codex-4"), a);
    assert_eq!([lab.used("agy-4"), lab.used("agy-p4")], [&*y, &y]);
    assert!(lab.said("agy4").contains("现在用的是 乙"));

    assert_eq!(lab.switch(&d), nothing(Some("claude")));
    type_into(managed, &say("claude 2", "claude2"));
    assert_eq!(lab.used("claude-2"), d);
    assert!(lab.said("claude2").contains("现在用的是 丑"));
    let login = lab.world.dir.join("browsers").join(&c);
    fs::write(login.join(r".claude\.credentials.json"), "").unwrap();
    assert_eq!(lab.switch(&c), nothing(None));
    type_into(managed, "claude 3");
    assert_eq!(lab.used("claude-3"), c);

    // 用户原来的都没动
    let home = lab.world.dir.join("home");
    for own in OWN {
        assert_eq!(fs::read_dir(home.join(own)).unwrap().count(), 0, "{own}");
    }
    drop(input);
    plain.wait().unwrap();
}

/// 换的时候正在跑的不断，它自己又启动的、留下的后台任务，始终是原来的账号
#[test]
fn running_commands_keep_their_account() {
    let lab = Lab::new(&["claude", "codex", "agy"]);
    let [a, b] = ["一号", "二号"].map(|name| lab.add(Platform::Gpt, name));
    let [x, y] = ["甲", "乙"].map(|name| lab.add(Platform::Gemini, name));
    let [c, d] = ["子", "丑"].map(|name| lab.add(Platform::Claude, name));
    let one = lab.terminal("one");
    let two = lab.terminal("two");
    type_into(one, "codex wait");
    assert_eq!(lab.used("codex-wait"), a);
    type_into(two, "agy /d /c call agylog wait");
    assert_eq!(lab.used("agy-wait"), x);
    // 同一个账号在两个终端里
    type_into(lab.terminal("three"), "claude wait");
    type_into(lab.terminal("four"), "claude wait2");
    assert_eq!(
        [lab.used("claude-wait"), lab.used("claude-wait2")],
        [&*c, &c]
    );
    let using = |name: &str, terminals| Using {
        name: name.into(),
        terminals,
        vscode: false,
    };
    assert_eq!(lab.switch(&b).using, [using("一号", 1)]);
    assert_eq!(lab.switch(&y).using, [using("甲", 1)]);
    assert_eq!(lab.switch(&d).using, [using("子", 2)]);
    let error = lab.core().remove_account(&lab.profile, &a, None);
    assert!(error.unwrap_err().contains("正在使用"), "正在跑的也删了");
    lab.go();
    assert_eq!(lab.used("codex-nested"), a, "中途换了账号");
    assert_eq!(lab.used("claude-nested"), c, "中途换了账号");
    assert_eq!(lab.used("claude-nested2"), c, "中途换了账号");
    assert_eq!(lab.used("agy-nested"), x, "中途换了账号");
    type_into(one, &say("codex after", "after"));
    assert_eq!(lab.used("codex-after"), b);
    lab.said("after");
    assert_eq!(lab.switch(&a).using, [], "已经退出的还算");

    // 命令退出了，后台任务还在
    lab.clear();
    type_into(one, "codex leave");
    assert_eq!(lab.used("codex-wait"), a);
    lab.switch(&b);
    type_into(one, "codex now");
    assert_eq!(lab.used("codex-now"), b);
    lab.go();
    assert_eq!(lab.used("codex-nested"), a, "后台任务换了账号");
    lab.clear();
    lab.go();
    type_into(two, "claude leave");
    assert_eq!(lab.used("claude-nested"), d);
}

/// VS Code 整个关掉再打开才换。开着时里面的一直是原来的账号，在外面敲 `code` 说明还在用谁
#[test]
fn vscode_keeps_its_accounts_until_it_is_closed() {
    let lab = Lab::new(&["codex", "code"]);
    let [a, b] = ["一号", "二号"].map(|name| lab.add(Platform::Gpt, name));
    let terminal = lab.terminal("cmd");
    type_into(terminal, "code open");
    assert_eq!(lab.used("code-open"), a);
    let own = lab.world.dir.join("home");
    let mut window = Command::new(own.join(r"local\Programs\Microsoft VS Code\Code.exe"))
        .args(["/d", "/k"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW)
        .spawn()
        .unwrap();
    let lock = own.join(r".ioswitch\vscode\code.lock");
    fs::write(&lock, window.id().to_string()).unwrap();
    type_into(terminal, "code same");
    assert_eq!(lab.used("code-same"), a, "没换过的照旧打开");

    let using = Using {
        name: "一号".into(),
        terminals: 0,
        vscode: true,
    };
    assert_eq!(lab.switch(&b).using, [using]);
    type_into(terminal, &say("code no", "refused"));
    let shown = lab.said("refused");
    assert!(
        shown.contains("VS Code 还在用 一号，全部关掉后再敲 code"),
        "{shown}"
    );
    lab.go();
    assert_eq!(lab.used("codex-plugin"), a, "里面的终端换了账号");
    assert_eq!(lab.used("code-inside"), a, "里面敲 code 换了账号");
    assert!(!lab.ran("code-no"));

    window.kill().unwrap();
    window.wait().unwrap();
    type_into(terminal, "code again");
    assert_eq!(lab.used("code-again"), b);
}

/// 没有默认账号、连接已经失效、IOSwitch 没开时都不启动，说清楚怎么办
#[test]
fn commands_refuse_to_run_without_an_account() {
    let mut lab = Lab::new(&["codex", "agy"]);
    let managed = lab.terminal("cmd");
    type_into(managed, &say("codex no", "none"));
    let shown = lab.said("none");
    assert!(shown.contains("没有默认的 GPT 账号"), "{shown}");
    type_into(managed, &say("agy /d /c call agylog no", "none-agy"));
    assert!(lab.said("none-agy").contains("没有默认的 Gemini 账号"));
    // 加了就能用，不用新开终端
    let a = lab.add(Platform::Gpt, "一号");
    type_into(managed, &say("codex 1", "added"));
    assert_eq!(lab.used("codex-1"), a);
    lab.said("added");
    // 删掉了，又没人接替
    lab.core().remove_account(&lab.profile, &a, None).unwrap();
    type_into(managed, &say("codex no", "removed"));
    assert!(lab.said("removed").contains("没有默认的 GPT 账号"));

    let b = lab.add(Platform::Gpt, "二号");
    let core = lab.desktop.core.clone();
    core.add_account(&lab.other, Platform::Gpt, "别的档案", Browser::Edge)
        .unwrap();
    let mut plain = lab.plain();
    let mut input = plain.stdin.take().unwrap();
    write!(input, "codex p1\r\n").unwrap();
    assert_eq!(lab.used("codex-p1"), b);
    core.activate(&lab.other).unwrap();
    write!(input, "{}\r\n", say("codex no", "stale")).unwrap();
    let shown = lab.said("stale");
    assert!(
        shown.contains("重新") || shown.contains("再执行 ioswitch -c"),
        "{shown}"
    );
    lab.desktop.close();
    write!(input, "{}\r\n", say("codex no", "closed")).unwrap();
    let shown = lab.said("closed");
    assert!(shown.contains("IOSwitch 没有运行"), "{shown}");
    assert!(!lab.ran("codex-no") && !lab.ran("agy-no"));
    write!(input, "exit\r\n").unwrap();
    plain.wait().unwrap();
}

/// 没装的敲了和普通终端一样找不到，也能设默认账号，提示里不提。开着的时候装上，原来的终端也用默认账号
#[test]
fn commands_installed_later_use_the_default_account() {
    let lab = Lab::new(&[]);
    let core = lab.core();
    let [a, b] = ["一号", "二号"].map(|name| lab.add(Platform::Gpt, name));
    let managed = lab.terminal("cmd");
    core.look_commands();
    let missing = "where claude codex agy code & claude no & codex no & code no";
    type_into(
        managed,
        &format!("({missing}) > found.txt 2>&1 & echo [end]>> found.txt"),
    );
    let shown = lab.said("found");
    assert!(
        !shown.contains("IOSwitch") && !shown.contains(".exe"),
        "看起来像装了：{shown}"
    );
    assert_eq!(lab.switch(&b), nothing(None));

    // 换过默认账号以后才装，打开终端时的账号已经旧了
    lab.install("codex");
    core.look_commands();
    type_into(managed, "codex later");
    assert_eq!(lab.used("codex-later"), b);
    lab.switch(&a);
    let fresh = lab.terminal("fresh");
    type_into(fresh, "codex fresh");
    assert_eq!(lab.used("codex-fresh"), a);
    type_into(managed, &say("where agy", "still"));
    assert!(!lab.said("still").contains("agy.exe"));

    fs::remove_file(lab.world.dir.join(r"bin\codex.cmd")).unwrap();
    core.look_commands();
    type_into(
        managed,
        "where codex > gone.txt 2>nul & echo [end]>> gone.txt",
    );
    assert_eq!(lab.said("gone").trim(), "[end]", "卸载了还在");
}

/// 装在只有启动配置才加进 PATH 的地方，例如 fnm，也看默认账号
#[test]
fn commands_added_by_the_shell_profile_use_the_default_account() {
    // Lab 会换掉 PATH，装在别处的 Git 之后就找不到了
    let bash = bash();
    let lab = Lab::new(&[]);
    let [a, b] = ["一号", "二号"].map(|name| lab.add(Platform::Gpt, name));
    let fnm = lab.world.dir.join("fnm");
    fs::create_dir_all(&fnm).unwrap();
    fs::write(fnm.join("codex.cmd"), CODEX).unwrap();
    let path = fnm.to_string_lossy().replace('\\', "/");
    bash_home(
        &lab.world,
        &format!("export PATH=\"$PATH:$(cygpath '{path}')\"\n"),
    );
    let app = shell_app("bash", bash, &lab.world.dir);
    let network = lab.core().network();
    let pid = network
        .launch_terminal(&app, Shell::Bash, None, None)
        .unwrap();
    type_into(pid, "codex 1");
    assert_eq!(lab.used("codex-1"), a);
    lab.switch(&b);
    type_into(pid, "codex 2");
    assert_eq!(lab.used("codex-2"), b);
}

/// 受管终端默认就在用户目录里打开，在这里敲 `claude` 也不碰原来的 `.claude`
#[test]
fn claude_in_the_user_folder_keeps_away_from_the_users_own() {
    let lab = Lab::new(&["claude"]);
    let id = lab.add(Platform::Claude, "一号");
    let home = lab.world.dir.join("home");
    let own = r#"{"env":{"HTTPS_PROXY":"http://127.0.0.1:1"}}"#;
    fs::write(home.join(r".claude\settings.json"), own).unwrap();
    fs::write(home.join(".claude.json"), "{}").unwrap();
    let script = "@echo off\r\n>\"%IOSWITCH_TEST_LOG%\\home.txt\" echo %* [%CLAUDE_CONFIG_DIR%][%CD%][end]\r\n";
    fs::write(lab.world.dir.join(r"bin\claude.cmd"), script).unwrap();
    let terminal = lab.terminal("cmd");
    type_into(terminal, "cd /d %USERPROFILE% & claude 1");
    let shown = read_when_ready(&lab.log.join("home.txt"), |shown| shown.contains("[end]"));
    let account = lab.world.dir.join("browsers").join(&id).join(".claude");
    let wanted = format!(
        "--project-config-root {} 1 [{}][{}][end]",
        account.join(r"ioswitch\home").display(),
        account.display(),
        home.display()
    );
    assert_eq!(shown.trim().replace('"', ""), wanted);
    // 用户目录本身是 Git 仓库时，里面的项目也会找到原来的 CLAUDE.md
    let settings: Json =
        serde_json::from_slice(&fs::read(account.join("settings.json")).unwrap()).unwrap();
    let skipped = format!("{}/.claude/**", home.display()).replace('\\', "/");
    assert_eq!(settings["claudeMdExcludes"][0], skipped);
    assert_eq!(fs::read_dir(home.join(".claude")).unwrap().count(), 1);
    let kept = fs::read_to_string(home.join(r".claude\settings.json")).unwrap();
    assert_eq!(kept, own);
}

/// 写完整路径，或者像 `npx` 那样从别处启动的，看不了默认账号：不让运行，说明直接敲。
/// 直接敲的，和它自己又启动的，照常
#[test]
fn commands_started_around_the_wrapper_are_refused() {
    let lab = Lab::new(&[]);
    let id = lab.add(Platform::Claude, "一号");
    lab.add(Platform::Gpt, "二号");
    lab.add(Platform::Gemini, "三号");
    let other = lab.world.dir.join("other x");
    fs::create_dir_all(&other).unwrap();
    for name in ["claude", "codex", "agy"] {
        fs::copy(cmd(), other.join(format!("{name}.exe"))).unwrap();
    }
    // 过一会儿才写，没拦住时看得出来
    let run = |name: &str, mark: &str| {
        let exe = other.join(format!("{name}.exe"));
        format!(
            "\"{}\" /d /c \"ping -n 3 127.0.0.1 >nul & echo x> %IOSWITCH_TEST_LOG%\\{mark}.txt\"",
            exe.display()
        )
    };
    let shim = |file: &Path, lines: &[String]| {
        fs::write(file, format!("@echo off\r\n{}\r\n", lines.join("\r\n"))).unwrap();
    };
    let bin = lab.world.dir.join("bin");
    // npm 装的就是这样从脚本里启动 exe
    let account = "echo claude-own [%CLAUDE_CONFIG_DIR%]>\"%IOSWITCH_TEST_LOG%\\claude-own.txt\"";
    shim(
        &bin.join("claude.cmd"),
        &[
            account.into(),
            run("claude", "inner"),
            run("codex", "inner-codex"),
        ],
    );
    let npx = lab.world.dir.join("npx.cmd");
    shim(&npx, &[run("claude", "npx-claude")]);

    let managed = lab.terminal("cmd");
    let mut plain = lab.plain();
    let mut input = plain.stdin.take().unwrap();
    for name in ["claude", "codex", "agy"] {
        let script = lab.world.dir.join(format!("full-{name}.cmd"));
        for (at, mark) in ["managed", "plain"].into_iter().enumerate() {
            shim(&script, &[run(name, &format!("{mark}-{name}"))]);
            let line = format!(
                "(call \"{}\" && echo ran || echo refused) > {mark}-{name}.txt & echo [end]>> {mark}-{name}.txt",
                script.display()
            );
            if at == 0 {
                type_into(managed, &line);
            } else {
                write!(input, "{line}\r\n").unwrap();
                input.flush().unwrap();
            }
            let shown = lab.said(&format!("{mark}-{name}"));
            assert!(shown.contains("refused"), "{mark} {name}：{shown}");
        }
        // 桌面端没有控制台，借终端的写
        assert!(
            wait_long(|| screen(managed).contains(&format!("请直接敲 {name}"))),
            "没有说明：{}",
            screen(managed)
        );
    }
    let said = fs::read(lab.world.dir.join("plain.log")).unwrap();
    let said = String::from_utf8_lossy(&said).into_owned();
    for name in ["claude", "codex", "agy"] {
        assert!(said.contains(&format!("请直接敲 {name}")), "{said}");
    }
    type_into(managed, "call npx.cmd & echo [end]> npx.txt");
    lab.said("npx");

    type_into(managed, "claude 1 & echo [end]> typed.txt");
    assert_eq!(lab.used("claude-own"), id);
    lab.said("typed");
    assert!(lab.ran("inner"), "直接敲的也拦了");
    for mark in [
        "managed-claude",
        "managed-codex",
        "managed-agy",
        "plain-claude",
        "plain-codex",
        "plain-agy",
        "npx-claude",
        "inner-codex",
    ] {
        assert!(!lab.ran(mark), "{mark} 还是运行了");
    }
    drop(input);
    plain.wait().unwrap();
}
