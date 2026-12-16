//! 在 ioswitch 打开的 PowerShell 7 里直接运行编译好的 terminal.exe。
//! 不设置代理变量，不读取运行配置。父进程和代理入口不匹配时不发请求。
//!
//! 构建与运行（使用 Cargo 的 examples 输出，不要复制到仓库根 target）：
//! `cargo build --manifest-path apps/ioswitch-desktop/src-tauri/Cargo.toml --example terminal`
//! `apps/ioswitch-desktop/src-tauri/target/debug/examples/terminal.exe [节点名]`
use ioswitch_desktop_lib::{
    network::{Connection, Endpoint, listeners, observe::dns_cache_snapshot, run_observed},
    tests::{cases, check_listener, dns_evidence, profile_request, udp_evidence},
};
use std::{
    env, fs,
    io::{Read, Seek, SeekFrom, Write},
    net::Ipv4Addr,
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

/// 等待内核日志刷盘并匹配本次请求的有界时间；超时仍按失败处理。
const LOG_WAIT: Duration = Duration::from_secs(3);
/// 文档约定的 Cargo examples 输出路径（相对仓库根）。
const CANONICAL_EXAMPLE: &str =
    r"apps\ioswitch-desktop\src-tauri\target\debug\examples\terminal.exe";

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

/// 当前 exe 是否在 Cargo 的 examples 输出目录（debug/release 均可）。
fn is_examples_output(exe: &Path) -> bool {
    let name = exe.file_name().map(|name| name.to_string_lossy());
    let parent = exe
        .parent()
        .and_then(Path::file_name)
        .map(|name| name.to_string_lossy());
    name.is_some_and(|name| name.eq_ignore_ascii_case("terminal.exe"))
        && parent.is_some_and(|name| name.eq_ignore_ascii_case("examples"))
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

/// 返回当前 UTC 时间的完整展示串和适合作为文件名的紧凑串。
fn utc_now(now: SystemTime) -> (String, String) {
    let seconds = now
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0);
    let days = (seconds / 86_400) as i64;
    let rest = seconds % 86_400;
    let (year, month, day) = civil_from_days(days);
    let (hour, minute, second) = (rest / 3600, rest % 3600 / 60, rest % 60);
    (
        format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z"),
        format!("{year:04}{month:02}{day:02}T{hour:02}{minute:02}{second:02}Z"),
    )
}

/// 把 1970-01-01 起的天数换算成公历日期（Howard Hinnant 算法）。
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (
        if month <= 2 { year + 1 } else { year },
        month as u32,
        day as u32,
    )
}

fn read_since(log: &mut fs::File, offset: u64) -> std::io::Result<String> {
    log.seek(SeekFrom::Start(offset))?;
    let mut bytes = Vec::new();
    log.read_to_end(&mut bytes)?;
    // 轮询时日志可能正好写在一半，按 UTF-8 有损解码避免临时读错误。
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// 有界等待内核日志刷盘，再按本次命令进程树的 TCP 源端口匹配 `profile_request`。
fn request_evidence(
    log: &mut fs::File,
    offset: u64,
    host: &str,
    connections: Result<Vec<Connection>, String>,
) -> std::io::Result<Result<String, String>> {
    let rows = match connections {
        Ok(rows) => rows,
        Err(error) => return Ok(Err(error)),
    };
    let deadline = Instant::now() + LOG_WAIT;
    loop {
        let text = read_since(log, offset)?;
        if let Some((row, _)) = profile_request(&text, host, &rows) {
            return Ok(Ok(format!(
                "PID {} 源端口 {} → {} → {host} → profile-proxy",
                row.pid, row.local_port, row.peer
            )));
        }
        if Instant::now() >= deadline {
            return Ok(Err("未匹配到本次请求的线路".into()));
        }
        thread::sleep(Duration::from_millis(100));
    }
}

fn show_evidence(
    show: &mut impl FnMut(&str) -> std::io::Result<()>,
    dns: &str,
    udp: &str,
) -> std::io::Result<()> {
    for line in dns.lines() {
        show(&format!("  DNS  {line}"))?;
    }
    for line in udp.lines() {
        show(&format!("  UDP  {line}"))?;
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let Inspection {
        pwsh,
        at,
        chain,
        core_exe,
    } = terminal()?;
    let dir = PathBuf::from(env::var_os("LOCALAPPDATA").ok_or("找不到应用数据目录")?)
        .join("com.ioswitch.desktop");
    let saved: serde_json::Value = serde_json::from_slice(&fs::read(dir.join("profiles.json"))?)?;
    // 出口记录按“代理编号/节点名”保存。不带参数时检查当前档案
    let records = saved["exits"].as_object().ok_or("没有出口记录")?;
    let (key, profile_label) = match env::args().nth(1) {
        Some(name) => {
            let mut keys = records
                .keys()
                .filter(|key| key.split_once('/').is_some_and(|(_, node)| node == name));
            let key = keys.next().ok_or("无该节点的出口记录")?;
            if keys.next().is_some() {
                return Err("多个代理有同名节点，请不带参数运行，检查当前档案".into());
            }
            (key.clone(), format!("{name}（参数）"))
        }
        None => {
            let current = saved["profiles"]
                .as_array()
                .and_then(|all| all.iter().find(|item| item["id"] == saved["current"]))
                .ok_or("没有当前档案")?;
            let text = |key: &str| current[key].as_str().unwrap_or_default();
            (
                format!("{}/{}", text("proxy"), text("node")),
                format!("{}（当前档案）", text("node")),
            )
        }
    };
    let exit: Ipv4Addr = records
        .get(&key)
        .and_then(|record| record["ip"].as_str())
        .ok_or("当前节点没有出口记录")?
        .parse()?;
    let exe = env::current_exe()?;
    let (timestamp, compact) = utc_now(SystemTime::now());
    let run = format!("{compact}-{}", std::process::id());
    let archive_name = format!("terminal-check-{run}.log");
    let mut log = fs::File::open(dir.join("logs/mihomo.log"))?;
    // 同时覆盖 latest（兼容既有用法）并保留本次带时间戳的报告。
    let mut report = fs::File::create(dir.join("logs/terminal-check.log"))?;
    let mut history = fs::File::create(dir.join("logs").join(&archive_name))?;
    let mut show = |line: &str| -> std::io::Result<()> {
        println!("{line}");
        writeln!(report, "{line}")?;
        writeln!(history, "{line}")
    };
    // 首行保留 PID 链和代理入口，便于先核对报告是否来自当前终端。
    show(&chain)?;
    let from_examples = is_examples_output(&exe);
    show(&format!(
        "terminal-check {} | run_id {run} | 时间 {timestamp}（UTC） | terminal PID {}",
        env!("CARGO_PKG_VERSION"),
        std::process::id()
    ))?;
    show(&format!(
        "exe {}（{}）",
        exe.display(),
        if from_examples {
            "Cargo examples 输出"
        } else {
            "非 Cargo examples 输出"
        }
    ))?;
    if !from_examples {
        show(&format!(
            "提示：约定构建输出为 {CANONICAL_EXAMPLE}（debug）；当前二进制不在 Cargo examples 目录，请确认不是旧副本。"
        ))?;
    }
    show(&format!(
        "节点 {profile_label} | 代理入口 127.0.0.1:{} → 内核 PID {}（{}） | 记录 terminal-check.log 与 {archive_name}",
        at.proxy_port,
        at.core_pid,
        core_exe.display()
    ))?;
    let mut passed = 0;
    let mut count = 0;
    let mut dns_collected = 0;
    let mut dns_unavailable = 0;
    let mut udp_collected = 0;
    let mut udp_unavailable = 0;
    let mut clients = vec![
        (
            "curl".to_string(),
            "curl.exe -fsS --max-time 15 https://api.ipify.org".into(),
            "api.ipify.org",
        ),
        (
            "pwsh → curl".into(),
            "pwsh -NoProfile -Command 'curl.exe -fsS --max-time 15 https://api.ipify.org'".into(),
            "api.ipify.org",
        ),
        (
            "Git".into(),
            "git ls-remote https://github.com/MetaCubeX/mihomo HEAD".into(),
            "github.com",
        ),
        (
            "npm".into(),
            "npm view typescript version --registry=https://registry.npmjs.org --prefer-online"
                .into(),
            "registry.npmjs.org",
        ),
    ];
    clients.extend(
        cases()
            .into_iter()
            .filter(|c| c.id.starts_with('D'))
            .map(|c| (c.title, c.command, "api.ipify.org")),
    );
    for (name, script, host) in clients {
        if terminal()?.at != at {
            return Err("档案已经变化".into());
        }
        let dns_before = dns_cache_snapshot(&pwsh);
        let offset = log.seek(SeekFrom::End(0))?;
        let mut cmd = Command::new(&pwsh);
        cmd.args(["-NoProfile", "-NonInteractive", "-Command", &script]);
        let out = match run_observed(cmd, Duration::from_secs(60), || true) {
            Ok(output) => output,
            Err(e) => {
                let dns_after = dns_cache_snapshot(&pwsh);
                let dns = dns_evidence(&[host.to_string()], &dns_before, &dns_after);
                if dns_before.is_ok() && dns_after.is_ok() {
                    dns_collected += 1;
                } else {
                    dns_unavailable += 1;
                }
                udp_unavailable += 1;
                count += 1;
                show(&format!("失败  {name}  {e}"))?;
                show_evidence(&mut show, &dns, "未执行（命令未成功结束，未采样 UDP 端点）")?;
                continue;
            }
        };
        let dns_after = dns_cache_snapshot(&pwsh);
        let dns = dns_evidence(&[host.to_string()], &dns_before, &dns_after);
        if dns_before.is_ok() && dns_after.is_ok() {
            dns_collected += 1;
        } else {
            dns_unavailable += 1;
        }
        let udp = udp_evidence(&out.udp);
        if out.udp.is_ok() {
            udp_collected += 1;
        } else {
            udp_unavailable += 1;
        }
        count += 1;
        let response = out.stdout.trim();
        let result = match host {
            "github.com" => response.ends_with("HEAD"),
            "registry.npmjs.org" => response.split('.').count() >= 3,
            _ => response.parse::<Ipv4Addr>().ok() == Some(exit),
        };
        let connections = out
            .connections
            .and_then(|rows| check_listener(rows, Some(at)));
        let evidence = request_evidence(&mut log, offset, host, connections)?;
        let ok = out.code == Some(0) && result && evidence.is_ok();
        if ok {
            passed += 1
        }
        let verdict = if ok { "通过" } else { "失败" };
        let response = if !result {
            "响应不符"
        } else if host == "api.ipify.org" {
            "出口一致"
        } else {
            "响应正常"
        };
        show(&format!(
            "{verdict}  {name}  退出码 {}  {response}  {}",
            out.code.unwrap_or(-1),
            evidence.unwrap_or_else(|e| e)
        ))?;
        show_evidence(&mut show, &dns, &udp)?;
    }
    show(&format!(
        "通过 {passed}/{count}，只检查本次命令进程树中采样到的 TCP 连接。"
    ))?;
    show(&format!(
        "观测：DNS 缓存 {dns_collected}/{count} 已采集，{dns_unavailable} 未执行或失败；UDP 本地端点 {udp_collected}/{count} 已采集，{udp_unavailable} 未执行或失败；仅作证据记录，不参与判定。"
    ))?;
    if passed != count {
        return Err("部分检查未通过".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{civil_from_days, is_core_exe, is_examples_output, utc_now};
    use std::{
        path::Path,
        time::{Duration, UNIX_EPOCH},
    };

    #[test]
    fn converts_utc_timestamps() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(19_723), (2024, 1, 1));
        let (text, compact) = utc_now(UNIX_EPOCH + Duration::from_secs(1_735_689_600));
        assert_eq!(text, "2025-01-01T00:00:00Z");
        assert_eq!(compact, "20250101T000000Z");
    }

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

    #[test]
    fn recognizes_cargo_examples_output() {
        assert!(is_examples_output(Path::new(
            r"D:\repo\apps\ioswitch-desktop\src-tauri\target\debug\examples\terminal.exe"
        )));
        assert!(!is_examples_output(Path::new(
            r"D:\repo\target\terminal.exe"
        )));
        assert!(!is_examples_output(Path::new(
            r"D:\repo\examples\other.exe"
        )));
    }
}
