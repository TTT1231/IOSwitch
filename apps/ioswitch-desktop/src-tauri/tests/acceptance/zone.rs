//! Windows 和终端的时区跟随出口。系统时区用假的代替，不动电脑的设置；终端是真的。

use std::{
    io,
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use ioswitch_desktop_lib::{app::Core, network::Shell};
use ioswitch_terminal::zone::{Clock, Keeper, Setting};

use super::terminal_cli::{
    bash, bash_home, cmd, desktop, read_when_ready, shell_app, type_into, windows_powershell,
    without_proxies,
};
use super::*;

const HOME: &str = "GMT Standard Time";
const TOKYO: &str = "Tokyo Standard Time";
const TAIPEI: &str = "Taipei Standard Time";

/// 依次设过的时区，最后一个是现在的
#[derive(Clone)]
struct Fake(Arc<Mutex<Vec<Setting>>>, Arc<AtomicBool>);

impl Fake {
    fn install(world: &mut World) -> Self {
        let home = Setting {
            key: HOME.into(),
            no_dst: false,
        };
        let fake = Self(Arc::new(Mutex::new(vec![home])), Arc::default());
        world.settings.ip_check = Some(check_plan());
        world.settings.node_rules = false;
        world.settings.zone = Some(Arc::new(Keeper::new(
            world.dir.join("timezone.json"),
            Box::new(fake.clone()),
            None,
        )));
        fake
    }

    fn all(&self) -> Vec<String> {
        let all = self.0.lock().unwrap();
        all.iter().map(|setting| setting.key.clone()).collect()
    }

    /// 用户自己在 Windows 里改
    fn choose(&self, key: &str) {
        self.0.lock().unwrap().push(Setting {
            key: key.into(),
            no_dst: false,
        });
    }

    /// 之后改时区都失败，或恢复正常
    fn refuse(&self, on: bool) {
        self.1.store(on, Ordering::Relaxed);
    }

    fn is(&self, key: &str) -> bool {
        self.all().last().is_some_and(|now| now == key)
    }
}

impl Clock for Fake {
    fn get(&self) -> io::Result<Setting> {
        Ok(self.0.lock().unwrap().last().unwrap().clone())
    }

    fn set(&self, setting: &Setting) -> io::Result<()> {
        if self.1.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        self.0.lock().unwrap().push(setting.clone());
        Ok(())
    }
}

/// 换档案时直接换成新的，停止后复原，关掉开关马上复原。上次没复原的，打开时先复原
#[test]
fn timezone_follows_the_exit_and_is_restored() {
    let mut world = World::new();
    let clock = Fake::install(&mut world);
    let left = world.settings.zone.clone().unwrap();
    left.apply("Asia/Seoul").unwrap();
    let (desktop, a, b) = desktop(&mut world);
    let core: &Core = &desktop.core;
    assert!(wait(|| clock.is(TOKYO)), "{:?}", clock.all());
    assert_eq!(
        clock.all(),
        [HOME, "Korea Standard Time", HOME, TOKYO],
        "打开时没有先复原"
    );
    world.control("check_loc=TW");
    desktop.core.activate(&b).unwrap();
    assert!(wait(|| clock.is(TAIPEI)), "{:?}", clock.all());
    assert_eq!(clock.all()[3..], [TOKYO, TAIPEI], "中间换回去过");
    // 重新检查时沿用
    core.recheck().unwrap();
    assert!(clock.is(TAIPEI));
    core.set_follow_timezone(false).unwrap();
    assert!(clock.is(HOME));
    core.set_follow_timezone(true).unwrap();
    assert!(wait(|| clock.is(TAIPEI)), "{:?}", clock.all());
    // 还在查的时候停止，查到了也不再改
    world.control("check_delay=1000");
    desktop.core.activate(&a).unwrap();
    core.stop().unwrap();
    assert!(clock.is(HOME));
    thread::sleep(Duration::from_secs(2));
    assert!(clock.is(HOME), "停止后又改了：{:?}", clock.all());
    assert!(!world.dir.join("timezone.json").exists());
}

/// 没改成的，界面一直提示，再开一次能改成
#[test]
fn timezone_failure_can_be_retried() {
    let mut world = World::new();
    let clock = Fake::install(&mut world);
    clock.refuse(true);
    let (desktop, _, _) = desktop(&mut world);
    let core = &desktop.core;
    assert!(wait(|| core.snapshot().timezone_failed));
    assert!(core.set_follow_timezone(true).is_err());
    let shown = core.snapshot();
    assert!(shown.follow_timezone && shown.timezone_failed);
    clock.refuse(false);
    core.set_follow_timezone(true).unwrap();
    assert!(clock.is(TOKYO), "{:?}", clock.all());
    assert!(!core.snapshot().timezone_failed);
    core.stop().unwrap();
    assert!(clock.is(HOME));
}

/// 中途被别的软件改掉的，界面看得出来，也不自动改回。再开一次才重新跟随
#[test]
fn timezone_changed_by_others_is_noticed() {
    let mut world = World::new();
    let clock = Fake::install(&mut world);
    let (desktop, _, _) = desktop(&mut world);
    let core = &desktop.core;
    assert!(wait(|| core.snapshot().timezone_matches == Some(true)));
    let other = Setting {
        key: TAIPEI.into(),
        no_dst: false,
    };
    clock.set(&other).unwrap();
    assert_eq!(core.snapshot().timezone_matches, Some(false));
    core.recheck().unwrap();
    assert!(clock.is(TAIPEI), "自动改了回去：{:?}", clock.all());
    clock.refuse(true);
    assert!(core.set_follow_timezone(true).is_err());
    assert!(core.snapshot().timezone_failed);
    clock.refuse(false);
    core.set_follow_timezone(true).unwrap();
    assert!(wait(|| core.snapshot().timezone_matches == Some(true)));
    assert!(clock.is(TOKYO), "{:?}", clock.all());
    clock.set(&other).unwrap();
    core.set_follow_timezone(true).unwrap();
    assert!(clock.is(TOKYO), "没有重新跟随：{:?}", clock.all());
    core.stop().unwrap();
    assert!(clock.is(TAIPEI), "没有换回中途改的：{:?}", clock.all());
    assert_eq!(core.snapshot().timezone_matches, None);
}

/// Windows 已经是节点的时区时，三种受管终端和 `ioswitch -c` 里都没有 `TZ`，用户自己设过的也清掉；
/// Windows 不是节点的时区时，`TZ` 设成节点的；关掉开关后不动用户的
#[test]
fn terminal_cli_timezone_variable_gives_way_to_windows() {
    let mut world = World::new();
    let clock = Fake::install(&mut world);
    // SAFETY: nextest 每个用例一个进程，设置时还没有别的线程读环境
    unsafe { std::env::set_var("TZ", "Europe/Paris") };
    let (desktop, _, _) = desktop(&mut world);
    let core = &desktop.core;
    bash_home(&world, "export TZ=Europe/Rome\n");
    let file = |name: &str| world.dir.join(format!("{name}.txt"));
    let unix = file("bash").display().to_string().replace('\\', "/");
    let to_cmd = |name: &str| format!("echo %TZ%[%IOSWITCH_TZ%]> \"{}\"", file(name).display());
    let open = |shell, program, name: &str, line: &str| {
        let app = shell_app(name, program, &world.dir);
        let network = core.network();
        let pid = network.launch_terminal(&app, shell, None, None).unwrap();
        type_into(pid, line);
        read_when_ready(&file(name), |shown| shown.contains(']'))
    };
    let shown = open(Shell::Cmd, cmd(), "cmd", &to_cmd("cmd"));
    assert_eq!(shown.trim(), "%TZ%[%IOSWITCH_TZ%]");
    assert!(clock.is(TOKYO), "打开终端前没有改好时区");
    // 空的 TZ 会被 Git Bash 当成 UTC，要看到真的没有
    let to_bash = format!("echo \"${{TZ-none}}[$IOSWITCH_TZ]\" > '{unix}'");
    let shown = open(Shell::Bash, bash(), "bash", &to_bash);
    assert_eq!(shown.trim(), "none[]");
    let to_powershell = format!(
        "\"$(Test-Path Env:TZ)$env:TZ[$env:IOSWITCH_TZ]\" | Set-Content -LiteralPath '{}'",
        file("powershell").display()
    );
    let open_powershell = || {
        let program = windows_powershell();
        open(Shell::PowerShell, program, "powershell", &to_powershell)
    };
    assert_eq!(open_powershell().trim(), "False[]");

    let plain = |name: &str| {
        let mut child =
            without_proxies(Command::new(&desktop.cli).arg("-c").current_dir(&world.dir))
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
    assert_eq!(plain("plain").trim(), "%TZ%[%IOSWITCH_TZ%]");

    clock.choose(TAIPEI);
    for name in ["cmd", "bash", "powershell"] {
        fs::remove_file(file(name)).unwrap();
    }
    let shown = open(Shell::Cmd, cmd(), "cmd", &to_cmd("cmd"));
    assert_eq!(shown.trim(), "Asia/Tokyo[%IOSWITCH_TZ%]");
    let shown = open(Shell::Bash, bash(), "bash", &to_bash);
    assert_eq!(shown.trim(), "Asia/Tokyo[]");
    assert_eq!(open_powershell().trim(), "TrueAsia/Tokyo[]");
    assert_eq!(plain("chosen").trim(), "Asia/Tokyo[%IOSWITCH_TZ%]");
    assert!(clock.is(TAIPEI), "改掉了用户自己选的时区");
    core.set_follow_timezone(false).unwrap();
    assert_eq!(plain("off").trim(), "Europe/Paris[%IOSWITCH_TZ%]");
}
