//! 真正启动、退出并重启 ioswitch-desktop.exe。驱动不持有应用的 Core。
#[path = "taskbar.rs"]
mod taskbar;
#[path = "ui.rs"]
mod ui;

use super::{Input, cleaned};
use crate::{
    Check,
    clients::{Report, Shell},
    current, identity, terminal,
    verdict::Verdict::{self, *},
};
use ioswitch_desktop_lib::network::Endpoint;
use ioswitch_terminal::protocol::QUIT_EVENT;
use std::{
    env,
    ffi::OsStr,
    fs,
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    os::windows::process::CommandExt,
    path::Path,
    process::{Child, Command, ExitCode, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};
use sysinfo::Pid;
use ui::{ADDRESS, Com, Ui, wait};
use windows_sys::Win32::{
    Foundation::CloseHandle,
    System::Threading::{CREATE_NO_WINDOW, EVENT_MODIFY_STATE, OpenEventW, SetEvent},
};

/// 终端里的客户端中途退出时，把原因写在这个文件里
const PROBLEM: &str = "problem";

#[derive(serde::Serialize, serde::Deserialize)]
struct Receipt {
    client: u32,
    core: u32,
    proxy: u16,
    controller: u16,
    status: Verdict,
    reason: String,
}

// 桌面启动的 PowerShell 只运行此固定客户端。按一次标记做一次请求，
// 不开放控制端口，不接受外部传入的命令。退出时随受管进程树一起停止。
pub fn client() -> ExitCode {
    let Ok(run) = env::var("IOSWITCH_E2E_RUN") else {
        return Unexecuted.into();
    };
    let work = env::temp_dir().join(run);
    // 这里的输出没有人看，写下原因交给驱动
    let give_up = |why: &str| {
        let _ = fs::write(work.join(PROBLEM), why);
        Failed.into()
    };
    let session = match terminal() {
        Ok(session) => session,
        Err(why) => return give_up(&why),
    };
    let data = work.join("desktop");
    let Some(profile) = current(&data) else {
        return give_up("读不到当前档案");
    };
    let log = work.join("mihomo.log");
    if let Err((_, why)) = profile.follow(session.at, &log) {
        return give_up(why);
    }
    // 没装 PowerShell 7 时受管终端是 Windows PowerShell，业务命令脚本要 PowerShell 7，在终端里另起
    let pwsh = ioswitch_desktop_lib::app::powershell()
        .map(Path::to_owned)
        .unwrap_or(session.pwsh);
    let shell = Shell {
        at: session.at,
        exit: profile.exit,
        log: &log,
        pwsh: &pwsh,
        manager: None,
    };
    let request = work.join("request");
    let tmp = work.join("reply.tmp");
    while work.is_dir() {
        if fs::remove_file(&request).is_err() {
            thread::sleep(Duration::from_millis(100));
            continue;
        }
        let (status, reason) = shell.probe(&work);
        let receipt = Receipt {
            client: std::process::id(),
            core: shell.at.core_pid,
            proxy: shell.at.proxy_port,
            controller: shell.at.controller_port,
            status,
            reason,
        };
        let sent = serde_json::to_vec(&receipt)
            .map_err(Into::into)
            .and_then(|body| fs::write(&tmp, body))
            .and_then(|()| fs::rename(&tmp, work.join("reply")));
        if let Err(error) = sent {
            return give_up(&format!("写不了结果：{error}"));
        }
    }
    Failed.into()
}

struct Desktop(Child);

impl Desktop {
    fn start(work: &Path) -> Check<Self> {
        let exe = env::current_exe()
            .ok()
            .and_then(|p| Some(p.parent()?.parent()?.join("ioswitch-desktop.exe")))
            .filter(|p| p.is_file())
            .ok_or((Unexecuted, "请先构建桌面程序"))?;
        let webview = work.join("webview");
        Self::open(
            &exe,
            work,
            &[
                ("IOSWITCH_E2E_RUN", work.file_name().unwrap()),
                ("WEBVIEW2_USER_DATA_FOLDER", webview.as_os_str()),
            ],
        )
    }

    fn open(exe: &Path, dir: &Path, vars: &[(&str, &OsStr)]) -> Check<Self> {
        let child = Command::new(exe)
            .envs(vars.iter().copied())
            .env(
                "WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS",
                "--force-renderer-accessibility",
            )
            .env_remove("IOSWITCH_E2E_CONFIG")
            .env_remove("IOSWITCH_E2E_NODE")
            .env_remove("IOSWITCH_E2E_NODE_2")
            .current_dir(dir)
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            // 桌面程序中途退出时，原因只写在这里
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|_| (Failed, "无法启动桌面程序"))?;
        Ok(Self(child))
    }

    /// 发退出信号，和托盘里确认退出走同一段代码，但不弹菜单和确认框，免得打扰正在用电脑的人。
    /// 不用 `ioswitch __close`：它会替桌面端结束没关掉的程序，查不出桌面端自己有没有清理干净
    fn quit(&self, work: &Path) -> Check {
        let name = format!("{QUIT_EVENT}-{}\0", work.file_name().unwrap().display());
        let name: Vec<u16> = name.encode_utf16().collect();
        // SAFETY: 名称以 0 结尾，句柄检查后使用并关闭
        let sent = unsafe {
            let event = OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr());
            !event.is_null() && {
                let sent = SetEvent(event) != 0;
                CloseHandle(event);
                sent
            }
        };
        sent.then_some(()).ok_or((Failed, "无法通知桌面程序退出"))
    }

    fn exited(&mut self) -> Check {
        let status = wait(15, "桌面进程没有退出", || {
            self.0.try_wait().ok().flatten()
        })?;
        if !status.success() {
            return Err((Failed, "桌面程序异常退出"));
        }
        Ok(())
    }

    fn probe(&self, ui: &Ui, report: &mut Report, phase: &str) -> Check<Session> {
        let [reply, request, problem] =
            ["reply", "request", PROBLEM].map(|name| report.work.join(name));
        fs::File::create_new(&request).map_err(|_| (Failed, "无法发起终端检查"))?;
        // 终端没打开时，原因只在提示里显示几秒
        let mut notice = None;
        let answer = wait(90, "受管终端未返回请求结果", || {
            notice = ui.notice().or(notice.take());
            let why = fs::read_to_string(&problem).ok();
            match why.filter(|why| !why.is_empty()) {
                Some(why) => Some(Err(why)),
                None => fs::read(&reply).ok().map(Ok),
            }
        });
        let bytes = match answer {
            Ok(Ok(bytes)) => bytes,
            lost => {
                let why = match lost {
                    Ok(Err(why)) => format!("终端里的验收程序退出了：{why}"),
                    _ if request.exists() => "终端没有取走请求".into(),
                    _ => "终端取走了请求，没有交回结果".into(),
                };
                let notice = notice.as_deref().unwrap_or("无");
                report.step(phase, Failed, &format!("{why}。界面最后的提示：{notice}"));
                return Err((Failed, "受管终端未返回请求结果"));
            }
        };
        fs::remove_file(reply).map_err(|_| (Failed, "无法清理终端检查结果"))?;
        let receipt: Receipt =
            serde_json::from_slice(&bytes).map_err(|_| (Failed, "无效的终端检查结果"))?;
        let (shell, _) =
            identity(Pid::from_u32(receipt.client)).map_err(|_| (Failed, "终端客户端已结束"))?;
        // 受管终端由 ioswitch 窗口助手创建，助手由本轮的桌面进程创建
        let (helper, _) = identity(shell).map_err(|_| (Failed, "受管终端已结束"))?;
        let (parent, helper_exe) = identity(helper).map_err(|_| (Failed, "窗口助手已结束"))?;
        if !helper_exe.ends_with("ioswitch.exe") || parent.as_u32() != self.0.id() {
            return Err((Failed, "请求不属于本轮启动的桌面进程"));
        }
        let at = Endpoint {
            core_pid: receipt.core,
            proxy_port: receipt.proxy,
            controller_port: receipt.controller,
        };
        report.step(
            phase,
            receipt.status,
            &format!(
                "桌面 PID {} → 助手 PID {helper} → PowerShell PID {shell}，内核 PID {}，{}",
                self.0.id(),
                at.core_pid,
                receipt.reason
            ),
        );
        Ok(Session {
            at,
            apps: [shell.as_u32(), receipt.client],
        })
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        // 异常中止只回收自己的进程句柄，不通过进程名杀其他实例。
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

#[derive(PartialEq)]
struct Session {
    at: Endpoint,
    apps: [u32; 2],
}

fn same_ports(a: Endpoint, b: Endpoint) -> bool {
    a.proxy_port == b.proxy_port && a.controller_port == b.controller_port
}

fn controller(profile: &crate::Current) -> Check<Vec<u8>> {
    fs::read(profile.file.with_file_name("mihomo-controller.json"))
        .map_err(|_| (Failed, "未找到当前档案的控制信息"))
}

/// 本机模拟的机场，返回的节点可以随时更换
struct Airport {
    url: String,
    node: Arc<Mutex<&'static str>>,
}

impl Airport {
    fn start(node: &'static str) -> Check<Self> {
        let err = |_| (Unexecuted, "无法启动模拟订阅服务");
        let server = TcpListener::bind("127.0.0.1:0").map_err(err)?;
        let port = server.local_addr().map_err(err)?.port();
        let node = Arc::new(Mutex::new(node));
        let current = node.clone();
        // 随验收进程一起结束
        thread::spawn(move || {
            for mut socket in server.incoming().flatten() {
                let request = BufReader::new(&socket).lines().map_while(Result::ok);
                request.take_while(|line| !line.is_empty()).for_each(drop);
                let body = format!(
                    "proxies: [{{name: {}, type: socks5, server: 127.0.0.1, port: 1}}]",
                    current.lock().unwrap()
                );
                let _ = write!(
                    socket,
                    "HTTP/1.1 200 OK\r\nContent-Disposition: attachment; filename=airport.yaml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        Ok(Self {
            url: format!("http://127.0.0.1:{port}/sub"),
            node,
        })
    }
}

/// 从空白环境开始，全部在界面上操作：选文件导入代理、填订阅地址导入并更新、新建档案
fn set_up(ui: &Ui, name: &str, input: &Input, report: &mut Report) -> Check {
    let file = std::path::absolute(&input.file).map_err(|_| (Unexecuted, "无法读取 YAML"))?;
    let file = file.to_string_lossy();
    ui.press("代理")?;
    ui.press("导入")?;
    if !ui.pick_file(&file)?.eq_ignore_ascii_case(&file) {
        return Err((Failed, "界面收到的文件与选择的不同"));
    }
    ui.press("导入")?;
    let stem = Path::new(&*file).file_stem().unwrap_or_default();
    ui.open_card(&stem.to_string_lossy())?;
    ui.lists(&input.node)?;
    ui.press("关闭")?;
    report.step(
        "选择文件导入",
        Passed,
        "在系统文件选择器里选中 YAML，代理和节点已导入",
    );

    let airport = Airport::start("更新前")?;
    ui.press("导入")?;
    ui.fill(ADDRESS, &airport.url)?;
    ui.press("导入")?;
    ui.open_card("airport")?;
    ui.lists("更新前")?;
    ui.press("关闭")?;
    *airport.node.lock().unwrap() = "更新后";
    ui.press("更新 airport")?;
    ui.open_card("airport")?;
    ui.lists("更新后")?;
    ui.press("关闭")?;
    report.step(
        "订阅地址导入",
        Passed,
        "模拟订阅已导入，内容更换后点「更新」显示新节点",
    );

    ui.press("档案")?;
    ui.press("新建档案")?;
    ui.fill("名称", name)?;
    ui.choose(&input.node)?;
    ui.press("创建")?;
    ui.press("确认创建")?;
    report.step("新建档案", Passed, "在界面上填写名称、选择节点并创建");
    Ok(())
}

/// 结束本轮桌面启动的内核，模拟它意外停止
fn end_core(pid: u32) -> Check {
    let done = Command::new("taskkill")
        .args(["/f", "/pid", &pid.to_string()])
        .creation_flags(CREATE_NO_WINDOW)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|_| (Failed, "无法结束内核"))?;
    done.success().then_some(()).ok_or((Failed, "无法结束内核"))
}

/// 按用户的顺序走一遍：导入文件和订阅、新建档案、激活、从「终端」菜单打开 PowerShell、关闭窗口、
/// 托盘左键和菜单、重复启动、退出、重新启动。
/// 关闭窗口后，内核、端口和终端都不能变，请求仍走档案线路；退出后全部清理干净。
/// 重新启动时不点激活，要自动恢复原来的档案、出口、端口和密钥。再收到托盘、停掉内核，点弹窗回来重试。
/// 最后按更新前的方式关掉。
/// 托盘的「退出」和确认框不在这里点。
pub(super) fn run(dir: &Path, input: &Input, report: &mut Report) -> Check {
    let name = "工作";
    fs::write(dir.join("profiles.json"), "{}").map_err(|_| (Unexecuted, "无法创建临时档案目录"))?;
    if !taskbar::start() {
        return Err((Unexecuted, "请使用 pnpm test:e2e:desktop"));
    }
    let _com = Com::start()?;
    let mut app = Desktop::start(&report.work)?;
    let pid = app.0.id();
    let ui = Ui::find(pid)?;
    set_up(&ui, name, input, report)?;
    ui.activate()?;
    let profile = wait(65, "未完成桌面档案激活", || current(dir))?;
    if profile.node != input.node || input.expected.is_some_and(|exit| exit != profile.exit) {
        return Err((Failed, "桌面节点或出口不符"));
    }
    ui.launch(name, profile.exit)?;
    let saved = controller(&profile)?;
    let session = app.probe(&ui, report, "桌面启动/终端")?;

    ui.hide()?;
    if app.probe(&ui, report, "关闭窗口后/终端")? != session {
        return Err((Failed, "关闭窗口更换了内核或终端"));
    }
    ui.restore()?;
    report.step("托盘左键", Passed, "恢复原窗口");
    ui.hide()?;
    ui.menu("打开")?;
    ui.visible(true)?;
    report.step("托盘菜单", Passed, "右键菜单「打开」恢复原窗口");

    ui.hide()?;
    Desktop::start(&report.work)?.exited()?;
    ui.visible(true)?;
    report.step("重复启动", Passed, "第二个进程退出，原窗口恢复");

    app.quit(&report.work)?;
    app.exited()?;
    cleaned(session.at, &session.apps)?;
    report.step(
        "退出",
        Passed,
        "桌面端正常退出，内核、终端、子进程和监听均已清理",
    );

    let mut second = Desktop::start(&report.work)?;
    let next = Ui::find(second.0.id())?;
    // 不点击激活或重试
    next.launch(name, profile.exit)?;
    let restarted = second.probe(&next, report, "桌面重启后/终端")?;
    let restored = current(dir).ok_or((Failed, "重启未恢复当前档案"))?;
    if pid == second.0.id()
        || session.at.core_pid == restarted.at.core_pid
        || !same_ports(session.at, restarted.at)
        || profile.file != restored.file
        || profile.exit != restored.exit
        || profile.node != restored.node
        || saved != controller(&restored)?
    {
        return Err((Failed, "重启后进程、档案、出口、端口或密钥不符"));
    }
    report.step(
        "真实桌面重启",
        Passed,
        "新进程自动恢复原档案、出口、端口和密钥",
    );

    next.press("设置")?;
    next.downloads_visible()?;
    next.hide()?;
    end_core(restarted.at.core_pid)?;
    next.open_notice("应用已全部关闭")?;
    next.visible(true)?;
    // 只有档案页有这个按钮
    next.press("重试")?;
    next.launch(name, profile.exit)?;
    let restarted = second.probe(&next, report, "点弹窗恢复后/终端")?;
    report.step(
        "收在托盘时的弹窗",
        Passed,
        "内核停掉后右下角弹窗，点它打开档案页，重试后恢复",
    );

    // 只调用安装程序用的命令，不真的更新
    let exe = env::current_exe().map_err(|_| (Failed, "无法定位桌面程序"))?;
    let dir = exe.ancestors().nth(2).ok_or((Failed, "无法定位桌面程序"))?;
    let closed = Command::new(dir.join(r"cli\ioswitch.exe"))
        .args(["__close", "run"])
        .arg(dir)
        .env("IOSWITCH_E2E_RUN", report.work.file_name().unwrap())
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .map_err(|_| (Failed, "无法运行 ioswitch.exe"))?;
    if !closed.success() {
        return Err((Failed, "更新前没能关掉 IOSwitch"));
    }
    // 退出码是 0 才说明桌面端自己退出，不是被结束的
    second.exited()?;
    cleaned(restarted.at, &restarted.apps)?;
    report.step(
        "更新前关闭",
        Passed,
        "安装程序用的命令让桌面端正常退出，内核、终端、子进程和监听均已清理",
    );
    Ok(())
}
