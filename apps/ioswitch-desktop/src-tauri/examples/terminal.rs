//! terminal.exe [节点名] 附着到桌面打开的 PowerShell，--smoke / --full 从普通终端独立运行。
#[path = "../tests/e2e/clients.rs"]
mod clients;
#[path = "../tests/e2e/evidence.rs"]
mod evidence;
#[path = "../tests/e2e/verdict.rs"]
mod verdict;
#[path = "../tests/e2e/workflow.rs"]
mod workflow;

use clients::{Report, Shell};
use ioswitch_desktop_lib::network::{Endpoint, listeners};
use std::{
    env, fs,
    io::Write,
    net::Ipv4Addr,
    path::{Path, PathBuf},
    process::ExitCode,
    time::{SystemTime, UNIX_EPOCH},
};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
use verdict::Verdict::{self, *};
type Check<T = ()> = Result<T, (Verdict, &'static str)>;

struct Inspection {
    pwsh: PathBuf,
    at: Endpoint,
    chain: String,
    core_exe: PathBuf,
}

fn identity(pid: Pid) -> Result<(Pid, PathBuf), String> {
    let mut s = System::new();
    s.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[pid]),
        true,
        ProcessRefreshKind::nothing().with_exe(UpdateKind::Always),
    );
    let p = s.process(pid).ok_or("进程已退出")?;
    Ok((
        p.parent().ok_or("无法查到父进程")?,
        p.exe().ok_or("无法核对程序路径")?.into(),
    ))
}

/// 内核可执行文件可能与桌面程序同目录，文件名以 mihomo 开头（例如
/// `mihomo.exe` 或 `mihomo-x86_64-pc-windows-msvc.exe`）。
fn is_core_exe(core: &Path, app: &Path) -> bool {
    let same_dir = core
        .parent()
        .zip(app.parent())
        .is_some_and(|(left, right)| {
            left.to_string_lossy()
                .eq_ignore_ascii_case(&right.to_string_lossy())
        });
    let name = core
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    same_dir && name.starts_with("mihomo") && name.ends_with(".exe")
}

fn terminal() -> Result<Inspection, String> {
    let fail = "请从 ioswitch 的「启动应用」打开 PowerShell 7，再直接运行 terminal.exe";
    let (shell, _) = identity(Pid::from_u32(std::process::id()))?;
    let (app, pwsh) = identity(shell)?;
    if !pwsh.ends_with("pwsh.exe") {
        return Err(fail.into());
    }
    let (_, exe) = identity(app)?;
    if !exe.ends_with("ioswitch-desktop.exe") {
        return Err(fail.into());
    }
    let url = env::var("https_proxy").unwrap_or_default();
    let proxy_port = url
        .strip_prefix("http://127.0.0.1:")
        .and_then(|v| v.parse::<u16>().ok())
        .filter(|_| env::var("http_proxy").ok().as_ref() == Some(&url))
        .ok_or("代理变量不匹配")?;
    let ports = listeners().map_err(|e| e.to_string())?;
    let listener = ports
        .iter()
        .find(|p| p.ip.is_loopback() && p.port == proxy_port)
        .ok_or("没有代理入口")?;
    let (owner, core) = identity(Pid::from_u32(listener.pid))?;
    if owner != app || !is_core_exe(&core, &exe) {
        return Err("代理端口不属于当前 ioswitch 的内核".into());
    }
    let controller_port = ports
        .iter()
        .find(|p| p.pid == listener.pid && p.port != proxy_port && p.ip.is_loopback())
        .ok_or("未找到控制端口")?
        .port;
    let at = Endpoint {
        core_pid: listener.pid,
        proxy_port,
        controller_port,
    };
    let chain = format!(
        "ioswitch PID {app} → PowerShell 7 PID {shell} → terminal PID {} | 127.0.0.1:{proxy_port} → Mihomo PID {} | NODE_USE_ENV_PROXY=1 {}",
        std::process::id(),
        at.core_pid,
        env::var("NODE_USE_ENV_PROXY").as_deref() == Ok("1")
    );
    Ok(Inspection {
        pwsh,
        at,
        chain,
        core_exe: core,
    })
}

struct Current {
    node: String,
    exit: Ipv4Addr,
    file: PathBuf,
}

// 只读当前档案。独立验收使用自己的 Core 和目录，不打开或写回用户的运行目录。
fn current(data: &Path) -> Option<Current> {
    let saved: serde_json::Value =
        serde_json::from_slice(&fs::read(data.join("profiles.json")).ok()?).ok()?;
    let item = saved["profiles"]
        .as_array()?
        .iter()
        .find(|p| p["id"] == saved["current"] && p["activated"] == true)?;
    let id = item["id"].as_str()?;
    if id.is_empty()
        || !id
            .bytes()
            .all(|v| v.is_ascii_alphanumeric() || v == b'-' || v == b'_')
    {
        return None;
    }
    let node = item["node"].as_str()?.to_owned();
    let key = format!("{}/{node}", item["proxy"].as_str()?);
    let exit = saved["exits"][key]["ip"].as_str()?.parse().ok()?;
    Some(Current {
        node,
        exit,
        file: data.join("mihomo").join(id).join("config.yaml"),
    })
}

fn attached(data: &Path, node: Option<&str>, report: &mut Report) -> Check {
    let guard = terminal().map_err(|_| {
        (
            Unexecuted,
            "请直接从 ioswitch 打开的 PowerShell 运行，或使用 test:e2e:smoke",
        )
    })?;
    let profile = current(data).ok_or((Unexecuted, "没有当前档案出口记录"))?;
    if node.is_some_and(|name| name != profile.node) {
        return Err((Unexecuted, "指定的节点与当前档案不同"));
    }
    println!("{}，内核 {}", guard.chain, guard.core_exe.display());
    let shell = Shell {
        pwsh: &guard.pwsh,
        at: guard.at,
        exit: profile.exit,
        log: &data.join("logs/mihomo.log"),
        manager: None,
    };
    for case in clients::BASIC {
        report.check(&shell, "terminal", case);
    }
    Ok(())
}

fn execute(data: &Path, mode: Option<&str>) -> std::io::Result<Verdict> {
    let name = format!(
        "ioswitch-e2e-{}-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
        std::process::id()
    );
    let logs = data.join("logs");
    fs::create_dir_all(&logs)?;
    let path = logs.join(format!("{name}.jsonl"));
    let mut file = fs::File::create_new(&path)?;
    let suite = mode.filter(|s| {
        matches!(
            *s,
            "--smoke" | "--full" | "--desktop" | "--installer" | "--subscription" | "--failure"
        )
    });
    let header = serde_json::json!({
        "run_id": name, "suite": suite.unwrap_or("terminal"), "revision": verdict::revision()
    });
    writeln!(file, "{header}")?;
    println!("报告 {}", path.display());
    let work = env::temp_dir().join(name);
    fs::create_dir(&work)?;
    let mut report = Report::new(work, file);
    let result = match suite {
        Some(suite) => workflow::run(data, suite, &mut report),
        None if mode.is_some_and(|s| s.starts_with('-')) => Err((Unexecuted, "未知验收选项")),
        None => attached(data, mode, &mut report),
    };
    if let Err((verdict, reason)) = result {
        report.step("验收", verdict, reason);
    }
    // 只移除本次 create_dir 成功创建的目录，保留本地报告。
    // WebView2 的子进程可能在主窗口退出后才释放临时文件。
    let mut attempts = 0;
    while fs::remove_dir_all(&report.work).is_err() && attempts < 50 {
        attempts += 1;
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    if report.work.exists() {
        report.step("清理", Failed, "临时目录清理失败");
    } else if result.is_ok() {
        report.step("清理", Passed, "已清理本次临时文件");
    }
    Ok(report.result())
}

fn main() -> ExitCode {
    let mut args = env::args().skip(1);
    let mode = args.next();
    #[cfg(feature = "desktop-e2e")]
    if mode.as_deref() == Some("--desktop-client") {
        return workflow::desktop::client();
    }
    if args.next().is_some() || matches!(mode.as_deref(), Some("-h" | "--help")) {
        println!(
            "terminal [节点名] | --smoke | --full | --desktop | --installer | --subscription | --failure"
        );
        return if matches!(mode.as_deref(), Some("-h" | "--help")) {
            ExitCode::SUCCESS
        } else {
            Unexecuted.into()
        };
    }
    let Some(data) = env::var_os("LOCALAPPDATA") else {
        eprintln!("未执行  缺少本机数据目录");
        return Unexecuted.into();
    };
    match execute(
        &PathBuf::from(data).join("com.ioswitch.desktop"),
        mode.as_deref(),
    ) {
        Ok(verdict) => verdict.into(),
        Err(_) => {
            eprintln!("失败  无法创建验收目录或报告");
            Failed.into()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::is_core_exe;
    use std::path::Path;
    #[test]
    fn accepts_sidecar_core_names_in_the_same_directory() {
        let app = Path::new(r"D:\app\ioswitch-desktop.exe");
        assert!(is_core_exe(Path::new(r"D:\app\mihomo.exe"), app));
        assert!(is_core_exe(
            Path::new(r"D:\app\mihomo-x86_64-pc-windows-msvc.exe"),
            app
        ));
        assert!(is_core_exe(Path::new(r"D:\app\MIHOMO.EXE"), app));
        assert!(!is_core_exe(Path::new(r"D:\other\mihomo.exe"), app));
        assert!(!is_core_exe(Path::new(r"D:\app\mihomo-notes.txt"), app));
        assert!(!is_core_exe(Path::new(r"D:\app\other.exe"), app));
    }
}
