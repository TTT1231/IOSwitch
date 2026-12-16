//! 安装正式版安装包，启动、使用、退出后卸载。应用本身不含任何验收开关，
//! 只在构建时换了名称和标识，因此有自己的安装目录、数据目录和卸载项。
use super::{
    Desktop, cleaned,
    ui::{Com, Overflow, Ui, wait},
};
use crate::{
    Check,
    clients::Report,
    current, identity,
    verdict::Verdict::*,
    workflow::{Input, open},
};
use ioswitch_desktop_lib::network::{
    Connection, Endpoint, Settings, listeners, observe::profile_request,
};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
use windows_sys::{
    Win32::{
        Foundation::CloseHandle,
        System::Threading::{OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE},
    },
    core::w,
};

const NAME: &str = "ioswitch-e2e";
const DATA: &str = "com.ioswitch.desktop.e2e";
const UNINSTALL: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\ioswitch-e2e";
/// 安装包记住上次安装位置的地方，卸载程序不会删
const REMEMBERED: &str = r"HKCU\Software\ioswitch-e2e";

fn folder(name: &str) -> Check<PathBuf> {
    env::var_os(name)
        .map(PathBuf::from)
        .ok_or((Unexecuted, "缺少用户目录"))
}

/// 中途失败时也要卸载并删掉自己的数据
struct Installed {
    dir: PathBuf,
    data: PathBuf,
}

impl Installed {
    fn uninstall(&self) -> Check {
        let exe = self.dir.join("uninstall.exe");
        if exe.is_file() {
            Command::new(exe)
                .arg("/S")
                .status()
                .map_err(|_| (Failed, "无法运行卸载程序"))?;
        }
        // 卸载程序会复制自己后立即返回
        wait(30, "卸载后仍有残留", || {
            (!self.dir.exists() && !exists(UNINSTALL) && shortcuts().ok()?.is_empty()).then_some(())
        })
    }

    fn forget(&self) -> Check {
        if exists(REMEMBERED) {
            let _ = Command::new("reg.exe")
                .args(["delete", REMEMBERED, "/f"])
                .output();
        }
        // WebView2 的子进程可能在主窗口退出后才释放文件
        wait(15, "无法删除验收数据", || {
            let _ = fs::remove_dir_all(&self.data);
            (!self.data.exists() && !exists(REMEMBERED)).then_some(())
        })
    }
}

impl Drop for Installed {
    fn drop(&mut self) {
        let _ = self.uninstall();
        let _ = self.forget();
    }
}

fn exists(key: &str) -> bool {
    Command::new("reg.exe")
        .args(["query", key])
        .output()
        .is_ok_and(|out| out.status.success())
}

fn shortcuts() -> Check<Vec<PathBuf>> {
    let desktop = folder("USERPROFILE")?.join("Desktop");
    let menu = folder("APPDATA")?.join(r"Microsoft\Windows\Start Menu\Programs");
    let file = format!("{NAME}.lnk");
    let all = [desktop.join(&file), menu.join(&file), menu.join(NAME)];
    Ok(all.into_iter().filter(|path| path.exists()).collect())
}

fn running() -> bool {
    // SAFETY: 名称以 0 结尾，句柄非空时关闭
    unsafe {
        let lock = OpenMutexW(
            SYNCHRONIZATION_SYNCHRONIZE,
            0,
            w!("Local\\ioswitch-desktop"),
        );
        !lock.is_null() && CloseHandle(lock) != 0
    }
}

/// 系统可能把用户目录重定向到别处，按实际位置比较
fn same_file(a: &Path, b: &Path) -> bool {
    a.canonicalize()
        .ok()
        .zip(b.canonicalize().ok())
        .is_some_and(|(a, b)| a == b)
}

fn child(parent: u32, exe: &str) -> Option<(u32, PathBuf)> {
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing().with_exe(UpdateKind::Always),
    );
    system.processes().values().find_map(|p| {
        let path = p.exe()?;
        let name = path.file_name()?.to_str()?;
        (p.parent() == Some(Pid::from_u32(parent)) && name.eq_ignore_ascii_case(exe))
            .then(|| (p.pid().as_u32(), path.to_owned()))
    })
}

/// 从应用的代理入口发出请求，出口和内核日志都要对得上
fn request(at: Endpoint, exit: std::net::Ipv4Addr, log: &Path) -> Check<String> {
    let out = Command::new("curl.exe")
        .args(["-sS", "-m", "30", "--noproxy", "", "-x"])
        .arg(format!("http://127.0.0.1:{}", at.proxy_port))
        .args(["-w", "\n%{local_port}", "https://api.ipify.org"])
        .output()
        .map_err(|_| (Unexecuted, "找不到 curl.exe"))?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let (ip, port) = text.rsplit_once('\n').unwrap_or_default();
    if !out.status.success() || ip.trim() != exit.to_string() {
        return Err((Failed, "经应用入口的请求失败或出口不符"));
    }
    let local_port = port.trim().parse().map_err(|_| (Failed, "缺少源端口"))?;
    let row = Connection {
        pid: 0,
        local_port,
        peer: ([127, 0, 0, 1], at.proxy_port).into(),
    };
    wait(
        3,
        "内核日志里没有这次请求的档案线路",
        || {
            let log = fs::read(log).ok()?;
            profile_request(&String::from_utf8_lossy(&log), "api.ipify.org", &[row]).map(|_| ())
        },
    )?;
    Ok(format!(
        "源端口 {local_port} → 127.0.0.1:{} → api.ipify.org → profile-proxy",
        at.proxy_port
    ))
}

fn endpoint(core: u32, profile: &Path) -> Check<Endpoint> {
    let saved: serde_json::Value = fs::read(profile.with_file_name("mihomo-controller.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .ok_or((Failed, "未找到当前档案的控制信息"))?;
    let port = |key: &str| {
        saved[key]
            .as_u64()
            .and_then(|port| u16::try_from(port).ok())
            .ok_or((Failed, "控制信息不完整"))
    };
    let at = Endpoint {
        core_pid: core,
        proxy_port: port("proxy_port")?,
        controller_port: port("port")?,
    };
    let rows = listeners().map_err(|_| (Unexecuted, "无法读取端口状态"))?;
    if ![at.proxy_port, at.controller_port]
        .iter()
        .all(|port| rows.iter().any(|row| row.pid == core && row.port == *port))
    {
        return Err((Failed, "端口不属于安装目录里的内核"));
    }
    Ok(at)
}

pub(in crate::workflow) fn run(input: &Input, settings: &Settings, report: &mut Report) -> Check {
    let setup = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target/release/bundle/nsis")
        .join(concat!(
            "ioswitch-e2e_",
            env!("CARGO_PKG_VERSION"),
            "_x64-setup.exe"
        ));
    if !setup.is_file() {
        return Err((Unexecuted, "请使用 pnpm test:e2e:installer 先构建安装包"));
    }
    // 正式版只允许运行一个，不能替用户关掉正在使用的
    if running() {
        return Err((Unexecuted, "请先退出正在运行的 ioswitch"));
    }
    let local = folder("LOCALAPPDATA")?;
    let installed = Installed {
        dir: local.join(NAME),
        data: local.join(DATA),
    };
    // 上次验收被强制结束时可能有残留
    installed.uninstall()?;
    installed.forget()?;

    let status = Command::new(&setup)
        .arg("/S")
        .status()
        .map_err(|_| (Failed, "无法运行安装包"))?;
    let exe = installed.dir.join("ioswitch-desktop.exe");
    let core = installed.dir.join("mihomo.exe");
    let same = || Some(fs::read(&core).ok()? == fs::read(&settings.core).ok()?);
    if !status.success() || !exe.is_file() || !exists(UNINSTALL) || shortcuts()?.is_empty() {
        return Err((Failed, "安装后缺少程序、卸载项或快捷方式"));
    }
    if same() != Some(true) {
        return Err((Failed, "安装的内核与仓库使用的不同"));
    }
    report.step("静默安装", Passed, "程序、内核、卸载项和快捷方式齐全");

    let file = std::path::absolute(&input.file).map_err(|_| (Unexecuted, "无法读取 YAML"))?;
    fs::create_dir(&installed.data).map_err(|_| (Unexecuted, "无法创建验收数据目录"))?;
    let mut settings = settings.clone();
    settings.runtime_dir = installed.data.join("mihomo");
    let backend = open(&installed.data, &settings)?;
    let proxy = backend
        .import_proxies(&[], &file.to_string_lossy())
        .map_err(|_| (Unexecuted, "无法导入 YAML，请检查节点和订阅缓存"))?
        .remove(0);
    backend
        .create_profile("工作", &proxy, &input.node)
        .map_err(|_| (Unexecuted, "未找到指定节点"))?;
    drop(backend);

    let _com = Com::start()?;
    let _overflow = Overflow::keep();
    let mut app = Desktop::open(&exe, &installed.dir, &[])?;
    let pid = app.0.id();
    let ui = Ui::find(pid)?;
    report.step("启动", Passed, "安装后的程序打开了窗口和托盘图标");

    ui.activate()?;
    let profile = wait(65, "未完成桌面档案激活", || {
        current(&installed.data)
    })?;
    if profile.node != input.node || input.expected.is_some_and(|exit| exit != profile.exit) {
        return Err((Failed, "桌面节点或出口不符"));
    }
    ui.launch("工作", profile.exit)?;
    let (core_pid, _) = child(pid, "mihomo.exe")
        .filter(|(_, path)| same_file(path, &core))
        .ok_or((Failed, "没有运行安装目录里的内核"))?;
    let (shell, _) = wait(15, "没有打开 PowerShell 7", || child(pid, "pwsh.exe"))?;
    let at = endpoint(core_pid, &profile.file)?;
    let log = installed.data.join("logs/mihomo.log");
    report.step("激活", Passed, &request(at, profile.exit, &log)?);

    ui.hide()?;
    let evidence = request(at, profile.exit, &log)?;
    if identity(Pid::from_u32(shell)).is_err() {
        return Err((Failed, "关闭窗口后终端已结束"));
    }
    Desktop::open(&exe, &installed.dir, &[])?.exited()?;
    ui.visible(true)?;
    report.step(
        "关闭窗口",
        Passed,
        &format!("托盘继续运行，再次打开恢复原窗口，{evidence}"),
    );

    ui.quit(true, true)?;
    app.exited()?;
    cleaned(at, &[shell])?;
    report.step("退出", Passed, "确认后程序、内核、终端和监听端口都已清理");

    installed.uninstall()?;
    report.step("卸载", Passed, "程序、卸载项和快捷方式都已删除");
    installed.forget()
}
