//! 真实窗口里的受管终端：Windows Terminal 的复制标签页和重新启动、mintty、真实按键的 Ctrl+C。
//! 会弹出窗口、抢焦点并发送按键，默认不跑：`pnpm test:rust windows_terminal -- --ignored`。
//! 每次发按键前都确认目标窗口在前台，不在就放弃，免得按键落到别的窗口。

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use ioswitch_desktop_lib::network::{App, Host, Manager, Shell};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, POINT, RECT},
    UI::{
        Input::KeyboardAndMouse::{
            INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_KEYUP,
            KEYEVENTF_UNICODE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEINPUT, SendInput,
            VIRTUAL_KEY, VK_CONTROL, VK_MENU, VK_RETURN, VK_SHIFT,
        },
        WindowsAndMessaging::{
            EnumWindows, GetClassNameW, GetCursorPos, GetForegroundWindow, GetWindowRect,
            GetWindowTextW, IsWindow, SW_RESTORE, SetCursorPos, SetForegroundWindow, ShowWindow,
        },
    },
};

use super::*;

fn key(vk: VIRTUAL_KEY, scan: u16, flags: u32) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn send(inputs: &[INPUT]) {
    // SAFETY: 数组在调用期间有效，结构体大小如实传入
    let sent = unsafe {
        SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            size_of::<INPUT>() as i32,
        )
    };
    assert_eq!(sent as usize, inputs.len(), "按键没有全部发出");
}

/// 一个真实窗口
#[derive(Clone, Copy)]
pub struct Window(pub HWND);

// SAFETY: 窗口句柄只是一个标识
unsafe impl Send for Window {}

impl Window {
    /// 按窗口类和标题里的文字找顶层窗口
    pub fn find(class: &str, title: &str, limit: Duration) -> Option<Self> {
        struct Search<'a> {
            class: &'a str,
            title: &'a str,
            found: HWND,
        }
        unsafe extern "system" fn each(hwnd: HWND, data: LPARAM) -> i32 {
            // SAFETY: data 指向调用方的 Search
            let search = unsafe { &mut *(data as *mut Search) };
            let mut buffer = [0u16; 512];
            // SAFETY: 缓冲区长度如实传入
            let len = unsafe { GetClassNameW(hwnd, buffer.as_mut_ptr(), buffer.len() as i32) };
            if String::from_utf16_lossy(&buffer[..len.max(0) as usize]) != search.class {
                return 1;
            }
            // SAFETY: 同上
            let len = unsafe { GetWindowTextW(hwnd, buffer.as_mut_ptr(), buffer.len() as i32) };
            if String::from_utf16_lossy(&buffer[..len.max(0) as usize]).contains(search.title) {
                search.found = hwnd;
                return 0;
            }
            1
        }
        let end = Instant::now() + limit;
        loop {
            let mut search = Search {
                class,
                title,
                found: std::ptr::null_mut(),
            };
            // SAFETY: 回调只在本次调用期间使用 search
            unsafe { EnumWindows(Some(each), &raw mut search as LPARAM) };
            if !search.found.is_null() {
                return Some(Self(search.found));
            }
            if Instant::now() > end {
                return None;
            }
            thread::sleep(Duration::from_millis(200));
        }
    }

    /// 只截这个窗口所在的区域，排查用
    pub fn capture(self, file: &Path) {
        let mut rect = RECT::default();
        // SAFETY: 输出指针有效
        unsafe { GetWindowRect(self.0, &mut rect) };
        let script = format!(
            "Add-Type -AssemblyName System.Drawing; $b = New-Object Drawing.Bitmap {w},{h}; $g = [Drawing.Graphics]::FromImage($b); $g.CopyFromScreen({x},{y},0,0,$b.Size); $b.Save('{file}')",
            w = rect.right - rect.left,
            h = rect.bottom - rect.top,
            x = rect.left,
            y = rect.top,
            file = file.display()
        );
        let _ = std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-Command", &script])
            .output();
    }

    pub fn exists(self) -> bool {
        // SAFETY: 只查询
        unsafe { IsWindow(self.0) != 0 }
    }

    /// 切到前台。Windows 限制后台进程抢前台，先按一下 Alt 才允许。
    /// 已经在前台就不按：mintty 这类窗口单按 Alt 会进菜单，吞掉后面的按键
    pub fn focus(self) {
        // SAFETY: 只查询
        if unsafe { GetForegroundWindow() } == self.0 {
            return;
        }
        for _ in 0..10 {
            // SAFETY: 只操作窗口的显示和前台
            unsafe {
                ShowWindow(self.0, SW_RESTORE);
                send(&[key(VK_MENU, 0, 0), key(VK_MENU, 0, KEYEVENTF_KEYUP)]);
                SetForegroundWindow(self.0);
            }
            thread::sleep(Duration::from_millis(300));
            // SAFETY: 只查询
            if unsafe { GetForegroundWindow() } == self.0 {
                return;
            }
        }
        panic!("没能把窗口切到前台，放弃发送按键");
    }

    fn ensure_front(self) {
        // SAFETY: 只查询
        assert!(
            unsafe { GetForegroundWindow() } == self.0,
            "目标窗口不在前台，放弃发送按键"
        );
    }

    /// 输入一行文字并回车
    pub fn type_line(self, line: &str) {
        self.focus();
        self.ensure_front();
        let mut inputs = vec![];
        for unit in line.encode_utf16() {
            inputs.push(key(0, unit, KEYEVENTF_UNICODE));
            inputs.push(key(0, unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP));
        }
        inputs.push(key(VK_RETURN, 0, 0));
        inputs.push(key(VK_RETURN, 0, KEYEVENTF_KEYUP));
        send(&inputs);
        thread::sleep(Duration::from_millis(300));
    }

    pub fn enter(self) {
        self.focus();
        self.ensure_front();
        send(&[key(VK_RETURN, 0, 0), key(VK_RETURN, 0, KEYEVENTF_KEYUP)]);
        thread::sleep(Duration::from_millis(300));
    }

    /// 组合键，例如 Ctrl+C、Ctrl+Shift+D
    pub fn chord(self, modifiers: &[VIRTUAL_KEY], letter: char) {
        self.focus();
        self.ensure_front();
        let vk = letter.to_ascii_uppercase() as VIRTUAL_KEY;
        let mut inputs: Vec<INPUT> = modifiers.iter().map(|m| key(*m, 0, 0)).collect();
        inputs.push(key(vk, 0, 0));
        inputs.push(key(vk, 0, KEYEVENTF_KEYUP));
        inputs.extend(modifiers.iter().rev().map(|m| key(*m, 0, KEYEVENTF_KEYUP)));
        send(&inputs);
        thread::sleep(Duration::from_millis(300));
    }

    /// 点窗口左半边的中间，点完鼠标放回原处。`ctrl` 是按着 Ctrl 点
    fn click(self, ctrl: bool) {
        self.focus();
        let button = |flags| INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dwFlags: flags,
                    ..Default::default()
                },
            },
        };
        let (mut rect, mut old) = (RECT::default(), POINT::default());
        // SAFETY: 输出指针有效
        unsafe {
            GetWindowRect(self.0, &mut rect);
            GetCursorPos(&mut old);
        }
        let x = rect.left + (rect.right - rect.left) / 4;
        let y = (rect.top + rect.bottom) / 2;
        if ctrl {
            send(&[key(VK_CONTROL, 0, 0)]);
        }
        // 终端要看到鼠标移过链接，才当成打开
        for step in 0..5 {
            // SAFETY: 只移动鼠标
            unsafe { SetCursorPos(x + step * 4, y) };
            thread::sleep(Duration::from_millis(60));
        }
        self.ensure_front();
        send(&[button(MOUSEEVENTF_LEFTDOWN)]);
        thread::sleep(Duration::from_millis(60));
        send(&[button(MOUSEEVENTF_LEFTUP)]);
        thread::sleep(Duration::from_millis(100));
        if ctrl {
            send(&[key(VK_CONTROL, 0, KEYEVENTF_KEYUP)]);
        }
        // SAFETY: 只移动鼠标
        unsafe { SetCursorPos(old.x, old.y) };
    }
}

pub const CTRL: VIRTUAL_KEY = VK_CONTROL;
pub const SHIFT: VIRTUAL_KEY = VK_SHIFT;

fn wt() -> PathBuf {
    let wt = PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap())
        .join(r"Microsoft\WindowsApps\wt.exe");
    assert!(fs::symlink_metadata(&wt).is_ok(), "需要 Windows Terminal");
    wt
}

fn cli_path(world: &World) -> PathBuf {
    super::terminal_cli::cli(world)
}

/// 当前所有进程，用来找出操作之后新出现的
fn snapshot() -> HashSet<u32> {
    processes()
        .processes()
        .keys()
        .map(|pid| pid.as_u32())
        .collect()
}

struct Spawned {
    pid: u32,
    name: String,
    cmd: String,
    proxy: Option<String>,
}

/// before 之后新出现的进程，带上命令行和 http_proxy
fn spawned_since(before: &HashSet<u32>) -> Vec<Spawned> {
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing()
            .with_cmd(UpdateKind::Always)
            .with_environ(UpdateKind::Always),
    );
    system
        .processes()
        .values()
        .filter(|p| !before.contains(&p.pid().as_u32()))
        .map(|p| Spawned {
            pid: p.pid().as_u32(),
            name: p.name().to_string_lossy().to_lowercase(),
            cmd: p
                .cmd()
                .iter()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join(" "),
            proxy: p.environ().iter().find_map(|item| {
                let item = item.to_string_lossy();
                let (name, value) = item.split_once('=')?;
                name.eq_ignore_ascii_case("http_proxy")
                    .then(|| value.to_string())
            }),
        })
        .collect()
}

fn read_when_ready(path: &Path, limit: Duration) -> Option<String> {
    let end = Instant::now() + limit;
    while Instant::now() < end {
        if let Ok(text) = fs::read_to_string(path)
            && !text.is_empty()
        {
            return Some(text);
        }
        thread::sleep(Duration::from_millis(100));
    }
    None
}

/// Windows Terminal 里的受管终端：
/// - 真实按键 Ctrl+C 只中断前台命令，终端和助手都还在；
/// - 复制标签页、进程退出后按 Enter 重新启动，都不会多出受管终端，也不会有带档案代理的普通页。
#[test]
#[ignore = "会打开 Windows Terminal 窗口并发送按键"]
fn windows_terminal_copies_and_restarts_are_not_managed() {
    let world = World::new();
    let mut settings = world.settings.clone();
    settings.hide_console = false;
    settings.cli = Some(cli_path(&world));
    let manager = Manager::new(settings);
    let at = activate(&manager, &world.profile("A"), &[]);
    let ours = format!("http://127.0.0.1:{}", at.proxy_port);
    let title = format!("ioswitch-wt-{}", std::process::id());
    // 和正式启动一样带上 Cmd 自带的 Windows Terminal 配置
    let host = Host {
        program: wt(),
        args: [
            "-w",
            "new",
            "-p",
            "{0caa0dad-35be-5f56-a8ff-afceeeaa6101}",
            "--title",
            &title,
            "--suppressApplicationTitle",
            "--",
            Host::COMMAND,
        ]
        .map(String::from)
        .to_vec(),
    };
    let app = App {
        name: "Cmd".into(),
        program: PathBuf::from(std::env::var_os("ComSpec").unwrap()),
        args: vec![],
        cwd: Some(world.dir.clone()),
        console: true,
    };
    let shell = manager
        .launch_terminal(&app, Shell::Cmd, Some(&host), None)
        .expect("Windows Terminal 里的终端没有打开");
    let helper = processes()
        .process(Pid::from_u32(shell))
        .and_then(|p| p.parent())
        .map(|p| p.as_u32())
        .unwrap();
    let window = Window::find(
        "CASCADIA_HOSTING_WINDOW_CLASS",
        &title,
        Duration::from_secs(10),
    )
    .expect("找不到 Windows Terminal 窗口");

    // 真实按键的 Ctrl+C：中断 ping，终端还在
    let alive_file = world.dir.join("alive.txt");
    window.type_line("ping -n 60 127.0.0.1 > nul");
    thread::sleep(Duration::from_millis(1500));
    let begun = Instant::now();
    window.chord(&[CTRL], 'c');
    window.type_line(&format!("echo alive > \"{}\"", alive_file.display()));
    let shown = read_when_ready(&alive_file, Duration::from_secs(20));
    println!("Ctrl+C 后用时 {:?}，结果 {shown:?}", begun.elapsed());
    assert!(
        shown.is_some_and(|text| text.contains("alive")),
        "Ctrl+C 没有中断前台命令"
    );
    assert!(alive(shell) && alive(helper), "Ctrl+C 关掉了受管终端");

    // 复制标签页
    let before = snapshot();
    window.chord(&[CTRL, SHIFT], 'd');
    thread::sleep(Duration::from_secs(4));
    let copied = spawned_since(&before);
    for p in &copied {
        println!(
            "复制后新进程 {} {} alive={} proxy={:?} cmd={}",
            p.pid,
            p.name,
            alive(p.pid),
            p.proxy,
            p.cmd
        );
    }
    assert_eq!(manager.state().apps, ["Cmd"], "复制出了受管终端");
    for p in &copied {
        assert_ne!(
            p.proxy.as_deref(),
            Some(ours.as_str()),
            "复制的页带着档案代理：{}",
            p.cmd
        );
        if p.cmd.contains("__helper") {
            assert!(wait(|| !alive(p.pid)), "重放的助手没有退出：{}", p.cmd);
        }
    }

    // 回到受管页，让它以非 0 退出，再按 Enter 重新启动
    window.chord(&[CTRL, VK_MENU], '1');
    window.type_line("exit 3");
    assert!(
        wait(|| !alive(shell) && !alive(helper)),
        "exit 后终端没有退出"
    );
    if let Ok(dir) = std::env::var("IOSWITCH_TEST_SHOTS") {
        thread::sleep(Duration::from_secs(2));
        window.capture(&Path::new(&dir).join("after-exit.png"));
    }
    // 重放的助手一闪而过：按 Enter 之前就开始勤拍快照
    let before = snapshot();
    let watching = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let watcher = {
        let watching = watching.clone();
        let before = before.clone();
        thread::spawn(move || {
            let (mut helpers, mut shells) = (HashSet::new(), HashSet::new());
            while watching.load(std::sync::atomic::Ordering::SeqCst) {
                for entry in ioswitch_terminal::process::snapshot().unwrap() {
                    if before.contains(&entry.pid) {
                        continue;
                    }
                    match entry.name.to_lowercase().as_str() {
                        "ioswitch.exe" => {
                            helpers.insert(entry.pid);
                        }
                        "cmd.exe" => {
                            shells.insert(entry.pid);
                        }
                        _ => {}
                    }
                }
                thread::sleep(Duration::from_millis(2));
            }
            (helpers, shells)
        })
    };
    window.enter();
    if let Ok(dir) = std::env::var("IOSWITCH_TEST_SHOTS") {
        thread::sleep(Duration::from_secs(1));
        window.capture(&Path::new(&dir).join("after-enter.png"));
    }
    thread::sleep(Duration::from_secs(3));
    watching.store(false, std::sync::atomic::Ordering::SeqCst);
    let (helpers, shells) = watcher.join().unwrap();
    println!("重启后出现的助手 {helpers:?}，Cmd {shells:?}");
    assert!(!helpers.is_empty(), "按 Enter 没有重新启动");
    assert!(helpers.iter().all(|pid| !alive(*pid)), "重放的助手没有退出");
    assert!(
        shells.iter().all(|pid| !alive(*pid)),
        "重启出了 Cmd：{shells:?}"
    );
    assert!(manager.state().apps.is_empty(), "重启出了受管终端");

    manager.stop().unwrap();
    // 关掉测试开的标签页。Ctrl+Shift+W 可能被别的软件占成全局快捷键，不用它：
    // 已退出的标签页按 Ctrl+D，复制出来的普通 Cmd 输入 exit
    window.chord(&[CTRL], 'd');
    thread::sleep(Duration::from_millis(700));
    if window.exists() {
        window.type_line("exit");
    }
    assert!(
        wait(|| !window.exists()),
        "测试开的 Windows Terminal 窗口没有关掉"
    );
}

/// 设置里把「其他」终端程序选成 Git 自带的 mintty：受管 Git Bash 能打开、带档案代理；
/// 启动脚本还在跑时按真实的 Ctrl+C 结束本次启动；放行后 Ctrl+C 只中断前台命令
#[test]
#[ignore = "会打开 mintty 窗口并发送按键"]
fn windows_terminal_mintty_runs_a_managed_git_bash() {
    let world = World::new();
    let mut settings = world.settings.clone();
    settings.hide_console = false;
    settings.cli = Some(cli_path(&world));
    let manager = Manager::new(settings);
    let at = activate(&manager, &world.profile("A"), &[]);
    let bash = ioswitch_desktop_lib::app::git_bash().expect("需要 Git Bash");
    let mintty = bash
        .parent()
        .and_then(Path::parent)
        .map(|root| root.join(r"usr\bin\mintty.exe"))
        .filter(|path| path.is_file())
        .expect("需要 mintty");
    let home = world.dir.join("home");
    fs::create_dir_all(&home).unwrap();
    let unix = |path: &Path| path.display().to_string().replace('\\', "/");
    let started = world.dir.join("started.txt");
    let open = |title: &str, profile: &str| {
        fs::write(home.join(".bash_profile"), profile).unwrap();
        // SAFETY: nextest 每个用例一个进程
        unsafe { std::env::set_var("HOME", &home) };
        let host = Host {
            program: mintty.clone(),
            args: vec!["-t".into(), title.into()],
        };
        let app = App {
            name: "Git Bash".into(),
            program: bash.clone(),
            args: vec![],
            cwd: Some(world.dir.clone()),
            console: true,
        };
        let manager = &manager;
        thread::scope(|scope| {
            let launching = scope
                .spawn(|| manager.launch_terminal(&app, Shell::Bash, Some(&host), Some("US01")));
            let window = Window::find("mintty", title, Duration::from_secs(20));
            (launching.join().unwrap(), window)
        })
    };

    // 正常打开：启动脚本第一行就有档案代理
    let first = world.dir.join("first.txt");
    let (opened, window) = open(
        &format!("ioswitch-mintty-{}", std::process::id()),
        &format!("env > '{}'\n", unix(&first)),
    );
    println!("mintty 打开结果：{opened:?}");
    let shell = opened.expect("mintty 里的受管 Git Bash 没有打开");
    let window = window.expect("找不到 mintty 窗口");
    let dump = fs::read_to_string(&first).unwrap_or_default();
    assert!(
        dump.contains(&format!("http_proxy=http://127.0.0.1:{}", at.proxy_port)),
        "启动脚本第一行没有档案代理：{dump}"
    );
    assert_eq!(manager.state().apps, ["Git Bash"]);

    // 放行后：真实按键 Ctrl+C 中断前台命令，终端还在
    let alive_file = world.dir.join("alive.txt");
    let shot = |name: &str| {
        if let Ok(dir) = std::env::var("IOSWITCH_TEST_SHOTS") {
            window.capture(&Path::new(&dir).join(name));
        }
    };
    shot("mintty-open.png");
    window.type_line("sleep 60");
    thread::sleep(Duration::from_millis(1500));
    shot("mintty-sleep.png");
    let begun = Instant::now();
    window.chord(&[CTRL], 'c');
    thread::sleep(Duration::from_millis(500));
    shot("mintty-ctrl-c.png");
    window.type_line(&format!("echo alive > '{}'", unix(&alive_file)));
    let shown = read_when_ready(&alive_file, Duration::from_secs(20));
    println!(
        "mintty 放行后 Ctrl+C 用时 {:?}，结果 {shown:?}",
        begun.elapsed()
    );
    assert!(shown.is_some(), "Ctrl+C 没有中断前台命令");
    assert!(alive(shell), "Ctrl+C 关掉了受管终端");
    manager.stop().unwrap();
    assert!(wait(|| !window.exists()), "停档后 mintty 窗口没有关");

    // 放行前：启动脚本卡着时按 Ctrl+C，这次不打开
    activate(&manager, &world.profile("A"), &[]);
    let title = format!("ioswitch-mintty-wait-{}", std::process::id());
    let profile = format!("cat /proc/$$/winpid > '{}'\nsleep 30\n", unix(&started));
    let manager_ref = &manager;
    let outcome = thread::scope(|scope| {
        fs::write(home.join(".bash_profile"), &profile).unwrap();
        let host = Host {
            program: mintty.clone(),
            args: vec!["-t".into(), title.clone()],
        };
        let app = App {
            name: "Git Bash".into(),
            program: bash.clone(),
            args: vec![],
            cwd: Some(world.dir.clone()),
            console: true,
        };
        let launching =
            scope.spawn(move || manager_ref.launch_terminal(&app, Shell::Bash, Some(&host), None));
        let window =
            Window::find("mintty", &title, Duration::from_secs(20)).expect("找不到 mintty 窗口");
        read_when_ready(&started, Duration::from_secs(20)).expect("启动脚本没有开始");
        let begun = Instant::now();
        window.chord(&[CTRL], 'c');
        let result = launching.join().unwrap();
        println!("mintty 放行前 Ctrl+C 后 {:?}：{result:?}", begun.elapsed());
        (result, begun.elapsed(), window)
    });
    assert!(outcome.0.is_err(), "放行前 Ctrl+C 后仍报告打开成功");
    assert!(
        outcome.1 < Duration::from_secs(15),
        "Ctrl+C 没有及时结束启动"
    );
    assert!(
        wait(|| !outcome.2.exists()),
        "放行前中断后 mintty 窗口没有关"
    );
    assert!(manager.state().apps.is_empty());
    manager.stop().unwrap();
}

/// 点击受管终端窗口里的链接，日常浏览器不能运行，网址交给 IOSwitch。电脑上有哪种窗口就测哪种，
/// 启动参数和正式打开时一样；控制台窗口里的链接不能点。
/// 用的是不存在的域名，没拦住时日常浏览器也打不开什么
#[test]
#[ignore = "会打开电脑上的各种终端窗口，移动鼠标并点击"]
fn windows_terminal_clicked_links_are_taken_over() {
    use terminals::Window as Kind;
    let world = World::new();
    let mut settings = world.settings.clone();
    settings.hide_console = false;
    settings.cli = Some(cli_path(&world));
    let manager = Manager::new(settings);
    let taken: std::sync::Arc<std::sync::Mutex<Vec<String>>> = Default::default();
    let log = taken.clone();
    manager.set_linker(std::sync::Arc::new(move |url: &str| {
        log.lock().unwrap().push(url.into());
    }));
    activate(&manager, &world.profile("A"), &[]);
    let finder = Finder::new();
    let comspec = PathBuf::from(std::env::var_os("ComSpec").unwrap());
    let bash = ioswitch_desktop_lib::app::git_bash().expect("需要 Git Bash");
    let in_cmd = finder.windows(ShellId::Cmd, None);
    let in_bash = finder.windows(ShellId::GitBash, Some(&bash));
    let mintty = in_bash.into_iter().filter(|x| x.window == Kind::Mintty);
    let cases = in_cmd
        .into_iter()
        .map(|found| (found, Shell::Cmd, &comspec))
        .chain(mintty.map(|found| (found, Shell::Bash, &bash)));
    for (found, shell, program) in cases {
        let kind = found.window;
        // WezTerm 和 Alacritty 直接点就打开，不用按 Ctrl
        let (class, ctrl) = match kind {
            Kind::WindowsTerminal => ("CASCADIA_HOSTING_WINDOW_CLASS", true),
            Kind::Mintty => ("mintty", true),
            Kind::Wezterm => ("org.wezfurlong.wezterm", false),
            Kind::Alacritty => ("Window Class", false),
            Kind::Console | Kind::Custom => continue,
        };
        let name = kind.name();
        let node = format!("link{}", std::process::id());
        // WezTerm 不能固定标题，只能按窗口类找
        let title = if kind == Kind::Wezterm { "" } else { &node };
        assert!(
            Window::find(class, title, Duration::ZERO).is_none(),
            "先关掉已经开着的 {name}"
        );
        let url = format!("https://{kind:?}.clicked.test/login?a=1&b=2").to_lowercase();
        // 每一行都是这个网址，点哪一行都行
        fs::write(world.dir.join("link.txt"), format!("{url}\r\n").repeat(60)).unwrap();
        let host = terminals::host(found, ShellId::from_kind(shell), program, Some(&node), "");
        let app = App {
            name: name.into(),
            program: program.clone(),
            args: vec![],
            cwd: Some(world.dir.clone()),
            console: true,
        };
        manager
            .launch_terminal(&app, shell, host.as_ref(), None)
            .unwrap_or_else(|error| panic!("{name} 没有打开：{error}"));
        let window = Window::find(class, title, Duration::from_secs(10))
            .unwrap_or_else(|| panic!("找不到 {name} 的窗口"));
        window.type_line(match shell {
            Shell::Bash => "cat link.txt",
            _ => "type link.txt",
        });
        thread::sleep(Duration::from_secs(1));
        let before = snapshot();
        // 浏览器把网址交给已经开着的窗口后马上退出，边等边记。启动过却没交给 IOSwitch 就是漏了；
        // 没启动过是没点中，例如有人正好在动鼠标，再点一次
        let mut browsers = HashSet::new();
        let mut got = false;
        for _ in 0..3 {
            window.click(ctrl);
            got = wait(|| {
                for process in ioswitch_terminal::process::snapshot().unwrap() {
                    let file = process.name.to_lowercase();
                    let browser = ["chrome.exe", "msedge.exe"].contains(&file.as_str());
                    if browser && !before.contains(&process.pid) {
                        browsers.insert((process.pid, file, process.parent));
                    }
                }
                !taken.lock().unwrap().is_empty()
            });
            if got || !browsers.is_empty() {
                break;
            }
            println!("{name} 没点中，再点一次");
        }
        if let Ok(dir) = std::env::var("IOSWITCH_TEST_SHOTS") {
            window.capture(&Path::new(&dir).join(format!("link-{kind:?}.png")));
        }
        assert!(
            got,
            "{name} 里点击的链接没有交给 IOSwitch，启动过的浏览器：{browsers:?}"
        );
        thread::sleep(Duration::from_secs(1));
        assert_eq!(*taken.lock().unwrap(), std::slice::from_ref(&url), "{name}");
        let left: Vec<String> = spawned_since(&before)
            .into_iter()
            .filter(|p| p.cmd.contains("clicked.test") && alive(p.pid))
            .map(|p| p.cmd)
            .collect();
        assert!(left.is_empty(), "{name} 的日常浏览器还在运行：{left:?}");
        println!("{name} 拦下了点击的链接");
        taken.lock().unwrap().clear();
    }
    manager.stop().unwrap();
}
