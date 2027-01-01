//! 从普通命令行运行桌面后端。所有档案、内核、终端和下载均属于本次验收。
#[cfg(feature = "desktop-e2e")]
#[path = "desktop.rs"]
pub mod desktop;
#[path = "../support/direct.rs"]
mod direct;
#[path = "rules.rs"]
mod rules;
#[path = "web.rs"]
mod web;
use crate::{
    Check, Current,
    clients::{Report, SMOKE, Shell},
    saved_profile,
    verdict::Verdict::{self, *},
};
use ioswitch_desktop_lib::{
    app::{Core, powershell},
    network::{Endpoint, Settings, Status, listeners},
};
use std::{
    env,
    ffi::OsString,
    path::{Path, PathBuf},
    sync::Arc,
    thread,
    time::Duration,
};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

struct Input {
    file: PathBuf,
    node: String,
    second: Option<String>,
    expected: Option<std::net::Ipv4Addr>,
}

/// 完整验收里能单独跑的一段，另一段是 `--smoke`。改了哪块就跑哪段，见 scripts/test-plan.ts
pub const WEB: &str = "--web";

/// 打开前的节点条件。要用户的 ipapi.is 密钥，不并进完整验收
pub const RULES: &str = "--rules";

type Var<'a> = &'a dyn Fn(&str) -> Option<OsString>;

/// 优先用指定的配置，其次用已激活档案，两者都没有才返回 None。
/// 选定以后跑失败就报失败，不再换成别的线路。
fn input(data: &Path, var: Var) -> Check<Option<Input>> {
    let text = |name| var(name).map(|v| v.to_string_lossy().into_owned());
    let second = text("IOSWITCH_E2E_NODE_2");
    match (var("IOSWITCH_E2E_CONFIG"), text("IOSWITCH_E2E_NODE")) {
        (Some(file), Some(node)) if !node.trim().is_empty() && Path::new(&file).is_file() => {
            Ok(Some(Input {
                file: file.into(),
                node,
                second,
                expected: None,
            }))
        }
        (None, None) => match saved_profile(data)? {
            Some(Current { file, node, exit }) => Ok(Some(Input {
                file,
                node,
                second,
                expected: Some(exit),
            })),
            None if second.is_none() => Ok(None),
            None => Err((
                Unexecuted,
                "无已激活档案，请补上 IOSWITCH_E2E_CONFIG 和 IOSWITCH_E2E_NODE",
            )),
        },
        _ => Err((
            Unexecuted,
            "请同时指定有效的 IOSWITCH_E2E_CONFIG 和 IOSWITCH_E2E_NODE",
        )),
    }
}

fn open(dir: &Path, settings: &Settings) -> Check<Arc<Core>> {
    Core::open(dir.into(), None, None, settings.clone())
        .map_err(|_| (Failed, "无法打开独立验收环境"))
}

fn shell(core: &Core) -> Check<Shell<'_>> {
    let state = core.network().state();
    if state.status != Status::Running {
        return Err((Failed, "档案未运行"));
    }
    Ok(Shell {
        at: state.endpoint.ok_or((Failed, "缺少代理入口"))?,
        exit: state.exit_ip.ok_or((Failed, "缺少已核对出口"))?,
        log: core
            .network()
            .settings()
            .core_output
            .as_deref()
            .ok_or((Failed, "没有保存内核的转发记录"))?,
        pwsh: powershell().ok_or((Unexecuted, "需要 PowerShell 7"))?,
        manager: Some(core.network()),
    })
}

pub fn alive(pid: u32) -> bool {
    let pid = Pid::from_u32(pid);
    let mut sys = System::new();
    sys.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[pid]),
        true,
        ProcessRefreshKind::nothing(),
    );
    sys.process(pid).is_some()
}

fn cleaned(at: Endpoint, apps: &[u32]) -> Check {
    let ports = listeners().map_err(|_| (Unexecuted, "无法读取旧端口状态"))?;
    if alive(at.core_pid)
        || apps.iter().copied().any(alive)
        || ports
            .iter()
            .any(|r| r.ip.is_loopback() && [at.proxy_port, at.controller_port].contains(&r.port))
    {
        return Err((Failed, "旧内核、终端或监听端口仍在运行"));
    }
    Ok(())
}

fn workflow(
    core: &Arc<Core>,
    input: &Input,
    proxy: &str,
    mode: &str,
    report: &mut Report,
) -> Check {
    let id = core
        .create_profile("工作", proxy, &input.node)
        .map_err(|_| (Unexecuted, "未找到指定节点"))?;
    core.activate(&id)
        .map_err(|_| (Failed, "临时档案激活失败，请检查内核、节点、中转和出口"))?;
    let session = shell(core)?;
    if input.expected.is_some_and(|ip| ip != session.exit) {
        return Err((Failed, "出口与已保存的档案不符"));
    }
    report.step("激活", Passed, "内核已启动，出口核对完成");
    if mode == "--ip" {
        report.ip_checks(&session, "主节点");
        return Ok(());
    }
    let full = mode == "--full";
    let smoke = full || mode == "--smoke";
    // 单独跑网页版也先看一眼代理环境，不对就不用往下跑了
    let first: &[&str] = if smoke { SMOKE } else { &SMOKE[..1] };
    for case in first {
        if report.check(&session, "冒烟", case) != Passed && *case == "env" {
            return Ok(());
        }
    }
    if full {
        report.local_dns(&session, "主节点");
    }
    if smoke {
        report.check(&session, "下载后", "curl");
    }
    // 两项同时跑，互不影响：IP 检测只看自己启动的命令，网页版只看浏览器进程
    let web = thread::scope(|scope| {
        let web = (full || mode == WEB).then(|| scope.spawn(|| web::check(core, &id)));
        if smoke {
            report.ip_checks(&session, "主节点");
        }
        web.map(|web| web.join().unwrap())
    });
    if let Some((verdict, reason)) = web {
        report.step("网页版", verdict, &reason);
    }
    Ok(())
}

fn stop(core: &Core) -> Check {
    let at = core.network().state().endpoint;
    core.stop().map_err(|_| (Failed, "停止临时档案失败"))?;
    if let Some(at) = at {
        cleaned(at, &[])?;
    }
    Ok(())
}

pub fn run(data: &Path, mode: &str, var: Var, report: &mut Report) -> Check {
    #[cfg(not(feature = "desktop-e2e"))]
    if mode == "--desktop" {
        return Err((Unexecuted, "请使用 pnpm test:e2e:desktop"));
    }
    let input = input(data, var)?.ok_or((
        Unexecuted,
        "无已激活档案，请设置 IOSWITCH_E2E_CONFIG 和 IOSWITCH_E2E_NODE",
    ))?;
    let exe = env::var_os("IOSWITCH_MIHOMO")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR")).join("binaries/mihomo-x86_64-pc-windows-msvc.exe")
        });
    if !exe.is_file() || powershell().is_none() {
        return Err((Unexecuted, "需要 Mihomo 和 PowerShell 7"));
    }
    let dir = report.work.join("desktop");
    std::fs::create_dir(&dir).map_err(|_| (Unexecuted, "无法创建临时档案目录"))?;
    let mut settings = Settings::new(exe, dir.join("mihomo"), dir.join("mihomo.log"));
    settings.hide_console = true;
    // 别的验收不带密钥，开着条件会全被拦下
    settings.node_rules = mode == RULES;
    settings.browser.args = vec!["--window-position=-32000,-32000".into()];
    // 受管终端的窗口助手：验收命令先把 ioswitch.exe 构建到 target/debug/cli
    settings.cli = env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.parent()?.join("cli").join("ioswitch.exe")))
        .filter(|cli| cli.is_file());
    settings.timeout = Duration::from_secs(15);
    // 桌面端激活后的检查只在冒烟、完整验收和 --ip 里跑，结果和上面的检测一起记下
    if !matches!(mode, "--smoke" | "--full" | "--ip" | RULES) {
        settings.ip_check = None;
    }
    #[cfg(feature = "desktop-e2e")]
    if mode == "--desktop" {
        return desktop::run(&dir, &input, report);
    }
    let core = open(&dir, &settings)?;
    let file = input
        .file
        .canonicalize()
        .map_err(|_| (Unexecuted, "无法读取 YAML"))?;
    let proxy = core
        .import_proxies(&[], &file.to_string_lossy())
        .map_err(|_| (Unexecuted, "无法导入 YAML，请检查节点和订阅缓存"))?
        .into_iter()
        .next()
        .ok_or((Unexecuted, "配置里没有可用代理"))?;
    if mode == RULES {
        let result =
            rules::key(data).and_then(|key| rules::run(&core, &input, &proxy, &key, report));
        stop(&core)?;
        return result;
    }
    let result = workflow(&core, &input, &proxy, mode, report);
    stop(&core)?;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct Temp(PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn temp() -> Temp {
        let dir = env::temp_dir().join(format!("ioswitch-source-{:x}", getrandom::u64().unwrap()));
        fs::create_dir(&dir).unwrap();
        Temp(dir)
    }

    fn vars(set: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        |name| {
            set.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, v)| v.into())
        }
    }

    const SAVED: &str = r#"{"current":"work","profiles":[{"id":"work","node":"已激活","proxy":"p","activated":true}],"exits":{"p/已激活":{"ip":"203.0.113.24"}}}"#;

    fn save(data: &Path, profiles: &str) {
        fs::write(data.join("profiles.json"), profiles).unwrap();
    }

    #[test]
    fn given_config_comes_before_the_activated_profile() {
        let data = temp();
        let data = data.0.as_path();
        let yaml = data.join("given.yaml");
        fs::write(&yaml, "proxies: []").unwrap();
        let given = [
            ("IOSWITCH_E2E_CONFIG", yaml.to_str().unwrap()),
            ("IOSWITCH_E2E_NODE", "指定"),
        ];
        assert!(input(data, &vars(&[])).unwrap().is_none());
        assert_eq!(
            input(data, &vars(&given)).unwrap().unwrap().node,
            "指定",
            "没有档案时也用指定的配置"
        );
        save(data, SAVED);
        assert_eq!(
            input(data, &vars(&given)).unwrap().unwrap().node,
            "指定",
            "指定的配置优先于已激活档案"
        );
        let active = input(data, &vars(&[])).unwrap().unwrap();
        assert_eq!(active.node, "已激活");
        assert!(active.expected.is_some());
        for none in [
            r#"{"current":null,"profiles":[]}"#.into(),
            SAVED.replace("true", "false"),
        ] {
            save(data, &none);
            assert!(input(data, &vars(&[])).unwrap().is_none(), "{none}");
        }
    }

    #[test]
    fn incomplete_input_is_reported() {
        let data = temp();
        let data = data.0.as_path();
        let yaml = data.join("given.yaml");
        fs::write(&yaml, "proxies: []").unwrap();
        for only in [
            ("IOSWITCH_E2E_CONFIG", yaml.to_str().unwrap()),
            ("IOSWITCH_E2E_NODE", "指定"),
            ("IOSWITCH_E2E_NODE_2", "第二个"),
        ] {
            let result = input(data, &vars(&[only]));
            assert!(matches!(result, Err((Unexecuted, _))), "{only:?}");
        }
        for broken in [
            "{".into(),
            "{}".into(),
            SAVED.replace(r#""current":"work""#, r#""current":"gone""#),
            SAVED.replace("exits", "other"),
            SAVED.replace("true", r#""yes""#),
        ] {
            save(data, &broken);
            let result = input(data, &vars(&[]));
            assert!(matches!(result, Err((Unexecuted, _))), "{broken}");
        }
    }

    fn report(work: &Path) -> Report {
        let file = fs::File::create(work.join("report.jsonl")).unwrap();
        Report::new(work.into(), file)
    }

    #[test]
    fn nothing_passes_without_a_real_line() {
        for mode in ["--smoke", "--full", "--web", "--desktop", "--ip"] {
            let dir = temp();
            let mut report = report(&dir.0);
            let result = run(&dir.0, mode, &vars(&[]), &mut report);
            assert!(matches!(result, Err((Unexecuted, _))), "{mode}");
        }
    }

    #[test]
    fn dead_node_fails() {
        let closed = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let yaml = |name| {
            format!(
                "proxies:\n  - {{name: {name}, type: http, server: 127.0.0.1, port: {closed}}}\n"
            )
        };
        // 先测指定的配置，再测已激活档案。
        for saved in [false, true] {
            let dir = temp();
            let file = if saved {
                save(&dir.0, SAVED);
                fs::create_dir_all(dir.0.join("mihomo/work")).unwrap();
                dir.0.join("mihomo/work/config.yaml")
            } else {
                dir.0.join("given.yaml")
            };
            fs::write(&file, yaml(if saved { "已激活" } else { "指定" })).unwrap();
            let given = [
                ("IOSWITCH_E2E_CONFIG", file.to_str().unwrap()),
                ("IOSWITCH_E2E_NODE", "指定"),
            ];
            let mut report = report(&dir.0);
            let set = if saved { &[][..] } else { &given[..] };
            let result = run(&dir.0, "--smoke", &vars(set), &mut report);
            assert!(matches!(result, Err((Failed, _))), "{result:?}");
        }
    }
}
