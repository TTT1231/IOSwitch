//! 账号的额度和用量。`codex`、`agy` 和 Antigravity 的后台程序用一段脚本代替，回的格式和真的一样。

use std::ffi::OsString;

use ioswitch_desktop_lib::{
    accounts::{Failed, Platform},
    app::Core,
    browser::Browser,
    network::DesktopOptions,
    quota::Window,
};
use ioswitch_terminal::{fence, process::Process};

use super::*;

/// 记下自己的环境，稍等一会儿再回答，让测试来得及看它
const CODEX: &str = r#"
const { appendFileSync, readFileSync } = require("node:fs");
const { existsSync } = require("node:fs"), own = process.env.CODEX_HOME + "/email.txt";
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
        say({ id, result: { account: mode === "out" ? null : { type: "chatgpt", email: existsSync(own) ? readFileSync(own, "utf8") : "a@b.test", planType: "pro" } } });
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

fn node_exe() -> PathBuf {
    let found = Command::new("where.exe").arg("node.exe").output().unwrap();
    let found = String::from_utf8_lossy(&found.stdout);
    found.lines().next().unwrap().into()
}

/// 稍等一会儿才开始听，关掉输入就退出，和真的一样
const SERVICE: &str = r#"
const { appendFileSync, readFileSync } = require("node:fs");
const dir = __dirname, args = process.argv.slice(2);
const option = name => args.find(arg => arg.startsWith(`--${name}=`))?.split("=")[1];
const { USERPROFILE, AGY_CLI_FORCE_FILE_TOKEN_STORAGE: files, HTTPS_PROXY } = process.env;
appendFileSync(dir + "/runs.txt", JSON.stringify({ pid: process.pid, USERPROFILE, files, HTTPS_PROXY, args }) + "\n");
const { existsSync, mkdirSync, writeFileSync } = require("node:fs"), agy = option("gemini_dir")?.concat("/antigravity-cli");
if (agy) {
    const login = existsSync(agy + "/antigravity-oauth-token-unified");
    appendFileSync(dir + "/lent.txt", login ? "x" : "没有");
    if (!login || readFileSync(dir + "/mode.txt", "utf8") === "out") process.exit(1);
}
const secret = option("csrf_token") ?? "1234";
const replies = {
    HasAuthToken: mode => mode === "out" ? { supportsUnifiedLogin: true } : { hasToken: true },
    GetUserStatus: mode => ({ userStatus: mode === "error" ? {} : { email: "a@b.test", userTier: { id: "g1-pro-tier", name: "Google AI Pro" } } }),
    RetrieveUserQuotaSummary: mode => ({ response: mode === "empty" ? {} : { groups: [{ displayName: "Gemini", buckets: [
        { window: "5h", remainingFraction: 0.75, resetTime: "2027-01-01T00:00:00Z" }] }] } }),
};
const server = require("node:http").createServer((request, response) => {
    const reply = replies[request.url.split("/").pop()];
    const allowed = request.headers["x-codeium-csrf-token"] === secret && request.method === "POST";
    response.writeHead(allowed ? 200 : 403, { "content-type": "application/json" });
    response.end(JSON.stringify(allowed ? reply(readFileSync(dir + "/mode.txt", "utf8")) : {}));
});
setTimeout(() => server.listen(Number(option("http_server_port") ?? 0), "127.0.0.1", () => {
    if (!agy) return;
    mkdirSync(agy + "/daemon", { recursive: true });
    writeFileSync(agy + "/daemon/cli-server.json", JSON.stringify({ port: server.address().port, csrfToken: secret }));
}), 1500);
process.stdin.resume().on("end", () => { appendFileSync(dir + "/quit.txt", "x"); process.exit(); });
"#;

/// 只登录了终端里的 `agy` 就让 `agy` 查，登录了 Antigravity 就让它自带的程序查。用的都是账号自己的登录，
/// 但不用它的对话和配置。Antigravity 开着时不查，关了再查
#[test]
fn gemini_quota_comes_from_where_it_signed_in() {
    let mut world = World::new();
    let dir = world.dir.clone();
    fs::write(dir.join("service.js"), SERVICE).unwrap();
    fs::write(dir.join("mode.txt"), "ok").unwrap();
    let service = Some((node_exe(), vec![dir.join("service.js").into()]));
    world.settings.antigravity_service = service.clone();
    world.settings.agy = service;
    world.settings.cli = Some(super::terminal_cli::cli(&world));
    world.settings.antigravity = super::antigravity::stand_in(&world);
    let core = world.open();
    let file = dir.join("airport.yaml");
    fs::write(
        &file,
        proxies(&[node("出口", "socks5", world.port("socks"))]),
    )
    .unwrap();
    let proxy = import_file(&core, &file);
    let profile = core.create_profile("工作", &proxy, "出口").unwrap();
    let id = core
        .add_account(&profile, Platform::Gemini, "主账号", Browser::Edge)
        .unwrap();
    let shown = || core.snapshot().quotas.get(&id).cloned().unwrap_or_default();
    let home = dir.join("browsers").join(&id).join(".gemini");
    fs::create_dir_all(&home).unwrap();
    core.look_quotas();
    assert!(!shown().signed_in);

    // 只看在不在，不读内容
    let agy = home.join("antigravity-cli");
    let agy_login = agy.join("antigravity-oauth-token-unified");
    fs::create_dir_all(&agy).unwrap();
    fs::write(&agy_login, "不是 JSON").unwrap();
    core.activate(&profile).unwrap();
    // 停在登录页的 Antigravity 不影响
    core.open_desktop(&id).unwrap();
    core.look_quotas();
    assert!(shown().signed_in);
    core.check_quotas();
    let cli = shown();
    assert_eq!(cli.problem, None);
    assert_eq!(cli.email.as_deref(), Some("a@b.test"));
    assert_eq!(cli.plan.as_deref(), Some("g1-pro-tier"));
    assert_eq!((cli.windows[0].minutes, cli.windows[0].used), (300, 25));
    let run = runs(&dir).remove(0);
    let port = core.snapshot().manager.endpoint.unwrap().proxy_port;
    assert_eq!(run["HTTPS_PROXY"], format!("http://127.0.0.1:{port}"));
    assert_eq!(run["files"], "true");
    let lent = home.join(r"ioswitch\agy");
    let wanted = [&format!("--gemini_dir={}", lent.display()), "server", "run"];
    assert_eq!(run["args"], serde_json::json!(wanted));
    assert_eq!(fs::read_to_string(dir.join("lent.txt")).unwrap(), "x");
    let name = agy_login.file_name().unwrap();
    assert!(
        !lent.join("antigravity-cli").join(name).exists(),
        "登录没有收回"
    );
    let pid = run["pid"].as_u64().unwrap() as u32;
    assert!(wait(|| !alive(pid)), "查完没有结束");
    fs::write(dir.join("mode.txt"), "out").unwrap();
    assert_eq!(core.check_quota(&id, true).unwrap_err(), "需要重新登录");
    assert_eq!(shown().windows, cli.windows);
    assert_eq!(fs::read_dir(&agy).unwrap().count(), 1, "动了账号的数据");
    fs::write(dir.join("mode.txt"), "ok").unwrap();
    core.close_desktop(&id);
    fs::remove_file(home.with_file_name("running")).unwrap();
    fs::remove_file(dir.join("runs.txt")).unwrap();

    // 现在的统一登录用这个名字，以前的没有 `-unified`
    let login = home.join("jetski-standalone-oauth-token-unified");
    fs::write(&login, "不是 JSON").unwrap();
    core.look_quotas();
    assert!(
        shown().signed_in && shown().email.is_none() && shown().windows.is_empty(),
        "两边可能不是同一个账号"
    );
    thread::scope(|scope| {
        scope.spawn(|| core.check_quotas());
        assert!(wait(|| !runs(&dir).is_empty()), "没有查");
        assert!(shown().checking);
        let run = &runs(&dir)[0];
        let process = Process::open_query(run["pid"].as_u64().unwrap() as u32).unwrap();
        assert!(fence::marked(&process).unwrap(), "没有断网标记");
        assert_eq!(
            run["USERPROFILE"],
            home.parent().unwrap().to_string_lossy().as_ref()
        );
        assert_eq!(run["files"], "true");
        let port = core.snapshot().manager.endpoint.unwrap().proxy_port;
        assert_eq!(run["HTTPS_PROXY"], format!("http://127.0.0.1:{port}"));
        let args = run["args"].to_string();
        for own in ["--app_data_dir=ioswitch", "--config_dir=ioswitch/config"] {
            assert!(args.contains(own), "会启动用户配的 MCP 程序：{args}");
        }
    });
    let online = shown();
    assert_eq!(online.email.as_deref(), Some("a@b.test"));
    assert_eq!(online.plan.as_deref(), Some("g1-pro-tier"));
    let used: Vec<_> = online
        .windows
        .iter()
        .map(|item| (item.minutes, item.used))
        .collect();
    assert_eq!(used, [(300, 25)]);
    assert!(!online.checking && online.problem.is_none());
    assert!(dir.join("quit.txt").is_file(), "不是自己退出的");
    core.check_quotas();
    assert_eq!(runs(&dir).len(), 1, "刚查过又查");

    for (mode, reason) in [
        ("out", "需要重新登录"),
        ("error", "没有查到账号"),
        ("empty", "没有查到额度"),
    ] {
        fs::write(dir.join("mode.txt"), mode).unwrap();
        let error = core.check_quota(&id, true).unwrap_err();
        assert!(error.contains(reason), "{error}");
        assert_eq!(
            (shown().windows, shown().at),
            (online.windows.clone(), online.at)
        );
        assert_eq!(shown().problem, Some(error));
    }
    fs::write(dir.join("mode.txt"), "ok").unwrap();

    let count = runs(&dir).len();
    core.open_desktop(&id).unwrap();
    core.look_quotas();
    core.check_quotas();
    assert!(
        core.check_quota(&id, true)
            .unwrap_err()
            .contains("Antigravity")
    );
    assert_eq!(runs(&dir).len(), count, "开着时也查了");
    core.close_desktop(&id);
    core.look_quotas();
    core.check_quotas();
    assert_eq!(runs(&dir).len(), count + 1, "关了没有查");
    assert!(shown().problem.is_none());
    core.check_quotas();
    assert_eq!(runs(&dir).len(), count + 1);

    core.stop().unwrap();
    drop(core);
    let core: Arc<Core> = world.open();
    core.look_quotas();
    let quota = core.snapshot().quotas.remove(&id).unwrap();
    assert_eq!(quota.email, online.email);
    // 退出了 Antigravity，还有 `agy` 的
    fs::remove_file(login).unwrap();
    core.look_quotas();
    let quota = core.snapshot().quotas.remove(&id).unwrap();
    assert!(quota.signed_in && quota.email.is_none() && quota.windows.is_empty());
    fs::remove_file(agy_login).unwrap();
    core.look_quotas();
    assert_eq!(core.snapshot().quotas.remove(&id), Some(Default::default()));
}

/// 先用本机的记录，旧了才查一次；查的时候用账号自己的数据，走档案代理，带断网标记。
/// 查不到时留着原来的数，退出登录后不再显示
#[test]
fn quota_comes_from_local_records_then_codex() {
    let mut world = World::new();
    let dir = world.dir.clone();
    fs::write(dir.join("codex.js"), CODEX).unwrap();
    fs::write(dir.join("mode.txt"), "ok").unwrap();
    world.settings.codex = Some((node_exe(), vec![dir.join("codex.js").into()]));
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

/// 两个账号登录了同一个真实账号：后面的不打开；开着的时候才登录成同一个的，关掉后登录的
#[test]
fn desktop_apps_open_once_per_real_account() {
    let mut world = World::new();
    let dir = world.dir.clone();
    fs::write(dir.join("codex.js"), CODEX).unwrap();
    fs::write(dir.join("service.js"), SERVICE).unwrap();
    fs::write(dir.join("mode.txt"), "ok").unwrap();
    world.settings.codex = Some((node_exe(), vec![dir.join("codex.js").into()]));
    world.settings.antigravity_service = Some((node_exe(), vec![dir.join("service.js").into()]));
    world.settings.cli = Some(super::terminal_cli::cli(&world));
    world.settings.antigravity = super::antigravity::stand_in(&world);
    world.settings.desktop = DesktopOptions {
        program: Some(Browser::Edge.find().unwrap()),
        args: ["--no-first-run", "--window-position=-32000,-32000"]
            .map(OsString::from)
            .into(),
        ..DesktopOptions::default()
    };
    let core = world.open();
    let file = dir.join("airport.yaml");
    let nodes = [node("出口", "socks5", world.port("socks"))];
    fs::write(&file, proxies(&nodes)).unwrap();
    let proxy = import_file(&core, &file);
    let profile = core.create_profile("工作", &proxy, "出口").unwrap();
    let add = |kind, name| {
        core.add_account(&profile, kind, name, Browser::Edge)
            .unwrap()
    };
    let own = |id: &str| dir.join("browsers").join(id);
    let open = || -> Vec<String> {
        let desktop = core.snapshot().manager.desktop;
        let open = desktop.into_iter().filter(|item| item.open);
        open.map(|item| item.account).collect()
    };
    let refused = |id: &str| {
        let error = core.open_desktop(id).unwrap_err();
        assert_eq!(error, "和「一号」登录的是同一个账号，先停止它再打开");
    };
    core.activate(&profile).unwrap();
    core.watch_same();

    let gemini = ["一号", "二号"].map(|name| {
        let id = add(Platform::Gemini, name);
        let home = own(&id).join(".gemini");
        fs::create_dir_all(&home).unwrap();
        fs::write(home.join("jetski-standalone-oauth-token-unified"), "").unwrap();
        id
    });
    // 开着时不查，要先知道第一个是谁
    core.look_quotas();
    core.check_quotas();
    core.open_desktop(&gemini[0]).unwrap();
    refused(&gemini[1]);
    core.close_desktop(&gemini[0]);
    core.open_desktop(&gemini[1]).unwrap();
    core.close_desktop(&gemini[1]);

    let sign_in = |id: &str, email: &str| {
        let home = own(id).join(".codex");
        fs::create_dir_all(&home).unwrap();
        fs::write(home.join("email.txt"), email).unwrap();
        fs::write(home.join("auth.json"), "").unwrap();
        core.look_quotas();
    };
    let [a, b] = ["一号", "二号"].map(|name| add(Platform::Gpt, name));
    sign_in(&a, "a@b.test");
    sign_in(&b, "A@b.test");
    core.open_desktop(&a).unwrap();
    refused(&b);
    // 已经开着的照样能回到窗口
    core.open_desktop(&a).unwrap();
    assert_eq!(open(), std::slice::from_ref(&a));

    // 退出登录，换成别人
    let sign_out = |id: &str| {
        fs::remove_file(own(id).join(r".codex\auth.json")).unwrap();
        core.look_quotas();
    };
    sign_out(&b);
    sign_in(&b, "c@b.test");
    core.open_desktop(&b).unwrap();
    thread::sleep(Duration::from_secs(5));
    assert_eq!(open().len(), 2, "关了不是同一个的");
    assert!(core.snapshot().web_failures.is_empty());
    // 先开的那个后来换了登录，关的是它，不是一直在用的
    sign_out(&a);
    sign_in(&a, "c@b.test");
    assert!(wait_long(|| open() == [b.clone()]), "没有关");
    let told = || {
        let failures = core.snapshot().web_failures;
        let mut mine = failures.iter().filter(|item| item.account == a);
        mine.any(|item| item.what == Failed::Same && item.message.contains("二号"))
    };
    assert!(wait(told), "没有说一声");
    core.stop().unwrap();
}

/// 每个账号各算各的，今天的显示在卡片上。删了对话、换了数据的位置、重新打开软件，数字都还在；
/// 删了账号就没了
#[test]
fn usage_is_counted_for_each_account() {
    let world = World::new();
    let core = world.open();
    let file = world.dir.join("airport.yaml");
    fs::write(&file, proxies(&[node("出口", "socks5", 1)])).unwrap();
    let proxy = import_file(&core, &file);
    let profile = core.create_profile("工作", &proxy, "出口").unwrap();
    let add = |kind, name| {
        core.add_account(&profile, kind, name, Browser::Edge)
            .unwrap()
    };
    let (a, b) = (add(Platform::Gpt, "一号"), add(Platform::Gpt, "二号"));
    let claude = add(Platform::Claude, "别家");
    let write = |id: &str, name: &str, tokens: u32| {
        let chats = world
            .dir
            .join("browsers")
            .join(id)
            .join(".codex/sessions/2026/12/26");
        fs::create_dir_all(&chats).unwrap();
        // 今天的，时间由 node 写，格式和 Codex 的一样
        let time = Command::new("node")
            .args(["-p", "new Date().toISOString()"])
            .output()
            .unwrap();
        let time = String::from_utf8(time.stdout).unwrap();
        let line = serde_json::json!({ "timestamp": time.trim(), "type": "token_usage_record", "payload": {
            "response_id": name, "model": "gpt-x",
            "usage": { "input_tokens": 5000 + tokens, "cached_input_tokens": 5000, "output_tokens": 7 } } });
        fs::write(
            chats.join(format!("rollout-{name}.jsonl")),
            format!("{line}\n"),
        )
        .unwrap();
    };
    write(&a, "r1", 100);
    write(&a, "r2", 20);
    write(&b, "r3", 3);
    write(&claude, "r4", 900);
    // Codex 的记录不会算到 Gemini 头上，它自己的在 `.gemini` 里
    let gemini = add(Platform::Gemini, "一号");
    write(&gemini, "r5", 900);
    let chats = world
        .dir
        .join("browsers")
        .join(&gemini)
        .join(r".gemini\antigravity-cli\conversations");
    fs::create_dir_all(&chats).unwrap();
    // 输入 10，缓存 20，输出 9，时间是现在
    let script = r#"
const { DatabaseSync } = require("node:sqlite");
const time = [0x08];
for (let left = Math.floor(Date.now() / 1000); left; left = Math.floor(left / 128)) time.push(left % 128 + (left > 127 ? 128 : 0));
const db = new DatabaseSync(process.argv[1]);
db.exec("CREATE TABLE gen_metadata (idx integer PRIMARY KEY, data blob); CREATE TABLE steps (idx integer PRIMARY KEY, metadata blob)");
db.prepare("INSERT INTO gen_metadata VALUES (0, ?)").run(Buffer.from("10010a0b2209100a180928145a016d", "hex"));
db.prepare("INSERT INTO steps VALUES (1, ?)").run(Buffer.from([0x0a, time.length, ...time]));
"#;
    let made = Command::new("node")
        .args(["-e", script])
        .arg(chats.join("a.db"))
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
    core.look_usage();
    let today = |core: &Core| {
        let report = core.usage();
        let mut all: Vec<_> = report
            .accounts
            .into_iter()
            .map(|(id, usage)| {
                let today = usage.days.iter().filter(|item| item.day == report.today);
                (id, today.map(|item| item.fresh + item.output).sum::<u64>())
            })
            .collect();
        all.sort_by_key(|item| item.1);
        all
    };
    let wanted = [(b.clone(), 10), (gemini.clone(), 19), (a.clone(), 134)];
    assert_eq!(today(&core), wanted);
    let report = core.usage();
    assert_eq!(report.accounts.len(), 3);
    let [row] = &report.accounts[&a].rows[..] else {
        panic!("{report:?}");
    };
    assert_eq!(row.day, report.today);
    assert_eq!((row.fresh, row.cached, row.output), (120, 10_000, 14));

    fs::remove_dir_all(world.dir.join("browsers").join(&a).join(".codex")).unwrap();
    core.set_browsers_dir(Some(&world.dir.join("disk")))
        .unwrap();
    core.look_usage();
    assert_eq!(today(&core), wanted);
    drop(core);
    let core = world.open();
    core.look_usage();
    assert_eq!(today(&core), wanted);
    core.remove_account(&profile, &a, None).unwrap();
    core.look_usage();
    assert_eq!(today(&core), wanted[..2]);
    assert!(!world.dir.join("disk").join(&a).exists(), "又建出来了");
}
