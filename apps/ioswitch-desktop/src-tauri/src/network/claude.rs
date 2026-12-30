//! 查 Claude 账号和额度。优先只在用户手动点刷新时读取桌面端或 CLI 已有凭据，经档案代理直查官方接口；
//! 若本机已安装并登录同一个账号的 Claude Code，且 OAuth 访问令牌已过期时，再回退给官方 `claude` 进程查
//! （绝不由 IOSwitch 主动刷新 refresh token，避免和客户端争抢导致掉登）。
//!
//! 官方 CLI 回退走 Agent SDK 的 `get_usage` 控制协议，不发消息，不占额度，也不启动用户配的 MCP 程序。

use std::{
    ffi::OsString,
    io::{BufRead as _, BufReader, PipeReader, PipeWriter, Write as _},
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use ioswitch_terminal::{
    account::{Account, Tool},
    claude,
    env::CLAUDE_LOGINS,
    process::{Process, spawn_piped},
};
use serde_json::{Value, json};

use super::{Error, Shared, not_active, process::Job, profile_env};
use crate::{accounts::Platform, claude::Credentials};

const LIMIT: Duration = Duration::from_secs(30);
const BODY_LIMIT: u64 = 1024 * 1024;
const OAUTH_BETA: &str = "oauth-2025-04-20";
const OAUTH_UA: &str = "claude-code/2.1.0";
const WEB_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/136.0.0.0 Safari/537.36";
/// 不读任何设置：里面可能写着别的代理和登录，也会启动用户配的 MCP 程序。不留下对话
const ARGS: [&str; 8] = [
    "--print",
    "--input-format=stream-json",
    "--output-format=stream-json",
    "--verbose",
    "--setting-sources=",
    "--strict-mcp-config",
    "--no-session-persistence",
    "--tools=",
];

pub struct Answer {
    /// 登录的账号，没登录时没有邮箱
    pub account: Value,
    /// `get_usage` 的结果
    pub usage: Result<Value, String>,
}

/// 经档案代理直查官方接口得到的结果
pub struct DirectAnswer {
    pub email: Option<String>,
    pub plan: Option<String>,
    /// `five_hour` / `seven_day` 原始结构
    pub limits: Value,
}

/// 直查失败的细分类别，便于决定是否回退给官方 CLI 以及向用户给出明确原因
#[derive(Debug)]
pub enum DirectError {
    /// 断网保护、出口核对、节点地区或档案停止等前置条件没过
    Gate(Error),
    /// 本地没有可用凭据
    NoCredentials { cookies_locked: bool },
    /// 凭据已过期或返回 401
    Unauthorized {
        oauth_expired: bool,
        session_rejected: bool,
    },
    /// 403 被 Claude 或 Cloudflare 拒绝读取
    Forbidden,
    /// 429 请求过于频繁
    RateLimited,
    /// 接口返回 200 但没有任何额度窗口（例如没有可用额度的套餐）
    NoLimits {
        email: Option<String>,
        plan: Option<String>,
    },
    /// 其他网络或解析错误
    Failed(String),
}

fn failed(message: &str) -> Error {
    Error::Command(message.into())
}

/// `skip` 里是包装程序，不是真的
fn find(skip: &Path) -> Option<(PathBuf, Vec<OsString>)> {
    let var = |name: &str| std::env::var_os(name).unwrap_or_default();
    let program = claude::find(&var("PATH"), &var("USERPROFILE"), skip)?;
    if program.extension().is_some_and(|ext| ext == "exe") {
        return Some((program, vec![]));
    }
    let cmd = PathBuf::from(var("SystemRoot")).join(r"System32\cmd.exe");
    Some((cmd, ["/d".into(), "/c".into(), program.into()].into()))
}

/// 正在后台运行的 Claude Code。丢弃时连它启动的程序一起结束
struct Running {
    _job: Job,
    _process: Process,
    input: PipeWriter,
    output: PipeReader,
}

fn broken<E>(_: E) -> Error {
    failed("没能运行 Claude Code，请稍后再试")
}

fn text(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|text| !text.is_empty())
        .map(Into::into)
}

fn map_org_type(org_type: &str) -> Option<String> {
    match org_type.to_ascii_lowercase().as_str() {
        "claude_max" => Some("max".into()),
        "claude_pro" => Some("pro".into()),
        "claude_enterprise" => Some("enterprise".into()),
        "claude_team" => Some("team".into()),
        "claude_free" | "free" => Some("free".into()),
        _ => None,
    }
}

/// 按 `/api/oauth/profile` 的组织类型判套餐档位（Free 独立成档，不按 rate_limit_tier 猜）
fn parse_oauth_plan(body: &Value) -> Option<String> {
    if let Some(org_type) = body["organization"]["organization_type"].as_str()
        && let Some(plan) = map_org_type(org_type)
    {
        return Some(plan);
    }
    let account = &body["account"];
    if account["has_claude_max"].as_bool() == Some(true) {
        return Some("max".into());
    }
    if account["has_claude_pro"].as_bool() == Some(true) {
        return Some("pro".into());
    }
    if account["has_claude_max"].as_bool() == Some(false)
        && account["has_claude_pro"].as_bool() == Some(false)
    {
        return Some("free".into());
    }
    None
}

/// 从 `/api/account` 的 `memberships[].organization` 推断档位
fn parse_web_org_plan(org: &Value) -> Option<String> {
    if let Some(org_type) = org["organization_type"].as_str()
        && let Some(plan) = map_org_type(org_type)
    {
        return Some(plan);
    }
    let caps = org["capabilities"].as_array()?;
    let has = |name: &str| caps.iter().any(|cap| cap.as_str() == Some(name));
    if has("claude_max") {
        Some("max".into())
    } else if has("claude_pro") {
        Some("pro".into())
    } else if has("raven_enterprise") {
        Some("enterprise".into())
    } else if has("raven") {
        Some("team".into())
    } else if has("chat") && org["billing_type"].as_str() == Some("none") {
        Some("free".into())
    } else {
        None
    }
}

fn has_claude_windows(limits: &Value) -> bool {
    ["five_hour", "seven_day"]
        .iter()
        .any(|name| limits[*name]["utilization"].as_f64().is_some())
}

fn get_json(
    agent: &ureq::Agent,
    url: &str,
    headers: &[(&str, &str)],
) -> Result<(u16, Option<Value>), String> {
    let mut request = agent.get(url);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let mut response = request
        .call()
        .map_err(|_| "没有连上 Claude 服务，请稍后再试".to_string())?;
    let status = response.status().as_u16();
    let body = response
        .body_mut()
        .with_config()
        .limit(BODY_LIMIT)
        .read_to_vec()
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
    Ok((status, body))
}

impl Shared {
    fn claude_program(&self) -> Option<(PathBuf, Vec<OsString>)> {
        let skip = self.settings.cli.as_deref().map(claude::dir);
        let own = self.settings.claude_code.clone();
        let found = own.or_else(|| find(&skip.unwrap_or_default()));
        found.filter(|(program, _)| program.is_file())
    }

    /// 电脑上装了没有
    pub(super) fn has_claude_code(&self) -> bool {
        self.claude_program().is_some()
    }

    /// 经档案代理直接调用 Claude 官方接口查询邮箱、套餐和 5 小时 / 7 天额度与恢复时间。
    /// 优先走 OAuth 接口（`api.anthropic.com`），无可用 OAuth Token 或失败时再尝试 `sessionKey` Cookie
    /// 调 `claude.ai/api/organizations/{org}/usage`
    pub(super) fn ask_claude_direct(
        &self,
        creds: &Credentials,
        expected_id: Option<&str>,
    ) -> Result<DirectAnswer, DirectError> {
        if creds.oauth_tokens.is_empty() && creds.session_key.is_none() {
            return Err(DirectError::NoCredentials {
                cookies_locked: creds.cookies_locked,
            });
        }
        self.check_fence().map_err(DirectError::Gate)?;
        self.confirm_exit().map_err(DirectError::Gate)?;
        let running = || self.endpoint();
        self.check_node(Platform::Claude, &|| running().is_some())
            .map_err(DirectError::Gate)?;
        let at = running().ok_or_else(|| DirectError::Gate(not_active()))?;
        let agent = super::agent(&self.settings, at.proxy_port, true)
            .map_err(|_| DirectError::Failed("没能建立代理连接，请稍后再试".into()))?;
        let api_base = self
            .settings
            .claude_api_base
            .as_deref()
            .unwrap_or("https://api.anthropic.com")
            .trim_end_matches('/');
        let web_base = self
            .settings
            .claude_web_base
            .as_deref()
            .unwrap_or("https://claude.ai")
            .trim_end_matches('/');

        let mut email: Option<String> = None;
        let mut plan: Option<String> = None;
        let mut org_id = creds.org_id.clone();
        let mut oauth_401 = false;
        let mut session_401 = false;
        let mut saw_403 = false;
        let mut saw_429 = false;
        let mut saw_empty_limits = false;
        let mut last_error: Option<String> = None;

        // 1. OAuth Bearer Token -> /api/oauth/profile + /api/oauth/usage
        for token in &creds.oauth_tokens {
            if self.endpoint() != Some(at) {
                return Err(DirectError::Gate(not_active()));
            }
            let auth = format!("Bearer {token}");
            let headers = [
                ("Authorization", auth.as_str()),
                ("anthropic-beta", OAUTH_BETA),
                ("Accept", "application/json"),
                ("Content-Type", "application/json"),
                ("User-Agent", OAUTH_UA),
            ];
            let mut wrong_account = false;
            match get_json(&agent, &format!("{api_base}/api/oauth/profile"), &headers) {
                Ok((200, Some(body))) => {
                    if let (Some(expected), Some(actual)) =
                        (expected_id, body["account"]["uuid"].as_str())
                        && !actual.eq_ignore_ascii_case(expected)
                    {
                        wrong_account = true;
                    } else {
                        email = text(&body["account"]["email"]).or(email);
                        plan = parse_oauth_plan(&body).or(plan);
                        org_id = org_id.or_else(|| text(&body["organization"]["uuid"]));
                    }
                }
                Ok((401, _)) => {
                    oauth_401 = true;
                    continue;
                }
                Ok((403, _)) => {
                    saw_403 = true;
                    continue;
                }
                Ok((429, _)) => saw_429 = true,
                Ok(_) => {}
                Err(error) => last_error = Some(error),
            }
            if wrong_account {
                continue;
            }
            if self.endpoint() != Some(at) {
                return Err(DirectError::Gate(not_active()));
            }
            match get_json(&agent, &format!("{api_base}/api/oauth/usage"), &headers) {
                Ok((200, Some(body))) => {
                    if has_claude_windows(&body) {
                        return Ok(DirectAnswer {
                            email,
                            plan,
                            limits: body,
                        });
                    }
                    saw_empty_limits = true;
                    break;
                }
                Ok((401, _)) => oauth_401 = true,
                Ok((403, _)) => saw_403 = true,
                Ok((429, _)) => saw_429 = true,
                Ok(_) => {}
                Err(error) => last_error = Some(error),
            }
        }

        // 2. 桌面端 Cookies sessionKey -> /api/account + /api/organizations/{org}/usage
        if let Some(session_key) = &creds.session_key {
            if self.endpoint() != Some(at) {
                return Err(DirectError::Gate(not_active()));
            }
            let cookie = match &creds.cf_clearance {
                Some(cf) => format!("sessionKey={session_key}; cf_clearance={cf}"),
                None => format!("sessionKey={session_key}"),
            };
            let headers = [
                ("Cookie", cookie.as_str()),
                ("Accept", "application/json"),
                ("Origin", "https://claude.ai"),
                ("Referer", "https://claude.ai/settings/usage"),
                ("User-Agent", WEB_UA),
            ];
            let mut wrong_account = false;
            if org_id.is_none() || email.is_none() || plan.is_none() {
                match get_json(&agent, &format!("{web_base}/api/account"), &headers) {
                    Ok((200, Some(body))) => {
                        if let (Some(expected), Some(actual)) = (expected_id, body["uuid"].as_str())
                            && !actual.eq_ignore_ascii_case(expected)
                        {
                            wrong_account = true;
                        } else {
                            email = email.or_else(|| text(&body["email_address"]));
                            if let Some(memberships) = body["memberships"].as_array() {
                                let picked = org_id
                                    .as_deref()
                                    .and_then(|wanted| {
                                        memberships.iter().find(|m| {
                                            m["organization"]["uuid"]
                                                .as_str()
                                                .is_some_and(|u| u.eq_ignore_ascii_case(wanted))
                                        })
                                    })
                                    .or_else(|| memberships.first());
                                if let Some(org) = picked.map(|m| &m["organization"]) {
                                    org_id = org_id.or_else(|| text(&org["uuid"]));
                                    plan = plan.or_else(|| parse_web_org_plan(org));
                                }
                            }
                        }
                    }
                    Ok((401, _)) => session_401 = true,
                    Ok((403, _)) => saw_403 = true,
                    Ok((429, _)) => saw_429 = true,
                    Ok(_) => {}
                    Err(error) => last_error = Some(error),
                }
            }
            if !wrong_account
                && !session_401
                && let Some(org) = org_id.as_deref()
            {
                if self.endpoint() != Some(at) {
                    return Err(DirectError::Gate(not_active()));
                }
                match get_json(
                    &agent,
                    &format!("{web_base}/api/organizations/{org}/usage"),
                    &headers,
                ) {
                    Ok((200, Some(body))) => {
                        if has_claude_windows(&body) {
                            return Ok(DirectAnswer {
                                email,
                                plan,
                                limits: body,
                            });
                        }
                        saw_empty_limits = true;
                    }
                    Ok((401, _)) => session_401 = true,
                    Ok((403, _)) => saw_403 = true,
                    Ok((429, _)) => saw_429 = true,
                    Ok(_) => {}
                    Err(error) => last_error = Some(error),
                }
            }
        }

        if saw_empty_limits {
            return Err(DirectError::NoLimits { email, plan });
        }
        if saw_429 {
            return Err(DirectError::RateLimited);
        }
        if saw_403 {
            return Err(DirectError::Forbidden);
        }
        if oauth_401 || session_401 {
            return Err(DirectError::Unauthorized {
                oauth_expired: oauth_401 && creds.oauth_expired,
                session_rejected: session_401,
            });
        }
        Err(DirectError::Failed(
            last_error.unwrap_or_else(|| "没有查到额度，请稍后再试".into()),
        ))
    }

    /// 和终端里的 `claude` 一样带断网标记、走档案线路，打开前的检查也一样
    fn run_claude(&self, home: &Path, own: &[&str]) -> Result<Running, Error> {
        let (program, mut args) = self
            .claude_program()
            .ok_or_else(|| failed("没有找到 Claude Code，请先安装"))?;
        args.extend(own.iter().map(OsString::from));
        self.check_fence()?;
        self.confirm_exit()?;
        let running = || self.endpoint();
        self.check_node(Platform::Claude, &|| running().is_some())?;
        let at = running().ok_or_else(not_active)?;
        let account = Account {
            id: String::new(),
            name: String::new(),
            dir: home.into(),
        };
        let own = Tool::Claude.vars(&account);
        let mut vars = profile_env(at, &self.settings);
        vars.retain(|(key, _)| {
            let mut taken = CLAUDE_LOGINS.iter().chain(own.iter().map(|(name, _)| name));
            !taken.any(|name| key.eq_ignore_ascii_case(name))
        });
        let own = own.into_iter();
        vars.extend(own.filter_map(|(name, value)| Some((name.into(), value?))));
        vars.push(("DISABLE_AUTOUPDATER".into(), "1".into()));

        let job = Job::new().map_err(broken)?;
        let (child, input, output) = spawn_piped(&program, &args, &vars).map_err(broken)?;
        let process = job.start(|| Ok(child)).map_err(broken)?;
        Ok(Running {
            _job: job,
            _process: process,
            input,
            output,
        })
    }

    /// `home` 是账号的 Claude Code 数据目录
    pub(super) fn ask_claude(&self, home: &Path) -> Result<Answer, Error> {
        let running = self.run_claude(home, &ARGS)?;
        let Running {
            _job,
            mut input,
            output,
            ..
        } = running;
        let (send, lines) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(output).lines().map_while(Result::ok) {
                let Ok(reply) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                if send.send(reply).is_err() {
                    return;
                }
            }
        });
        let end = Instant::now() + LIMIT;
        let mut ask = |id: &str, request: Value| -> Result<Result<Value, String>, Error> {
            let line = json!({ "type": "control_request", "request_id": id, "request": request });
            writeln!(input, "{line}").map_err(broken)?;
            loop {
                let left = end.saturating_duration_since(Instant::now());
                let mut reply = lines
                    .recv_timeout(left)
                    .map_err(|_| failed("Claude Code 没有回应，请稍后再试"))?;
                let answer = &mut reply["response"];
                if reply_id(answer) != Some(id) {
                    continue;
                }
                return Ok(if answer["subtype"] == "success" {
                    Ok(answer["response"].take())
                } else {
                    Err(answer["error"].as_str().unwrap_or_default().into())
                });
            }
        };
        let mut hello = ask("1", json!({ "subtype": "initialize" }))?
            .map_err(|_| failed("Claude Code 版本太旧，请更新"))?;
        let usage = ask(
            "2",
            json!({ "subtype": "get_usage", "skip_behaviors": true }),
        )?;
        Ok(Answer {
            account: hello["account"].take(),
            usage,
        })
    }
}

fn reply_id(answer: &Value) -> Option<&str> {
    answer["request_id"].as_str()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oauth_and_web_plans_are_mapped_from_organization_type() {
        for (org_type, expected) in [
            ("claude_max", Some("max")),
            ("claude_pro", Some("pro")),
            ("claude_team", Some("team")),
            ("claude_enterprise", Some("enterprise")),
            ("claude_free", Some("free")),
        ] {
            let body = json!({ "organization": { "organization_type": org_type } });
            assert_eq!(parse_oauth_plan(&body).as_deref(), expected);
        }
        let free = json!({ "account": { "has_claude_max": false, "has_claude_pro": false } });
        assert_eq!(parse_oauth_plan(&free).as_deref(), Some("free"));
        let web_max = json!({ "capabilities": ["chat", "claude_max"] });
        assert_eq!(parse_web_org_plan(&web_max).as_deref(), Some("max"));
        let web_free = json!({ "capabilities": ["chat"], "billing_type": "none" });
        assert_eq!(parse_web_org_plan(&web_free).as_deref(), Some("free"));
    }
}
