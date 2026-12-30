//! 每个 Claude 账号有自己的一份 Claude Code 数据，放在账号目录的 `.claude` 里，和平时用户目录下的一样。
//! 终端里的 `claude`、VS Code 的插件和 Claude 桌面应用都用它。用户目录下的 `.claude` 和
//! `.claude.json` 不读也不改。

use std::{
    fs, io,
    path::{Path, PathBuf},
    ptr, slice,
    time::Duration,
};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use ioswitch_terminal::{
    account::Tool,
    cowork,
    env::{CLAUDE_HOME, proxy_url},
    links,
    process::{self, Entry, Process, same_file},
    vscode,
};
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest as _, Sha256};
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::Cryptography::{CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptUnprotectData},
};

use crate::{
    accounts::Platform,
    app::{Core, lock, now_ms},
    sqlite,
};

pub(crate) const FOLDER: &str = ".claude";
/// 登录文件，只看在不在。里面也存着 MCP 的登录，退出以后可能还在
pub(crate) const LOGIN: &str = ".credentials.json";

/// Claude Code 登录的是谁
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Who {
    #[serde(rename = "accountUuid")]
    pub id: String,
    #[serde(rename = "emailAddress")]
    pub email: String,
}

/// 终端里的 `claude` 登录的是谁。`account` 是账号自己的目录
pub(crate) fn cli_login(account: &Path) -> Option<Who> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct State {
        oauth_account: Option<Who>,
    }
    let home = account.join(FOLDER);
    if !home.join(LOGIN).is_file() {
        return None;
    }
    let text = fs::read(home.join(".claude.json")).ok()?;
    serde_json::from_slice::<State>(&text).ok()?.oauth_account
}

/// Claude 桌面应用的窗口数据。Claude 的后台服务全电脑只有一个，Cowork 的虚拟机按这个文件夹的名字分，
/// 不看完整路径。名字一样，几个账号和从外面打开的会用同一个虚拟机，所以带上编号
pub(crate) fn window(account: &Path) -> PathBuf {
    let id = account.file_name().unwrap_or_default().to_string_lossy();
    account.join(format!("{}{id}", cowork::NAME))
}

/// Claude 桌面应用登录的是谁。只有编号，它没有把邮箱明文写在本机
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct App {
    pub id: String,
    /// 正在用的组织，额度按组织分
    pub org: Option<String>,
}

/// 和终端里的各登各的。退出登录后编号还留着，要连「上次是不是登录着」一起看。没记过时按编号在不在算，
/// 它自己也是这样。都没写进官方文档，是从 Claude 桌面端程序里看出来的
pub(crate) fn app_login(account: &Path) -> Option<App> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Config {
        last_known_account_uuid: Option<String>,
        last_active_org_uuid: Option<String>,
        window_size_was_signed_in: Option<bool>,
    }
    let text = fs::read(window(account).join("config.json")).ok()?;
    let config: Config = serde_json::from_slice(&text).ok()?;
    let id = config.last_known_account_uuid.filter(|id| !id.is_empty())?;
    (config.window_size_was_signed_in != Some(false)).then_some(App {
        id,
        org: config.last_active_org_uuid,
    })
}

/// Claude 桌面应用开着时，每隔几分钟查一次额度，把百分比记在这里。没有恢复时间
pub(crate) fn usage_file(account: &Path) -> PathBuf {
    window(account).join("plan-usage-history.json")
}

/// 最近一次记下的额度
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Usage {
    /// 什么时候的，毫秒
    pub at: u64,
    pub five_hour: Option<f64>,
    pub week: Option<f64>,
}

pub(crate) fn app_usage(account: &Path, app: &App) -> Option<Usage> {
    #[derive(Deserialize)]
    struct Book {
        samples: Vec<Sample>,
    }
    #[derive(Deserialize)]
    struct Sample {
        t: f64,
        org: Option<String>,
        u: Used,
    }
    #[derive(Deserialize)]
    struct Used {
        fh: Option<f64>,
        sd: Option<f64>,
    }
    let text = fs::read(usage_file(account)).ok()?;
    let book: Book = serde_json::from_slice(&text).ok()?;
    let own = |sample: &Sample| app.org.is_none() || sample.org == app.org;
    let last = book.samples.into_iter().rfind(own)?;
    Some(Usage {
        at: last.t as u64,
        five_hour: last.u.fh,
        week: last.u.sd,
    })
}

/// 从本机只读解出的 Claude 凭据，只在用户手动点刷新时于内存里经档案代理发请求。
/// 不落盘、不写日志、不主动刷 refresh token（免得和桌面端/CLI 争抢一次性 refresh token 导致掉登）
#[derive(Clone, Default)]
pub(crate) struct Credentials {
    /// 按优先级排好的 OAuth Access Token（`sk-ant-oat01-...`）
    pub oauth_tokens: Vec<String>,
    /// 桌面端 `Cookies` 里的 `sessionKey`（`sk-ant-sid01-...`）
    pub session_key: Option<String>,
    /// 同一个 `Cookies` 库里的 `cf_clearance`
    pub cf_clearance: Option<String>,
    /// 正在用的组织编号（来自 `config.json` 或 `lastActiveOrg` Cookie）
    pub org_id: Option<String>,
    /// `Cookies` 文件存在但被桌面端独占锁住，暂时读不到
    pub cookies_locked: bool,
    /// 本地读到的 OAuth Token 全部已过记录的过期时间
    pub oauth_expired: bool,
}

/// 本地 OAuth Token 候选排序权重：优先未过期、带 `user:profile`、桌面端 V2/V1、匹配当前账号与组织、过期时间晚
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct TokenRank {
    unexpired: bool,
    has_profile: bool,
    tier: u8,
    acct_matches: bool,
    org_matches: bool,
    expires_at: u64,
}

type TokenCandidate = (TokenRank, String);

/// 只读提取当前账号对应的本地凭据。桌面端与 CLI 登录了不同账号时，只用桌面端的，不混用 CLI 凭据
pub(crate) fn credentials(account: &Path, app: Option<&App>, cli: Option<&Who>) -> Credentials {
    let mut out = Credentials {
        org_id: app.and_then(|app| app.org.clone()),
        ..Credentials::default()
    };
    let now = now_ms();
    let mut candidates: Vec<TokenCandidate> = vec![];
    if let Some(app) = app {
        let dir = window(account);
        let master = os_crypt_key(&dir);
        collect_desktop_oauth(&dir, app, master.as_ref(), now, &mut candidates);
        read_desktop_cookies(&dir, master.as_ref(), &mut out);
    }
    let cli_matches = cli.is_some_and(|cli| app.is_none_or(|app| app.id == cli.id));
    if cli_matches {
        collect_cli_oauth(account, now, &mut candidates);
    }
    candidates.sort_by_key(|candidate| std::cmp::Reverse(candidate.0));
    let any_valid = candidates.iter().any(|(rank, _)| rank.unexpired);
    if !candidates.is_empty() && !any_valid {
        out.oauth_expired = true;
    }
    for (rank, token) in candidates {
        // 有未过期的就只试未过期的；全过期时留最新的一条，防止本机时钟略快误杀
        if any_valid && !rank.unexpired {
            continue;
        }
        if !out.oauth_tokens.contains(&token) {
            out.oauth_tokens.push(token);
        }
        if !any_valid {
            break;
        }
    }
    out
}

fn unprotect_dpapi(blob: &[u8]) -> Option<Vec<u8>> {
    let len = u32::try_from(blob.len()).ok()?;
    if len == 0 {
        return None;
    }
    let input = CRYPT_INTEGER_BLOB {
        cbData: len,
        pbData: blob.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: ptr::null_mut(),
    };
    // SAFETY: `input` 指向有效缓冲区，`output` 由 Windows 分配并在拷贝后立即 LocalFree
    let ok = unsafe {
        CryptUnprotectData(
            &input,
            ptr::null_mut(),
            ptr::null(),
            ptr::null_mut(),
            ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if ok == 0 || output.pbData.is_null() {
        return None;
    }
    // SAFETY: CryptUnprotectData 成功返回时 `output.pbData` 长度为 `output.cbData`
    let plain = unsafe {
        let bytes = slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(output.pbData.cast());
        bytes
    };
    Some(plain)
}

/// 读取 Electron/Chromium `Local State` 里由 DPAPI 保护的 32 字节 AES-256 主密钥
fn os_crypt_key(window_dir: &Path) -> Option<[u8; 32]> {
    let text = fs::read(window_dir.join("Local State")).ok()?;
    let state: Value = serde_json::from_slice(&text).ok()?;
    let encoded = state["os_crypt"]["encrypted_key"].as_str()?.trim();
    let decoded = BASE64.decode(encoded).ok()?;
    let protected = decoded.strip_prefix(b"DPAPI")?;
    unprotect_dpapi(protected)?.try_into().ok()
}

/// 解密 Electron `safeStorage` / Chromium `os_crypt` 密文：
/// - `v10`/`v11`: 3 字节前缀 + 12 字节 nonce + AES-256-GCM 密文与 16 字节 tag
/// - `v20`: App-Bound Encryption，无提权服务解不开，直接跳过
/// - 其余: 旧版直接 DPAPI 保护的数据块
fn decrypt_os_crypt(blob: &[u8], key: Option<&[u8; 32]>) -> Option<Vec<u8>> {
    if blob.starts_with(b"v20") {
        return None;
    }
    if blob.starts_with(b"v10") || blob.starts_with(b"v11") {
        let key = key?;
        if blob.len() < 3 + 12 + 16 {
            return None;
        }
        let nonce = Nonce::try_assume_unique_for_key(&blob[3..15]).ok()?;
        let unbound = UnboundKey::new(&AES_256_GCM, key).ok()?;
        let opening = LessSafeKey::new(unbound);
        let mut buf = blob[15..].to_vec();
        let plain = opening.open_in_place(nonce, Aad::empty(), &mut buf).ok()?;
        return Some(plain.to_vec());
    }
    unprotect_dpapi(blob)
}

/// 解析桌面端 `oauth:tokenCache` 键：`[acct:<accountUuid>|]<clientId>:<orgId>:<apiHost>:<scope>`
fn parse_oauth_key(key: &str) -> (Option<&str>, Option<&str>, Option<&str>, &str) {
    let (acct, rest) = match key.strip_prefix("acct:") {
        Some(after) => match after.split_once('|') {
            Some((acct, rest)) => (Some(acct), rest),
            None => (None, key),
        },
        None => (None, key),
    };
    let Some((_, after_client)) = rest.split_once(':') else {
        return (acct, None, None, "");
    };
    let Some((org, after_org)) = after_client.split_once(':') else {
        return (acct, None, None, "");
    };
    let org = (!org.is_empty()).then_some(org);
    // `apiHost` 形如 `https://api.anthropic.com`，里面带一个 `:`，要在 `://` 之后再拆 scope
    let scheme_end = after_org.find("://").map_or(0, |pos| pos + "://".len());
    match after_org[scheme_end..].find(':') {
        Some(rel) => {
            let split = scheme_end + rel;
            (
                acct,
                org,
                Some(&after_org[..split]),
                &after_org[split + 1..],
            )
        }
        None => (acct, org, Some(after_org), ""),
    }
}

fn normalize_ms(raw: u64) -> u64 {
    if raw > 0 && raw < 10_000_000_000 {
        raw.saturating_mul(1000)
    } else {
        raw
    }
}

fn collect_desktop_oauth(
    window_dir: &Path,
    app: &App,
    master: Option<&[u8; 32]>,
    now: u64,
    out: &mut Vec<TokenCandidate>,
) {
    let Ok(raw) = fs::read(window_dir.join("config.json")) else {
        return;
    };
    let Ok(config) = serde_json::from_slice::<Value>(&raw) else {
        return;
    };
    for (tier, key_name) in [(3u8, "oauth:tokenCacheV2"), (2u8, "oauth:tokenCache")] {
        let Some(encoded) = config[key_name].as_str() else {
            continue;
        };
        let Ok(bytes) = BASE64.decode(encoded.trim()) else {
            continue;
        };
        let Some(plain) = decrypt_os_crypt(&bytes, master) else {
            continue;
        };
        let Ok(map) = serde_json::from_slice::<Map<String, Value>>(&plain) else {
            continue;
        };
        for (cache_key, entry) in map {
            let Some(token) = entry["token"]
                .as_str()
                .or_else(|| entry["accessToken"].as_str())
                .filter(|token| !token.is_empty())
            else {
                continue;
            };
            let (acct, org, host, scope) = parse_oauth_key(&cache_key);
            if let Some(acct) = acct
                && !acct.eq_ignore_ascii_case(&app.id)
            {
                continue;
            }
            if let Some(host) = host {
                let lower = host.to_ascii_lowercase();
                if lower.contains("staging")
                    || lower.contains("localhost")
                    || lower.contains("127.0.0.1")
                {
                    continue;
                }
                if !lower.contains("api.anthropic.com") {
                    continue;
                }
            }
            if let (Some(active_org), Some(org)) = (app.org.as_deref(), org)
                && !org.eq_ignore_ascii_case(active_org)
            {
                continue;
            }
            let expires_at = normalize_ms(entry["expiresAt"].as_u64().unwrap_or(0));
            let unexpired = expires_at == 0 || expires_at > now.saturating_add(30_000);
            let has_profile = scope.split_whitespace().any(|s| s == "user:profile");
            let acct_matches = acct.is_some_and(|a| a.eq_ignore_ascii_case(&app.id));
            let org_matches = app
                .org
                .as_deref()
                .zip(org)
                .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b));
            out.push((
                TokenRank {
                    unexpired,
                    has_profile,
                    tier,
                    acct_matches,
                    org_matches,
                    expires_at,
                },
                token.to_owned(),
            ));
        }
    }
}

fn collect_cli_oauth(account: &Path, now: u64, out: &mut Vec<TokenCandidate>) {
    let Ok(raw) = fs::read(account.join(FOLDER).join(LOGIN)) else {
        return;
    };
    let Ok(data) = serde_json::from_slice::<Value>(&raw) else {
        return;
    };
    let oauth = &data["claudeAiOauth"];
    let Some(token) = oauth["accessToken"]
        .as_str()
        .filter(|token| !token.is_empty())
    else {
        return;
    };
    let expires_at = normalize_ms(oauth["expiresAt"].as_u64().unwrap_or(0));
    let unexpired = expires_at == 0 || expires_at > now.saturating_add(30_000);
    let has_profile = oauth["scopes"]
        .as_array()
        .is_none_or(|scopes| scopes.iter().any(|s| s.as_str() == Some("user:profile")));
    out.push((
        TokenRank {
            unexpired,
            has_profile,
            tier: 1,
            acct_matches: true,
            org_matches: true,
            expires_at,
        },
        token.to_owned(),
    ));
}

fn read_desktop_cookies(window_dir: &Path, master: Option<&[u8; 32]>, out: &mut Credentials) {
    let candidates = [
        window_dir.join("Network").join("Cookies"),
        window_dir.join("Cookies"),
    ];
    let Some(path) = candidates.into_iter().find(|path| path.is_file()) else {
        return;
    };
    let Ok(reader) = sqlite::Reader::open(&path) else {
        out.cookies_locked = true;
        return;
    };
    const SQL: &str = "SELECT host_key, name, value, encrypted_value FROM cookies \
        WHERE host_key IN ('claude.ai', '.claude.ai') \
        AND name IN ('sessionKey', 'cf_clearance', 'lastActiveOrg') \
        ORDER BY last_update_utc DESC";
    let result = reader.cookie_rows(SQL, |host, name, plain, encrypted| {
        let decoded = if !plain.is_empty() {
            Some(plain.to_owned())
        } else if !encrypted.is_empty() {
            decrypt_os_crypt(encrypted, master).and_then(|bytes| decode_cookie_bytes(host, &bytes))
        } else {
            None
        };
        let Some(value) = decoded.filter(|v| !v.is_empty()) else {
            return;
        };
        match name {
            "sessionKey" if out.session_key.is_none() => out.session_key = Some(value),
            "cf_clearance" if out.cf_clearance.is_none() => out.cf_clearance = Some(value),
            "lastActiveOrg" if out.org_id.is_none() => out.org_id = Some(value),
            _ => {}
        }
    });
    if result.is_err() && out.session_key.is_none() {
        out.cookies_locked = true;
    }
}

/// Chromium Cookies 数据库版本 >= 24 会在密文明文前拼 32 字节 `SHA256(host_key)`，解出后按精确哈希剥掉
fn decode_cookie_bytes(host: &str, plain: &[u8]) -> Option<String> {
    let hash = Sha256::digest(host.as_bytes());
    let body = if plain.len() >= 32 && plain[..32] == hash[..] {
        &plain[32..]
    } else {
        plain
    };
    let text = String::from_utf8(body.to_vec()).ok()?;
    let trimmed = text.trim_matches('\0').trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

pub(crate) fn home(root: &Path, id: &str) -> PathBuf {
    root.join(id).join(FOLDER)
}

/// 项目在用户目录下，用户目录又是一个 Git 仓库时，Claude Code 会一路往上找，把原来 `.claude` 里的
/// CLAUDE.md 和规则也读进来。写在账号自己的设置里，终端、插件和桌面应用都有效
pub(crate) fn prepare(home: &Path) -> io::Result<()> {
    fs::create_dir_all(home)?;
    let Some(user) = std::env::var_os("USERPROFILE") else {
        return Ok(());
    };
    let own = user.to_string_lossy().replace('\\', "/");
    let file = home.join("settings.json");
    let text = match fs::read_to_string(&file) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error),
    };
    // 写坏了的不动，它自己会报错
    let next = vscode::include(&text, "claudeMdExcludes", &format!("{own}/.claude/**"));
    // 桌面应用里的换掉了，见 `local`。Code 页里运行的命令还用原来的，不然找不到装在里面的程序和缓存
    let next = match std::env::var("LOCALAPPDATA") {
        Ok(local) => next.and_then(|text| vscode::set_variable(&text, "LOCALAPPDATA", &local)),
        Err(_) => next,
    };
    match next {
        Some(next) if next != text => {
            let temp = file.with_extension("json.ioswitch");
            fs::write(&temp, next)?;
            fs::rename(temp, file)
        }
        _ => Ok(()),
    }
}

/// 桌面应用从 `%LOCALAPPDATA%\Claude-3p` 读本机配置，全电脑共用，只能换掉这个变量才能每个账号一份。
/// `account` 是账号自己的目录
pub(crate) fn local(account: &Path) -> PathBuf {
    account.join("Local")
}

/// 把桌面应用和 Cowork 的虚拟机都固定到档案的代理。虚拟机由 Claude 的后台服务代为联网，
/// 不认 `--proxy-server` 和环境变量，不设就跟着 Windows 的系统代理走。
/// 官方文档：<https://claude.com/docs/third-party/claude-desktop/network-proxy.md>
pub(crate) fn pin_proxy(local: &Path, port: u16) -> io::Result<()> {
    const OURS: &str = "00000000-0000-4000-8000-000000000001";
    let dir = local.join(r"Claude-3p\configLibrary");
    fs::create_dir_all(&dir)?;
    let read = |file: &Path| -> Map<String, Value> {
        let text = fs::read_to_string(file).unwrap_or_default();
        serde_json::from_str(&text).unwrap_or_default()
    };
    let write = |file: &Path, value: Value| {
        let next = file.with_extension("json.ioswitch");
        fs::write(&next, value.to_string())?;
        fs::rename(next, file)
    };
    // 用户在它的设置窗口里存过的，只改代理这一项
    let index = dir.join("_meta.json");
    let used = read(&index)
        .get("appliedId")
        .and_then(Value::as_str)
        .filter(|id| id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-'))
        .map(|id| dir.join(id).with_extension("json"))
        .filter(|file| file.is_file());
    let file = match used {
        Some(file) => file,
        None => {
            let entry = json!({ "id": OURS, "name": "IOSwitch" });
            write(&index, json!({ "appliedId": OURS, "entries": [entry] }))?;
            dir.join(OURS).with_extension("json")
        }
    };
    let mut all = read(&file);
    all.remove("egressProxyPacUrl");
    all.insert("egressProxyUrl".into(), proxy_url(port).into());
    // 更新由 Windows 的系统服务下载，不带断网标记，也不走上面的代理，会用真实 IP 连 Claude 的下载服务器
    all.insert("disableAutoUpdates".into(), true.into());
    // 它可以把 Claude Code 放进 WSL 里跑，那里用的是真实 IP。SSH 的开关个人账号用不了，另外拦
    all.insert("disableWslSessions".into(), true.into());
    write(&file, all.into())
}

/// 记着完整路径的文件：装了哪些插件、在哪，和设置里写的程序。换数据的位置后要跟着改，不然插件用不了
pub(crate) fn records(account: &Path) -> Vec<PathBuf> {
    let home = account.join(FOLDER);
    let mut files = vec![home.join("settings.json"), home.join(".claude.json")];
    let plugins = fs::read_dir(home.join("plugins")).into_iter().flatten();
    files.extend(plugins.flatten().map(|entry| entry.path()));
    files.retain(|file| file.is_file() && file.extension().is_some_and(|ext| ext == "json"));
    files
}

/// 是后台服务，或者它开的控制台。会话由它们启动
fn is_service(args: &[String]) -> bool {
    args.first().is_some_and(|arg| arg == "daemon") || args.iter().any(|arg| arg == "--bg-pty-host")
}

/// 关掉这些账号的后台会话。它们由一个脱离了终端的服务带着，终端全关了还在，一直用着旧线路，
/// 数据也删不掉。运行的是用户自己装的程序，看不出是谁的，要看它启动时用的数据目录
pub(crate) fn stop_services(homes: &[PathBuf]) {
    let mine = |entry: &Entry| {
        let own = || {
            let args = links::arguments(&Process::open_query(entry.pid).ok()?)?;
            let home = links::variable(entry.pid, CLAUDE_HOME)?;
            let known = homes.iter().any(|own| same_file(own, Path::new(&home)));
            Some(is_service(&args) && known)
        };
        entry.name.eq_ignore_ascii_case("claude.exe") && own().unwrap_or(false)
    };
    // 关掉一个时另一个可能刚启动，关一遍再看一遍
    for _ in 0..3 {
        let all = process::snapshot().unwrap_or_default();
        let mut found: Vec<u32> = all
            .iter()
            .filter(|entry| mine(entry))
            .map(|entry| entry.pid)
            .collect();
        if found.is_empty() {
            return;
        }
        // 会话和会话启动的命令都在它们下面
        let mut at = 0;
        while let Some(parent) = found.get(at).copied() {
            let children = all.iter().filter(|entry| entry.parent == parent);
            let fresh: Vec<_> = children
                .map(|entry| entry.pid)
                .filter(|pid| !found.contains(pid))
                .collect();
            found.extend(fresh);
            at += 1;
        }
        let found: Vec<_> = found
            .into_iter()
            .filter_map(|pid| Process::open(pid).ok())
            .collect();
        for process in &found {
            process.kill(0);
        }
        for process in &found {
            let _ = process.wait(Some(Duration::from_secs(2)));
        }
    }
}

impl Core {
    pub(crate) fn stop_claude_services(&self) {
        let homes: Vec<_> = {
            let inner = lock(&self.inner);
            let root = self.browsers_root(&inner.saved);
            let accounts = inner.saved.profiles.iter().flat_map(|item| &item.accounts);
            accounts
                .filter(|account| account.kind == Platform::Claude)
                .map(|account| home(&root, &account.id))
                .collect()
        };
        if !homes.is_empty() {
            stop_services(&homes);
        }
    }

    /// 终端打开时的 `CLAUDE_CONFIG_DIR`，给不经过 `cli/claude` 又没拦住的用。
    /// 没有默认账号时放在一个文件下面，谁也建不出来
    pub fn claude_home(&self, profile: &str) -> PathBuf {
        let _data = self.use_web_data();
        let _codex = self.use_codex();
        let (id, root) = {
            let inner = lock(&self.inner);
            let profile = inner.saved.find(profile).ok();
            let account = profile.and_then(|profile| profile.cli_account(Platform::Claude));
            let Some(account) = account else {
                return self.nowhere(Tool::Claude);
            };
            (account.id.clone(), self.browsers_root(&inner.saved))
        };
        let home = home(&root, &id);
        if self.ready_browsers_dir().is_ok() {
            let _ = prepare(&home);
        }
        home
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_login_and_the_usage_are_read() {
        let name = format!("ioswitch-who-{}", std::process::id());
        let account = std::env::temp_dir().join(name);
        fs::create_dir_all(account.join(FOLDER)).unwrap();
        fs::create_dir_all(window(&account)).unwrap();
        let config = window(&account).join("config.json");
        for (text, expected) in [
            (
                r#"{"lastKnownAccountUuid":"a","windowSizeWasSignedIn":true}"#,
                Some("a"),
            ),
            (r#"{"lastKnownAccountUuid":"a"}"#, Some("a")),
            (
                r#"{"lastKnownAccountUuid":"a","windowSizeWasSignedIn":false}"#,
                None,
            ),
            (
                r#"{"lastKnownAccountUuid":"","windowSizeWasSignedIn":true}"#,
                None,
            ),
            (r#"{"lastKnownAccountUuid":null}"#, None),
            (r#"{"windowSizeWasSignedIn":true}"#, None),
            ("{", None),
        ] {
            fs::write(&config, text).unwrap();
            let found = app_login(&account).map(|app| app.id);
            assert_eq!(found.as_deref(), expected, "{text}");
        }
        assert_eq!(cli_login(&account), None);
        let state =
            r#"{"oauthAccount":{"accountUuid":"b","emailAddress":"b@b.test","x":1},"projects":{}}"#;
        fs::write(account.join(r".claude\.claude.json"), state).unwrap();
        assert_eq!(cli_login(&account), None, "登录文件没了还算");
        fs::write(account.join(FOLDER).join(LOGIN), "不是 JSON").unwrap();
        let (id, email) = ("b".into(), "b@b.test".into());
        assert_eq!(cli_login(&account), Some(Who { id, email }));
        fs::write(account.join(r".claude\.claude.json"), "{}").unwrap();
        assert_eq!(cli_login(&account), None);
        // 额度只看正在用的组织的
        let app = |org: Option<&str>| App {
            id: "a".into(),
            org: org.map(Into::into),
        };
        assert_eq!(app_usage(&account, &app(None)), None);
        let book = r#"{"version":2,"samples":[
            {"t":1000,"org":"x","u":{"fh":12.5,"sd":3,"xu":1}},
            {"t":2000,"org":"y","u":{"sd":80}}]}"#;
        fs::write(usage_file(&account), book).unwrap();
        let found = |at, five_hour, week| {
            Some(Usage {
                at,
                five_hour,
                week,
            })
        };
        let x = found(1000, Some(12.5), Some(3.0));
        assert_eq!(app_usage(&account, &app(Some("x"))), x);
        assert_eq!(
            app_usage(&account, &app(None)),
            found(2000, None, Some(80.0))
        );
        assert_eq!(app_usage(&account, &app(Some("z"))), None);
        fs::remove_dir_all(account).unwrap();
    }

    #[test]
    fn the_app_is_pinned_to_the_profile() {
        let local = std::env::temp_dir().join(format!("ioswitch-pin-{}", std::process::id()));
        let dir = local.join(r"Claude-3p\configLibrary");
        let read = |file: &str| -> Value {
            serde_json::from_slice(&fs::read(dir.join(file)).unwrap()).unwrap()
        };
        let used = || {
            let id = read("_meta.json")["appliedId"].as_str().unwrap().to_owned();
            read(&format!("{id}.json"))
        };
        for port in [7890, 7891] {
            pin_proxy(&local, port).unwrap();
            let url = format!("http://127.0.0.1:{port}");
            let wanted = json!({
                "egressProxyUrl": url, "disableAutoUpdates": true, "disableWslSessions": true
            });
            assert_eq!(used(), wanted);
        }
        // 用户自己存过的配置留着
        let own = "11111111-2222-3333-4444-555555555555";
        let index = json!({ "appliedId": own, "entries": [{ "id": own, "name": "我的" }] });
        fs::write(dir.join("_meta.json"), index.to_string()).unwrap();
        let mine = json!({ "egressProxyPacUrl": "x", "disableAutoUpdates": false, "a": 1 });
        fs::write(dir.join(format!("{own}.json")), mine.to_string()).unwrap();
        pin_proxy(&local, 7892).unwrap();
        assert_eq!(read("_meta.json"), index);
        let url = "http://127.0.0.1:7892";
        let wanted = json!({
            "a": 1, "disableAutoUpdates": true, "disableWslSessions": true, "egressProxyUrl": url
        });
        assert_eq!(used(), wanted);
        fs::remove_dir_all(local).unwrap();
    }

    fn protect_dpapi(plain: &[u8]) -> Vec<u8> {
        use windows_sys::Win32::Security::Cryptography::CryptProtectData;
        let input = CRYPT_INTEGER_BLOB {
            cbData: plain.len() as u32,
            pbData: plain.as_ptr().cast_mut(),
        };
        let mut output = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: ptr::null_mut(),
        };
        // SAFETY: 测试数据有效，返回缓冲区拷贝后立即 LocalFree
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

    fn encrypt_v10(key: &[u8; 32], nonce: &[u8; 12], plain: &[u8]) -> Vec<u8> {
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

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02X}")).collect()
    }

    #[test]
    fn desktop_oauth_cache_and_cookies_are_decrypted_read_only() {
        let name = format!("ioswitch-claude-creds-{}", std::process::id());
        let account = std::env::temp_dir().join(name);
        let _ = fs::remove_dir_all(&account);
        let win = window(&account);
        fs::create_dir_all(win.join("Network")).unwrap();
        fs::create_dir_all(account.join(FOLDER)).unwrap();

        let key = [0x42u8; 32];
        let mut dpapi_key = b"DPAPI".to_vec();
        dpapi_key.extend_from_slice(&protect_dpapi(&key));
        let local_state = json!({ "os_crypt": { "encrypted_key": BASE64.encode(&dpapi_key) } });
        fs::write(win.join("Local State"), local_state.to_string()).unwrap();

        let future = now_ms() + 3_600_000;
        let past = now_ms().saturating_sub(3_600_000);
        let cache_v2 = json!({
            "acct:acct-a|cid:org-1:https://api.anthropic.com:user:inference": { "token": "tok-no-profile", "expiresAt": future + 5000 },
            "acct:acct-a|cid:org-1:https://api.anthropic.com:user:inference user:profile": { "token": "tok-best", "expiresAt": future },
            "acct:acct-b|cid:org-1:https://api.anthropic.com:user:profile": { "token": "tok-other-acct", "expiresAt": future + 9000 },
            "acct:acct-a|cid:org-2:https://api.anthropic.com:user:profile": { "token": "tok-other-org", "expiresAt": future + 9000 },
            "acct:acct-a|cid:org-1:https://api-staging.anthropic.com:user:profile": { "token": "tok-staging", "expiresAt": future + 9000 },
            "acct:acct-a|cid:org-1:https://api.anthropic.com:user:profile": { "token": "tok-expired", "expiresAt": past },
        });
        let cache_v1 = json!({
            "cid:org-1:https://api.anthropic.com:user:profile": { "token": "tok-v1", "expiresAt": future },
        });
        let enc_v2 = encrypt_v10(&key, &[1u8; 12], cache_v2.to_string().as_bytes());
        // V1 用直接 DPAPI 格式覆盖旧版分支
        let enc_v1 = protect_dpapi(cache_v1.to_string().as_bytes());
        let config = json!({
            "lastKnownAccountUuid": "acct-a",
            "lastActiveOrgUuid": "org-1",
            "windowSizeWasSignedIn": true,
            "oauth:tokenCacheV2": BASE64.encode(&enc_v2),
            "oauth:tokenCache": BASE64.encode(&enc_v1),
        });
        fs::write(win.join("config.json"), config.to_string()).unwrap();

        // Chromium v24+ Cookies 密文前拼 32 字节 SHA256(host_key)
        let mut sid_plain = Sha256::digest(b".claude.ai").to_vec();
        sid_plain.extend_from_slice(b"sk-ant-sid01-demo");
        let sid_enc = encrypt_v10(&key, &[2u8; 12], &sid_plain);
        let cf_enc = encrypt_v10(&key, &[3u8; 12], b"cf-demo");
        let cookies_db = win.join("Network").join("Cookies");
        sqlite::run(
            &cookies_db,
            &format!(
                "CREATE TABLE cookies (host_key TEXT, name TEXT, value TEXT, encrypted_value BLOB, last_update_utc INTEGER);
                 INSERT INTO cookies VALUES ('.claude.ai', 'sessionKey', '', X'{}', 200);
                 INSERT INTO cookies VALUES ('claude.ai', 'cf_clearance', '', X'{}', 150);",
                hex(&sid_enc),
                hex(&cf_enc)
            ),
        )
        .unwrap();

        // 同账号的 CLI 凭据也参与候选，排在桌面端 V2/V1 之后
        fs::write(
            account.join(FOLDER).join(".claude.json"),
            r#"{"oauthAccount":{"accountUuid":"acct-a","emailAddress":"a@b.test"}}"#,
        )
        .unwrap();
        fs::write(
            account.join(FOLDER).join(LOGIN),
            json!({ "claudeAiOauth": { "accessToken": "tok-cli", "expiresAt": future } })
                .to_string(),
        )
        .unwrap();

        let app = app_login(&account).unwrap();
        let cli = cli_login(&account).unwrap();
        let creds = credentials(&account, Some(&app), Some(&cli));
        assert_eq!(
            creds.oauth_tokens,
            ["tok-best", "tok-v1", "tok-cli", "tok-no-profile"]
        );
        assert_eq!(creds.session_key.as_deref(), Some("sk-ant-sid01-demo"));
        assert_eq!(creds.cf_clearance.as_deref(), Some("cf-demo"));
        assert_eq!(creds.org_id.as_deref(), Some("org-1"));
        assert!(!creds.oauth_expired && !creds.cookies_locked);

        // CLI 登录的是另一个账号时，不混入它的 token
        let other_cli = Who {
            id: "acct-other".into(),
            email: "o@b.test".into(),
        };
        let creds = credentials(&account, Some(&app), Some(&other_cli));
        assert!(!creds.oauth_tokens.iter().any(|t| t == "tok-cli"));

        fs::remove_dir_all(account).unwrap();
    }
}
