//! 账号的 ChatGPT 桌面应用。CI 没有装，用同样内核的 Edge 代替，测打开、同时开、停止和换线路。
//! 装了 ChatGPT 的电脑上另跑 `chatgpt_real_`，用没登录的窗口，不碰已登录的。

use std::ffi::OsString;

use ioswitch_desktop_lib::{accounts::Platform, browser::Browser, network::DesktopOptions};
use ioswitch_terminal::{fence, process::Process};

use super::*;

struct Apps {
    // 先停内核和应用，再删临时目录
    core: Arc<Core>,
    profile: String,
    proxy: String,
    world: World,
}

impl Drop for Apps {
    fn drop(&mut self) {
        let _ = self.core.stop();
    }
}

impl Apps {
    fn new(real: bool) -> Self {
        let mut world = World::new();
        world.settings.browser.args = [
            "--ignore-certificate-errors",
            "--window-position=-32000,-32000",
        ]
        .map(OsString::from)
        .into();
        world.settings.browser.policy = ioswitch_terminal::webrtc::Policy::testing(&format!(
            r"Software\IOSwitch-test-{}",
            std::process::id()
        ));
        if real {
            let args = ["--force-renderer-accessibility"].map(OsString::from);
            world.settings.desktop.args = args.into();
        } else {
            world.settings.desktop = DesktopOptions {
                program: Some(Browser::Edge.find().unwrap()),
                args: ["--no-first-run", "--window-position=-32000,-32000"]
                    .map(OsString::from)
                    .into(),
                ..DesktopOptions::default()
            };
        }
        let core = world.open();
        let file = world.dir.join("airport.yaml");
        let nodes = ["出口", "备用"].map(|name| node(name, "socks5", world.port("socks")));
        fs::write(&file, proxies(&nodes)).unwrap();
        let proxy = import_file(&core, &file);
        let profile = core.create_profile("工作", &proxy, "出口").unwrap();
        core.activate(&profile).unwrap();
        Self {
            core,
            profile,
            proxy,
            world,
        }
    }

    fn add(&self, name: &str) -> String {
        self.core
            .add_account(&self.profile, Platform::Gpt, name, Browser::Edge)
            .unwrap()
    }

    fn dir(&self, id: &str) -> PathBuf {
        self.world.dir.join("browsers").join(id)
    }

    /// 用这个账号窗口数据的主进程
    fn roots(&self, id: &str) -> Vec<u32> {
        let mark = format!("--user-data-dir={}", self.dir(id).join("chatgpt").display());
        let all = processes();
        let mine = all.processes().values().filter(|process| {
            let args: Vec<_> = process
                .cmd()
                .iter()
                .map(|arg| arg.to_string_lossy())
                .collect();
            args.iter().any(|arg| *arg == mark)
                && !args.iter().any(|arg| arg.starts_with("--type="))
        });
        mine.map(|process| process.pid().as_u32())
            .filter(|pid| alive(*pid))
            .collect()
    }

    fn open_ones(&self) -> Vec<String> {
        let desktop = self.core.snapshot().manager.desktop;
        let open = desktop.into_iter().filter(|item| item.open);
        open.map(|item| item.account).collect()
    }
}

/// 几个账号同时开，各用各的数据，都带断网标记；再点回到原来的；停一个不影响另一个
#[test]
fn chatgpt_runs_once_per_account_side_by_side() {
    let apps = Apps::new(false);
    let core = &apps.core;
    let (a, b) = (apps.add("一号"), apps.add("二号"));
    let claude = core
        .add_account(&apps.profile, Platform::Claude, "别家", Browser::Edge)
        .unwrap();
    assert!(core.open_desktop(&claude).is_err());
    thread::scope(|scope| {
        for id in [&a, &b] {
            scope.spawn(|| core.open_desktop(id).unwrap());
        }
    });
    let roots = [&a, &b].map(|id| apps.roots(id));
    assert!(roots.iter().all(|found| found.len() == 1), "{roots:?}");
    for root in roots.iter().flatten() {
        assert!(fence::marked(&Process::open_query(*root).unwrap()).unwrap());
    }
    assert!(apps.dir(&a).join("codex-home/config.toml").is_file());
    let mut names = core.running_apps();
    names.sort();
    assert_eq!(names, ["GPT · 一号 ChatGPT", "GPT · 二号 ChatGPT"]);

    core.open_desktop(&a).unwrap();
    assert_eq!(apps.roots(&a), roots[0], "又开了一个");
    core.close_desktop(&a);
    assert_eq!(apps.roots(&a), [0u32; 0]);
    assert_eq!(apps.roots(&b), roots[1]);
    assert_eq!(apps.open_ones(), std::slice::from_ref(&b));

    // 自己退出的，卡片跟着变，留下的程序也收拾掉
    Process::open(roots[1][0]).unwrap().kill(0);
    assert!(wait(|| core.snapshot().manager.desktop.is_empty()));
    core.open_desktop(&b).unwrap();
    core.remove_account(&apps.profile, &b, None).unwrap();
    assert!(!apps.dir(&b).exists());
    assert_eq!(apps.roots(&b), [0u32; 0]);
}

/// 换节点后自动在新线路上重开，换档案和停止后不重开
#[test]
fn chatgpt_reopens_only_after_changing_the_line() {
    let apps = Apps::new(false);
    let core = &apps.core;
    let id = apps.add("主账号");
    core.open_desktop(&id).unwrap();
    let old = apps.roots(&id);
    core.set_line(&apps.profile, &apps.proxy, "备用").unwrap();
    assert!(old.iter().all(|pid| !alive(*pid)), "旧的没有关");
    assert!(wait_long(|| apps.open_ones() == [id.clone()]), "没有重开");
    assert_ne!(apps.roots(&id), old);
    assert!(core.snapshot().web_failures.is_empty());

    let other = core.create_profile("另一个", &apps.proxy, "出口").unwrap();
    core.activate(&other).unwrap();
    assert_eq!(apps.roots(&id), [0u32; 0]);
    core.activate(&apps.profile).unwrap();
    thread::sleep(Duration::from_secs(2));
    assert!(core.snapshot().manager.desktop.is_empty(), "自己重开了");
    core.open_desktop(&id).unwrap();
    core.stop().unwrap();
    assert_eq!(apps.roots(&id), [0u32; 0]);
    let error = core.open_desktop(&id).unwrap_err();
    assert!(error.contains("没有激活的档案"), "{error}");
}

/// 点没登录的窗口里的登录按钮
const SIGN_IN: &str = r#"
param([int]$Id)
Add-Type -AssemblyName UIAutomationClient,UIAutomationTypes
$A=[Windows.Automation.AutomationElement]; $T=[Windows.Automation.TreeScope]
$mine=New-Object Windows.Automation.PropertyCondition($A::ProcessIdProperty,$Id)
$button=New-Object Windows.Automation.PropertyCondition($A::ControlTypeProperty,[Windows.Automation.ControlType]::Button)
$end=(Get-Date).AddSeconds(40)
while((Get-Date) -lt $end){
  foreach($window in $A::RootElement.FindAll($T::Children,$mine)){
    foreach($found in $window.FindAll($T::Descendants,$button)){
      if($found.Current.Name -match 'sign in|log in|登录'){
        $found.GetCurrentPattern([Windows.Automation.InvokePattern]::Pattern).Invoke(); exit 0 } } }
  Start-Sleep -Milliseconds 500 }
[Console]::OutputEncoding=[Text.Encoding]::UTF8
foreach($window in $A::RootElement.FindAll($T::Children,$mine)){
  foreach($found in $window.FindAll($T::Descendants,[Windows.Automation.Condition]::TrueCondition)){ $found.Current.Name } }
exit 1
"#;

/// 真的 ChatGPT，没登录：同时开两个，登录页用账号自己的浏览器经档案打开，再点回到原窗口，停止时正常退出
#[test]
#[ignore = "要装 ChatGPT，会弹出两个窗口"]
fn chatgpt_real_signs_in_through_the_account_browser() {
    let apps = Apps::new(true);
    let core = &apps.core;
    core.set_webrtc_guard(false).unwrap();
    let (a, b) = (apps.add("一号"), apps.add("二号"));
    core.open_desktop(&a).unwrap();
    core.open_desktop(&b).unwrap();
    let roots = [&a, &b].map(|id| apps.roots(id));
    assert!(roots.iter().all(|found| found.len() == 1), "{roots:?}");
    let script = apps.world.dir.join("sign-in.ps1");
    fs::write(&script, format!("\u{feff}{SIGN_IN}")).unwrap();
    let clicked = Command::new("powershell.exe")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(&script)
        .args(["-Id", &roots[0][0].to_string()])
        .output()
        .unwrap();
    let names = String::from_utf8_lossy(&clicked.stdout);
    assert!(
        clicked.status.success(),
        "没有找到登录按钮，窗口上是：{names}"
    );
    assert!(
        wait_long(|| apps.world.saw("socks", "auth.openai.com")),
        "登录页没有经档案打开：{:?}",
        core.snapshot()
            .web_failures
            .iter()
            .map(|item| &item.message)
            .collect::<Vec<_>>()
    );
    let web = core.snapshot().manager.web;
    assert!(web.len() == 1 && web[0].account == a && web[0].open);

    core.open_desktop(&a).unwrap();
    assert_eq!(apps.roots(&a), roots[0]);
    let begin = Instant::now();
    core.close_desktop(&a);
    assert!(begin.elapsed() < Duration::from_secs(4), "没有正常退出");
    assert_eq!(apps.roots(&b), roots[1]);
}
