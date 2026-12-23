//! 真实线路 E2E 专项。用指定的 Clash YAML 启动独立内核，核对 /dns/query 的 DoH 线路。
//! 日常业务通常把域名交给上游解析，另由受管终端验收。运行方法见 docs/desktop/acceptance.md。

#[path = "../tests/e2e/verdict.rs"]
mod verdict;
use clean_env as _;
use ioswitch_desktop_lib::{
    app,
    network::{
        self, Manager, Profile, Settings,
        clash::ClashConfig,
        observe::{DnsCacheEntry, dns_cache_snapshot, is_profile_proxy},
    },
};
use regex::Regex;
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    net::{IpAddr, Ipv4Addr, SocketAddrV4},
    path::{Path, PathBuf},
    process::{Command, ExitCode},
    sync::LazyLock,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use verdict::Verdict::{self, Failed, Passed, Unexecuted};

const HELP: &str = "doh-check <Clash YAML> <节点名> [域名] [--type A|AAAA] [--doh both|cf|google]
          [--out <新 JSON 文件>] [--allow-host-cache]
默认查询 registry.npmjs.org 的 A 记录。both 启用两台解析器，至少一台须有完整线路证据。
使用仓库内的 Mihomo v1.19.33 或 IOSWITCH_MIHOMO 指定的内核。订阅缓存路径相对于 YAML。
--allow-host-cache 仅用于排查，允许本机 DNS 缓存新增或刷新目标域名。";
const CORE_VERSION: &str = "v1.19.33";
const CF: Ipv4Addr = Ipv4Addr::new(1, 1, 1, 1);
const GOOGLE: Ipv4Addr = Ipv4Addr::new(8, 8, 8, 8);

// 只报告固定的失败原因，错误原文可能带订阅地址、凭据或出口 IP。
type Check<T = ()> = Result<T, (Verdict, &'static str)>;

struct Args {
    config: PathBuf,
    node: String,
    domain: String,
    qtype: String,
    resolvers: &'static [Ipv4Addr],
    out: Option<PathBuf>,
    allow_host_cache: bool,
}

fn parse_args(mut args: impl Iterator<Item = String>) -> Result<Option<Args>, &'static str> {
    let mut positional = Vec::new();
    let mut qtype = String::from("A");
    let mut resolvers: &'static [_] = &[CF, GOOGLE];
    let mut out = None;
    let mut allow_host_cache = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(None),
            "--type" => {
                qtype = args.next().ok_or("缺少查询类型")?.to_ascii_uppercase();
                if !matches!(qtype.as_str(), "A" | "AAAA") {
                    return Err("--type 只支持 A 或 AAAA");
                }
            }
            "--doh" => {
                let mode = args.next().ok_or("缺少解析器选项")?;
                resolvers = match mode.to_ascii_lowercase().as_str() {
                    "both" => &[CF, GOOGLE],
                    "cf" => &[CF],
                    "google" => &[GOOGLE],
                    _ => return Err("--doh 只支持 both、cf 或 google"),
                };
            }
            "--out" => {
                let file = args
                    .next()
                    .filter(|s| !s.trim().is_empty())
                    .ok_or("缺少报告路径")?;
                out = Some(file.into());
            }
            "--allow-host-cache" => allow_host_cache = true,
            _ if arg.starts_with('-') => return Err("未知选项"),
            _ => positional.push(arg),
        }
    }
    let [file, node, rest @ ..] = positional.as_slice() else {
        return Err("请指定配置文件和节点名");
    };
    if file.trim().is_empty() || node.trim().is_empty() || rest.len() > 1 {
        return Err("请指定配置文件、节点名和至多一个域名");
    }
    let input = rest.first().map_or("registry.npmjs.org", String::as_str);
    let domain = input
        .strip_suffix('.')
        .unwrap_or(input)
        .to_ascii_lowercase();
    if domain.len() > 253
        || !domain.contains('.')
        || domain.parse::<IpAddr>().is_ok()
        || domain.split('.').any(|label| {
            label.is_empty()
                || label.len() > 63
                || label.starts_with('-')
                || label.ends_with('-')
                || !label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
    {
        return Err("请提供有效的域名");
    }
    Ok(Some(Args {
        config: file.into(),
        node: node.clone(),
        domain,
        qtype,
        resolvers,
        out,
        allow_host_cache,
    }))
}

// 只保存已知解析器地址，不把日志中的代理名、客户端地址或请求内容写入报告。
#[derive(Default, Serialize)]
struct Route {
    dns: BTreeSet<Ipv4Addr>,
    profile_proxy: BTreeSet<Ipv4Addr>,
    unexpected_dns: bool,
    other_route: bool,
}

impl Route {
    fn check(&self) -> Check {
        if self.other_route {
            return Err((Failed, "解析器出现直连或其他线路"));
        }
        if self.unexpected_dns {
            return Err((Failed, "目标域名使用了非预期的解析器"));
        }
        if self.dns.is_empty() || self.profile_proxy.is_empty() {
            return Err((Unexecuted, "缺少本次查询的 DNS 或 profile-proxy 日志"));
        }
        if self.dns.is_disjoint(&self.profile_proxy) {
            return Err((Failed, "DNS 和 TCP 日志中的解析器不一致"));
        }
        Ok(())
    }
}

fn resolver(server: &str) -> Option<Ipv4Addr> {
    let url = tauri::Url::parse(server).ok()?;
    if url.scheme() != "https"
        || url.port_or_known_default() != Some(443)
        || url.path() != "/dns-query"
    {
        return None;
    }
    url.host_str()?.parse().ok()
}

fn analyze_log(log: &str, args: &Args) -> Route {
    static DNS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"^time="[^"]+" level=debug msg="\[DNS\] resolve (\S+) (\S+) from (\S+)"$"#)
            .unwrap()
    });
    static TCP: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"^time="[^"]+" level=info msg="\[TCP\] \S+ --> (\S+) (?:match \S+ )?using (.+)"$"#,
        )
        .unwrap()
    });
    let mut route = Route::default();
    for line in log.lines() {
        if let Some(c) = DNS.captures(line) {
            if !c[1]
                .trim_end_matches('.')
                .eq_ignore_ascii_case(&args.domain)
                || c[2] != args.qtype
            {
                continue;
            }
            match resolver(&c[3]).filter(|ip| args.resolvers.contains(ip)) {
                Some(ip) => {
                    route.dns.insert(ip);
                }
                None => route.unexpected_dns = true,
            }
        } else if let Some(c) = TCP.captures(line)
            && let Ok(at) = c[1].parse::<SocketAddrV4>()
            && at.port() == 443
            && [CF, GOOGLE].contains(at.ip())
        {
            if args.resolvers.contains(at.ip()) && is_profile_proxy(&c[2]) {
                route.profile_proxy.insert(*at.ip());
            } else {
                route.other_route = true;
            }
        }
    }
    route
}

fn query_route(manager: &Manager, offset: u64, args: &Args) -> Route {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let route = analyze_log(&manager.log_since(offset), args);
        if route.other_route || route.unexpected_dns || Instant::now() >= deadline {
            return route;
        }
        if !route.dns.is_empty() && !route.profile_proxy.is_empty() {
            // 双解析器可能同时响应，再等一次日志刷盘。
            thread::sleep(Duration::from_millis(150));
            return analyze_log(&manager.log_since(offset), args);
        }
        thread::sleep(Duration::from_millis(100));
    }
}

fn answer_count(body: &Value, qtype: &str) -> usize {
    let kind = if qtype == "A" { 1 } else { 28 };
    body["Answer"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|item| {
            item["type"] == kind
                && item["data"]
                    .as_str()
                    .and_then(|s| s.parse::<IpAddr>().ok())
                    .is_some_and(|ip| ip.is_ipv4() == (kind == 1))
        })
        .count()
}

// 比较目标域名的记录内容和最大 TTL，正常倒计时不算刷新。
fn cache_changed(before: &[DnsCacheEntry], after: &[DnsCacheEntry], domain: &str) -> bool {
    let mut previous = BTreeMap::new();
    for entry in before.iter().filter(|e| e.name == domain) {
        let mut data = entry.data.clone();
        data.sort();
        let ttl = previous.entry(data).or_insert(0);
        *ttl = entry.ttl.max(*ttl);
    }
    after.iter().filter(|e| e.name == domain).any(|entry| {
        let mut data = entry.data.clone();
        data.sort();
        previous.get(&data).is_none_or(|ttl| entry.ttl > *ttl)
    })
}

#[derive(Default, Serialize)]
struct Evidence {
    core_version: Option<&'static str>,
    http_status: Option<u16>,
    answer_count: usize,
    route: Route,
    tcp_samples: usize,
    sample_errors: usize,
    direct_observed: bool,
    cache_changed: Option<bool>,
}

fn run_session(
    manager: &Manager,
    profile: &Profile,
    pwsh: &Path,
    args: &Args,
    evidence: &mut Evidence,
) -> Check {
    let at = manager.activate(profile, &[]).map_err(|err| match err {
        network::Error::Exit(_) => (Failed, "节点出口核对失败"),
        _ => (Failed, "无法激活临时档案，请核对节点和中转"),
    })?;
    if !manager
        .state()
        .checks
        .iter()
        .any(|c| c.name == "内核版本" && c.value == CORE_VERSION)
    {
        return Err((Unexecuted, "运行中的 Mihomo 版本不符"));
    }
    evidence.core_version = Some(CORE_VERSION);

    let before =
        dns_cache_snapshot(pwsh).map_err(|_| (Unexecuted, "查询前无法读取 Windows DNS 缓存"))?;
    let offset = manager.log_offset();
    let (reply, after, route) = thread::scope(|scope| {
        let query = scope.spawn(|| {
            let reply = manager.dns_query(&args.domain, &args.qtype);
            let after = dns_cache_snapshot(pwsh);
            (reply, after, query_route(manager, offset, args))
        });
        while !query.is_finished() {
            match network::connections(vec![at.core_pid]) {
                Ok(rows) => {
                    evidence.tcp_samples += 1;
                    evidence.direct_observed |= rows.iter().any(|row| {
                        row.peer.port() == 443 && matches!(row.peer.ip(), IpAddr::V4(CF | GOOGLE))
                    });
                }
                Err(_) => evidence.sample_errors += 1,
            }
            thread::sleep(Duration::from_millis(10));
        }
        query.join()
    })
    .map_err(|_| (Failed, "DoH 查询线程异常退出"))?;
    evidence.route = route;
    evidence.cache_changed = after
        .ok()
        .map(|after| cache_changed(&before, &after, &args.domain));
    let reply = reply.map_err(|_| (Failed, "内核 DNS 查询失败"))?;
    evidence.http_status = Some(reply.code);
    evidence.answer_count = answer_count(&reply.body, &args.qtype);
    if reply.code != 200 || evidence.answer_count == 0 {
        return Err((Failed, "DNS 查询未返回 HTTP 200 或缺少对应类型的答案"));
    }
    if evidence.direct_observed {
        return Err((Failed, "采样发现内核直连解析器"));
    }
    if evidence.cache_changed == Some(true) && !args.allow_host_cache {
        return Err((Failed, "Windows DNS 缓存出现目标域名新增或刷新"));
    }
    evidence.route.check()?;
    if evidence.tcp_samples == 0 || evidence.cache_changed.is_none() {
        return Err((Unexecuted, "缺少 TCP 采样或查询后的 DNS 缓存"));
    }
    Ok(())
}

fn load_profile(args: &Args) -> Check<(Profile, Vec<u16>)> {
    // provider 缓存始终相对于调用方给出的 YAML，避免从其他软件的配置目录取到同名节点。
    let dir = args.config.parent().unwrap_or(Path::new("."));
    let config = ClashConfig::load(&args.config, dir.into())
        .map_err(|_| (Unexecuted, "无法读取或解析指定的 Clash YAML"))?;
    let chain = config
        .chain(&args.node)
        .map_err(|_| (Unexecuted, "无法解析指定节点，请检查中转和订阅缓存路径"))?;
    let profile = Profile {
        id: "doh".into(),
        name: "DoH E2E".into(),
        chain,
        exit_ip: None,
        lan: vec![],
    };
    Ok((profile, config.ports()))
}

fn run(args: &Args, evidence: &mut Evidence) -> Check {
    let (profile, ports) = load_profile(args)?;
    let pwsh = app::powershell().ok_or((Unexecuted, "需要 PowerShell 7"))?;
    let core = env::var_os("IOSWITCH_MIHOMO")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR")).join("binaries/mihomo-x86_64-pc-windows-msvc.exe")
        });
    let version = Command::new(&core).arg("-v").output().map_err(|_| {
        (
            Unexecuted,
            "无法运行 Mihomo，请检查内核文件或 IOSWITCH_MIHOMO",
        )
    })?;
    if !version.status.success()
        || !String::from_utf8_lossy(&version.stdout)
            .split_whitespace()
            .any(|v| v == CORE_VERSION)
    {
        return Err((Unexecuted, "日志验证需要 Mihomo v1.19.33"));
    }

    let nonce = getrandom::u64().map_err(|_| (Unexecuted, "无法生成临时目录名"))?;
    let temp = env::temp_dir().join(format!("ioswitch-doh-{nonce:016x}"));
    let mut settings = Settings::new(core, temp.join("run"), temp.join("core.log"));
    settings.known_proxies = network::known_proxy_ports(&ports);
    settings.timeout = Duration::from_secs(15);
    settings.log_level = "debug".into();
    settings
        .nameservers
        .retain(|url| resolver(url).is_some_and(|ip| args.resolvers.contains(&ip)));
    if settings.nameservers.len() != args.resolvers.len() {
        return Err((Unexecuted, "内核配置缺少指定的 DoH 解析器"));
    }

    // 只删除本次成功创建的目录。先停止内核，再清除可能含节点凭据的配置和日志。
    fs::create_dir(&temp).map_err(|_| (Unexecuted, "无法创建临时目录"))?;
    let manager = Manager::new(settings);
    let result = run_session(&manager, &profile, pwsh, args, evidence);
    let stopped = manager.stop();
    drop(manager);
    fs::remove_dir_all(&temp).map_err(|_| (Failed, "临时目录清理失败"))?;
    stopped.map_err(|_| (Failed, "临时内核停止失败"))?;
    result
}

fn execute(args: &Args) -> Verdict {
    let mut evidence = Evidence::default();
    let (verdict, reason) = match run(args, &mut evidence) {
        Ok(()) => (Passed, "DNS 和 TCP 日志确认同一解析器经 profile-proxy 访问"),
        Err(problem) => problem,
    };
    if let Some(path) = &args.out {
        let report = json!({
            "tool": "doh-check", "status": verdict, "reason": reason,
            "revision": verdict::revision(),
            "timestamp_ms": SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis(),
            "domain": args.domain, "type": args.qtype, "resolvers": args.resolvers,
            "allow_host_cache": args.allow_host_cache, "evidence": evidence,
        });
        if let Err(error) = write_report(path, &report) {
            eprintln!("失败  无法写入报告，请使用可写的新文件路径（{error}）");
            return Failed;
        }
    }
    let confirmed: Vec<_> = evidence
        .route
        .dns
        .intersection(&evidence.route.profile_proxy)
        .collect();
    println!(
        "{}  DoH {} {}  {reason}",
        verdict.label(),
        args.domain,
        args.qtype
    );
    println!(
        "解析器 {confirmed:?}，答案 {} 条，TCP 采样 {} 次",
        evidence.answer_count, evidence.tcp_samples
    );
    if evidence.cache_changed == Some(true) && args.allow_host_cache {
        println!("本次已允许 Windows DNS 缓存变化，仅供排查");
    }
    verdict
}

fn write_report(path: &Path, report: &Value) -> std::io::Result<()> {
    if let Some(dir) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(dir)?;
    }
    serde_json::to_writer_pretty(fs::File::create_new(path)?, report)?;
    Ok(())
}

fn main() -> ExitCode {
    let mut input = env::args().skip(1).collect::<Vec<_>>();
    if input.first().is_some_and(|flag| flag == "--env") {
        let (Ok(file), Ok(node)) = (
            env::var("IOSWITCH_E2E_CONFIG"),
            env::var("IOSWITCH_E2E_NODE"),
        ) else {
            eprintln!("未执行  请指定 IOSWITCH_E2E_CONFIG 和 IOSWITCH_E2E_NODE");
            return Unexecuted.into();
        };
        input.splice(..1, [file, node]);
        if !input.iter().any(|s| s == "--out")
            && let Some(data) = env::var_os("LOCALAPPDATA")
        {
            let ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis();
            let path = PathBuf::from(data)
                .join("com.ioswitch.desktop/logs")
                .join(format!("ioswitch-doh-{ms}-{}.json", std::process::id()));
            println!("报告 {}", path.display());
            input.extend(["--out".into(), path.to_string_lossy().into_owned()]);
        }
    }
    match parse_args(input.into_iter()) {
        Ok(Some(args)) => execute(&args).into(),
        Ok(None) => {
            println!("{HELP}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("未执行  {error}\n{HELP}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inputs() -> Args {
        parse_args(
            ["test.yaml", "test-node", "example.test"]
                .map(String::from)
                .into_iter(),
        )
        .unwrap()
        .unwrap()
    }

    #[test]
    fn fresh_profile_loads_provider_next_to_yaml() {
        let dir = env::temp_dir().join(format!("doh-test-{:016x}", getrandom::u64().unwrap()));
        fs::create_dir(&dir).unwrap();
        let mut args = inputs();
        args.config = dir.join("source.yaml");
        fs::write(
            &args.config,
            "proxy-providers:\n  sample: {type: file, path: ./nodes.yaml}",
        )
        .unwrap();
        fs::write(
            dir.join("nodes.yaml"),
            "proxies:\n  - {name: test-node, type: socks5, server: 192.0.2.1, port: 1080}",
        )
        .unwrap();
        let result = load_profile(&args);
        fs::remove_dir_all(dir).unwrap();
        let (profile, _) = result.unwrap();
        assert_eq!(profile.exit_ip, None);
        assert_eq!(profile.chain[0].node["name"], "test-node");
    }

    #[test]
    fn matches_query_and_resolver_on_the_profile_route() {
        let args = inputs();
        let dns = r#"time="test" level=debug msg="[DNS] resolve example.test A from https://1.1.1.1:443/dns-query""#;
        let tcp = r#"time="test" level=info msg="[TCP] mihomo --> 1.1.1.1:443 using profile-proxy[relay]""#;
        let good = format!("{dns}\n{tcp}");
        assert!(analyze_log(&good, &args).check().is_ok());
        for line in [
            dns.to_owned(),
            tcp.to_owned(),
            good.replace(" A ", " AAAA "),
            good.replace("example.test", "other.test"),
        ] {
            assert_eq!(analyze_log(&line, &args).check().unwrap_err().0, Unexecuted);
        }
        for invalid in ["DIRECT", "profile-proxy[DIRECT]", "profile-proxy[REJECT]"] {
            let log = good.replace("profile-proxy[relay]", invalid);
            assert_eq!(analyze_log(&log, &args).check().unwrap_err().0, Failed);
        }
        let mismatched = good.replacen("1.1.1.1", "8.8.8.8", 1);
        assert_eq!(
            analyze_log(&mismatched, &args).check().unwrap_err().0,
            Failed
        );
    }

    #[test]
    fn only_counts_answers_of_the_requested_type() {
        let body = json!({"Answer": [
            {"type": 1, "data": "192.0.2.1"}, {"type": 28, "data": "2001:db8::1"},
            {"type": 5, "data": "alias.test."}, {"type": 1, "data": "invalid"}
        ]});
        assert_eq!(answer_count(&body, "A"), 1);
        assert_eq!(answer_count(&body, "AAAA"), 1);
        assert_eq!(answer_count(&Value::Null, "A"), 0);
    }

    #[test]
    fn cache_detects_new_records_and_ttl_refresh() {
        let domain = "example.test";
        let entry = |ttl| DnsCacheEntry {
            name: domain.into(),
            ttl,
            data: vec!["192.0.2.1".into()],
        };
        assert!(!cache_changed(&[entry(30)], &[entry(29)], domain));
        assert!(cache_changed(&[entry(30)], &[entry(60)], domain));
        assert!(cache_changed(&[], &[entry(30)], domain));
        assert!(!cache_changed(&[], &[entry(30)], "other.test"));
    }
}
