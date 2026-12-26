//! GPT 账号的额度。`codex` 用一段脚本代替，回的格式和真的一样。

use ioswitch_desktop_lib::{accounts::Platform, app::Core, browser::Browser, quota::Window};
use ioswitch_terminal::{fence, process::Process};

use super::*;

/// 记下自己的环境，稍等一会儿再回答，让测试来得及看它
const CODEX: &str = r#"
const { appendFileSync, readFileSync } = require("node:fs");
const dir = __dirname, lines = require("node:readline").createInterface({ input: process.stdin });
const { CODEX_HOME, HTTPS_PROXY } = process.env;
appendFileSync(dir + "/runs.txt", JSON.stringify({ pid: process.pid, CODEX_HOME, HTTPS_PROXY, args: process.argv.slice(2) }) + "\n");
const say = message => console.log(JSON.stringify(message));
let ready = false;
lines.on("line", line => {
    const { id, method } = JSON.parse(line), mode = readFileSync(dir + "/mode.txt", "utf8");
    if (method === "initialized") ready = true;
    if (method === "initialize") setTimeout(() => say({ id, result: {} }), 1500);
    say({ method: "remoteControl/status/changed", params: {} });
    if (method === "account/read" && ready)
        say({ id, result: { account: mode === "out" ? null : { type: "chatgpt", email: "a@b.test", planType: "pro" } } });
    if (method === "account/rateLimits/read")
        say(mode === "error" ? { id, error: { code: 1, message: "x" } } : { id, result: { rateLimits: {
            planType: "pro", primary: { usedPercent: 30, windowDurationMins: 300, resetsAt: 1900000000 }, secondary: null } } });
});
lines.on("close", () => process.exit());
"#;

fn runs(dir: &Path) -> Vec<Json> {
    let text = fs::read_to_string(dir.join("runs.txt")).unwrap_or_default();
    let lines = text
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok());
    lines.collect()
}

/// 先用本机的记录，旧了才查一次；查的时候用账号自己的数据，走档案代理，带断网标记。
/// 查不到时留着原来的数，退出登录后不再显示
#[test]
fn quota_comes_from_local_records_then_codex() {
    let mut world = World::new();
    let dir = world.dir.clone();
    fs::write(dir.join("codex.js"), CODEX).unwrap();
    fs::write(dir.join("mode.txt"), "ok").unwrap();
    let node_exe = Command::new("where.exe").arg("node.exe").output().unwrap();
    let node_exe = String::from_utf8_lossy(&node_exe.stdout)
        .lines()
        .next()
        .unwrap()
        .to_string();
    world.settings.codex = Some((node_exe.into(), vec![dir.join("codex.js").into()]));
    world.settings.cli = Some(super::terminal_cli::cli(&world));
    let core = world.open();
    let file = dir.join("airport.yaml");
    fs::write(
        &file,
        proxies(&[node("出口", "socks5", world.port("socks"))]),
    )
    .unwrap();
    let proxy = import_file(&core, &file);
    let profile = core.create_profile("工作", &proxy, "出口").unwrap();
    let add = |kind, name| {
        core.add_account(&profile, kind, name, Browser::Edge)
            .unwrap()
    };
    let id = add(Platform::Gpt, "主账号");
    let other = add(Platform::Gpt, "没登录的");
    let claude = add(Platform::Claude, "别家");
    let shown = |id: &str| core.snapshot().quotas.get(id).cloned().unwrap_or_default();

    core.look_quotas();
    assert!(!shown(&id).signed_in);
    let home = dir.join("browsers").join(&id).join(".codex");
    let chats = home.join("sessions/2026/12/26");
    fs::create_dir_all(&chats).unwrap();
    // 只看它在不在，不读内容
    fs::write(home.join("auth.json"), "不是 JSON").unwrap();
    let record = r#"{"timestamp":"2026-12-26T18:56:31.573Z","type":"event_msg","payload":{"type":"token_count","rate_limits":{"limit_id":"codex","primary":{"used_percent":7.0,"window_minutes":300,"resets_at":1798318148},"secondary":{"used_percent":9.0,"window_minutes":10080,"resets_at":1798886218},"plan_type":"plus"}}}"#;
    fs::write(chats.join("rollout-a.jsonl"), format!("{record}\n")).unwrap();
    core.look_quotas();
    let local = shown(&id);
    assert!(local.signed_in && local.email.is_none());
    assert_eq!(local.plan.as_deref(), Some("plus"));
    assert_eq!(local.at, Some(1_798_311_391_573));
    let used: Vec<_> = local
        .windows
        .iter()
        .map(|item| (item.minutes, item.used))
        .collect();
    assert_eq!(used, [(300, 7), (10080, 9)]);
    assert!(core.check_quota(&id, true).is_err(), "档案没运行也查了");
    assert!(runs(&dir).is_empty());

    core.activate(&profile).unwrap();
    thread::scope(|scope| {
        scope.spawn(|| core.check_quotas());
        assert!(wait(|| !runs(&dir).is_empty()), "没有查");
        assert!(shown(&id).checking);
        let run = &runs(&dir)[0];
        let process = Process::open_query(run["pid"].as_u64().unwrap() as u32).unwrap();
        assert!(fence::marked(&process).unwrap(), "没有断网标记");
        assert_eq!(run["CODEX_HOME"], home.to_string_lossy().as_ref());
        assert_eq!(run["args"], serde_json::json!(["app-server"]));
        let port = core.snapshot().manager.endpoint.unwrap().proxy_port;
        assert_eq!(run["HTTPS_PROXY"], format!("http://127.0.0.1:{port}"));
    });
    let online = shown(&id);
    assert_eq!(online.email.as_deref(), Some("a@b.test"));
    assert_eq!(online.plan.as_deref(), Some("pro"));
    let window = Window {
        minutes: 300,
        used: 30,
        reset: Some(1_900_000_000_000),
    };
    assert_eq!(online.windows, [window]);
    assert!(!online.checking && online.problem.is_none());
    let pid = runs(&dir)[0]["pid"].as_u64().unwrap() as u32;
    assert!(wait(|| !alive(pid)), "查完没有结束");
    core.check_quotas();
    assert_eq!(runs(&dir).len(), 1, "刚查过又查，或者查了没登录的");
    assert!(core.check_quota(&other, true).is_err());
    assert!(core.check_quota(&claude, true).is_err());

    for (mode, reason) in [("out", "需要重新登录"), ("error", "没有查到额度")] {
        fs::write(dir.join("mode.txt"), mode).unwrap();
        let error = core.check_quota(&id, true).unwrap_err();
        assert!(error.contains(reason), "{error}");
        let kept = shown(&id);
        assert_eq!((kept.windows, kept.at), (online.windows.clone(), online.at));
        assert_eq!(kept.problem, Some(error));
    }
    // 旧的本机记录不会盖过新查到的；重新打开软件后还在
    core.look_quotas();
    assert_eq!(shown(&id).at, online.at);
    core.stop().unwrap();
    drop(core);
    let core: Arc<Core> = world.open();
    core.look_quotas();
    let quota = core.snapshot().quotas.remove(&id).unwrap();
    assert_eq!((quota.email, quota.at), (online.email, online.at));
    fs::remove_file(home.join("auth.json")).unwrap();
    core.look_quotas();
    assert_eq!(core.snapshot().quotas.remove(&id), Some(Default::default()));
}
