//! 终端里打开的网页。每次都让用户在主窗口里选用哪个账号打开，不替用户决定。

use std::{
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

use ioswitch_terminal::links;
use serde::Serialize;
use tauri::State;

use crate::{
    accounts::Platform,
    app::{Core, blocking, lock},
};

/// 网址的长度上限，登录网址通常不到 2000
const MAX_URL: usize = 16 * 1024;
/// 弹窗标题里放得下的长度，多出来的界面也会省略
const SHOWN_PATH: usize = 80;
/// 正在问的网页，这么久内再打开不重新问，只把弹窗带到前面
const REPEAT: Duration = Duration::from_secs(3);
/// 有的程序会连着打开两次，拦浏览器的两处也可能都收到。选好或关掉弹窗后，
/// 只忽略这么短时间内的，再长用户自己再点一次就没反应了
const TWICE: Duration = Duration::from_secs(1);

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

/// 弹窗标题里显示的网站和路径。网页文件只显示文件名，只是打开浏览器时都是空的
fn shown(url: &str) -> Option<(&str, String)> {
    if url.is_empty() {
        return Some(("", String::new()));
    }
    if let Some(host) = links::host(url) {
        return Some((host, shown_path(url)));
    }
    let file = links::is_file(url) || Path::new(url).is_absolute();
    let name = url.rsplit(['/', '\\']).next()?;
    (file && !name.is_empty()).then(|| (name, String::new()))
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
        const SITES: [(&str, Platform); 7] = [
            ("openai.com", Platform::Gpt),
            ("chatgpt.com", Platform::Gpt),
            ("claude.ai", Platform::Claude),
            ("claude.com", Platform::Claude),
            ("anthropic.com", Platform::Claude),
            ("google.com", Platform::Gemini),
            ("antigravity.google", Platform::Gemini),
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
        let (host, path) = shown(url)
            .filter(|_| url.len() <= MAX_URL && !url.chars().any(char::is_control))
            .ok_or("网址无效")?;
        let run = self.manager.run().ok_or("请先在 IOSwitch 里激活档案")?;
        {
            let mut inner = lock(&self.inner);
            let now = Instant::now();
            let asking = (inner.links.pending.as_ref()).is_some_and(|link| link.url == url);
            let limit = if asking { REPEAT } else { TWICE };
            let repeated = inner
                .links
                .last
                .as_ref()
                .is_some_and(|(last, at)| last == url && now.duration_since(*at) < limit);
            if repeated {
                drop(inner);
                if asking {
                    self.show();
                }
                return Ok(());
            }
            inner.links.last = Some((url.into(), now));
            inner.web_seq += 1;
            inner.links.pending = Some(Pending {
                seq: inner.web_seq,
                host: host.into(),
                path,
                kind: Platform::of(host),
                url: url.into(),
                profile: run.profile,
            });
        }
        self.show();
        Ok(())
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
        for file in [r"C:\做好的\report.html", "file:///C:/a/report.html"] {
            assert_eq!(shown(file), Some(("report.html", String::new())), "{file}");
        }
        assert_eq!(shown("report.html"), None);
        assert_eq!(shown(""), Some(("", String::new())));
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
            ("antigravity.google", Some(Platform::Gemini)),
            ("github.com", None),
            ("notclaude.ai", None),
            ("claude.ai.evil.test", None),
        ] {
            assert!(Platform::of(host) == kind, "{host}");
        }
    }
}
