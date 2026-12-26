//! 终端里打开的网页。每次都让用户在主窗口里选用哪个账号打开，不替用户决定。
//! 本机网页不用选，直接用日常浏览器打开。

use std::{
    io,
    os::windows::process::CommandExt,
    process::{Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};

use ioswitch_terminal::links;
use serde::Serialize;
use tauri::State;
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

use crate::{
    accounts::Platform,
    app::{Core, blocking, lock},
};

/// 网址的长度上限，登录网址通常不到 2000
const MAX_URL: usize = 16 * 1024;
/// 弹窗标题里放得下的长度，多出来的界面也会省略
const SHOWN_PATH: usize = 80;
/// 有的程序没等到浏览器会马上再打开一次
const REPEAT: Duration = Duration::from_secs(3);

/// 等用户选账号的网页
#[derive(Clone, Serialize)]
pub struct Pending {
    /// 递增的编号，界面凭它判断提示过没有
    pub seq: u64,
    pub host: String,
    /// 域名后面的开头一段，只用来显示。登录网址后面带着一次性的参数，不整条交给界面
    pub path: String,
    /// 网址是哪个平台的，这个平台的账号排在前面。认不出时为空
    pub kind: Option<Platform>,
    #[serde(skip)]
    url: String,
    #[serde(skip)]
    profile: String,
}

#[derive(Default)]
pub(crate) struct Links {
    pub pending: Option<Pending>,
    last: Option<(String, Instant)>,
}

impl Links {
    /// 刚打开过同一个。不是的话记下来
    fn repeated(&mut self, url: &str) -> bool {
        let now = Instant::now();
        let last = self.last.as_ref();
        if last.is_some_and(|(last, at)| last == url && now.duration_since(*at) < REPEAT) {
            return true;
        }
        self.last = Some((url.into(), now));
        false
    }
}

/// 网址里域名后面的开头一段，只有一个 `/` 时不显示
fn shown_path(url: &str) -> String {
    let rest = url.split_once("://").map_or("", |(_, rest)| rest);
    let path = rest
        .find(['/', '?', '#', '\\'])
        .map_or("", |at| &rest[at..]);
    match path {
        "/" => String::new(),
        _ => path.chars().take(SHOWN_PATH).collect(),
    }
}

impl Platform {
    /// 登录这个平台要打开的网站
    fn of(host: &str) -> Option<Self> {
        const SITES: [(&str, Platform); 6] = [
            ("openai.com", Platform::Gpt),
            ("chatgpt.com", Platform::Gpt),
            ("claude.ai", Platform::Claude),
            ("claude.com", Platform::Claude),
            ("anthropic.com", Platform::Claude),
            ("google.com", Platform::Gemini),
        ];
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        SITES
            .iter()
            .find(|(site, _)| {
                host.strip_suffix(site)
                    .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
            })
            .map(|(_, kind)| *kind)
    }
}

impl Core {
    /// 有要在主窗口里处理的事时，怎么把它显示出来
    pub fn set_show(&self, show: impl Fn() + Send + Sync + 'static) {
        let _ = self.show.set(Box::new(show));
    }

    pub(crate) fn show(&self) {
        if let Some(show) = self.show.get() {
            show();
        }
    }

    /// 终端里来的网页，请用户在主窗口里选用哪个账号打开。返回时网页还没打开
    pub fn open_link(&self, url: &str) -> Result<(), String> {
        if url.len() > MAX_URL || url.chars().any(char::is_control) {
            return Err("网址无效".into());
        }
        if links::stays_here(url) {
            if lock(&self.inner).links.repeated(url) {
                return Ok(());
            }
            return self
                .open_everyday(url)
                .map_err(|_| "没能打开浏览器，请自己打开这个网页".into());
        }
        let host = links::host(url).ok_or("网址无效")?;
        let run = self.manager.run().ok_or("请先在 IOSwitch 里激活档案")?;
        {
            let mut inner = lock(&self.inner);
            if inner.links.repeated(url) {
                return Ok(());
            }
            inner.web_seq += 1;
            inner.links.pending = Some(Pending {
                seq: inner.web_seq,
                host: host.into(),
                path: shown_path(url),
                kind: Platform::of(host),
                url: url.into(),
                profile: run.profile,
            });
        }
        self.show();
        Ok(())
    }

    /// 从这里启动，不带断网标记，也不会跟着终端关掉。只启动系统设的浏览器，
    /// 不能直接打开 `page`：它可能是个程序，运行起来就绕过断网保护了
    fn open_everyday(&self, page: &str) -> io::Result<()> {
        let (program, mut args) = match &self.manager.settings().everyday {
            Some(own) => own.clone(),
            None => (
                links::default_program().ok_or(io::ErrorKind::NotFound)?,
                vec![],
            ),
        };
        args.push(page.into());
        // `ioswitch_terminal::process` 里的启动函数都会加断网标记，这里不能用
        Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map(drop)
    }

    /// 用户选好了账号
    pub fn choose_link(&self, seq: u64, account: &str) -> Result<bool, String> {
        let pending = {
            let mut inner = lock(&self.inner);
            let current = inner.saved.current.clone();
            inner
                .links
                .pending
                .take_if(|link| link.seq == seq)
                .filter(|link| Some(&link.profile) == current.as_ref())
                .ok_or("这个网页已经失效，请在终端里重新打开")?
        };
        self.open_account(account, Some(&pending.url))
    }

    pub fn dismiss_link(&self, seq: u64) {
        lock(&self.inner)
            .links
            .pending
            .take_if(|link| link.seq == seq);
    }
}

#[tauri::command]
pub async fn choose_link(
    core: State<'_, Arc<Core>>,
    seq: u64,
    account: String,
) -> Result<bool, String> {
    blocking(core, move |core| core.choose_link(seq, &account)).await
}

#[tauri::command]
pub fn dismiss_link(core: State<'_, Arc<Core>>, seq: u64) {
    core.dismiss_link(seq);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_start_of_the_path_is_shown() {
        for (url, path) in [
            ("https://claude.ai", ""),
            ("https://claude.ai/", ""),
            ("https://a.test:8443/x?a=1#b", "/x?a=1#b"),
            ("https://a.test?q=/x", "?q=/x"),
        ] {
            assert_eq!(shown_path(url), path, "{url}");
        }
        let long = format!("https://claude.ai/oauth?state={}", "密".repeat(500));
        assert_eq!(shown_path(&long).chars().count(), SHOWN_PATH);
    }

    #[test]
    fn platform_follows_the_login_site() {
        for (host, kind) in [
            ("auth.openai.com", Some(Platform::Gpt)),
            ("chatgpt.com", Some(Platform::Gpt)),
            ("claude.ai", Some(Platform::Claude)),
            ("CLAUDE.com.", Some(Platform::Claude)),
            ("console.anthropic.com", Some(Platform::Claude)),
            ("accounts.google.com", Some(Platform::Gemini)),
            ("github.com", None),
            ("notclaude.ai", None),
            ("claude.ai.evil.test", None),
        ] {
            assert!(Platform::of(host) == kind, "{host}");
        }
    }
}
