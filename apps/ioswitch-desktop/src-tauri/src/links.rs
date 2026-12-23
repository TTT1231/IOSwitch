//! 终端里打开的网页。按网址认出平台，用对应账号的网页版打开；
//! 拿不准用哪个账号时让用户在主窗口里选。

use std::{
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use ioswitch_terminal::links;
use serde::Serialize;
use tauri::State;

use crate::{
    accounts::{Platform, WebFailure},
    app::{Core, blocking, lock},
};

/// 网址的长度上限，登录网址通常不到 2000
const MAX_URL: usize = 16 * 1024;
/// 有的程序没等到浏览器会马上再打开一次
const REPEAT: Duration = Duration::from_secs(3);

/// 等用户选账号的网页
#[derive(Clone, Serialize)]
pub struct Pending {
    /// 递增的编号，界面凭它判断提示过没有
    pub seq: u64,
    pub host: String,
    /// 认不出平台时为空，所有账号都可以选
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

    fn show(&self) {
        if let Some(show) = self.show.get() {
            show();
        }
    }

    /// 用当前档案的账号网页版打开终端里来的网页。只有一个合适的账号时直接打开，
    /// 否则让用户选。返回时网页可能还没打开，没打开的原因显示在主窗口里
    pub fn open_link(self: &Arc<Self>, url: &str) -> Result<(), String> {
        let host = links::host(url)
            .filter(|_| url.len() <= MAX_URL && !url.chars().any(char::is_control))
            .ok_or("网址无效")?;
        let run = self.manager.run().ok_or("请先在 IOSwitch 里激活档案")?;
        let kind = Platform::of(host);
        let only = {
            let mut inner = lock(&self.inner);
            let now = Instant::now();
            let repeated = inner
                .links
                .last
                .as_ref()
                .is_some_and(|(last, at)| last == url && now.duration_since(*at) < REPEAT);
            if repeated {
                return Ok(());
            }
            inner.links.last = Some((url.into(), now));
            let accounts = &inner.saved.find(&run.profile)?.accounts;
            let mut fit = accounts
                .iter()
                .filter(|account| kind.is_none_or(|kind| account.kind == kind));
            match (fit.next(), fit.next()) {
                (Some(account), None) => {
                    let id = account.id.clone();
                    inner.links.pending = None;
                    Some(id)
                }
                _ => {
                    inner.web_seq += 1;
                    inner.links.pending = Some(Pending {
                        seq: inner.web_seq,
                        host: host.into(),
                        kind,
                        url: url.into(),
                        profile: run.profile,
                    });
                    None
                }
            }
        };
        match only {
            Some(account) => self.open_in_background(account, url.into()),
            None => self.show(),
        }
        Ok(())
    }

    fn open_in_background(self: &Arc<Self>, account: String, url: String) {
        let core = self.clone();
        thread::spawn(move || {
            let Err(message) = core.open_account(&account, Some(&url)) else {
                return;
            };
            {
                let mut inner = lock(&core.inner);
                inner.web_seq += 1;
                let seq = inner.web_seq;
                inner.web_failures.push(WebFailure {
                    seq,
                    account,
                    message,
                    link: true,
                });
            }
            core.show();
        });
    }

    /// 用户选好了账号
    pub fn choose_link(self: &Arc<Self>, seq: u64, account: &str) -> Result<(), String> {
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
) -> Result<(), String> {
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
