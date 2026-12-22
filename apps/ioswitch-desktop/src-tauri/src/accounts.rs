//! 档案下的账号：保存、删除、选浏览器、打开网页版，以及换线路后重新打开。

use std::{fs, path::PathBuf, sync::Arc};

use serde::{Deserialize, Serialize};
use tauri::State;

use crate::{
    app::{Core, Saved, SavedProfile, blocking, lock},
    browser::{Browser, files},
    network::BrowserLaunch,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Platform {
    #[serde(rename = "GPT")]
    Gpt,
    Claude,
    Gemini,
}

impl Platform {
    fn name(self) -> &'static str {
        match self {
            Self::Gpt => "GPT",
            Self::Claude => "Claude",
            Self::Gemini => "Gemini",
        }
    }

    fn url(self) -> &'static str {
        match self {
            Self::Gpt => "https://chatgpt.com/",
            Self::Claude => "https://claude.ai/",
            Self::Gemini => "https://gemini.google.com/",
        }
    }
}

/// 只存这几项。网站的登录状态都在浏览器自己的目录里，IOSwitch 不读
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    /// 固定编号，也是数据目录的名字
    pub id: String,
    pub kind: Platform,
    pub name: String,
    pub browser: Browser,
}

/// 浏览器设置里的一个选项
#[derive(Clone, Serialize)]
pub struct BrowserEntry {
    pub id: Browser,
    pub name: &'static str,
    pub available: bool,
}

/// 换线路后自动重新打开时没通过的账号。没有点按钮的操作可以接住报错，放在快照里
#[derive(Clone, Serialize)]
pub struct WebFailure {
    /// 递增的编号，界面凭它判断提示过没有
    pub seq: u64,
    pub account: String,
    pub message: String,
}

/// 换线路时关掉的网页版，新线路通过后重新打开。只记在内存里
#[derive(Default)]
pub(crate) struct Reopen {
    profile: String,
    accounts: Vec<String>,
}

fn new_id() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| "没能生成账号编号，请重试".to_string())?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn find<'a>(profile: &'a SavedProfile, id: &str) -> Result<&'a Account, String> {
    profile
        .accounts
        .iter()
        .find(|account| account.id == id)
        .ok_or_else(|| "这个账号已经不存在".into())
}

const BUSY: &str = "账号的浏览器数据正在使用，关掉相关程序后重试";

impl Core {
    fn browsers_dir(&self) -> PathBuf {
        self.data_dir.join("browsers")
    }

    /// 上次没删完的账号数据
    pub(crate) fn sweep_accounts(&self) {
        files::sweep(&self.browsers_dir());
    }

    pub(crate) fn browser_entries() -> Vec<BrowserEntry> {
        Browser::ALL
            .map(|browser| BrowserEntry {
                id: browser,
                name: browser.name(),
                available: browser.find().is_some(),
            })
            .to_vec()
    }

    fn update<T>(&self, change: impl FnOnce(&mut Saved) -> Result<T, String>) -> Result<T, String> {
        lock(&self.inner).edit(&self.profiles_file, change)
    }

    /// 每一类分开显示，各自不重名就行。大小写不同也算重名
    pub fn add_account(
        &self,
        profile: &str,
        kind: Platform,
        name: &str,
        browser: Browser,
    ) -> Result<String, String> {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > 30 || name.chars().any(char::is_control) {
            return Err("账号名称需要 1 到 30 个字符".into());
        }
        let id = new_id()?;
        self.update(|saved| {
            let accounts = &mut saved.find_mut(profile)?.accounts;
            if accounts.iter().any(|account| {
                account.kind == kind && account.name.to_lowercase() == name.to_lowercase()
            }) {
                return Err(format!(
                    "已经有叫“{name}”的 {} 账号了，换个名字",
                    kind.name()
                ));
            }
            accounts.push(Account {
                id: id.clone(),
                kind,
                name: name.into(),
                browser,
            });
            Ok(id.clone())
        })
    }

    /// 先关掉它的浏览器，再删掉账号和两个浏览器的数据。数据还被占用时什么都不删
    pub fn remove_account(&self, profile: &str, id: &str) -> Result<(), String> {
        find(lock(&self.inner).saved.find(profile)?, id)?;
        self.manager.close_browser(id);
        let gone = files::retire(&self.browsers_dir(), id).map_err(|_| BUSY.to_string())?;
        let result = self.update(|saved| {
            saved
                .find_mut(profile)?
                .accounts
                .retain(|account| account.id != id);
            Ok(())
        });
        if let Some(gone) = gone {
            match result {
                // 没删完的下次打开软件时接着删
                Ok(()) => drop(fs::remove_dir_all(gone)),
                Err(_) => files::unretire(&gone),
            }
        }
        result
    }

    /// 准备删除一个档案下全部账号的数据，返回删除和放回要用的目录
    pub(crate) fn retire_accounts(&self, profile: &str) -> Result<Vec<PathBuf>, String> {
        let accounts = lock(&self.inner).saved.find(profile)?.accounts.clone();
        let mut gone = vec![];
        for account in accounts {
            match files::retire(&self.browsers_dir(), &account.id) {
                Ok(dir) => gone.extend(dir),
                Err(_) => {
                    gone.iter().for_each(|dir| files::unretire(dir));
                    return Err(BUSY.into());
                }
            }
        }
        Ok(gone)
    }

    /// 这个账号用过哪些浏览器。换到没用过的要重新登录
    pub fn used_browsers(&self, id: &str) -> Vec<Browser> {
        let dir = self.browsers_dir().join(id);
        Browser::ALL
            .into_iter()
            .filter(|browser| files::valid_id(id) && dir.join(browser.folder()).is_dir())
            .collect()
    }

    /// 换浏览器。原来的开着就先正常关闭，两边的数据都保留
    pub fn set_account_browser(
        &self,
        profile: &str,
        id: &str,
        browser: Browser,
    ) -> Result<(), String> {
        if find(lock(&self.inner).saved.find(profile)?, id)?.browser == browser {
            return Ok(());
        }
        self.manager.close_browser(id);
        self.update(|saved| {
            let accounts = &mut saved.find_mut(profile)?.accounts;
            let account = accounts
                .iter_mut()
                .find(|account| account.id == id)
                .ok_or("这个账号已经不存在")?;
            account.browser = browser;
            Ok(())
        })
    }

    /// 网页语言跟不跟随出口地区。下次打开网页版时生效
    pub fn set_follow_language(&self, profile: &str, on: bool) -> Result<(), String> {
        self.update(|saved| {
            saved.find_mut(profile)?.follow_language = on;
            Ok(())
        })
    }

    /// 关掉时只删 IOSwitch 自己给 Chrome 写的策略，用户取消管理员确认就保持开启
    pub fn set_webrtc_guard(&self, on: bool) -> Result<(), String> {
        use ioswitch_terminal::webrtc::Problem;
        if !on {
            let policy = &self.manager.settings().browser.policy;
            policy.disable().map_err(|problem| match problem {
                Problem::Cancelled => "没有管理员确认，WebRTC 防护保持开启".to_string(),
                Problem::Failed(_) => "没能删掉 Chrome 的 WebRTC 设置，请重试".into(),
            })?;
        }
        self.update(|saved| {
            saved.webrtc_off = !on;
            Ok(())
        })
    }

    /// 打开当前档案里一个账号的网页版。已经打开时唤起原窗口
    pub fn open_web(&self, id: &str) -> Result<(), String> {
        let (account, follow_language, webrtc) = {
            let inner = lock(&self.inner);
            let current = inner.saved.current.as_deref().unwrap_or_default();
            let profile = inner.saved.find(current)?;
            (
                find(profile, id)?.clone(),
                profile.follow_language,
                !inner.saved.webrtc_off,
            )
        };
        let browser = account.browser;
        let name = browser.name();
        let program = browser
            .find()
            .ok_or_else(|| format!("没有找到 {name}，请先安装"))?;
        if browser.directory_forced() {
            return Err(format!("{name} 的管理策略指定了数据目录，不能分开保存账号"));
        }
        if !files::valid_id(&account.id) {
            return Err("账号记录不对，请删除后重新添加".into());
        }
        self.manager
            .open_browser(&BrowserLaunch {
                label: format!("{} · {}", account.kind.name(), account.name),
                url: account.kind.url().into(),
                dir: self.browsers_dir().join(&account.id),
                account: account.id,
                browser,
                program,
                follow_language,
                webrtc,
            })
            .map_err(|error| error.to_string())
    }

    /// 停掉旧线路之前调用。`change` 为真是用户换节点或换代理，记下开着的网页版；
    /// 重试沿用上次没来得及打开的名单；换到别的档案就清空
    pub(crate) fn note_open_web(&self, profile: &str, change: bool, same: bool) {
        let state = self.manager.state();
        let mut inner = lock(&self.inner);
        inner.web_failures.clear();
        if !same || inner.reopen.profile != profile {
            inner.reopen = Reopen {
                profile: profile.into(),
                accounts: vec![],
            };
        }
        if change && same {
            for web in state.web.into_iter().filter(|web| web.open) {
                if !inner.reopen.accounts.contains(&web.account) {
                    inner.reopen.accounts.push(web.account);
                }
            }
        }
    }

    pub(crate) fn forget_open_web(&self) {
        lock(&self.inner).reopen = Reopen::default();
    }

    /// 新线路启动成功后，每个账号各走一遍核对。没通过的只提示这一个
    pub(crate) fn reopen_web(self: &Arc<Self>) {
        let accounts = std::mem::take(&mut lock(&self.inner).reopen.accounts);
        for account in accounts {
            let core = self.clone();
            std::thread::spawn(move || {
                let Err(message) = core.open_web(&account) else {
                    return;
                };
                let mut inner = lock(&core.inner);
                inner.web_seq += 1;
                let seq = inner.web_seq;
                inner.web_failures.push(WebFailure {
                    seq,
                    account,
                    message,
                });
            });
        }
    }
}

#[tauri::command]
pub async fn add_account(
    core: State<'_, Arc<Core>>,
    profile: String,
    kind: Platform,
    name: String,
    browser: Browser,
) -> Result<String, String> {
    blocking(core, move |core| {
        core.add_account(&profile, kind, &name, browser)
    })
    .await
}

#[tauri::command]
pub async fn remove_account(
    core: State<'_, Arc<Core>>,
    profile: String,
    id: String,
) -> Result<(), String> {
    blocking(core, move |core| core.remove_account(&profile, &id)).await
}

#[tauri::command]
pub async fn set_account_browser(
    core: State<'_, Arc<Core>>,
    profile: String,
    id: String,
    browser: Browser,
) -> Result<(), String> {
    blocking(core, move |core| {
        core.set_account_browser(&profile, &id, browser)
    })
    .await
}

#[tauri::command]
pub async fn open_web(core: State<'_, Arc<Core>>, id: String) -> Result<(), String> {
    blocking(core, move |core| core.open_web(&id)).await
}

#[tauri::command]
pub fn set_follow_language(
    core: State<'_, Arc<Core>>,
    profile: String,
    on: bool,
) -> Result<(), String> {
    core.set_follow_language(&profile, on)
}

/// 关闭时可能要等管理员确认，不能占着界面线程
#[tauri::command]
pub async fn set_webrtc_guard(core: State<'_, Arc<Core>>, on: bool) -> Result<(), String> {
    blocking(core, move |core| core.set_webrtc_guard(on)).await
}

#[tauri::command]
pub fn used_browsers(core: State<'_, Arc<Core>>, id: String) -> Vec<Browser> {
    core.used_browsers(&id)
}
