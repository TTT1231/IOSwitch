//! 账号的额度和用量。`codex`、`agy` 和 Antigravity 的后台程序用一段脚本代替，回的格式和真的一样。

use std::ffi::OsString;

use ioswitch_desktop_lib::{
    accounts::{Failed, Platform},
    app::Core,
    browser::Browser,
    network::DesktopOptions,
    quota::{ResetSource, Window},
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
    if (method === "account/rateLimits/read") {
        const rateLimits = { planType: "pro", primary: { usedPercent: 30, windowDurationMins: 300, resetsAt: 1900000000 }, secondary: null };
        const week = resetsAt => ({ usedPercent: 37, windowDurationMins: 10080, resetsAt });
        if (mode === "multiple") say({ id, result: {
            rateLimits: { ...rateLimits, limitId: "codex_other", secondary: week(1799156460) },
            rateLimitsByLimitId: { codex: { ...rateLimits, secondary: week(1799213040) } }
        } });
        else if (mode === "empty") say({ id, result: { rateLimits: {} } });
        else say(mode === "error" ? { id, error: { code: 1, message: "x" } } : { id, result: { rateLimits } });
    }
});
lines.on("close", () => process.exit());
"#;

/// `claude` 查额度时的问答，和真的一样先打招呼
const CLAUDE: &str = r#"
const { appendFileSync, readFileSync } = require("node:fs");
const dir = __dirname, lines = require("node:readline").createInterface({ input: process.stdin });
const { CLAUDE_CONFIG_DIR, HTTPS_PROXY, ANTHROPIC_API_KEY } = process.env;
appendFileSync(dir + "/runs.txt", JSON.stringify({ pid: process.pid, CLAUDE_CONFIG_DIR, HTTPS_PROXY, ANTHROPIC_API_KEY, args: process.argv.slice(2) }) + "\n");
const say = message => console.log(JSON.stringify(message));
const email = JSON.parse(readFileSync(CLAUDE_CONFIG_DIR + "/.claude.json", "utf8")).oauthAccount.emailAddress;
lines.on("line", line => {
    const { request_id, request } = JSON.parse(line), mode = readFileSync(dir + "/mode.txt", "utf8");
    say({ type: "system", subtype: "status" });
    const reply = response => say({ type: "control_response", response: { subtype: "success", request_id, response } });
    if (request.subtype === "initialize")
        setTimeout(() => reply({ commands: [], account: mode === "out" ? {} : { email } }), 500);
    if (request.subtype !== "get_usage") return;
    if (mode === "error") return say({ type: "control_response", response: { subtype: "error", request_id, error: "x" } });
    if (mode === "out" || mode === "none") return reply({ subscription_type: null, rate_limits_available: false, rate_limits: null });
    reply({ subscription_type: "max", rate_limits_available: true, rate_limits: {
        five_hour: { utilization: 30, resets_at: "2027-01-01T00:00:00.000000+00:00" }, seven_day: null } });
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
/// 但不用它的对话和配置。Antigravity 开着时也能查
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
    // 停在登录页的 Antigravity 不影响，且未手动点刷新时不联网查
    core.open_desktop(&id).unwrap();
    core.look_quotas();
    assert!(
        shown().signed_in && runs(&dir).is_empty(),
        "没点刷新就联网查了"
    );
    core.check_quota(&id, true).unwrap();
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
    assert!(runs(&dir).is_empty(), "没点刷新就联网查了");
    thread::scope(|scope| {
        scope.spawn(|| core.check_quota(&id, true).unwrap());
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
    assert_eq!(runs(&dir).len(), count, "没点刷新就查了");
    core.check_quota(&id, true).unwrap();
    assert_eq!(runs(&dir).len(), count + 1, "开着时没有查");
    assert!(shown().problem.is_none());
    core.close_desktop(&id);
    core.look_quotas();
    assert_eq!(runs(&dir).len(), count + 1, "没点刷新就查了");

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
    assert_eq!(
        local.reset_source,
        Some(ResetSource::Local(1_798_311_391_573))
    );
    let used: Vec<_> = local
        .windows
        .iter()
        .map(|item| (item.minutes, item.used))
        .collect();
    assert_eq!(used, [(300, 7), (10080, 9)]);
    assert!(core.check_quota(&id, true).is_err(), "档案没运行也查了");
    assert!(runs(&dir).is_empty());

    core.activate(&profile).unwrap();
    core.look_quotas();
    assert!(runs(&dir).is_empty(), "激活后没点刷新也联网查了");
    thread::scope(|scope| {
        scope.spawn(|| core.check_quota(&id, true).unwrap());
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
    assert_eq!(online.reset_source, online.at.map(ResetSource::Online));
    assert!(!online.checking && online.problem.is_none());
    let pid = runs(&dir)[0]["pid"].as_u64().unwrap() as u32;
    assert!(wait(|| !alive(pid)), "查完没有结束");
    assert_eq!(runs(&dir).len(), 1);
    assert!(core.check_quota(&other, true).is_err());
    assert!(core.check_quota(&claude, true).is_err());

    fs::write(dir.join("mode.txt"), "multiple").unwrap();
    core.check_quota(&id, true).unwrap();
    let online = shown(&id);
    assert_eq!(online.windows[1].reset, Some(1_799_213_040_000));
    for (mode, reason) in [
        ("out", "需要重新登录"),
        ("error", "没有查到额度"),
        ("empty", "没有查到额度"),
    ] {
        fs::write(dir.join("mode.txt"), mode).unwrap();
        let error = core.check_quota(&id, true).unwrap_err();
        assert!(error.contains(reason), "{error}");
        let kept = shown(&id);
        assert_eq!((kept.windows, kept.at), (online.windows.clone(), online.at));
        assert_eq!(kept.reset_source, online.reset_source);
        assert_eq!(kept.problem, Some(error));
    }
    // 旧的本机记录不会盖过新查到的；重新打开软件后还在
    core.look_quotas();
    assert_eq!(shown(&id).at, online.at);
    // 查到一半停档案，查的程序一起关掉，不会留到内核停了以后
    let before = runs(&dir).len();
    thread::scope(|scope| {
        let asking = scope.spawn(|| core.check_quota(&id, true));
        assert!(wait(|| runs(&dir).len() > before), "没有查");
        let pid = runs(&dir)[before]["pid"].as_u64().unwrap() as u32;
        assert!(alive(pid));
        core.stop().unwrap();
        assert!(!alive(pid), "停了档案还在查");
        assert_eq!(asking.join().unwrap().unwrap_err(), "当前没有激活的档案");
    });
    drop(core);
    let core: Arc<Core> = world.open();
    core.look_quotas();
    let quota = core.snapshot().quotas.remove(&id).unwrap();
    assert_eq!((quota.email, quota.at), (online.email, online.at));
    assert_eq!(quota.reset_source, online.reset_source);
    fs::remove_file(home.join("auth.json")).unwrap();
    core.look_quotas();
    assert_eq!(core.snapshot().quotas.remove(&id), Some(Default::default()));
}

/// 不用装 Claude Code，平时看桌面应用记在本机的百分比，不联网。
/// 换了账号、退出登录后不再显示原来的；没有可读凭据时点刷新给出明确提示并保留旧数
#[test]
fn claude_quota_comes_from_what_the_app_wrote() {
    let apps = claude_world(|_| {});
    let core = &apps.core;
    let id = apps.add(Platform::Claude, "主账号");
    let shown = || core.snapshot().quotas.get(&id).cloned().unwrap_or_default();
    let own = apps.dir(&id);
    core.look_quotas();
    assert!(!shown().signed_in);
    let error = core.check_quota(&id, true).unwrap_err();
    assert!(error.contains("没有登录"), "{error}");

    app_signs_in(&own, "a");
    core.look_quotas();
    assert!(shown().signed_in && shown().windows.is_empty() && shown().at.is_none());
    app_records(&own, "a", 5000, 12.4);
    core.look_quotas();
    let first = shown();
    assert_eq!(used(&first), [(300, 12), (10080, 80)]);
    assert_eq!((first.at, &first.email), (Some(5000), &None));
    // 没有凭据缓存和 Cookies 时点刷新报错，原来的数留着
    let error = core.check_quota(&id, true).unwrap_err();
    assert!(error.contains("没有读到登录凭据"), "{error}");
    assert_eq!((shown().windows, shown().at), (first.windows, first.at));
    assert_eq!(shown().problem, Some(error));
    // 桌面应用写出更新的本地记录时，清掉上次的报错并更新百分比
    app_records(&own, "a", 6000, 35.0);
    core.look_quotas();
    assert_eq!((used(&shown())[0], shown().at), ((300, 35), Some(6000)));
    assert!(shown().problem.is_none());

    app_signs_in(&own, "b");
    core.look_quotas();
    assert!(
        shown().signed_in && shown().windows.is_empty(),
        "还是上一个账号的"
    );
    app_signs_out(&own, "b");
    core.look_quotas();
    assert_eq!(shown(), Default::default());
    core.stop().unwrap();
}

fn protect_dpapi_test(plain: &[u8]) -> Vec<u8> {
    use std::{ptr, slice};
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::Cryptography::{CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData},
    };
    let input = CRYPT_INTEGER_BLOB {
        cbData: plain.len() as u32,
        pbData: plain.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: ptr::null_mut(),
    };
    // SAFETY: 测试用临时明文有效，返回缓冲区复制后立即释放
    let ok = unsafe {
        CryptProtectData(
            &input,
            ptr::null(),
            ptr::null(),
            ptr::null_mut(),
            ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    assert_ne!(ok, 0, "CryptProtectData 失败");
    unsafe {
        let bytes = slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(output.pbData.cast());
        bytes
    }
}

fn encrypt_v10_test(key: &[u8; 32], nonce: &[u8; 12], plain: &[u8]) -> Vec<u8> {
    use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
    let unbound = UnboundKey::new(&AES_256_GCM, key).unwrap();
    let sealing = LessSafeKey::new(unbound);
    let mut buf = plain.to_vec();
    sealing
        .seal_in_place_append_tag(Nonce::assume_unique_for_key(*nonce), Aad::empty(), &mut buf)
        .unwrap();
    let mut out = b"v10".to_vec();
    out.extend_from_slice(nonce);
    out.extend_from_slice(&buf);
    out
}

fn write_desktop_creds(
    own: &Path,
    who: &str,
    org: &str,
    oauth_token: Option<&str>,
    session_key: Option<&str>,
) {
    use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
    use sha2::{Digest as _, Sha256};

    let id = own.file_name().unwrap().to_string_lossy();
    let win = own.join(format!("Claude-{id}"));
    fs::create_dir_all(win.join("Network")).unwrap();
    let key = [0x24u8; 32];
    let mut dpapi_key = b"DPAPI".to_vec();
    dpapi_key.extend_from_slice(&protect_dpapi_test(&key));
    let local_state =
        serde_json::json!({ "os_crypt": { "encrypted_key": BASE64.encode(&dpapi_key) } });
    fs::write(win.join("Local State"), local_state.to_string()).unwrap();

    let mut config = serde_json::json!({
        "lastKnownAccountUuid": who,
        "lastActiveOrgUuid": org,
        "windowSizeWasSignedIn": true,
    });
    if let Some(token) = oauth_token {
        let future = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64
            + 3_600_000;
        let cache = serde_json::json!({
            format!("acct:{who}|cid:{org}:https://api.anthropic.com:user:inference user:profile"): {
                "token": token,
                "expiresAt": future,
            }
        });
        let enc = encrypt_v10_test(&key, &[7u8; 12], cache.to_string().as_bytes());
        config["oauth:tokenCacheV2"] = serde_json::json!(BASE64.encode(&enc));
    }
    fs::write(win.join("config.json"), config.to_string()).unwrap();

    let cookies = win.join("Network").join("Cookies");
    let _ = fs::remove_file(&cookies);
    if let Some(sid) = session_key {
        let mut plain = Sha256::digest(b".claude.ai").to_vec();
        plain.extend_from_slice(sid.as_bytes());
        let enc = encrypt_v10_test(&key, &[8u8; 12], &plain);
        let hex: String = enc.iter().map(|b| format!("{b:02X}")).collect();
        // 用 winsqlite3 建表并写入模拟 Cookies
        let sql = format!(
            "CREATE TABLE cookies (host_key TEXT, name TEXT, value TEXT, encrypted_value BLOB, last_update_utc INTEGER);
             INSERT INTO cookies VALUES ('.claude.ai', 'sessionKey', '', X'{hex}', 200);"
        );
        let script = format!(
            "const {{ DatabaseSync }} = require('node:sqlite'); const db = new DatabaseSync({}); db.exec({}); db.close();",
            serde_json::to_string(&cookies.to_string_lossy().as_ref()).unwrap(),
            serde_json::to_string(&sql).unwrap(),
        );
        let out = Command::new(node_exe())
            .args(["-e", &script])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

/// 不用装 Claude Code、也不用二次授权：登录后只读 Claude 桌面端已有凭据经档案代理直查完整额度、
/// 恢复时间、邮箱和套餐；不点刷新不联网；OAuth 不可用时自动尝试桌面端 Cookies；403/429/过期保留旧数
#[test]
fn claude_desktop_quota_comes_from_direct_api_without_claude_code() {
    let apps = claude_world(|world| {
        world.settings.claude_api_base = Some("https://check.test".into());
        world.settings.claude_web_base = Some("https://check.test".into());
    });
    let core = &apps.core;
    let id = apps.add(Platform::Claude, "主账号");
    let shown = || core.snapshot().quotas.get(&id).cloned().unwrap_or_default();
    let own = apps.dir(&id);

    write_desktop_creds(&own, "a", "org-a", Some("tok-desktop"), Some("sid-desktop"));
    let now = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64
    };
    app_records(&own, "org-a", now().saturating_sub(60_000), 12.4);
    core.look_quotas();
    // 没点刷新不联网查，只看本机百分比
    assert_eq!(
        apps.world.control("")["claude_requests"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    assert_eq!(used(&shown()), [(300, 12), (10080, 80)]);

    // 用户手动点刷新：走档案代理直查 /api/oauth/profile + /api/oauth/usage
    core.check_quota(&id, true).unwrap();
    let full = shown();
    assert_eq!(full.email.as_deref(), Some("desktop@b.test"));
    assert_eq!(full.plan.as_deref(), Some("max"));
    assert_eq!(used(&full), [(300, 28), (10080, 61)]);
    assert_eq!(full.windows[0].reset, Some(4_070_926_800_000));
    assert!(full.problem.is_none());
    assert!(
        apps.world.saw("socks", "check.test:443"),
        "没有经档案代理请求"
    );
    let reqs = apps.world.control("")["claude_requests"]
        .as_array()
        .unwrap()
        .clone();
    assert!(
        reqs.iter()
            .any(|r| r["path"] == "/api/oauth/profile" && r["auth"] == "Bearer tok-desktop")
    );
    assert!(
        reqs.iter()
            .any(|r| r["path"] == "/api/oauth/usage" && r["beta"] == "oauth-2025-04-20")
    );

    // 桌面应用又写了一次本机历史：保留直查拿到的邮箱、套餐和恢复时间
    app_records(&own, "org-a", now() + 10_000, 35.0);
    core.look_quotas();
    let newer = shown();
    assert_eq!(newer.email.as_deref(), Some("desktop@b.test"));
    assert_eq!(newer.plan.as_deref(), Some("max"));
    assert_eq!(newer.reset_source, full.at.map(ResetSource::Online));
    assert_eq!(
        (newer.windows[0].used, newer.windows[0].reset),
        (35, Some(4_070_926_800_000))
    );

    // OAuth 401/过期时自动切到桌面端 Cookies 查 /api/organizations/org-a/usage
    apps.world.control("claude_oauth=401&claude_web=ok");
    core.check_quota(&id, true).unwrap();
    let via_web = shown();
    assert_eq!(used(&via_web), [(300, 42), (10080, 70)]);
    assert_eq!(via_web.windows[0].reset, Some(4_070_930_400_000));
    let reqs = apps.world.control("")["claude_requests"]
        .as_array()
        .unwrap()
        .clone();
    assert!(reqs.iter().any(|r| {
        r["path"] == "/api/organizations/org-a/usage"
            && r["cookie"]
                .as_str()
                .unwrap_or("")
                .contains("sessionKey=sid-desktop")
    }));

    // 403 / 429 / 双端 401 均保留上次读到的额度并记录明确提示
    let kept = shown();
    for (query, reason) in [
        ("claude_oauth=403&claude_web=403", "拒绝读取额度"),
        ("claude_oauth=429&claude_web=429", "查询太频繁"),
        ("claude_oauth=401&claude_web=401", "需要重新登录"),
    ] {
        apps.world.control(query);
        let error = core.check_quota(&id, true).unwrap_err();
        assert!(error.contains(reason), "{query}: {error}");
        assert_eq!(
            (shown().windows, shown().at),
            (kept.windows.clone(), kept.at)
        );
        assert_eq!(shown().problem, Some(error));
    }

    // 仅 OAuth 过期且没有 Cookies、桌面应用未打开时，提示打开桌面应用刷新
    write_desktop_creds(&own, "a", "org-a", Some("tok-expired"), None);
    apps.world.control("claude_oauth=401");
    let error = core.check_quota(&id, true).unwrap_err();
    assert!(error.contains("打开 Claude 桌面应用"), "{error}");

    // Free 账号没有额度窗口，仍记下邮箱和套餐并提示没有额度可查
    apps.world.control("claude_oauth=free");
    let error = core.check_quota(&id, true).unwrap_err();
    assert!(error.contains("没有额度可查"), "{error}");
    assert_eq!(shown().email.as_deref(), Some("free@b.test"));
    assert_eq!(shown().plan.as_deref(), Some("free"));
    core.stop().unwrap();
}

/// 同账号已安装并登录 Claude Code 时，本地 OAuth 过期或直查被拒后自动回退给官方 CLI 查（绝不自行刷新 token）；
/// 没点刷新前不自动跑；桌面端切换账号后不混用旧 CLI 凭据
#[test]
fn claude_code_fallback_runs_only_on_manual_refresh() {
    // SAFETY: nextest 每个用例一个进程，设置时还没有别的线程读环境
    unsafe { std::env::set_var("ANTHROPIC_API_KEY", "own-key") };
    let apps = claude_world(|world| {
        let script = world.dir.join("claude.js");
        fs::write(&script, CLAUDE).unwrap();
        fs::write(world.dir.join("mode.txt"), "ok").unwrap();
        world.settings.claude_code = Some((node_exe(), vec![script.into()]));
        world.settings.claude_api_base = Some("https://check.test".into());
        world.settings.claude_web_base = Some("https://check.test".into());
    });
    let (core, dir) = (&apps.core, apps.world.dir.clone());
    let id = apps.add(Platform::Claude, "主账号");
    let shown = || core.snapshot().quotas.get(&id).cloned().unwrap_or_default();
    let own = dir.join("browsers").join(&id);
    let home = own.join(".claude");
    fs::create_dir_all(&home).unwrap();
    fs::write(
        home.join(".claude.json"),
        r#"{"oauthAccount":{"accountUuid":"a","emailAddress":"a@b.test"}}"#,
    )
    .unwrap();
    // CLI 令牌返回 401，验证自动回退给官方 claude CLI
    fs::write(
        home.join(".credentials.json"),
        r#"{"claudeAiOauth":{"accessToken":"tok-stale","expiresAt":1}}"#,
    )
    .unwrap();
    apps.world.control("claude_oauth=401");
    core.look_quotas();
    assert!(runs(&dir).is_empty(), "没点刷新就启动了 Claude Code");

    core.check_quota(&id, true).unwrap();
    let run = runs(&dir).pop().unwrap();
    assert_eq!(run["CLAUDE_CONFIG_DIR"], home.to_string_lossy().as_ref());
    assert!(run["ANTHROPIC_API_KEY"].is_null(), "带了电脑上原来的登录");
    let args = run["args"].as_array().unwrap();
    assert!(args.contains(&"--setting-sources=".into()), "{args:?}");
    let port = core.snapshot().manager.endpoint.unwrap().proxy_port;
    assert_eq!(run["HTTPS_PROXY"], format!("http://127.0.0.1:{port}"));
    let full = shown();
    assert_eq!(full.email.as_deref(), Some("a@b.test"));
    assert_eq!(full.plan.as_deref(), Some("max"));
    assert_eq!(
        (full.windows[0].used, full.windows[0].reset),
        (30, Some(1_798_761_600_000))
    );

    let kept = shown();
    for (mode, reason) in [
        ("out", "需要重新登录"),
        ("none", "没有额度可查"),
        ("error", "没有查到额度"),
    ] {
        fs::write(dir.join("mode.txt"), mode).unwrap();
        let error = core.check_quota(&id, true).unwrap_err();
        assert!(error.contains(reason), "{error}");
        assert_eq!(
            (shown().windows, shown().at),
            (kept.windows.clone(), kept.at)
        );
        assert_eq!(shown().problem, Some(error));
    }

    // 桌面应用登录了另一个账号，终端里的旧登录不混入
    app_signs_in(&own, "c");
    core.look_quotas();
    let other = shown();
    assert!(other.signed_in && other.email.is_none() && other.plan.is_none());
    let before = runs(&dir).len();
    assert!(core.check_quota(&id, true).is_err());
    assert_eq!(runs(&dir).len(), before, "混用了别的账号的 Claude Code");
    core.stop().unwrap();
}

fn used(quota: &ioswitch_desktop_lib::quota::Quota) -> Vec<(u64, u32)> {
    let windows = quota.windows.iter();
    windows.map(|item| (item.minutes, item.used)).collect()
}

/// 激活好的档案，里面的 Claude 用假的
fn claude_world(change: impl FnOnce(&mut World)) -> super::antigravity::Apps {
    super::antigravity::Apps::with(|world| {
        world.settings.claude = super::claude_app::stand_in(world);
        world.settings.cli = Some(super::terminal_cli::cli(world));
        // 不用这台电脑上装的
        world.settings.claude_code = Some((world.dir.join("没装"), vec![]));
        change(world);
    })
}

/// Claude 桌面应用记下的额度
fn app_records(own: &Path, org: &str, at: u64, used: f64) {
    let id = own.file_name().unwrap().to_string_lossy();
    let book = serde_json::json!({ "version": 2, "samples": [
        { "t": at - 1, "org": org, "u": { "fh": 99, "sd": 99 } },
        { "t": at, "org": org, "u": { "fh": used, "sd": 80, "sn": 1 } },
    ] });
    let file = own.join(format!("Claude-{id}/plan-usage-history.json"));
    fs::write(file, book.to_string()).unwrap();
}

/// Claude 桌面应用记在窗口数据里的
fn app_config(own: &Path, who: &str, signed_in: bool) {
    let id = own.file_name().unwrap().to_string_lossy();
    let data = own.join(format!("Claude-{id}"));
    fs::create_dir_all(&data).unwrap();
    let config = serde_json::json!({
        "lastKnownAccountUuid": who, "lastActiveOrgUuid": who, "windowSizeWasSignedIn": signed_in, "scale": 0,
    });
    fs::write(data.join("config.json"), config.to_string()).unwrap();
}

fn app_signs_in(own: &Path, who: &str) {
    app_config(own, who, true);
}

/// 退出登录后编号还留着
fn app_signs_out(own: &Path, who: &str) {
    app_config(own, who, false);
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
    world.settings.claude = super::claude_app::stand_in(&world);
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

    let told = |id: &str, by: &str| {
        let failures = core.snapshot().web_failures;
        let mut mine = failures.iter().filter(|item| item.account == id);
        mine.any(|item| item.what == Failed::Same && item.message.contains(by))
    };
    let gemini = ["一号", "二号"].map(|name| {
        let id = add(Platform::Gemini, name);
        let home = own(&id).join(".gemini");
        fs::create_dir_all(&home).unwrap();
        fs::write(home.join("jetski-standalone-oauth-token-unified"), "").unwrap();
        id
    });
    // 开着时也能查邮箱
    core.look_quotas();
    core.open_desktop(&gemini[0]).unwrap();
    refused(&gemini[1]);
    // 没登录时能一起开，开着的时候登录成同一个的，关掉后登录的
    let login = own(&gemini[1]).join(r".gemini\jetski-standalone-oauth-token-unified");
    fs::remove_file(&login).unwrap();
    core.look_quotas();
    core.open_desktop(&gemini[1]).unwrap();
    fs::write(&login, "").unwrap();
    core.look_quotas();
    assert!(
        wait_long(|| open() == [gemini[0].clone()]),
        "没有关后登录的"
    );
    assert!(wait(|| told(&gemini[1], "一号")), "没有说一声");
    core.close_desktop(&gemini[0]);
    fs::remove_file(own(&gemini[1]).join("running")).unwrap();
    core.open_desktop(&gemini[1]).unwrap();
    core.close_desktop(&gemini[1]);

    // Claude 看桌面应用自己记的，终端里的 `claude` 登录的是谁不算
    let [a, b] = ["一号", "二号"].map(|name| add(Platform::Claude, name));
    let cli = own(&b).join(".claude");
    fs::create_dir_all(&cli).unwrap();
    fs::write(cli.join(".credentials.json"), "").unwrap();
    let state = r#"{"oauthAccount":{"accountUuid":"x","emailAddress":"x@b.test"}}"#;
    fs::write(cli.join(".claude.json"), state).unwrap();
    app_signs_in(&own(&a), "x");
    core.open_desktop(&a).unwrap();
    app_signs_in(&own(&b), "x");
    refused(&b);
    // 退出登录的、登录成别人的不拦
    app_signs_out(&own(&b), "x");
    core.open_desktop(&b).unwrap();
    app_signs_in(&own(&b), "y");
    thread::sleep(Duration::from_secs(5));
    assert_eq!(open().len(), 2, "关了不是同一个的");
    assert!(!told(&a, "") && !told(&b, ""));
    // 开着的时候登录成同一个的
    app_signs_in(&own(&b), "x");
    assert!(wait_long(|| open() == [a.clone()]), "没有关后登录的");
    assert!(wait(|| told(&b, "一号")), "没有说一声");
    core.close_desktop(&a);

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
    assert!(!told(&a, "") && !told(&b, ""));
    // 先开的那个后来换了登录，关的是它，不是一直在用的
    sign_out(&a);
    sign_in(&a, "c@b.test");
    assert!(wait_long(|| open() == [b.clone()]), "没有关");
    assert!(wait(|| told(&a, "二号")), "没有说一声");
    core.stop().unwrap();
}

/// 每个账号各算各的，今天的显示在卡片上。删了对话、换了数据的位置、重新打开软件，数字都还在；
/// 删了账号就没了
#[test]
fn usage_is_counted_for_each_account() {
    let world = World::new();
    let core = world.open();
    let file = world.dir.join("airport.yaml");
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
    let (a, b) = (add(Platform::Gpt, "一号"), add(Platform::Gpt, "二号"));
    let claude = add(Platform::Claude, "别家");
    let time = || {
        let out = Command::new("node")
            .args(["-p", "new Date().toISOString()"])
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    let write = |id: &str, name: &str, tokens: u32| {
        let chats = world
            .dir
            .join("browsers")
            .join(id)
            .join(".codex/sessions/2026/12/26");
        fs::create_dir_all(&chats).unwrap();
        // 今天的，时间由 node 写，格式和 Codex 的一样
        let line = serde_json::json!({ "timestamp": time(), "type": "token_usage_record", "payload": {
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
    let other = core.create_profile("其他", &proxy, "出口").unwrap();
    let same = core
        .add_account(&other, Platform::Gpt, "一号", Browser::Edge)
        .unwrap();
    write(&same, "another", 99);
    // Codex 的记录不会算到 Claude 和 Gemini 头上，它们各自的在 `.claude` 和 `.gemini` 里
    write(&claude, "r4", 900);
    let claude_chats = world
        .dir
        .join("browsers")
        .join(&claude)
        .join(r".claude\projects\work");
    fs::create_dir_all(claude_chats.join(r"s1\subagents")).unwrap();
    let now = time();
    // 同一请求分两块写出，取最后的输出 16。加上子代理和两次缓存读取，一共 210
    let main_lines = [
        serde_json::json!({ "type": "assistant", "timestamp": &now, "message": { "id": "m1", "model": "claude-opus-4-6",
            "usage": { "input_tokens": 10, "cache_creation_input_tokens": 4, "cache_read_input_tokens": 100, "output_tokens": 4 } } }),
        serde_json::json!({ "type": "assistant", "timestamp": &now, "message": { "id": "m1", "model": "claude-opus-4-6",
            "usage": { "input_tokens": 10, "cache_creation_input_tokens": 4, "cache_read_input_tokens": 100, "output_tokens": 16 } } }),
    ]
    .map(|v| format!("{v}\n"))
    .concat();
    let sub_line = format!(
        "{}\n",
        serde_json::json!({ "type": "assistant", "timestamp": &now, "message": { "id": "m2", "model": "claude-sonnet-4-6",
            "usage": { "input_tokens": 15, "cache_creation_input_tokens": 5, "cache_read_input_tokens": 50, "output_tokens": 10 } } })
    );
    fs::write(claude_chats.join("s1.jsonl"), main_lines).unwrap();
    fs::write(claude_chats.join(r"s1\subagents\agent-1.jsonl"), sub_line).unwrap();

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
                (
                    id,
                    today
                        .map(|item| item.fresh + item.cached + item.output)
                        .sum::<u64>(),
                )
            })
            .collect();
        all.sort_by_key(|item| item.1);
        all
    };
    let wanted = [
        (gemini.clone(), 39),
        (claude.clone(), 210),
        (b.clone(), 5_010),
        (a.clone(), 10_134),
    ];
    assert!(today(&core).is_empty());
    core.activate(&other).unwrap();
    assert_eq!(today(&core), [(same.clone(), 5106)]);
    core.activate(&profile).unwrap();
    assert_eq!(today(&core), wanted);
    let report = core.usage();
    assert_eq!(report.accounts.len(), 4);
    let [row] = &report.accounts[&a].rows[..] else {
        panic!("{report:?}");
    };
    assert_eq!(row.day, report.today);
    assert_eq!((row.fresh, row.cached, row.output), (120, 10_000, 14));

    core.stop().unwrap();
    assert!(today(&core).is_empty());
    fs::remove_dir_all(world.dir.join("browsers").join(&a).join(".codex")).unwrap();
    core.set_browsers_dir(Some(&world.dir.join("disk")))
        .unwrap();
    core.look_usage();
    core.activate(&profile).unwrap();
    assert_eq!(today(&core), wanted);
    core.stop().unwrap();
    drop(core);
    let core = world.open();
    core.look_usage();
    assert!(today(&core).is_empty());
    core.activate(&profile).unwrap();
    assert_eq!(today(&core), wanted);
    core.look_quotas();
    assert!(core.snapshot().quotas.contains_key(&a));
    core.remove_account(&profile, &a, None).unwrap();
    assert_eq!(today(&core), wanted[..3]);
    assert!(!core.snapshot().quotas.contains_key(&a));
    core.look_usage();
    assert_eq!(today(&core), wanted[..3]);
    assert!(!world.dir.join("disk").join(&a).exists(), "又建出来了");
    core.activate(&other).unwrap();
    assert_eq!(today(&core), [(same.clone(), 5106)]);
    core.delete_profile(&other).unwrap();
    assert!(today(&core).is_empty());
    assert!(!core.snapshot().quotas.contains_key(&same));
    core.activate(&profile).unwrap();
    assert_eq!(today(&core), wanted[..3]);
    core.stop().unwrap();
}
