//! 语言跟随出口。Windows 的语言用假的代替，不动电脑的设置；终端是真的。

use std::{
    io,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use ioswitch_desktop_lib::network::Shell;
use ioswitch_terminal::language::{Keeper, Locale, Setting};

use super::terminal_cli::{
    bash, bash_home, cmd, desktop, read_when_ready, shell_app, type_into, windows_powershell,
};
use super::*;

#[derive(Clone)]
struct Fake(Arc<Mutex<Vec<Setting>>>, Arc<AtomicBool>);

fn home() -> Setting {
    let tags = |list: &[&str]| Some(list.iter().map(|tag| (*tag).into()).collect());
    Setting {
        preferred: tags(&["zh-Hans-CN", "en-US"]),
        display: tags(&["zh-CN"]),
        format: Some("zh-CN".into()),
        formats: [("sCurrency".into(), "¥".into())].into(),
        ..Setting::default()
    }
}

impl Fake {
    fn install(world: &mut World) -> Self {
        let fake = Self(Arc::new(Mutex::new(vec![home()])), Arc::default());
        world.settings.ip_check = Some(check_plan());
        world.settings.node_rules = false;
        world.settings.language = Some(Arc::new(Keeper::new(
            world.dir.join("language.json"),
            Box::new(fake.clone()),
            None,
        )));
        fake
    }

    /// 依次排在最前的首选语言
    fn all(&self) -> Vec<String> {
        let all = self.0.lock().unwrap();
        let first = |setting: &Setting| setting.preferred.as_ref().unwrap()[0].clone();
        all.iter().map(first).collect()
    }

    fn currency(&self) -> String {
        self.0.lock().unwrap().last().unwrap().formats["sCurrency"].clone()
    }

    fn is(&self, language: &str) -> bool {
        self.all().last().is_some_and(|now| now == language)
    }

    fn restored(&self) -> bool {
        self.0.lock().unwrap().last() == Some(&home())
    }
}

impl Locale for Fake {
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

    fn installed(&self) -> Vec<String> {
        vec!["zh-CN".into()]
    }

    fn current(&self) -> Vec<String> {
        vec!["zh-CN".into()]
    }
}

/// 打开开关才改；换档案时直接换成新的，停止或关掉开关后复原。上次没复原的，打开时先复原
#[test]
fn system_language_follows_the_exit_only_when_asked() {
    let mut world = World::new();
    let fake = Fake::install(&mut world);
    let left = world.settings.language.clone().unwrap();
    left.apply("ko-KR").unwrap();
    let (desktop, a, b) = desktop(&mut world);
    let core = &desktop.core;
    assert!(fake.restored(), "打开时没有先复原：{:?}", fake.all());
    // 等检查有了结果，确认默认不改
    assert_eq!(core.network().language(), Some("ja-JP"));
    assert!(!core.snapshot().follow_system_language);
    assert!(fake.restored(), "没打开开关就改了：{:?}", fake.all());

    core.set_follow_system_language(true).unwrap();
    assert!(wait(|| fake.is("ja-JP")), "{:?}", fake.all());
    let before = fake.all().len();
    world.control("check_loc=TW");
    core.activate(&b).unwrap();
    assert!(wait(|| fake.is("zh-Hant-TW")), "{:?}", fake.all());
    assert_eq!(fake.all().len(), before + 1, "中间换回去过");
    assert_eq!(fake.currency(), "NT$");
    core.set_follow_system_language(false).unwrap();
    assert!(fake.restored());
    core.set_follow_system_language(true).unwrap();
    assert!(wait(|| fake.is("zh-Hant-TW")), "{:?}", fake.all());
    // 还在查的时候停止，查到了也不再改
    world.control("check_delay=1000");
    core.activate(&a).unwrap();
    core.stop().unwrap();
    assert!(fake.restored());
    thread::sleep(Duration::from_secs(2));
    assert!(fake.restored(), "停止后又改了：{:?}", fake.all());
    assert!(!world.dir.join("language.json").exists());
}

/// 没改成的，界面一直提示，再开一次能改成
#[test]
fn system_language_failure_can_be_retried() {
    let mut world = World::new();
    let fake = Fake::install(&mut world);
    let (desktop, _, _) = desktop(&mut world);
    let core = &desktop.core;
    assert_eq!(core.network().language(), Some("ja-JP"));
    fake.1.store(true, Ordering::Relaxed);
    assert!(core.set_follow_system_language(true).is_err());
    assert!(!core.snapshot().follow_system_language, "没改成却打开了");
    fake.1.store(false, Ordering::Relaxed);
    core.set_follow_system_language(true).unwrap();
    assert!(fake.is("ja-JP"), "{:?}", fake.all());
    let shown = core.snapshot();
    assert!(shown.follow_system_language && !shown.system_language_failed);
    core.stop().unwrap();
    assert!(fake.restored());
}

/// 三种受管终端里的 `LANG` 都是节点的，用户自己设过的也换掉；关掉开关后不动用户的
#[test]
fn terminal_cli_language_variable_is_the_exit_one() {
    let mut world = World::new();
    let fake = Fake::install(&mut world);
    // SAFETY: nextest 每个用例一个进程，设置时还没有别的线程读环境
    unsafe { std::env::set_var("LANG", "zh_CN.UTF-8") };
    let (desktop, _, _) = desktop(&mut world);
    let core = &desktop.core;
    bash_home(&world, "export LANG=zh_CN.UTF-8\n");
    let file = |name: &str| world.dir.join(format!("{name}.txt"));
    let open = |shell, program, name: &str, line: &str| {
        let app = shell_app(name, program, &world.dir);
        let pid = (core.network())
            .launch_terminal(&app, shell, None, None)
            .unwrap();
        type_into(pid, line);
        read_when_ready(&file(name), |shown| shown.contains(']'))
    };
    let to_cmd = |name: &str| {
        let file = file(name);
        format!("echo %LANG%[%IOSWITCH_LANG%]> \"{}\"", file.display())
    };
    let shown = open(Shell::Cmd, cmd(), "cmd", &to_cmd("cmd"));
    assert_eq!(shown.trim(), "ja_JP.UTF-8[%IOSWITCH_LANG%]");
    let unix = file("bash").display().to_string().replace('\\', "/");
    let line = format!("echo \"$LANG[$IOSWITCH_LANG]\" > '{unix}'");
    let shown = open(Shell::Bash, bash(), "bash", &line);
    assert_eq!(shown.trim(), "ja_JP.UTF-8[]");
    let line = format!(
        "\"$env:LANG[$env:IOSWITCH_LANG]\" | Set-Content -LiteralPath '{}'",
        file("powershell").display()
    );
    let shown = open(Shell::PowerShell, windows_powershell(), "powershell", &line);
    assert_eq!(shown.trim(), "ja_JP.UTF-8[]");
    core.set_follow_language(false).unwrap();
    let shown = open(Shell::Cmd, cmd(), "off", &to_cmd("off"));
    assert_eq!(shown.trim(), "zh_CN.UTF-8[%IOSWITCH_LANG%]");
    assert!(fake.restored(), "终端改了 Windows 的语言");
}
