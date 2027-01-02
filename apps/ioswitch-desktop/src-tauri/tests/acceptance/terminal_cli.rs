//! 受管终端和 `ioswitch` 命令的本机集成用例。真实 Mihomo、真实 ioswitch.exe、
//! 隐藏控制台里的真实 Cmd、Git Bash 和 Windows PowerShell。
//! 往终端里输入命令走控制台的真实输入路径（WriteConsoleInput），结果由命令写进临时文件。
//! 需要 IOSWITCH_CLI 指向本轮构建的 ioswitch.exe，`pnpm test:rust` 会先构建它。

use std::{
    os::windows::{io::AsRawHandle, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use ioswitch_desktop_lib::{
    accounts::Platform,
    app::Core,
    browser::Browser,
    ipc,
    network::{App, Host, Settings, Shell},
};
use ioswitch_terminal::fence::{Fence, Problem};
use windows_sys::Win32::System::Console::{
    CTRL_BREAK_EVENT, CTRL_C_EVENT, GenerateConsoleCtrlEvent, INPUT_RECORD, KEY_EVENT,
    LEFT_CTRL_PRESSED, WriteConsoleInputW,
};

pub use super::console::type_into;
use super::console::{attach, detach, screen};
use super::*;

/// 本轮构建的 ioswitch.exe，复制到用例自己的目录，按桌面端的布局放在 cli 子目录
pub fn cli(world: &World) -> PathBuf {
    let built = PathBuf::from(
        std::env::var("IOSWITCH_CLI").expect("未设置 IOSWITCH_CLI，请用 pnpm test:rust 运行"),
    );
    assert!(built.is_file(), "找不到 ioswitch.exe：{}", built.display());
    let dir = world.dir.join("cli");
    fs::create_dir_all(&dir).unwrap();
    let copy = dir.join("ioswitch.exe");
    fs::copy(&built, &copy).unwrap();
    // 终端用的 ssh、scp 和 sftp，和构建时一样由它自己生成
    let made = Command::new(&copy)
        .arg("__shims")
        .arg(dir.join("ssh"))
        .creation_flags(NO_WINDOW)
        .status()
        .unwrap();
    assert!(made.success());
    copy
}

/// 桌面端的管道。终端里的 ioswitch 从环境变量找到它：测试构建才认这两个变量
pub struct Desktop {
    pub core: Arc<Core>,
    server: Option<ipc::Server>,
    pub cli: PathBuf,
}

impl Desktop {
    /// 命令行连不上它，档案还在运行
    pub fn close(&mut self) {
        if let Some(server) = self.server.take() {
            server.stop();
        }
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        self.close();
        self.core.shutdown();
    }
}

fn pipe_name() -> String {
    format!(
        "{}-test-desktop-{}",
        ioswitch_terminal::pipe::default_name().unwrap(),
        ioswitch_terminal::protocol::ticket()
    )
}

/// 两个档案 A、B 共用一个模拟节点，激活 A，打开本地管道
pub fn desktop(world: &mut World) -> (Desktop, String, String) {
    let cli = cli(world);
    world.settings.cli = Some(cli.clone());
    let source = world.dir.join("nodes.yaml");
    fs::write(
        &source,
        format!(
            "proxies:\n  - {{name: 🇺🇸 美国01, type: socks5, server: 127.0.0.1, port: {}}}\n",
            world.port("socks")
        ),
    )
    .unwrap();
    let core = Core::open(
        world.dir.clone(),
        Some(source),
        Some(world.dir.clone()),
        world.settings.clone(),
    )
    .unwrap();
    let proxy = core.snapshot().proxies[0].id.clone();
    let a = core.create_profile("档案 A", &proxy, "🇺🇸 美国01").unwrap();
    let b = core.create_profile("档案 B", &proxy, "🇺🇸 美国01").unwrap();
    core.activate(&a).unwrap();
    let name = pipe_name();
    // SAFETY: nextest 每个用例一个进程，设置时还没有别的线程读环境
    unsafe {
        std::env::set_var("IOSWITCH_PIPE", &name);
        std::env::set_var("IOSWITCH_DESKTOP", std::env::current_exe().unwrap());
        // 电脑上装了什么不影响用例
        std::env::set_var("IOSWITCH_SAVED_PATH", "");
    }
    let server = ipc::start(
        core.clone(),
        ipc::Options {
            name,
            cli: cli.clone(),
        },
    )
    .unwrap();
    (
        Desktop {
            core,
            server: Some(server),
            cli,
        },
        a,
        b,
    )
}

/// 控制台程序不开窗口
const NO_WINDOW: u32 = windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

/// 去掉测试进程自己带的各种代理变量，Windows 上按名字不分大小写去掉。
/// 也让控制台程序不开窗口
pub fn without_proxies(command: &mut Command) -> &mut Command {
    command.creation_flags(NO_WINDOW);
    for name in ioswitch_terminal::env::SET
        .iter()
        .chain(ioswitch_terminal::env::CLEARED.iter())
        .chain(["IOSWITCH_CONNECTION"].iter())
    {
        command.env_remove(name);
    }
    command
}

fn run_cli(cli: &Path, args: &[&str], cwd: &Path) -> Output {
    without_proxies(Command::new(cli).args(args).current_dir(cwd))
        .creation_flags(NO_WINDOW)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

pub fn read_when_ready(path: &Path, done: impl Fn(&str) -> bool) -> String {
    // 平时几秒就写完，CI 的机器忙时超过 20 秒
    let end = Instant::now() + Duration::from_secs(60);
    loop {
        let shown = fs::read(path).map(|bytes| text(&bytes)).unwrap_or_default();
        if done(&shown) {
            return shown;
        }
        assert!(Instant::now() < end, "{} 没有写完：{shown}", path.display());
        thread::sleep(Duration::from_millis(100));
    }
}

/// 怎么打断终端
#[derive(Clone, Copy, Debug)]
enum Interrupt {
    /// 往控制台输入里写一个 Ctrl+C 按键。注意：这样写进去的按键只有在有程序读控制台输入时
    /// 才会变成中断（Git Bash 跑启动脚本时会读）；用户真按键由控制台直接转成中断，
    /// 在真实窗口的用例里用 SendInput 验
    Key,
    /// 控制台事件，绕过输入模式，验证事件回调
    CtrlC,
    CtrlBreak,
}

fn interrupt(pid: u32, how: Interrupt) {
    match how {
        Interrupt::Key => press_ctrl_c(pid),
        Interrupt::CtrlC => signal(pid, CTRL_C_EVENT),
        Interrupt::CtrlBreak => signal(pid, CTRL_BREAK_EVENT),
    }
}

fn press_ctrl_c(pid: u32) {
    attach(pid);
    let input = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("CONIN$")
        .unwrap();
    let records: Vec<INPUT_RECORD> = [1, 0]
        .into_iter()
        .map(|down| {
            // SAFETY: INPUT_RECORD 全零是有效值，再按键盘事件填写
            let mut record: INPUT_RECORD = unsafe { std::mem::zeroed() };
            record.EventType = KEY_EVENT as u16;
            // SAFETY: 写入联合体里的键盘事件
            unsafe {
                let key = &mut record.Event.KeyEvent;
                key.bKeyDown = down;
                key.wRepeatCount = 1;
                key.wVirtualKeyCode = 0x43;
                key.wVirtualScanCode = 0x2E;
                key.uChar.UnicodeChar = 0x03;
                key.dwControlKeyState = LEFT_CTRL_PRESSED;
            }
            record
        })
        .collect();
    let mut written = 0;
    // SAFETY: 句柄是控制台输入，记录数组在调用期间有效
    let ok = unsafe {
        WriteConsoleInputW(
            input.as_raw_handle(),
            records.as_ptr(),
            records.len() as u32,
            &mut written,
        )
    };
    assert!(ok != 0, "输入失败：{}", std::io::Error::last_os_error());
    thread::sleep(Duration::from_millis(300));
    detach();
}

/// 在终端的控制台里产生 Ctrl+C 或 Ctrl+Break 事件
fn signal(pid: u32, event: u32) {
    attach(pid);
    // SAFETY: 发给共用这个控制台的全部进程，本测试进程已忽略
    unsafe { GenerateConsoleCtrlEvent(event, 0) };
    thread::sleep(Duration::from_millis(300));
    detach();
}

/// 在隐藏的新控制台里启动程序，标准输入输出就是这个控制台。返回进程句柄
fn spawn_hidden_console(line: &str, cwd: &Path) -> std::os::windows::io::OwnedHandle {
    use std::os::windows::{ffi::OsStrExt, io::FromRawHandle};
    use windows_sys::Win32::{
        Foundation::CloseHandle,
        System::Threading::{
            CREATE_NEW_CONSOLE, CreateProcessW, PROCESS_INFORMATION, STARTF_USESHOWWINDOW,
            STARTUPINFOW,
        },
        UI::WindowsAndMessaging::SW_HIDE,
    };
    let mut command: Vec<u16> = line.encode_utf16().chain(Some(0)).collect();
    let dir: Vec<u16> = cwd.as_os_str().encode_wide().chain(Some(0)).collect();
    let startup = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        dwFlags: STARTF_USESHOWWINDOW,
        wShowWindow: SW_HIDE as u16,
        ..Default::default()
    };
    let mut info = PROCESS_INFORMATION::default();
    // SAFETY: 缓冲区都以 0 结尾，在调用期间有效
    let ok = unsafe {
        CreateProcessW(
            std::ptr::null(),
            command.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            CREATE_NEW_CONSOLE,
            std::ptr::null(),
            dir.as_ptr(),
            &startup,
            &mut info,
        )
    };
    assert!(ok != 0, "启动失败：{}", std::io::Error::last_os_error());
    // SAFETY: 句柄由 CreateProcessW 创建，线程句柄不再需要
    unsafe {
        CloseHandle(info.hThread);
        std::os::windows::io::OwnedHandle::from_raw_handle(info.hProcess)
    }
}

pub fn shell_app(name: &str, program: PathBuf, cwd: &Path) -> App {
    App {
        name: name.into(),
        program,
        args: vec![],
        cwd: Some(cwd.to_owned()),
        console: true,
    }
}

pub fn cmd() -> PathBuf {
    PathBuf::from(std::env::var_os("ComSpec").unwrap())
}

pub fn windows_powershell() -> PathBuf {
    PathBuf::from(std::env::var_os("SystemRoot").unwrap())
        .join(r"System32\WindowsPowerShell\v1.0\powershell.exe")
}

pub fn bash() -> PathBuf {
    ioswitch_desktop_lib::app::git_bash().expect("需要 Git Bash")
}

/// Git Bash 用临时 HOME 放用户配置，日常的配置不受影响
pub fn bash_home(world: &World, profile: &str) -> PathBuf {
    let home = world.dir.join("home");
    fs::create_dir_all(&home).unwrap();
    fs::write(home.join(".bash_profile"), profile).unwrap();
    // SAFETY: 同上，桌面端把自己的环境交给窗口助手
    unsafe { std::env::set_var("HOME", &home) };
    home
}

fn env_value<'a>(dump: &'a str, key: &str) -> Option<&'a str> {
    dump.lines().find_map(|line| {
        let (name, value) = line.split_once('=')?;
        name.eq_ignore_ascii_case(key).then_some(value.trim_end())
    })
}

fn assert_proxy_env(dump: &str, port: u16, who: &str) {
    let proxy = format!("http://127.0.0.1:{port}");
    assert_eq!(
        env_value(dump, "http_proxy"),
        Some(proxy.as_str()),
        "{who}：{dump}"
    );
    assert_eq!(
        env_value(dump, "https_proxy"),
        Some(proxy.as_str()),
        "{who}"
    );
    assert_eq!(
        env_value(dump, "no_proxy"),
        Some("localhost,127.0.0.1"),
        "{who}"
    );
    assert_eq!(env_value(dump, "NODE_USE_ENV_PROXY"), Some("1"), "{who}");
    for tool in ["npm_config_proxy", "npm_config_https_proxy", "PIP_PROXY"] {
        assert_eq!(env_value(dump, tool), Some(proxy.as_str()), "{who} {tool}");
    }
    assert_eq!(env_value(dump, "all_proxy"), None, "{who} 残留了 all_proxy");
}

/// 进入交互后：代理正确，启动用的内部变量都已删掉
fn assert_profile_env(dump: &str, port: u16, who: &str) {
    assert_proxy_env(dump, port, who);
    for gone in [
        "IOSWITCH_TICKET",
        "IOSWITCH_REPORT",
        "IOSWITCH_CHECK",
        "IOSWITCH_CONNECTION",
    ] {
        assert_eq!(env_value(dump, gone), None, "{who} 残留了 {gone}");
    }
}

fn running_port(core: &Core) -> u16 {
    core.network().run().expect("档案没有运行").proxy_port
}

fn helper_of(shell: u32) -> u32 {
    let system = processes();
    system
        .process(Pid::from_u32(shell))
        .and_then(|process| process.parent())
        .map(|parent| parent.as_u32())
        .expect("找不到窗口助手")
}

/// 三种 Shell 在隐藏控制台里打开：启动前设好代理、清掉冲突变量和内部变量，
/// 终端里的 ioswitch -s 显示已受管、断线保护已启用；切档后终端和助手一起退出
#[test]
fn terminal_cli_managed_terminals_are_protected_and_close_on_switch() {
    let mut world = World::new();
    let (desktop, _a, b) = desktop(&mut world);
    let core = &desktop.core;
    let port = running_port(core);
    bash_home(&world, "PS1='mine$ '\n");
    // SAFETY: 同上
    unsafe {
        std::env::set_var("ALL_PROXY", "socks5://wrong.invalid:1");
        std::env::set_var("HTTP_PROXY", "http://wrong.invalid:2");
    }
    let work = world.dir.join("工作 目录");
    fs::create_dir_all(&work).unwrap();
    // Cmd 按控制台代码页输出中文路径，改用目录里的标记文件确认工作目录
    fs::write(work.join("here.txt"), "in-work-dir\n").unwrap();
    let cli = desktop.cli.display().to_string();
    type Script<'a> = Box<dyn Fn(&Path, &Path) -> String + 'a>;
    let cases: [(Shell, App, Script<'_>); 3] = [
        (
            Shell::Cmd,
            shell_app("Cmd", cmd(), &work),
            Box::new(|env: &Path, status: &Path| {
                format!(
                    "set > \"{}\" & type here.txt >> \"{}\" & \"{cli}\" -s > \"{}\" 2>&1",
                    env.display(),
                    env.display(),
                    status.display()
                )
            }),
        ),
        (
            Shell::Bash,
            shell_app("Git Bash", bash(), &work),
            Box::new(|env: &Path, status: &Path| {
                let unix = |path: &Path| path.display().to_string().replace('\\', "/");
                format!(
                    "env > '{}'; printf 'PS1=%s\\n' \"$PS1\" >> '{}'; cat here.txt >> '{}'; '{}' -s > '{}' 2>&1",
                    unix(env),
                    unix(env),
                    unix(env),
                    cli.replace('\\', "/"),
                    unix(status)
                )
            }),
        ),
        (
            Shell::PowerShell,
            shell_app("Windows PowerShell", windows_powershell(), &work),
            Box::new(|env: &Path, status: &Path| {
                format!(
                    "Get-ChildItem Env: | ForEach-Object {{ \"$($_.Name)=$($_.Value)\" }} | Set-Content -Encoding UTF8 -LiteralPath '{}'; Get-Content here.txt | Add-Content -Encoding UTF8 -LiteralPath '{}'; [Console]::OutputEncoding = [Text.Encoding]::UTF8; & '{cli}' -s 2>&1 | Out-File -Encoding utf8 -LiteralPath '{}'",
                    env.display(),
                    env.display(),
                    status.display()
                )
            }),
        ),
    ];
    let mut pids = vec![];
    for (kind, app, command) in cases {
        let name = app.name.clone();
        let shell = core
            .network()
            .launch_terminal(&app, kind, None, Some("US01"))
            .unwrap_or_else(|error| panic!("{name} 没有打开：{error}"));
        let helper = helper_of(shell);
        assert!(alive(shell) && alive(helper), "{name} 已退出");
        let env = world.dir.join(format!("{name}-env.txt"));
        let status = world.dir.join(format!("{name}-status.txt"));
        type_into(shell, &command(&env, &status));
        let status_text = read_when_ready(&status, |shown| shown.contains("断线保护"));
        let dump = read_when_ready(&env, |shown| shown.contains("in-work-dir"));
        assert_profile_env(&dump, port, &name);
        assert!(
            status_text.contains("受管状态    已受管"),
            "{name}：{status_text}"
        );
        assert!(
            status_text.contains("断线保护    已启用"),
            "{name}：{status_text}"
        );
        assert!(
            status_text.contains("代理配置    已匹配"),
            "{name}：{status_text}"
        );
        if kind == Shell::Bash {
            assert!(
                dump.contains("PS1=mine$ ") || dump.contains("PS1=US01 mine$ "),
                "{dump}"
            );
            assert!(dump.contains("PS1=US01 mine$ "), "提示符没有标识：{dump}");
        }
        pids.extend([shell, helper]);
    }
    let running = core.network().state().apps;
    assert_eq!(running, ["Cmd", "Git Bash", "Windows PowerShell"]);
    // Git Bash 的启动脚本写在临时目录里，读完自删
    let temp = world.settings.temp_dir.join("terminal");
    assert!(temp.is_dir(), "启动脚本没有写在临时目录");
    let leftovers: Vec<_> = fs::read_dir(&temp)
        .unwrap()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().ends_with(".sh"))
        .collect();
    assert!(leftovers.is_empty(), "启动文件没有清理：{leftovers:?}");
    let unrelated = world.mock.id();
    core.activate(&b).unwrap();
    assert!(
        wait(|| pids.iter().all(|pid| !alive(*pid))),
        "切档后终端仍在运行：{pids:?}"
    );
    assert!(alive(unrelated), "切档误杀了无关进程");
    assert!(core.network().state().apps.is_empty());
}

/// 启动脚本的第一行就已经拿到档案代理；脚本改了代理会被提醒并在本终端修正；
/// 用户的函数和别名保留
#[test]
fn terminal_cli_startup_scripts_see_the_proxy_first_and_changes_are_fixed() {
    let mut world = World::new();
    let (desktop, _, _) = desktop(&mut world);
    let core = &desktop.core;
    let port = running_port(core);
    let first = world.dir.join("first.txt");
    let unix = |path: &Path| path.display().to_string().replace('\\', "/");
    bash_home(
        &world,
        &format!(
            "env > '{}'\nexport http_proxy=http://10.0.0.1:1\nexport NO_PROXY='*'\nhello() {{ echo hi-from-profile; }}\nalias ll='echo ll-alias'\n",
            unix(&first)
        ),
    );
    let shell = core
        .network()
        .launch_terminal(
            &shell_app("Git Bash", bash(), &world.dir),
            Shell::Bash,
            None,
            Some("US01"),
        )
        .unwrap();
    let dump = read_when_ready(&first, |shown| shown.contains("PATH"));
    // 脚本执行期间还能看到本次启动用的内部变量，放行后删掉
    assert_proxy_env(&dump, port, "脚本首行");
    let after = world.dir.join("after.txt");
    type_into(
        shell,
        &format!("env > '{0}'; hello >> '{0}'; ll >> '{0}'", unix(&after)),
    );
    let dump = read_when_ready(&after, |shown| shown.contains("ll-alias"));
    assert_profile_env(&dump, port, "脚本执行后");
    // Git Bash 区分大小写：用户导出的 NO_PROXY 要清掉，只留档案的 no_proxy
    assert!(
        !dump.lines().any(|line| line.starts_with("NO_PROXY=")),
        "额外的绕过范围没有清掉：{dump}"
    );
    assert!(dump.contains("hi-from-profile"));
}

/// 启动脚本提前退出、或修不好的冲突：终端没有打开，实例不登记，没有残留进程
#[test]
fn terminal_cli_failed_startup_leaves_nothing_behind() {
    let mut world = World::new();
    let (desktop, _, _) = desktop(&mut world);
    let core = &desktop.core;
    let marker = world.dir.join("ran.txt");
    bash_home(&world, "exit 7\n");
    let error = core
        .network()
        .launch_terminal(
            &shell_app("Git Bash", bash(), &world.dir),
            Shell::Bash,
            None,
            None,
        )
        .expect_err("启动脚本提前退出时不能算打开");
    assert!(
        error
            .to_string()
            .contains("启动脚本执行完之前退出了（退出码 7）"),
        "{error}"
    );
    let failed = &world.logged("app_open_failed")[0];
    assert_eq!(failed["error_code"], "terminal_shell_exited");
    assert_eq!(failed["details"]["exit_code"], 7);
    assert!(failed["incident_id"].is_string(), "没有存下前后的细节");
    assert!(core.network().state().apps.is_empty());
    assert!(!marker.exists());
    let launched: Vec<_> = processes()
        .processes()
        .values()
        .filter(|p| {
            p.parent() == Some(Pid::from_u32(std::process::id()))
                && p.name()
                    .to_string_lossy()
                    .eq_ignore_ascii_case("ioswitch.exe")
        })
        .map(|p| p.pid().as_u32())
        .filter(|pid| alive(*pid))
        .collect();
    assert!(launched.is_empty(), "窗口助手没有退出：{launched:?}");
}

/// 微软商店或 WinGet 装的 PowerShell 7，只能经执行别名启动
fn store_powershell() -> PathBuf {
    let alias = PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap())
        .join(r"Microsoft\WindowsApps\pwsh.exe");
    assert!(
        fs::symlink_metadata(&alias).is_ok(),
        "需要微软商店版 PowerShell 7"
    );
    alias
}

/// 在商店版 PowerShell 的受管终端里，用各种方式各启动一个长时间运行的程序。
/// 返回 Shell、窗口助手和这些程序；最后一个由内层的商店版 PowerShell 启动
fn busy_store_terminal(world: &World, desktop: &Desktop) -> Vec<(String, u32)> {
    let shell = desktop
        .core
        .network()
        .launch_terminal(
            &shell_app("PowerShell 7", store_powershell(), &world.dir),
            Shell::PowerShell,
            None,
            Some("US01"),
        )
        .unwrap_or_else(|error| panic!("商店版 PowerShell 没有打开：{error}"));
    let dir = world.dir.join("pids");
    fs::create_dir_all(&dir).unwrap();
    let d = dir.display();
    let ping = "-ArgumentList '-n','90','127.0.0.1'";
    let inner = dir.join("inner.ps1");
    fs::write(
        &inner,
        format!(
            r"$PID | Set-Content '{d}\inner'
(Start-Process ping {ping} -NoNewWindow -PassThru).Id | Set-Content '{d}\inner-child'
Start-Sleep 90
"
        ),
    )
    .unwrap();
    // Start-Job 的标准输出用来和终端通信，里面的程序要写到别处
    let script = dir.join("busy.ps1");
    fs::write(
        &script,
        format!(
            r#"(Start-Process ping {ping} -NoNewWindow -PassThru -RedirectStandardOutput '{d}\out').Id | Set-Content '{d}\same-console'
(Start-Process ping {ping} -WindowStyle Hidden -PassThru).Id | Set-Content '{d}\shell-execute'
$null = Start-Job {{ $PID | Set-Content '{d}\job'; (Start-Process ping {ping} -NoNewWindow -PassThru -RedirectStandardOutput '{d}\job-out').Id | Set-Content '{d}\job-child'; Start-Sleep 90 }}
(Start-Process cmd -ArgumentList '/d','/c','pwsh -NoProfile -ExecutionPolicy Bypass -File "{}"' -WindowStyle Hidden -PassThru).Id | Set-Content '{d}\cmd'
"#,
            inner.display()
        ),
    )
    .unwrap();
    type_into(
        shell,
        &format!(
            ". ([scriptblock]::Create((Get-Content -Raw -LiteralPath '{}')))",
            script.display()
        ),
    );
    let mut pids = vec![
        ("Shell".to_string(), shell),
        ("窗口助手".to_string(), helper_of(shell)),
    ];
    for name in [
        "same-console",
        "shell-execute",
        "job",
        "job-child",
        "cmd",
        "inner",
        "inner-child",
    ] {
        let pid = read_when_ready(&dir.join(name), |shown| shown.trim().parse::<u32>().is_ok());
        pids.push((name.into(), pid.trim().parse().unwrap()));
    }
    pids
}

fn still_open(pids: &[(String, u32)]) -> Vec<&(String, u32)> {
    pids.iter().filter(|(_, pid)| alive(*pid)).collect()
}

fn managed(desktop: &Desktop, pid: u32) -> bool {
    let process = ioswitch_terminal::process::Process::open_query(pid).unwrap();
    desktop.core.network().owns(&process)
}

/// 商店版 PowerShell 的受管终端：它和它启动的程序都受管、带着档案代理，停档时一起退出
#[test]
#[ignore = "需要微软商店版 PowerShell 7"]
fn terminal_cli_store_powershell_keeps_everything_it_starts() {
    let mut world = World::new();
    let (desktop, _, _) = desktop(&mut world);
    let core = &desktop.core;
    let port = running_port(core);
    let pids = busy_store_terminal(&world, &desktop);
    let (nested, direct) = pids.split_last().unwrap();
    let escaped: Vec<_> = direct
        .iter()
        .filter(|(_, pid)| !managed(&desktop, *pid))
        .collect();
    assert!(escaped.is_empty(), "不受管：{escaped:?}");
    // 内层是用执行别名打开的，Windows 让它启动的程序脱离作业，由运行监视收进来
    assert!(
        wait(|| managed(&desktop, nested.1)),
        "内层 PowerShell 启动的程序不受管"
    );

    let shell = pids[0].1;
    let env = world.dir.join("env.txt");
    let status = world.dir.join("status.txt");
    let dump = world.dir.join("dump.cmd");
    fs::write(
        &dump,
        format!("@set > \"{0}\"\r\n@echo done>> \"{0}\"\r\n", env.display()),
    )
    .unwrap();
    type_into(
        shell,
        &format!(
            "& '{}'; [Console]::OutputEncoding = [Text.Encoding]::UTF8; & '{}' -s 2>&1 | Out-File -Encoding utf8 -LiteralPath '{}'",
            dump.display(),
            desktop.cli.display(),
            status.display()
        ),
    );
    let shown = read_when_ready(&status, |shown| shown.contains("断线保护"));
    assert!(shown.contains("受管状态    已受管"), "{shown}");
    let dump = read_when_ready(&env, |shown| shown.contains("done"));
    assert_profile_env(&dump, port, "商店版 PowerShell 启动的程序");

    core.stop().unwrap();
    assert!(
        wait(|| still_open(&pids).is_empty()),
        "停档后仍在运行：{:?}",
        still_open(&pids)
    );
}

/// IOSwitch 被强制结束时来不及清理，商店版 PowerShell 和它启动的程序也不能留在后台
#[test]
#[ignore = "需要微软商店版 PowerShell 7"]
fn terminal_cli_store_powershell_closes_when_ioswitch_is_killed() {
    nothing_left_when_killed(
        "terminal_cli_store_powershell_closes_when_ioswitch_is_killed",
        busy_store_terminal,
    );
}

/// 打开终端后强制结束 IOSwitch，`open` 返回的程序必须全部退出。
/// `test` 是调用它的用例名：用例把自己再启动一遍扮演 IOSwitch
fn nothing_left_when_killed(test: &str, open: fn(&World, &Desktop) -> Vec<(String, u32)>) {
    const CHILD: &str = "IOSWITCH_TEST_STORE_CHILD";
    if std::env::var_os(CHILD).is_some() {
        // 由下面的父进程启动，扮演 IOSwitch，打开终端后等着被结束
        let mut world = World::new();
        let (desktop, _, _) = desktop(&mut world);
        let pids = open(&world, &desktop);
        // 等运行监视把脱离作业的程序收进来。收不进来的，由父进程报告哪些留了下来
        wait(|| pids.iter().all(|(_, pid)| managed(&desktop, *pid)));
        let ready = serde_json::json!({ "pids": pids, "mock": world.mock.id(), "dir": world.dir });
        println!("\nREADY {ready}");
        thread::sleep(Duration::from_secs(60));
        return;
    }
    let mut host = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            &format!("terminal_cli::{test}"),
            "--ignored",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let ready = BufReader::new(host.stdout.take().unwrap())
        .lines()
        .map_while(Result::ok)
        .find_map(|line| serde_json::from_str::<Json>(line.strip_prefix("READY ")?).ok())
        .expect("子进程没有打开终端");
    let pids: Vec<(String, u32)> = serde_json::from_value(ready["pids"].clone()).unwrap();
    assert_eq!(
        still_open(&pids).len(),
        pids.len(),
        "强制结束前就有程序退出了：{pids:?}"
    );

    host.kill().unwrap();
    host.wait().unwrap();
    let stopped = wait(|| still_open(&pids).is_empty());
    let left = format!("{:?}", still_open(&pids));
    // 模拟服务不归 IOSwitch 管，由测试自己收尾
    let _ = Command::new("taskkill")
        .args(["/F", "/PID", &ready["mock"].to_string()])
        .output();
    assert!(stopped, "IOSwitch 被结束后仍在运行：{left}");
    remove(Path::new(ready["dir"].as_str().unwrap()));
}

/// 在 Cmd、Git Bash 和 Windows PowerShell 的受管终端里各敲一次 `pwsh`，
/// 打开商店版 PowerShell，再由它用几种方式启动长时间运行的程序。
/// 返回三个终端的 Shell、窗口助手、内层 PowerShell 和这些程序
fn store_powershell_in_other_shells(world: &World, desktop: &Desktop) -> Vec<(String, u32)> {
    // 电脑上可能还装了独立版，让 `pwsh` 先找到商店版的执行别名
    let mut path = store_powershell().parent().unwrap().as_os_str().to_owned();
    path.push(";");
    path.push(std::env::var_os("PATH").unwrap());
    // SAFETY: 同上，桌面端把自己的环境交给窗口助手
    unsafe { std::env::set_var("PATH", path) };
    bash_home(world, "");
    let mut pids = vec![];
    for (name, program, kind) in [
        ("Cmd", cmd(), Shell::Cmd),
        ("Git Bash", bash(), Shell::Bash),
        (
            "Windows PowerShell",
            windows_powershell(),
            Shell::PowerShell,
        ),
    ] {
        let shell = desktop
            .core
            .network()
            .launch_terminal(&shell_app(name, program, &world.dir), kind, None, None)
            .unwrap_or_else(|error| panic!("{name} 没有打开：{error}"));
        pids.push((name.to_string(), shell));
        pids.push((format!("{name} 的窗口助手"), helper_of(shell)));
        let dir = world.dir.join(name.replace(' ', "-"));
        fs::create_dir_all(&dir).unwrap();
        let d = dir.display();
        let ping = "-ArgumentList '-n','180','127.0.0.1'";
        // left-behind 由再里面一层的 PowerShell 启动，那一层随后马上退出
        let last = dir.join("last.ps1");
        fs::write(
            &last,
            format!(
                r"Start-Sleep 2
(Start-Process ping {ping} -WindowStyle Hidden -PassThru).Id | Set-Content '{d}\left-behind'
"
            ),
        )
        .unwrap();
        let script = dir.join("inner.ps1");
        fs::write(
            &script,
            format!(
                r#"(Start-Process ping {ping} -NoNewWindow -PassThru -RedirectStandardOutput '{d}\out').Id | Set-Content '{d}\same-console'
(Start-Process ping {ping} -WindowStyle Hidden -PassThru).Id | Set-Content '{d}\shell-execute'
$null = Start-Job {{ $PID | Set-Content '{d}\job'; (Start-Process ping {ping} -NoNewWindow -PassThru -RedirectStandardOutput '{d}\job-out').Id | Set-Content '{d}\job-child'; Start-Sleep 180 }}
pwsh -NoProfile -ExecutionPolicy Bypass -File "{}"
$PID | Set-Content '{d}\pwsh'
"#,
                last.display()
            ),
        )
        .unwrap();
        type_into(
            shell,
            &format!(
                "pwsh -NoLogo -NoProfile -NoExit -ExecutionPolicy Bypass -File {}",
                script.display().to_string().replace('\\', "/")
            ),
        );
        let started = [
            "same-console",
            "shell-execute",
            "job",
            "job-child",
            "left-behind",
            "pwsh",
        ]
        .map(|started| {
            let pid = read_when_ready(&dir.join(started), |shown| {
                shown.trim().parse::<u32>().is_ok()
            });
            (format!("{name} {started}"), pid.trim().parse().unwrap())
        });
        let inner = started.last().unwrap().1;
        pids.extend(started);
        let image = ioswitch_terminal::process::Process::open_query(inner)
            .and_then(|process| process.image())
            .unwrap();
        assert!(
            ioswitch_terminal::process::packaged(&image),
            "{name} 里打开的不是商店版：{}",
            image.display()
        );

        // 查完状态后让它忙着：停在提示符时，窗口没了它自己就会退出，看不出有没有被关掉
        let status = dir.join("status.txt");
        type_into(
            inner,
            &format!(
                "[Console]::OutputEncoding = [Text.Encoding]::UTF8; & '{}' -s 2>&1 | Out-File -Encoding utf8 -LiteralPath '{}'; 1 | Set-Content '{d}\\busy'; Start-Sleep 180",
                desktop.cli.display(),
                status.display()
            ),
        );
        read_when_ready(&dir.join("busy"), |shown| shown.contains('1'));
        let shown = fs::read_to_string(&status).unwrap();
        assert!(shown.contains("受管状态    已受管"), "{name}：{shown}");
    }
    pids
}

/// 其他 Shell 的受管终端里敲 `pwsh` 打开商店版 PowerShell：它不能加入已经有 Shell 的作业，
/// 仍然要受管，`ioswitch -s` 认得出来，停档时和它启动的程序一起退出
#[test]
#[ignore = "需要微软商店版 PowerShell 7"]
fn terminal_cli_store_powershell_inside_other_shells_is_managed() {
    let mut world = World::new();
    let (desktop, _, _) = desktop(&mut world);
    let pids = store_powershell_in_other_shells(&world, &desktop);
    wait(|| pids.iter().all(|(_, pid)| managed(&desktop, *pid)));
    let escaped: Vec<_> = pids
        .iter()
        .filter(|(_, pid)| !managed(&desktop, *pid))
        .collect();
    assert!(escaped.is_empty(), "不受管：{escaped:?}");

    desktop.core.stop().unwrap();
    assert!(
        wait(|| still_open(&pids).is_empty()),
        "停档后仍在运行：{:?}",
        still_open(&pids)
    );
}

/// 同上，IOSwitch 被强制结束时也不能留下内层的 PowerShell 和它启动的程序
#[test]
#[ignore = "需要微软商店版 PowerShell 7"]
fn terminal_cli_store_powershell_inside_other_shells_closes_when_ioswitch_is_killed() {
    nothing_left_when_killed(
        "terminal_cli_store_powershell_inside_other_shells_closes_when_ioswitch_is_killed",
        store_powershell_in_other_shells,
    );
}

/// 运行监视会把不在作业里的程序收进来，不能抢在 Windows 创建完商店版 PowerShell 之前，
/// 否则报拒绝访问：从「终端」菜单打不开，在终端里敲 `pwsh` 也打不开
#[test]
#[ignore = "需要微软商店版 PowerShell 7"]
fn terminal_cli_store_powershell_starts_while_being_watched() {
    let mut world = World::new();
    let (desktop, _, _) = desktop(&mut world);
    let core = desktop.core.clone();
    let done = Arc::new(AtomicBool::new(false));
    // 平时的监视半秒查一次，很少撞上。这里接连不断地查，中间让一下，不然别的步骤拿不到锁
    let watching = {
        let (core, done) = (core.clone(), done.clone());
        thread::spawn(move || {
            let own = ioswitch_terminal::process::Process::current();
            while !done.load(Ordering::Relaxed) {
                core.network().owns(&own);
                thread::sleep(Duration::from_millis(5));
            }
        })
    };
    let shell = core
        .network()
        .launch_terminal(&shell_app("Cmd", cmd(), &world.dir), Shell::Cmd, None, None)
        .unwrap();
    let result = world.dir.join("nested.txt");
    type_into(
        shell,
        &format!(
            r#"(for /l %i in (1,1,10) do @"{}" -NoProfile -Command "'started'") > "{1}" 2>&1 & echo done >> "{1}""#,
            store_powershell().display(),
            result.display()
        ),
    );
    let opened: Vec<_> = (0..5)
        .map(|_| {
            core.network().launch_terminal(
                &shell_app("PowerShell 7", store_powershell(), &world.dir),
                Shell::PowerShell,
                None,
                None,
            )
        })
        .collect();
    let nested = read_when_ready(&result, |shown| shown.contains("done"));
    done.store(true, Ordering::Relaxed);
    watching.join().unwrap();

    let failed: Vec<_> = opened.iter().filter_map(|x| x.as_ref().err()).collect();
    assert!(failed.is_empty(), "打不开：{failed:?}");
    assert_eq!(nested.matches("started").count(), 10, "{nested}");
    for shell in opened.into_iter().flatten() {
        assert!(managed(&desktop, shell), "创建完以后没有收进来");
    }
}

/// 启动期间停档：等待立即取消，不等 20 秒窗口期限，本次启动的进程全部退出
#[test]
fn terminal_cli_stopping_while_scripts_run_cancels_the_launch() {
    let mut world = World::new();
    let (desktop, _, _) = desktop(&mut world);
    let core = desktop.core.clone();
    let started = world.dir.join("started.txt");
    bash_home(
        &world,
        &format!(
            "cat /proc/$$/winpid > '{}'\nsleep 60\n",
            started.display().to_string().replace('\\', "/")
        ),
    );
    let app = shell_app("Git Bash", bash(), &world.dir);
    let launching = {
        let core = core.clone();
        thread::spawn(move || {
            core.network()
                .launch_terminal(&app, Shell::Bash, None, None)
        })
    };
    let pid: u32 = read_when_ready(&started, |shown| shown.trim().parse::<u32>().is_ok())
        .trim()
        .parse()
        .unwrap();
    assert!(alive(pid));
    let begun = Instant::now();
    core.stop().unwrap();
    let result = launching.join().unwrap();
    assert!(result.is_err(), "停档后不能报告打开成功");
    assert!(
        begun.elapsed() < Duration::from_secs(10),
        "停档等了窗口期限：{:?}",
        begun.elapsed()
    );
    assert!(wait(|| !alive(pid)), "启动中的 Shell 没有退出");
}

/// 放行前按 Ctrl+C（真实按键和控制台事件）或 Ctrl+Break：结束本次启动，之后输入的命令不会执行
#[test]
fn terminal_cli_interrupting_before_release_closes_the_terminal() {
    for event in [Interrupt::Key, Interrupt::CtrlC, Interrupt::CtrlBreak] {
        let mut world = World::new();
        let (desktop, _, _) = desktop(&mut world);
        let core = desktop.core.clone();
        let started = world.dir.join("started.txt");
        let marker = world.dir.join("ran.txt");
        let unix = |path: &Path| path.display().to_string().replace('\\', "/");
        bash_home(
            &world,
            &format!("cat /proc/$$/winpid > '{}'\nsleep 30\n", unix(&started)),
        );
        let app = shell_app("Git Bash", bash(), &world.dir);
        let launching = {
            let core = core.clone();
            thread::spawn(move || {
                core.network()
                    .launch_terminal(&app, Shell::Bash, None, None)
            })
        };
        let pid: u32 = read_when_ready(&started, |shown| shown.trim().parse::<u32>().is_ok())
            .trim()
            .parse()
            .unwrap();
        interrupt(pid, event);
        // 中断后立刻试着输入，标记文件不能出现
        let _ =
            std::panic::catch_unwind(|| type_into(pid, &format!("echo x > '{}'", unix(&marker))));
        let result = launching.join().unwrap();
        assert!(result.is_err(), "中断后不能报告打开成功（{event:?}）");
        assert!(wait(|| !alive(pid)), "中断后 Shell 仍在运行（{event:?}）");
        thread::sleep(Duration::from_millis(500));
        assert!(!marker.exists(), "放行前执行了输入的命令（{event:?}）");
        assert!(core.network().state().apps.is_empty());
    }
}

/// ioswitch -c --managed：按发起命令的 Shell 和目录另开受管终端，原窗口不变；
/// 只有桌面端最终确认才报告成功
#[test]
fn terminal_cli_managed_connection_opens_a_terminal_in_the_callers_directory() {
    let mut world = World::new();
    let (desktop, _, b) = desktop(&mut world);
    let core = &desktop.core;
    let work = world.dir.join("项目");
    fs::create_dir_all(&work).unwrap();
    let output = run_cli(&desktop.cli, &["-c", "--managed"], &work);
    let err = text(&output.stderr);
    assert!(output.status.success(), "{err}");
    assert!(
        err.contains("已打开受管终端 · 档案 A · 节点 🇺🇸 美国01"),
        "{err}"
    );
    assert_eq!(
        core.network().state().apps,
        ["Cmd"],
        "测试进程不是 Shell，按 Cmd 打开"
    );
    core.activate(&b).unwrap();
    assert!(wait(|| core.network().state().apps.is_empty()));

    core.stop().unwrap();
    let refused = run_cli(&desktop.cli, &["-c", "--managed"], &work);
    assert_eq!(refused.status.code(), Some(1));
    assert!(text(&refused.stderr).contains("请先在 IOSwitch 里激活档案"));
}

/// 受管终端按 Claude 的条件看节点，菜单和命令行一样；ioswitch -c 不看
#[test]
fn terminal_cli_managed_terminal_needs_a_node_that_suits_claude() {
    let mut world = World::new();
    world.settings.ip_check = Some(check_plan());
    let (desktop, _, _) = desktop(&mut world);
    let core = &desktop.core;
    let refused = |message: &str| {
        let output = run_cli(&desktop.cli, &["-c", "--managed"], &world.dir);
        let shown = text(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{shown}");
        assert!(shown.contains(message), "{shown}");
        let error = core.launch("cmd").unwrap_err();
        assert!(error.contains(message), "{error}");
        assert!(core.network().state().apps.is_empty());
    };
    refused("请先在设置里填 ipapi 密钥");
    core.set_ipapi_key("k1").unwrap();
    world.control("check_risk=vpn,proxy");
    core.recheck().unwrap();
    refused("节点有很大风险");
    // 提示里不说是哪一项，日志里写明，和没打开的是同一次操作
    let why = world.logged("node_refused").pop().unwrap();
    assert_eq!(why["details"]["unmet"][0], "ipapi_vpn", "{why}");
    assert_eq!(why["details"]["unmet"][1], "ipapi_proxy", "{why}");
    let failed = world.logged("app_open_failed").pop().unwrap();
    assert_eq!(failed["error_code"], "node_risky");
    assert_eq!(failed["operation_id"], why["operation_id"]);

    let plain = without_proxies(Command::new(&desktop.cli).arg("-c").current_dir(&world.dir))
        .env("ComSpec", cmd())
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(plain.status.success(), "{}", text(&plain.stderr));

    world.control("check_risk=");
    core.recheck().unwrap();
    let output = run_cli(&desktop.cli, &["-c", "--managed"], &world.dir);
    assert!(output.status.success(), "{}", text(&output.stderr));
}

/// 状态查询：普通窗口里手动配置相同代理也不算受管；没有运行的档案、桌面端未开分别能辨认
#[test]
fn terminal_cli_status_tells_profile_config_and_identity_apart() {
    let mut world = World::new();
    let (mut desktop, _, _) = desktop(&mut world);
    let port = running_port(&desktop.core);
    let proxy = format!("http://127.0.0.1:{port}");
    let output = without_proxies(Command::new(&desktop.cli).arg("-s"))
        .env("http_proxy", &proxy)
        .env("https_proxy", &proxy)
        .env("no_proxy", "localhost,127.0.0.1")
        .env("NODE_USE_ENV_PROXY", "1")
        .output()
        .unwrap();
    let shown = text(&output.stdout);
    assert!(output.status.success());
    for line in [
        "桌面端      运行中",
        "当前档案    档案 A",
        "当前节点    🇺🇸 美国01",
        &format!("代理入口    127.0.0.1:{port}"),
        "内核状态    正常",
        "代理配置    已匹配",
        "受管状态    未受管",
        "断线保护    未启用",
    ] {
        assert!(shown.contains(line), "缺少「{line}」：{shown}");
    }
    let secret = world.secret();
    assert!(!shown.contains(&secret) && !text(&output.stderr).contains(&secret));
    // 复制来的连接标记只说明连的是哪次运行，不会让普通窗口变成受管
    let run = desktop.core.network().run().unwrap();
    let copied = without_proxies(Command::new(&desktop.cli).arg("-s"))
        .env(
            "IOSWITCH_CONNECTION",
            ioswitch_terminal::protocol::marker(&run.profile, &run.run),
        )
        .output()
        .unwrap();
    let shown = text(&copied.stdout);
    assert!(shown.contains("连接状态    有效"), "{shown}");
    assert!(shown.contains("受管状态    未受管"), "{shown}");
    // 本地管道不开 TCP 端口：测试进程自己没有任何监听
    let me = std::process::id();
    assert!(
        listeners().iter().all(|(_, pid)| *pid != me),
        "桌面端的管道开了 TCP 监听"
    );
    desktop.core.stop().unwrap();
    let stopped = run_cli(&desktop.cli, &["-s"], &world.dir);
    assert!(stopped.status.success());
    assert!(text(&stopped.stdout).contains("内核状态    已停止"));
    assert!(text(&stopped.stderr).contains("请先在 IOSwitch 里激活档案"));
    desktop.server.take().unwrap().stop();
    let gone = run_cli(&desktop.cli, &["-s"], &world.dir);
    assert_eq!(gone.status.code(), Some(1));
    assert!(text(&gone.stderr).contains("请先打开 IOSwitch"));
}

/// 普通连接：进入同一窗口的子 Shell，切档不跟随，原连接显示为不匹配或已失效，
/// 不能嵌套；退出码交回原 Shell
#[test]
fn terminal_cli_plain_connection_survives_switch_and_reports_staleness() {
    use std::io::Write as _;
    let mut world = World::new();
    let (desktop, a, b) = desktop(&mut world);
    let core = desktop.core.clone();
    let port = running_port(&core);
    let file = |name: &str| world.dir.join(name);
    let mut child = without_proxies(Command::new(&desktop.cli).arg("-c").current_dir(&world.dir))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let cli = desktop.cli.display().to_string();
    let status = |name: &str| format!("\"{cli}\" -s > \"{}\" 2>&1\r\n", file(name).display());
    input
        .write_all(format!("set > \"{}\"\r\n", file("env.txt").display()).as_bytes())
        .unwrap();
    input.write_all(status("s1.txt").as_bytes()).unwrap();
    input
        .write_all(format!("\"{cli}\" -c > \"{}\" 2>&1\r\n", file("c1.txt").display()).as_bytes())
        .unwrap();
    let s1 = read_when_ready(&file("s1.txt"), |shown| shown.contains("连接状态"));
    assert!(
        s1.contains("当前档案    档案 A") && s1.contains("代理配置    已匹配"),
        "{s1}"
    );
    assert!(
        s1.contains("受管状态    未受管") && s1.contains("断线保护    未启用"),
        "{s1}"
    );
    assert!(
        s1.contains("原连接档案  档案 A") && s1.contains("连接状态    有效"),
        "{s1}"
    );
    let c1 = read_when_ready(&file("c1.txt"), |shown| !shown.is_empty());
    assert!(c1.contains("当前终端已连接 IOSwitch"), "不嵌套：{c1}");
    let env = read_when_ready(&file("env.txt"), |shown| {
        shown.contains("IOSWITCH_CONNECTION")
    });
    assert_eq!(
        env_value(&env, "http_proxy"),
        Some(format!("http://127.0.0.1:{port}").as_str())
    );

    core.activate(&b).unwrap();
    input.write_all(status("s2.txt").as_bytes()).unwrap();
    input
        .write_all(format!("\"{cli}\" -c > \"{}\" 2>&1\r\n", file("c2.txt").display()).as_bytes())
        .unwrap();
    let s2 = read_when_ready(&file("s2.txt"), |shown| shown.contains("连接状态"));
    assert!(
        s2.contains("当前档案    档案 B") && s2.contains("原连接档案  档案 A"),
        "{s2}"
    );
    assert!(s2.contains("连接状态    与当前档案不匹配"), "{s2}");
    let c2 = read_when_ready(&file("c2.txt"), |shown| !shown.is_empty());
    assert!(c2.contains("请先输入 exit"), "{c2}");
    let asked = world.logged("cli_request");
    let connect = |line: &&Json| line["details"]["request"] == "connect";
    let codes: Vec<_> = asked.iter().filter(connect).collect();
    assert!(
        codes.iter().any(|line| line["result"] == "success")
            && codes
                .iter()
                .any(|line| line["error_code"] == "connection_stale"),
        "{codes:?}"
    );

    core.activate(&a).unwrap();
    input.write_all(status("s3.txt").as_bytes()).unwrap();
    let s3 = read_when_ready(&file("s3.txt"), |shown| shown.contains("连接状态"));
    assert!(
        s3.contains("连接状态    原连接已失效"),
        "切回 A 后运行编号已变：{s3}"
    );
    input.write_all(b"exit 7\r\n").unwrap();
    drop(input);
    let output = child.wait_with_output().unwrap();
    let err = text(&output.stderr);
    assert_eq!(output.status.code(), Some(7), "{err}");
    assert_eq!(err.matches("警告  请勿手动").count(), 1, "{err}");
    assert!(
        core.network().state().apps.is_empty(),
        "普通连接不进运行列表"
    );
}

/// 放行后的 Ctrl+C 只中断前台命令：受管终端和窗口助手都还在，之后输入的命令照常执行
#[test]
fn terminal_cli_ctrl_c_after_release_only_stops_the_running_command() {
    let mut world = World::new();
    let (desktop, _, _) = desktop(&mut world);
    let core = &desktop.core;
    let shell = core
        .network()
        .launch_terminal(&shell_app("Cmd", cmd(), &world.dir), Shell::Cmd, None, None)
        .unwrap();
    let helper = helper_of(shell);
    let started = world.dir.join("started.txt");
    let alive_file = world.dir.join("alive.txt");
    type_into(
        shell,
        &format!(
            "echo x > \"{}\" & ping -n 60 127.0.0.1 > nul",
            started.display()
        ),
    );
    read_when_ready(&started, |shown| !shown.is_empty());
    thread::sleep(Duration::from_millis(500));
    let begun = Instant::now();
    signal(shell, CTRL_C_EVENT);
    type_into(shell, &format!("echo alive > \"{}\"", alive_file.display()));
    read_when_ready(&alive_file, |shown| shown.contains("alive"));
    assert!(
        begun.elapsed() < Duration::from_secs(20),
        "Ctrl+C 没有中断前台命令"
    );
    assert!(alive(shell) && alive(helper), "Ctrl+C 关掉了受管终端");
    assert_eq!(core.network().state().apps, ["Cmd"]);
}

/// ioswitch -c 进入后：Ctrl+C 交给子 Shell 和前台命令，等待的 CLI 不退出，原 Shell 不抢读；
/// exit 3 回到原 Shell，它拿到的退出码是 3
#[test]
fn terminal_cli_plain_connection_keeps_ctrl_c_inside_and_returns_the_exit_code() {
    let mut world = World::new();
    let (desktop, _, _) = desktop(&mut world);
    let file = |name: &str| world.dir.join(name);
    let cli = desktop.cli.display().to_string();
    // 原 Shell 是一个隐藏控制台里的 Cmd，ioswitch -c 在它里面进入子 Shell
    let parent = spawn_hidden_console(&format!("\"{}\" /d /k", cmd().display()), &world.dir);
    // SAFETY: 句柄是进程句柄
    let parent_pid =
        unsafe { windows_sys::Win32::System::Threading::GetProcessId(parent.as_raw_handle()) };
    thread::sleep(Duration::from_millis(500));
    type_into(parent_pid, &format!("\"{cli}\" -c"));
    type_into(
        parent_pid,
        &format!("\"{cli}\" -s > \"{}\" 2>&1", file("inside.txt").display()),
    );
    let inside = read_when_ready(&file("inside.txt"), |shown| shown.contains("连接状态"));
    assert!(
        inside.contains("连接状态    有效"),
        "没有进入子 Shell：{inside}"
    );
    type_into(
        parent_pid,
        &format!(
            "echo x > \"{}\" & ping -n 60 127.0.0.1 > nul",
            file("started.txt").display()
        ),
    );
    read_when_ready(&file("started.txt"), |shown| !shown.is_empty());
    thread::sleep(Duration::from_millis(500));
    let begun = Instant::now();
    signal(parent_pid, CTRL_C_EVENT);
    // 还在子 Shell 里：来源标记还在
    type_into(
        parent_pid,
        &format!(
            "echo [%IOSWITCH_CONNECTION%] > \"{}\"",
            file("after.txt").display()
        ),
    );
    let after = read_when_ready(&file("after.txt"), |shown| shown.contains('['));
    assert!(
        begun.elapsed() < Duration::from_secs(20),
        "Ctrl+C 没有中断前台命令"
    );
    assert!(after.contains("[v1:"), "Ctrl+C 后离开了子 Shell：{after}");
    type_into(parent_pid, "exit 3");
    type_into(
        parent_pid,
        &format!(
            "echo [%ERRORLEVEL%][%IOSWITCH_CONNECTION%] > \"{}\"",
            file("code.txt").display()
        ),
    );
    let code = read_when_ready(&file("code.txt"), |shown| shown.contains(']'));
    assert!(
        code.contains("[3][%IOSWITCH_CONNECTION%]"),
        "原 Shell 拿到的退出码不对：{code}"
    );
    // SAFETY: 结束测试自己启动的原 Shell
    unsafe { windows_sys::Win32::System::Threading::TerminateProcess(parent.as_raw_handle(), 0) };
}

/// 用过的启动请求再来一次（复制标签页、重新启动、恢复旧会话都是重跑原来的命令）：
/// 窗口助手说明请求已失效后退出，不创建 Shell，不影响已经打开的终端。
/// 启动完成后重放、正在启动时重放各试一次
#[test]
fn terminal_cli_replayed_launch_request_is_refused() {
    let mut world = World::new();
    let (desktop, _, _) = desktop(&mut world);
    let core = desktop.core.clone();
    let helper_args = |helper: u32| -> Vec<String> {
        let system = processes();
        let process = system.process(Pid::from_u32(helper)).expect("助手已退出");
        process
            .cmd()
            .iter()
            .skip(1)
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    };
    let replay = |args: &[String]| {
        let child = Command::new(&desktop.cli)
            .creation_flags(NO_WINDOW)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let pid = child.id();
        let output = child.wait_with_output().unwrap();
        // 它没有创建任何子进程
        // 只数 Shell：没有控制台时系统会给它配一个 conhost.exe，不算它创建的
        let spawned = processes()
            .processes()
            .values()
            .filter(|p| p.parent() == Some(Pid::from_u32(pid)))
            .filter(|p| {
                let name = p.name().to_string_lossy().to_lowercase();
                ["cmd.exe", "bash.exe", "pwsh.exe", "powershell.exe"].contains(&name.as_str())
            })
            .count();
        (output, spawned)
    };

    let shell = core
        .network()
        .launch_terminal(&shell_app("Cmd", cmd(), &world.dir), Shell::Cmd, None, None)
        .unwrap();
    let args = helper_args(helper_of(shell));
    assert_eq!(args[0], "__helper", "{args:?}");
    let (output, spawned) = replay(&args);
    assert_eq!(output.status.code(), Some(1));
    assert!(text(&output.stderr).contains("这次终端启动请求已失效"));
    assert_eq!(spawned, 0, "重放的请求创建了进程");
    assert_eq!(core.network().state().apps, ["Cmd"]);
    assert!(alive(shell));

    // 正在启动时：原来的启动不受影响，重放的请求同样被拒
    let started = world.dir.join("started.txt");
    bash_home(
        &world,
        &format!(
            "cat /proc/$$/winpid > '{}'\nsleep 5\n",
            started.display().to_string().replace('\\', "/")
        ),
    );
    let launching = {
        let core = core.clone();
        let app = shell_app("Git Bash", bash(), &world.dir);
        thread::spawn(move || {
            core.network()
                .launch_terminal(&app, Shell::Bash, None, None)
        })
    };
    read_when_ready(&started, |shown| shown.trim().parse::<u32>().is_ok());
    let system = processes();
    let helper = system
        .processes()
        .values()
        .find(|p| {
            p.name()
                .to_string_lossy()
                .eq_ignore_ascii_case("ioswitch.exe")
                && p.cmd().iter().any(|arg| arg == "__helper")
                // 同时在跑的其他用例也有助手
                && p.parent() == Some(Pid::from_u32(std::process::id()))
                && p.pid().as_u32() != helper_of(shell)
        })
        .map(|p| p.pid().as_u32())
        .expect("找不到正在启动的终端的助手");
    let (output, spawned) = replay(&helper_args(helper));
    assert_eq!(output.status.code(), Some(1));
    assert!(text(&output.stderr).contains("这次终端启动请求已失效"));
    assert_eq!(spawned, 0);
    launching.join().unwrap().expect("原来的启动应当照常完成");
    assert_eq!(core.network().state().apps, ["Cmd", "Git Bash"]);
}

/// 两个同名终端：在其中一个里 exit，只有它和它的助手退出，另一个和内核、运行编号都不变
#[test]
fn terminal_cli_closing_one_of_two_same_name_terminals_keeps_the_other() {
    let mut world = World::new();
    let (desktop, _, _) = desktop(&mut world);
    let core = &desktop.core;
    let run = core.network().run().unwrap();
    let open = || {
        core.network()
            .launch_terminal(&shell_app("Cmd", cmd(), &world.dir), Shell::Cmd, None, None)
            .unwrap()
    };
    let (first, second) = (open(), open());
    let (first_helper, second_helper) = (helper_of(first), helper_of(second));
    assert_eq!(core.network().state().apps, ["Cmd", "Cmd"]);
    type_into(first, "exit");
    assert!(
        wait(|| !alive(first) && !alive(first_helper)),
        "exit 后终端没有关"
    );
    assert!(wait(|| core.network().state().apps == ["Cmd"]));
    let opened = world.logged("app_opened");
    assert_eq!(opened.len(), 2);
    let closed = world.logged("app_closed");
    assert_eq!(closed.len(), 1, "{closed:?}");
    assert_eq!(closed[0]["details"]["kind"], "terminal");
    assert_eq!(closed[0]["details"]["app"], "Cmd");
    assert_eq!(closed[0]["details"]["reason"], "exited");
    // 两个同名的也分得清关的是先打开的那个
    assert_eq!(closed[0]["application_id"], opened[0]["application_id"]);
    assert_ne!(closed[0]["application_id"], opened[1]["application_id"]);
    assert!(
        alive(second) && alive(second_helper),
        "另一个同名终端被关了"
    );
    assert_eq!(core.network().run(), Some(run), "内核或运行编号变了");
    let marker = world.dir.join("second.txt");
    type_into(second, &format!("echo ok > \"{}\"", marker.display()));
    read_when_ready(&marker, |shown| shown.contains("ok"));
}

/// 有节点标识时加在原提示符前面；取不到节点、没有标识时提示符原样保留，
/// 不露出 `%IOSWITCH_BADGE%`，也不多出空格
#[test]
fn terminal_cli_prompt_badge_is_added_only_when_there_is_one() {
    let mut world = World::new();
    let (desktop, _, _) = desktop(&mut world);
    let core = &desktop.core;
    bash_home(&world, "PS1='mine$ '\n");
    // 测试进程可能继承了别的提示符，清掉后终端用 Cmd 的默认值
    // SAFETY: 同上，nextest 每个用例一个进程
    unsafe { std::env::remove_var("PROMPT") };
    for badge in [Some("US01"), None] {
        let file = world
            .dir
            .join(format!("cmd-{}.txt", badge.unwrap_or("none")));
        let shell = core
            .network()
            .launch_terminal(
                &shell_app("Cmd", cmd(), &world.dir),
                Shell::Cmd,
                None,
                badge,
            )
            .unwrap();
        type_into(shell, &format!("echo [%PROMPT%] > \"{}\"", file.display()));
        let shown = read_when_ready(&file, |shown| shown.contains(']'));
        match badge {
            Some(badge) => assert!(shown.contains(&format!("[{badge} $P$G]")), "{shown}"),
            None => assert!(
                shown.contains("[$P$G]"),
                "没有标识时 Cmd 的提示符被改了：{shown}"
            ),
        }
        let file = world
            .dir
            .join(format!("bash-{}.txt", badge.unwrap_or("none")));
        let shell = core
            .network()
            .launch_terminal(
                &shell_app("Git Bash", bash(), &world.dir),
                Shell::Bash,
                None,
                badge,
            )
            .unwrap();
        type_into(
            shell,
            &format!(
                "printf '[%s]' \"$PS1\" > '{}'",
                file.display().to_string().replace('\\', "/")
            ),
        );
        let shown = read_when_ready(&file, |shown| shown.contains(']'));
        match badge {
            Some(badge) => assert_eq!(shown, format!("[{badge} mine$ ]")),
            None => assert_eq!(shown, "[mine$ ]", "没有标识时 Git Bash 的提示符被改了"),
        }
    }
}

/// Cmd 打开后，第一个提示符前没有多余的文字。原来的窗口标题很长时，
/// Cmd 会多报一句 `Not enough memory resources...`
#[test]
fn terminal_cli_cmd_shows_nothing_before_the_first_prompt() {
    let mut world = World::new();
    let (desktop, _, _) = desktop(&mut world);
    // SAFETY: 同上，nextest 每个用例一个进程
    unsafe { std::env::remove_var("PROMPT") };
    // 去掉空白，长的行在屏幕上会折成几行
    let shown = |pid: u32, badge: &str| {
        let mut shown = String::new();
        let ready = wait_long(|| {
            shown = screen(pid).split_whitespace().collect();
            shown.contains(badge) && shown.ends_with('>')
        });
        assert!(ready, "没有等到提示符：{shown}");
        shown
    };

    let managed = desktop
        .core
        .network()
        .launch_terminal(
            &shell_app("Cmd", cmd(), &world.dir),
            Shell::Cmd,
            None,
            Some("US01"),
        )
        .unwrap();
    let text = shown(managed, "US01");
    assert!(text.starts_with("US01"), "提示符前有多余的文字：{text}");

    let parent = spawn_hidden_console(&format!("\"{}\" /d /k", cmd().display()), &world.dir);
    // SAFETY: 句柄是进程句柄
    let pid =
        unsafe { windows_sys::Win32::System::Threading::GetProcessId(parent.as_raw_handle()) };
    thread::sleep(Duration::from_millis(500));
    type_into(pid, &format!("title {}", "T".repeat(240)));
    type_into(pid, &format!("\"{}\" -c", desktop.cli.display()));
    let text = shown(pid, "(IOSwitch)");
    assert!(
        text.contains("返回原终端。(IOSwitch)"),
        "提示符前有多余的文字：{text}"
    );
    // 先退出子 Shell 再退出原 Shell，否则它们还占着临时目录
    type_into(pid, "exit");
    type_into(pid, "exit");
    assert!(wait(|| !alive(pid)), "Cmd 没有退出");
}

/// 以管理员身份运行程序，会弹出 UAC，要人点「是」。`wait` 时等程序结束。
/// 用户拒绝时返回 false
fn run_elevated(program: &Path, arguments: &str, wait: bool) -> bool {
    let quote = |text: &str| format!("'{}'", text.replace('\'', "''"));
    let script = format!(
        "Start-Process -Verb RunAs -WindowStyle Hidden {} -FilePath {} -ArgumentList {}",
        if wait { "-Wait" } else { "" },
        quote(&program.display().to_string()),
        quote(arguments)
    );
    Command::new("powershell.exe")
        .args(["-NoProfile", "-Command", &script])
        .status()
        .is_ok_and(|status| status.success())
}

/// 普通权限的 IOSwitch，管理员权限的终端里执行 ioswitch -s 和 ioswitch -c：
/// 都提示双方权限不同，返回非 0，不连接
#[test]
#[ignore = "会弹出 UAC，需要手动同意"]
fn elevation_admin_terminal_is_refused_by_a_normal_desktop() {
    let mut world = World::new();
    let (desktop, _, _) = desktop(&mut world);
    let pipe = std::env::var("IOSWITCH_PIPE").unwrap();
    let file = |name: &str| world.dir.join(name).display().to_string();
    let cli = desktop.cli.display().to_string();
    let script = world.dir.join("elevated.cmd");
    let lines = [
        "@echo off".to_string(),
        format!("set \"IOSWITCH_PIPE={pipe}\""),
        format!(
            "set \"IOSWITCH_DESKTOP={}\"",
            std::env::current_exe().unwrap().display()
        ),
        // 确认确实以管理员身份运行：高完整性级别
        format!(
            "whoami /groups | find \"S-1-16-12288\" > \"{}\"",
            file("high.txt")
        ),
        format!("\"{cli}\" -s > \"{}\" 2>&1", file("status.txt")),
        // 不能写成 echo %ERRORLEVEL%> 文件：echo 1> 会被当成重定向句柄 1
        format!("(echo %ERRORLEVEL%)> \"{}\"", file("status.code")),
        format!("\"{cli}\" -c < nul > \"{}\" 2>&1", file("connect.txt")),
        format!("(echo %ERRORLEVEL%)> \"{}\"", file("connect.code")),
    ];
    fs::write(&script, lines.join("\r\n") + "\r\n").unwrap();
    println!("请在弹出的 UAC 窗口里点「是」");
    assert!(
        run_elevated(&cmd(), &format!("/d /c \"{}\"", script.display()), true),
        "UAC 被拒绝"
    );
    // whoami 按控制台代码页输出，不一定是 UTF-8
    let read = |name: &str| {
        let bytes = fs::read(world.dir.join(name)).unwrap_or_default();
        String::from_utf8_lossy(&bytes).into_owned()
    };
    assert!(
        read("high.txt").contains("S-1-16-12288"),
        "终端不是以管理员身份运行的"
    );
    for (output, code) in [
        ("status.txt", "status.code"),
        ("connect.txt", "connect.code"),
    ] {
        assert_eq!(read(code).trim(), "1", "{output}：{}", read(output));
        assert!(
            read(output).contains("IOSwitch 和当前终端的权限不同，请都用普通权限打开后重试"),
            "{output}：{}",
            read(output)
        );
    }
    assert!(desktop.core.network().state().apps.is_empty());
}

/// 窗口以管理员身份运行助手（例如 Windows Terminal 里这个 Shell 设成了以管理员身份运行）：
/// 桌面端拒绝接管，不创建 Shell。要在 20 秒的窗口报到期限内点 UAC 的「是」
#[test]
#[ignore = "会弹出 UAC，需要手动同意"]
fn elevation_admin_window_is_refused() {
    let mut world = World::new();
    world.settings.hide_console = false;
    let (desktop, _, _) = desktop(&mut world);
    let launcher = world.dir.join("elevate.ps1");
    fs::write(
        &launcher,
        "param([Parameter(ValueFromRemainingArguments = $true)][string[]]$Rest)\r\n\
         $line = ($Rest | Select-Object -Skip 1 | ForEach-Object { '\"' + $_ + '\"' }) -join ' '\r\n\
         Start-Process -Verb RunAs -WindowStyle Hidden -FilePath $Rest[0] -ArgumentList $line\r\n",
    )
    .unwrap();
    let host = Host {
        program: windows_powershell(),
        args: vec![
            "-NoProfile".into(),
            "-ExecutionPolicy".into(),
            "Bypass".into(),
            "-File".into(),
            launcher.display().to_string(),
            Host::COMMAND.into(),
        ],
    };
    let before = processes();
    let had_cmd: std::collections::HashSet<u32> = before
        .processes()
        .values()
        .filter(|p| p.name().to_string_lossy().eq_ignore_ascii_case("cmd.exe"))
        .map(|p| p.pid().as_u32())
        .collect();
    println!("请在 20 秒内点 UAC 窗口里的「是」");
    let error = desktop
        .core
        .network()
        .launch_terminal(
            &shell_app("Cmd", cmd(), &world.dir),
            Shell::Cmd,
            Some(&host),
            None,
        )
        .expect_err("管理员权限的窗口不能接管");
    assert!(error.to_string().contains("权限不同"), "{error}");
    assert!(desktop.core.network().state().apps.is_empty());
    let new_cmd: Vec<u32> = processes()
        .processes()
        .values()
        .filter(|p| p.name().to_string_lossy().eq_ignore_ascii_case("cmd.exe"))
        .map(|p| p.pid().as_u32())
        .filter(|pid| !had_cmd.contains(pid) && alive(*pid))
        .collect();
    assert!(new_cmd.is_empty(), "创建了 Shell：{new_cmd:?}");
}

const ELEVATED_DESKTOP: &str = "ioswitch-elevated-desktop.txt";

/// 由下一个用例以管理员身份启动，扮演以管理员身份运行的 IOSwitch。
/// 参数经临时文件传：以管理员身份启动的进程拿不到父进程的环境变量
#[test]
#[ignore = "由 elevation_normal_terminal_is_refused_by_an_admin_desktop 以管理员身份启动"]
fn uac_child_admin_desktop() {
    // 只在被下一个用例以管理员身份启动时做事，普通权限下直接返回
    if !ioswitch_terminal::process::current_elevated() {
        return;
    }
    let text = fs::read_to_string(std::env::temp_dir().join(ELEVATED_DESKTOP)).expect("缺少参数");
    let lines: Vec<&str> = text.lines().collect();
    let [pipe, cli, ready, done, data] = lines[..] else {
        panic!("参数不对");
    };
    let data = PathBuf::from(data);
    fs::create_dir_all(&data).unwrap();
    let settings = Settings::new(data.join("mihomo.exe"), data.join("run"), None);
    let core = Core::open(data.clone(), None, None, settings).unwrap();
    let server = ipc::start(
        core.clone(),
        ipc::Options {
            name: pipe.into(),
            cli: cli.into(),
        },
    )
    .unwrap();
    fs::write(ready, "ok").unwrap();
    let end = Instant::now() + Duration::from_secs(120);
    while !Path::new(done).exists() && Instant::now() < end {
        thread::sleep(Duration::from_millis(100));
    }
    server.stop();
    drop(core);
    let _ = fs::remove_dir_all(&data);
}

/// 管理员权限的 IOSwitch，普通终端执行 ioswitch -s 和 ioswitch -c：都提示双方权限不同
#[test]
#[ignore = "会弹出 UAC，需要手动同意"]
fn elevation_normal_terminal_is_refused_by_an_admin_desktop() {
    let world = World::new();
    let cli = cli(&world);
    let name = pipe_name();
    let ready = world.dir.join("ready.txt");
    let done = world.dir.join("done.txt");
    let data = std::env::temp_dir().join(format!("ioswitch-elevated-{}", std::process::id()));
    let params = std::env::temp_dir().join(ELEVATED_DESKTOP);
    fs::write(
        &params,
        [
            name.clone(),
            cli.display().to_string(),
            ready.display().to_string(),
            done.display().to_string(),
            data.display().to_string(),
        ]
        .join("\n"),
    )
    .unwrap();
    println!("请在弹出的 UAC 窗口里点「是」");
    assert!(
        run_elevated(
            &std::env::current_exe().unwrap(),
            "--exact terminal_cli::uac_child_admin_desktop --ignored --nocapture",
            false
        ),
        "UAC 被拒绝"
    );
    let end = Instant::now() + Duration::from_secs(180);
    while !ready.exists() {
        assert!(Instant::now() < end, "管理员权限的桌面端没有启动");
        thread::sleep(Duration::from_millis(200));
    }
    for args in [&["-s"][..], &["-c"]] {
        let output = without_proxies(Command::new(&cli).args(args))
            .env("IOSWITCH_PIPE", &name)
            .env("IOSWITCH_DESKTOP", std::env::current_exe().unwrap())
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let err = text(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{args:?}：{err}");
        assert!(
            err.contains("IOSwitch 和当前终端的权限不同，请都用普通权限打开后重试"),
            "{args:?}：{err}"
        );
    }
    fs::write(&done, "ok").unwrap();
    let _ = fs::remove_file(params);
    thread::sleep(Duration::from_secs(1));
}

/// AutoRun 用例的注册表值：只在 IOSwitch 启动的 Cmd 里生效，这时才有 IOSWITCH_TICKET
const AUTORUN_TEST: &str = r#"if defined IOSWITCH_TICKET (set "http_proxy=http://10.0.0.1:1" & set "PROMPT=[autorun] $P$G" & echo IOSWITCH_AUTORUN_TEST>>"%IOSWITCH_CWD%\autorun.txt")"#;

/// Cmd 的 AutoRun 在启动脚本复核之前执行：它改的代理被修正，它设的提示符保留并加上标识，
/// 只执行一次。受管终端和 ioswitch -c 各验一次。
/// AutoRun 只能写在当前用户的注册表里，所以只在 CI 用完就销毁的机器上跑，不改开发者的电脑
#[test]
#[ignore = "要改当前用户的注册表，只在 CI 跑"]
fn autorun_cmd_runs_once_before_the_check() {
    assert!(
        std::env::var("GITHUB_ACTIONS").is_ok_and(|value| value == "true"),
        "这个用例会改当前用户的注册表，只在 CI 跑"
    );
    let configured = Command::new("reg")
        .args([
            "add",
            r"HKCU\Software\Microsoft\Command Processor",
            "/v",
            "AutoRun",
            "/d",
            AUTORUN_TEST,
            "/f",
        ])
        .creation_flags(NO_WINDOW)
        .output()
        .unwrap();
    assert!(
        configured.status.success(),
        "AutoRun 没有写进注册表：{}",
        text(&configured.stderr)
    );
    let mut world = World::new();
    let (desktop, _, _) = desktop(&mut world);
    let core = &desktop.core;
    let port = running_port(core);
    // SAFETY: nextest 每个用例一个进程
    unsafe { std::env::remove_var("PROMPT") };

    // 受管终端
    let managed = world.dir.join("managed");
    fs::create_dir_all(&managed).unwrap();
    let shell = core
        .network()
        .launch_terminal(
            &shell_app("Cmd", cmd(), &managed),
            Shell::Cmd,
            None,
            Some("US01"),
        )
        .expect("受管 Cmd 没有打开");
    let dump = managed.join("env.txt");
    type_into(
        shell,
        &format!("set > \"{0}\" & echo [%PROMPT%] >> \"{0}\"", dump.display()),
    );
    let shown = read_when_ready(&dump, |shown| shown.contains("[US01"));
    assert_profile_env(&shown, port, "AutoRun 之后");
    assert!(
        shown.contains("[US01 [autorun] $P$G]"),
        "AutoRun 的提示符没保留：{shown}"
    );
    let runs = fs::read_to_string(managed.join("autorun.txt")).unwrap_or_default();
    assert_eq!(runs.lines().count(), 1, "AutoRun 执行次数不对：{runs}");

    // ioswitch -c
    use std::io::Write as _;
    let plain = world.dir.join("plain");
    fs::create_dir_all(&plain).unwrap();
    let mut child = without_proxies(Command::new(&desktop.cli).arg("-c").current_dir(&plain))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"echo [%PROMPT%][%http_proxy%]\r\nexit 0\r\n")
        .unwrap();
    let output = child.wait_with_output().unwrap();
    let out = text(&output.stdout);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    assert!(
        text(&output.stderr).contains("http_proxy 指向其他代理"),
        "没有提醒 AutoRun 改了代理"
    );
    assert!(
        out.contains(&format!(
            "[(IOSwitch) [autorun] $P$G][http://127.0.0.1:{port}]"
        )),
        "{out}"
    );
    let runs = fs::read_to_string(plain.join("autorun.txt")).unwrap_or_default();
    assert_eq!(runs.lines().count(), 1, "AutoRun 执行次数不对：{runs}");
}

/// Windows PowerShell 5.1 的联网命令默认不读代理变量。受管终端和普通连接里都要经过档案，
/// 信任的局域网设备和本机照常能用
#[test]
fn terminal_cli_windows_powershell_requests_use_the_profile() {
    use std::io::Write as _;
    let ip = lan_ip();
    let mut world = World::with_lan(Some(ip));
    let (desktop, _, _) = desktop(&mut world);
    desktop.core.trust_device(&ip.to_string()).unwrap();
    let script = |out: &Path| {
        format!(
            "$ErrorActionPreference = 'Stop'; Add-Type -AssemblyName System.Net.Http
$ways = [ordered]@{{
    irm = {{ param($u) Invoke-RestMethod $u -TimeoutSec 8 }}
    iwr = {{ param($u) [Text.Encoding]::ASCII.GetString((Invoke-WebRequest $u -UseBasicParsing -TimeoutSec 8).RawContentStream.ToArray()) }}
    WebClient = {{ param($u) (New-Object Net.WebClient).DownloadString($u) }}
    HttpClient = {{ param($u) (New-Object Net.Http.HttpClient).GetStringAsync($u).GetAwaiter().GetResult() }}
}}
$lines = foreach ($way in $ways.Keys) {{ foreach ($u in 'http://{ip}:{}/', 'http://probe.test/', 'http://localhost:{}/') {{
    try {{ $r = & $ways[$way] $u }} catch {{ $r = 'failed' }}
    \"$way $u $r\"
}} }}
($lines + 'DONE') | Out-File -Encoding utf8 -LiteralPath '{}'",
            world.port("lan_a"),
            world.port("direct"),
            out.display()
        )
    };
    let load = |file: &Path| format!("iex (Get-Content -Raw -LiteralPath '{}')", file.display());

    let managed = world.dir.join("managed.txt");
    let file = world.dir.join("managed.ps1");
    fs::write(&file, script(&managed)).unwrap();
    let shell = desktop
        .core
        .network()
        .launch_terminal(
            &shell_app("Windows PowerShell", windows_powershell(), &world.dir),
            Shell::PowerShell,
            None,
            None,
        )
        .unwrap();
    type_into(shell, &load(&file));
    let managed = read_when_ready(&managed, |shown| shown.contains("DONE"));

    let plain = world.dir.join("plain.txt");
    let file = world.dir.join("plain.ps1");
    fs::write(&file, script(&plain)).unwrap();
    let connect = format!("& '{}' -c", desktop.cli.display());
    let mut child = without_proxies(
        Command::new(windows_powershell())
            .args(["-NoLogo", "-NoProfile", "-Command", &connect])
            .current_dir(&world.dir),
    )
    .stdin(Stdio::piped())
    .stdout(Stdio::null())
    .stderr(Stdio::null())
    .spawn()
    .unwrap();
    let mut input = child.stdin.take().unwrap();
    write!(input, "{}\r\nexit\r\n", load(&file)).unwrap();
    drop(input);
    let plain = read_when_ready(&plain, |shown| shown.contains("DONE"));
    child.wait().unwrap();

    for (who, shown) in [("受管终端", managed), ("普通连接", plain)] {
        for way in ["irm", "iwr", "WebClient", "HttpClient"] {
            let result = |target: &str| {
                shown
                    .lines()
                    // 5.1 写的 UTF-8 文件开头有 BOM
                    .map(|line| line.trim_start_matches('\u{feff}'))
                    .find(|line| line.starts_with(way) && line.contains(target))
                    .and_then(|line| line.trim_end().rsplit(' ').next())
                    .unwrap_or_else(|| panic!("{who} {way} 没有结果：{shown}"))
                    .to_string()
            };
            assert_eq!(result(&ip.to_string()), "lan", "{who} {way} 连不上局域网");
            assert_eq!(result("probe.test"), "via-upstream", "{who} {way}：{shown}");
            assert_eq!(result("localhost"), "direct", "{who} {way} 连不上本机服务");
        }
    }
}

/// Git、npm 和 pip 的配置文件里写了别的代理，终端里仍走档案，文件不改
#[test]
fn terminal_cli_tools_with_their_own_proxy_still_use_the_profile() {
    let mut world = World::new();
    let (desktop, _, _) = desktop(&mut world);
    // 假装是用户日常用的另一个代理：记下谁连过，立即断开
    let other = TcpListener::bind("127.0.0.1:0").unwrap();
    let elsewhere = format!("http://127.0.0.1:{}", other.local_addr().unwrap().port());
    let used: Arc<Mutex<Vec<String>>> = Arc::default();
    let log = used.clone();
    thread::spawn(move || {
        for stream in other.incoming().flatten() {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut line = String::new();
            let _ = BufReader::new(&stream).read_line(&mut line);
            log.lock().unwrap().push(line);
        }
    });
    let home = bash_home(&world, "");
    let gitconfig = format!(
        "[http]\n\tproxy = {elsewhere}\n[http \"https://github.com\"]\n\tproxy = {elsewhere}\n"
    );
    fs::write(home.join(".gitconfig"), &gitconfig).unwrap();
    fs::write(
        home.join(".npmrc"),
        format!("proxy={elsewhere}/\nhttps-proxy={elsewhere}/\nnoproxy=npm.test\n"),
    )
    .unwrap();
    fs::write(
        home.join("pip.ini"),
        format!("[global]\nproxy = {elsewhere}\n"),
    )
    .unwrap();
    let out = world.dir.join("tools.txt");
    let unix = |path: &Path| path.display().to_string().replace('\\', "/");
    let script = world.dir.join("tools.sh");
    fs::write(
        &script,
        format!(
            "export NPM_CONFIG_USERCONFIG='{home}/.npmrc' PIP_CONFIG_FILE='{home}/pip.ini' GIT_TERMINAL_PROMPT=0
git ls-remote http://git.test/x.git
git ls-remote https://github.com/x/x.git
npm view left-pad version --registry http://npm.test/ --fetch-retries 0
python -m pip download zzz --index-url http://pip.test/simple --trusted-host pip.test --no-deps --retries 0 --disable-pip-version-check
echo DONE > '{}'
",
            unix(&out),
            home = unix(&home)
        ),
    )
    .unwrap();
    let shell = desktop
        .core
        .network()
        .launch_terminal(
            &shell_app("Git Bash", bash(), &world.dir),
            Shell::Bash,
            None,
            None,
        )
        .unwrap();
    type_into(shell, &format!(". '{}' > /dev/null 2>&1", unix(&script)));
    let end = Instant::now() + Duration::from_secs(90);
    while !out.exists() {
        assert!(Instant::now() < end, "工具没有跑完");
        thread::sleep(Duration::from_millis(200));
    }
    let used = used.lock().unwrap();
    assert!(used.is_empty(), "请求改走了别的代理：{used:?}");
    for target in [
        "git.test:80",
        "github.com:443",
        "npm.test:80",
        "pip.test:80",
    ] {
        assert!(world.saw("socks", target), "{target} 没有经过档案");
    }
    assert_eq!(
        fs::read_to_string(home.join(".gitconfig")).unwrap(),
        gitconfig
    );
}

/// 内核一退出终端就关掉，不等下一轮检查：连没人监听的端口要 2 秒，
/// 等它的话，这期间端口可能被别的程序占用，接走终端里的请求
#[test]
fn terminal_cli_closes_right_after_the_core_exits() {
    let mut world = World::new();
    let (desktop, _, _) = desktop(&mut world);
    let core = &desktop.core;
    let shell = core
        .network()
        .launch_terminal(&shell_app("Cmd", cmd(), &world.dir), Shell::Cmd, None, None)
        .unwrap();
    let core_pid = core.network().state().endpoint.unwrap().core_pid;
    assert!(alive(shell) && alive(core_pid));
    Command::new("taskkill")
        .creation_flags(NO_WINDOW)
        .args(["/F", "/PID", &core_pid.to_string()])
        .output()
        .unwrap();
    assert!(wait(|| !alive(core_pid)));
    let exited = Instant::now();
    assert!(wait(|| !alive(shell)), "终端没有关闭");
    let took = exited.elapsed();
    assert!(took < Duration::from_millis(1500), "{took:?} 后才关闭");
    assert!(wait(|| core.network().state().error.is_some()));
    let error = core.network().state().error.unwrap();
    // 内核退出时系统先收回端口，稍后才标成已退出。正好查到这中间，说的就是端口
    assert!(
        ["内核意外退出", "内核端口的归属"]
            .iter()
            .any(|reason| error.contains(reason)),
        "{error}"
    );
}

/// 留着的普通子 Shell 用的还是同一个端口。档案重新启动时，出口核对通过之前它的请求都被拒绝：
/// 出口对不上就一个也不放，对得上才接着用
#[test]
fn terminal_cli_plain_connection_waits_for_the_exit_check() {
    use std::io::Write as _;
    let mut world = World::new();
    let (desktop, a, _) = desktop(&mut world);
    let core = desktop.core.clone();
    let script = world.dir.join("loop.mjs");
    // 不停地发请求，普通 HTTP 和 CONNECT 各一半
    fs::write(
        &script,
        r#"import http from "node:http";
const { hostname: host, port } = new URL(process.env.http_proxy);
const skip = () => {};
setInterval(() => {
    const headers = { host: "early.test", connection: "close" };
    http.get({ host, port, path: "http://early.test/", headers, agent: false }, res => res.resume()).on("error", skip);
    http.request({ host, port, method: "CONNECT", path: "early-tls.test:443", agent: false })
        .on("connect", (_, socket) => socket.on("error", skip).end("x"))
        .on("error", skip)
        .end();
}, 20);
setTimeout(() => process.exit(), 60000);
"#,
    )
    .unwrap();
    let mut child = without_proxies(Command::new(&desktop.cli).arg("-c").current_dir(&world.dir))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    input
        .write_all(format!("node \"{}\"\r\n", script.display()).as_bytes())
        .unwrap();
    // 上游收到的业务请求和出口探测
    let seen = |host: &str| {
        world.control("")["socks"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|target| target.as_str().unwrap().starts_with(host))
            .count()
    };
    let refused = || {
        world
            .core_log()
            .lines()
            .filter(|line| line.contains("early") && line.contains("using REJECT"))
            .count()
    };
    assert!(
        wait(|| seen("early.test") > 0 && seen("early-tls.test") > 0),
        "子 Shell 没有发出请求"
    );
    let port = running_port(&core);

    // 出口对不上：探测晚回应，拉长核对的时间
    core.stop().unwrap();
    world.control("exit=198.51.100.9&exit_delay=1500");
    let (before, probes, rejected) = (seen("early"), seen("exit.test"), refused());
    let error = core.activate(&a).unwrap_err();
    assert!(error.contains("实际 198.51.100.9"), "{error}");
    assert!(seen("exit.test") > probes, "没有核对出口");
    assert_eq!(seen("early"), before, "出口没核对就放出了请求");
    assert!(refused() > rejected, "核对期间没有请求到达内核");

    // 出口对得上：核对期间不放，通过后接着能用
    world.control(&format!("exit={EXIT}"));
    let (before, probes) = (seen("early"), seen("exit.test"));
    thread::scope(|scope| {
        let activation = scope.spawn(|| core.activate(&a));
        assert!(wait(|| seen("exit.test") > probes), "没有核对出口");
        thread::sleep(Duration::from_millis(800));
        assert_eq!(seen("early"), before, "出口没核对完就放出了请求");
        activation.join().unwrap().unwrap();
    });
    assert_eq!(running_port(&core), port, "子 Shell 要用的端口变了");
    let (plain, tls) = (seen("early.test"), seen("early-tls.test"));
    assert!(
        wait(|| seen("early.test") > plain && seen("early-tls.test") > tls),
        "核对通过后子 Shell 仍不能联网"
    );
    let _ = Command::new("taskkill")
        .creation_flags(NO_WINDOW)
        .args(["/F", "/T", "/PID", &child.id().to_string()])
        .output();
    drop(input);
    child.wait().unwrap();
}

/// 不认代理变量的程序也绕不过档案：受管终端、普通连接里直连外网立即被拒绝，
/// 它们启动的程序也一样，经档案的请求照常。地址是文档专用的，不通向任何机器
#[test]
fn terminal_cli_programs_cannot_bypass_the_profile() {
    let mut world = World::new();
    let (desktop, _a, _b) = desktop(&mut world);
    // 10013 是 Windows 说不允许连接。没拦住的话要等到超时
    // 结果攒齐了一次写完：下面在不停地读这个文件，5.1 的 Add-Content 碰上了会丢行
    let line = |who: &str| {
        format!(
            "curl.exe -sk -m 10 -o nul https://{who}.cut.test/ & cmd /d /c powershell -NoProfile -Command \"$all = foreach ($at in '192.0.2.1', '2001:db8::1') {{ $e = try {{ (New-Object Net.Sockets.Socket ([Net.IPAddress]$at).AddressFamily, Stream, Tcp).Connect($at, 443) }} catch {{ $_.Exception.InnerException.ErrorCode }}; [string]$e }}; Set-Content {who}.txt ($all + 'end')\""
        )
    };
    let shell = desktop
        .core
        .network()
        .launch_terminal(&shell_app("Cmd", cmd(), &world.dir), Shell::Cmd, None, None)
        .unwrap();
    type_into(shell, &line("managed"));
    let mut child = without_proxies(Command::new(&desktop.cli).arg("-c").current_dir(&world.dir))
        .env("ComSpec", cmd())
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    write!(child.stdin.as_mut().unwrap(), "{}\r\n", line("plain")).unwrap();
    for who in ["managed", "plain"] {
        let file = world.dir.join(format!("{who}.txt"));
        let text = read_when_ready(&file, |text| text.contains("end"));
        let codes: Vec<_> = text.lines().map(str::trim).collect();
        // 电脑没有 IPv6 时报的是没有路由
        let [v4, v6, "end"] = codes[..] else {
            panic!("{who}：{text}");
        };
        assert!(
            v4 == "10013" && ["10013", "10051"].contains(&v6),
            "{who}：{text}"
        );
        assert!(
            world.saw("socks", &format!("{who}.cut.test")),
            "{who} 走不了档案"
        );
    }
    let _ = Command::new("taskkill")
        .creation_flags(NO_WINDOW)
        .args(["/F", "/T", "/PID", &child.id().to_string()])
        .output();
    child.wait().unwrap();
}

/// 断网保护没装好就不打开，开着的时候失效了就全部关掉
#[test]
fn terminal_cli_needs_the_fence_all_the_time() {
    let mut world = World::new();
    let up = Arc::new(AtomicBool::new(false));
    let state = up.clone();
    world.settings.fence = Some(Fence::testing(
        move || match state.load(Ordering::Relaxed) {
            true => Ok(()),
            false => Err(Problem::Missing),
        },
        || Ok(()),
    ));
    let (desktop, _a, _b) = desktop(&mut world);
    let open = || {
        desktop.core.network().launch_terminal(
            &shell_app("Cmd", cmd(), &world.dir),
            Shell::Cmd,
            None,
            None,
        )
    };
    let error = open().unwrap_err().to_string();
    assert!(error.contains("还没有安装断网保护"), "{error}");
    assert_eq!(desktop.core.snapshot().manager.status, Status::Running);

    up.store(true, Ordering::Relaxed);
    let shell = open().unwrap();
    assert!(alive(shell));
    up.store(false, Ordering::Relaxed);
    assert!(wait(|| !alive(shell)), "失效后终端还开着");
    let mut error = None;
    assert!(wait(|| {
        error = desktop.core.snapshot().manager.error;
        error.is_some()
    }));
    assert!(error.unwrap().contains("断网保护失效"));
}

/// 规则还在却拦不住，只有打开时的试连看得出来：碰巧一次不算，确定了就连开着的一起关掉
#[test]
fn terminal_cli_opening_finds_a_fence_that_lets_through() {
    let mut world = World::new();
    let leaks = Arc::new(AtomicUsize::new(0));
    let left = leaks.clone();
    world.settings.fence = Some(Fence::testing(
        || Ok(()),
        move || {
            let leak = left.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1));
            match leak {
                Ok(_) => Err(Problem::Open),
                Err(_) => Ok(()),
            }
        },
    ));
    let (desktop, _a, _b) = desktop(&mut world);
    let open = || {
        desktop.core.network().launch_terminal(
            &shell_app("Cmd", cmd(), &world.dir),
            Shell::Cmd,
            None,
            None,
        )
    };
    let first = open().unwrap();
    leaks.store(1, Ordering::Relaxed);
    let second = open().unwrap();
    assert!(alive(first) && alive(second));

    leaks.store(2, Ordering::Relaxed);
    let error = open().unwrap_err().to_string();
    assert!(error.contains("断网保护没有生效"), "{error}");
    assert!(
        wait(|| !alive(first) && !alive(second)),
        "拦不住了终端还开着"
    );
    let error = desktop.core.snapshot().manager.error.unwrap();
    assert!(error.contains("断网保护失效"), "{error}");
    // 打开三次，第二次多试一遍，第三次两遍都没拦住
    let tests = world.logged("fence_self_test");
    let results: Vec<_> = tests
        .iter()
        .map(|line| {
            assert_eq!(line["self_test"], true);
            assert_eq!(line["details"]["stage"], "before_open");
            line["result"].as_str().unwrap()
        })
        .collect();
    assert_eq!(
        results,
        ["success", "failed", "success", "failed", "failed"]
    );
    assert_eq!(tests[4]["details"]["failures_in_a_row"], 2);
    assert_eq!(world.logged("fence_lost").len(), 1);
}

/// 规则还在却拦不住，不用等下次打开：开着的时候会定期试连。没做完的、碰巧一次的都不关
#[test]
fn terminal_cli_keeps_probing_the_fence_while_open() {
    const BLOCKED: usize = 0;
    const UNFINISHED: usize = 1;
    const ONCE: usize = 2;
    const OPEN: usize = 3;
    let mut world = World::new();
    let state = Arc::new(AtomicUsize::new(BLOCKED));
    let tries = Arc::new(AtomicUsize::new(0));
    let (now, count) = (state.clone(), tries.clone());
    let pace = Duration::from_millis(200);
    world.settings.fence = Some(
        Fence::testing(
            || Ok(()),
            move || {
                count.fetch_add(1, Ordering::Relaxed);
                match now.load(Ordering::Relaxed) {
                    UNFINISHED => Err(Problem::Unfinished),
                    ONCE => {
                        now.store(BLOCKED, Ordering::Relaxed);
                        Err(Problem::Open)
                    }
                    OPEN => Err(Problem::Open),
                    _ => Ok(()),
                }
            },
        )
        .paced(pace, pace),
    );
    let (desktop, _a, _b) = desktop(&mut world);
    let shell = desktop
        .core
        .network()
        .launch_terminal(&shell_app("Cmd", cmd(), &world.dir), Shell::Cmd, None, None)
        .unwrap();
    for harmless in [BLOCKED, UNFINISHED, ONCE] {
        state.store(harmless, Ordering::Relaxed);
        let before = tries.load(Ordering::Relaxed);
        assert!(
            wait(|| tries.load(Ordering::Relaxed) >= before + 2),
            "开着的时候没有试连"
        );
        assert!(alive(shell), "{harmless} 不该关掉终端");
    }
    assert_eq!(desktop.core.snapshot().manager.status, Status::Running);

    state.store(OPEN, Ordering::Relaxed);
    assert!(wait(|| !alive(shell)), "拦不住了终端还开着");
    let mut error = None;
    assert!(wait(|| {
        error = desktop.core.snapshot().manager.error;
        error.is_some()
    }));
    let error = error.unwrap();
    assert!(error.contains("断网保护失效"), "{error}");
}

/// 打开前真的查一次出口。查不到就不打开，已经开着的不受影响；出口变了，开着的也一起关掉
#[test]
fn terminal_cli_opens_only_when_the_exit_is_unchanged() {
    let mut world = World::new();
    let (desktop, a, _) = desktop(&mut world);
    let network = desktop.core.network();
    let app = shell_app("Cmd", cmd(), &world.dir);
    let open = || network.launch_terminal(&app, Shell::Cmd, None, None);
    let connect = |args: &[&str]| {
        let output = run_cli(&desktop.cli, args, &world.dir);
        (output.status.code(), text(&output.stderr))
    };
    let first = open().unwrap();

    world.control("exit=none");
    let error = open().unwrap_err().to_string();
    assert!(error.contains("连不上这个节点，没有打开"), "{error}");
    let error = network.launch(&world.app("app")).unwrap_err().to_string();
    assert!(error.contains("连不上这个节点，没有打开"), "{error}");
    for args in [&["-c"][..], &["-c", "--managed"]] {
        let (code, shown) = connect(args);
        assert_eq!(code, Some(1), "{args:?}：{shown}");
        assert!(
            shown.contains("连不上这个节点，没有打开"),
            "{args:?}：{shown}"
        );
    }
    assert_eq!(desktop.core.snapshot().manager.status, Status::Running);
    assert!(alive(first), "查不到出口不该关掉已经开着的终端");

    // 只失败一次会重试，不挡住打开
    world.control(&format!("exit={EXIT}&exit_failures=1"));
    let second = open().unwrap();
    assert!(alive(second));
    let (code, shown) = connect(&["-c"]);
    assert_eq!(code, Some(0), "{shown}");

    for args in [None, Some(&["-c"][..])] {
        world.control("exit=198.51.100.7");
        let error = match args {
            None => open().unwrap_err().to_string(),
            Some(args) => connect(args).1,
        };
        assert!(error.contains("节点的 IP 变了，没有打开"), "{error}");
        assert!(wait(
            || desktop.core.snapshot().manager.status == Status::Failed
        ));
        world.control(&format!("exit={EXIT}"));
        desktop.core.activate(&a).unwrap();
    }
    assert!(
        wait(|| !alive(first) && !alive(second)),
        "出口变了终端还开着"
    );
}

/// 订阅刚换了出口节点的参数，档案还没查到新出口时打开终端：接受新的出口，照常打开
#[test]
fn terminal_cli_opening_accepts_the_exit_of_an_updated_node() {
    let mut world = World::new();
    let (desktop, a, _) = desktop(&mut world);
    let exit = |kind: &str, port: &str| proxies(&[node("出口", kind, world.port(port))]);
    world.airport(&exit("socks5", "socks"));
    let proxy = desktop
        .core
        .import_proxies(&[], &world.airport_url())
        .unwrap()
        .remove(0);
    desktop.core.set_line(&a, &proxy, "出口").unwrap();

    world.airport(&exit("http", "http"));
    desktop.core.update_proxy(&proxy).unwrap();
    world.control("exit=198.51.100.7");
    let shell = desktop
        .core
        .network()
        .launch_terminal(&shell_app("Cmd", cmd(), &world.dir), Shell::Cmd, None, None)
        .unwrap();
    assert!(alive(shell));
    let state = desktop.core.snapshot().manager;
    assert_eq!(state.exit_ip, Some("198.51.100.7".parse().unwrap()));
}

/// 工具自己的配置里写了别的代理：能用变量盖过去的照样走档案，盖不过去的在进入时提醒
#[test]
fn terminal_cli_tool_configs_do_not_override_the_profile() {
    let mut world = World::new();
    let (desktop, a, _b) = desktop(&mut world);
    let other = format!("http://127.0.0.1:{}", world.port("http"));
    let write = |file: &str, text: String| {
        let path = world.dir.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    };
    write(
        "cargo/config.toml",
        format!(
            "[http]\nproxy = \"{other}\"\n[net]\nretry = 0\n[registries.x]\nindex = \"sparse+https://cargo.tool.test/\"\n"
        ),
    );
    write(
        "pnpm/.npmrc",
        format!("proxy={other}\nhttps-proxy={other}\n"),
    );
    // 查的是默认 CLI 账号的配置，不是电脑原来的
    let codex = desktop
        .core
        .add_account(&a, Platform::Gpt, "主账号", Browser::Edge)
        .unwrap();
    write(
        &format!("browsers/{codex}/.codex/.env"),
        format!("HTTPS_PROXY={other}\n"),
    );
    let log = world.dir.join("plain.log");
    let mut child = without_proxies(Command::new(&desktop.cli).arg("-c").current_dir(&world.dir))
        .env("ComSpec", cmd())
        .env("CARGO_HOME", world.dir.join("cargo"))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(fs::File::create(&log).unwrap())
        .spawn()
        .unwrap();
    write!(
        child.stdin.as_mut().unwrap(),
        "start /b cargo search foo --registry x\r\ncd pnpm\r\nstart /b cmd /c pnpm view foo --registry https://pnpm.tool.test/\r\n"
    )
    .unwrap();
    for host in ["cargo.tool.test", "pnpm.tool.test"] {
        assert!(wait(|| world.saw("socks", host)), "{host} 没有走档案");
        assert!(!world.saw("http", host), "{host} 走了配置里的代理");
    }
    let shown = read_when_ready(&log, |text| text.contains("不走档案"));
    assert!(
        shown.contains("Codex") && shown.contains(r"\.codex\.env"),
        "{shown}"
    );
    let _ = Command::new("taskkill")
        .creation_flags(NO_WINDOW)
        .args(["/F", "/T", "/PID", &child.id().to_string()])
        .output();
    child.wait().unwrap();
}

#[path = "links.rs"]
mod links;
