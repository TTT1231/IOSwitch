//! Windows 弹的「你要如何打开」。选择框和选中的浏览器都用改了名字的 Cmd 代替，不开窗口；
//! 选中的浏览器真的运行起来就留下一个文件。

use ioswitch_terminal::{fence, process::spawn_app};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

use super::{
    terminal_cli::{Desktop, cmd, desktop},
    *,
};

const URL: &str = "https://claude.ai/oauth/authorize?a=1";

struct Chooser {
    // 先停内核，再删临时目录
    desktop: Desktop,
    world: World,
}

impl Chooser {
    /// 弹出后过两秒替用户选 `browser`，用它打开 [`URL`]
    fn new(browser: &str) -> Self {
        let mut world = World::new();
        let (desktop, ..) = desktop(&mut world);
        let dir = world.dir.display().to_string();
        for name in ["OpenWith.exe", browser] {
            fs::copy(cmd(), world.dir.join(name)).unwrap();
        }
        let page = "@ping -n 2 127.0.0.1 > nul\r\n@echo %1 > \"%~dp0ran.txt\"\r\n";
        fs::write(world.dir.join("page.cmd"), page).unwrap();
        let pick = format!(
            "@ping -n 3 127.0.0.1 > nul\r\n@\"{dir}\\{browser}\" /d /c \"{dir}\\page.cmd\" {URL}\r\n"
        );
        fs::write(world.dir.join("pick.cmd"), pick).unwrap();
        desktop.core.watch_outside();
        // 开始看着之前就有的选择框不管
        thread::sleep(Duration::from_millis(500));
        Self { desktop, world }
    }

    fn program(&self) -> PathBuf {
        self.world.dir.join("OpenWith.exe")
    }

    fn script(&self) -> PathBuf {
        self.world.dir.join("pick.cmd")
    }

    fn ran(&self) -> bool {
        self.world.dir.join("ran.txt").exists()
    }

    fn asked(&self) -> Option<String> {
        self.desktop.core.snapshot().link.map(|link| link.host)
    }

    /// 受管的程序弹的选择框带断网标记，但不在它的作业里
    fn assert_handed_over(&self) {
        let args = ["/d".into(), "/c".into(), self.script().into()];
        let env: Vec<_> = std::env::vars_os().collect();
        let mut asking = spawn_app(&self.program(), &args, &env).unwrap();
        assert!(fence::marked(&asking.process).unwrap());
        asking.resume().unwrap();
        assert!(
            wait(|| self.asked().as_deref() == Some("claude.ai")),
            "没有拦下选好的浏览器"
        );
        thread::sleep(Duration::from_secs(2));
        assert!(!self.ran(), "选好的浏览器运行了");
    }
}

#[test]
fn chooser_of_a_managed_program_hands_the_page_over() {
    Chooser::new("msedge.exe").assert_handed_over();
}

/// 选的不是默认浏览器，也不是 Chrome 和 Edge
#[test]
fn chooser_hands_the_page_over_from_any_browser() {
    Chooser::new("another-browser.exe").assert_handed_over();
}

/// 用户在别处点链接弹的不管
#[test]
fn chooser_opened_elsewhere_is_left_alone() {
    let chooser = Chooser::new("msedge.exe");
    let mut asking = Command::new(chooser.program())
        .args(["/d", "/c"])
        .arg(chooser.script())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .unwrap();
    assert!(wait(|| chooser.ran()), "选好的浏览器没有运行");
    asking.wait().unwrap();
    assert_eq!(chooser.asked(), None);
}
