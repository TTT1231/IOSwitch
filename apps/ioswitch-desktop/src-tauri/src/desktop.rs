//! 账号的桌面应用：打开、停止，和它点开的网页。GPT 是 ChatGPT，Claude 是 Claude，Gemini 是 Antigravity。
//! 启动和关闭在 `network/desktop.rs`。

use std::{
    path::Path,
    sync::{Arc, Mutex, Weak},
    thread,
    time::{Duration, Instant},
};

use ioswitch_terminal::{
    account::{self, Tool},
    cowork,
    remote::Way,
};
use tauri::State;

use crate::{
    accounts::{Failed, Platform},
    app::{Core, blocking, lock},
    browser::files,
    claude, codex, gemini,
    network::{DesktopLaunch, Linker},
};

/// 窗口自己的数据，和这个账号的浏览器数据并排。名字和它们平时用的一样
const CHATGPT: &str = "Codex";
const ANTIGRAVITY: &str = "Antigravity";

/// 在它里面敲同一个平台的命令，用的也是这个账号，不看默认的是谁
fn pinned(tool: Tool, id: &str, dir: &Path) -> Vec<(String, String)> {
    let account = account::Account {
        id: id.into(),
        name: String::new(),
        dir: dir.into(),
    };
    let vars = tool.vars(&account).into_iter();
    vars.filter_map(|(name, value)| Some((name.into(), value?.into_string().ok()?)))
        .collect()
}

impl Core {
    /// 打开当前档案里一个账号的桌面应用。已经打开时回到原来的窗口
    pub fn open_desktop(self: &Arc<Self>, id: &str) -> Result<(), String> {
        self.open_desktop_at(id, None)
    }

    /// `url` 是网页里点「打开应用」时交给它的链接
    fn open_desktop_at(self: &Arc<Self>, id: &str, url: Option<String>) -> Result<(), String> {
        let account = {
            let inner = lock(&self.inner);
            let current = inner.saved.current.as_deref().unwrap_or_default();
            let mut accounts = inner.saved.find(current)?.accounts.iter();
            accounts
                .find(|account| account.id == id)
                .cloned()
                .ok_or("这个账号已经不存在")?
        };
        let options = self.manager.settings().desktop_of(account.kind);
        let program = options.find(account.kind).ok_or(match account.kind {
            Platform::Gpt => "没有找到 ChatGPT，请先从微软商店安装",
            Platform::Claude => "没有找到 Claude，请先安装",
            Platform::Gemini => "没有找到 Antigravity，请先安装",
        })?;
        if !files::valid_id(&account.id) {
            return Err("账号记录不对，请删除后重新添加".into());
        }
        self.check_same(&account)?;
        // 打开过程中不能换存放位置
        let _data = self.use_web_data();
        let root = self.ready_browsers_dir()?;
        let own = root.join(&account.id);
        let text = |path: &Path| path.to_string_lossy().into_owned();
        let (data, vars) = {
            let _codex = self.use_codex();
            match account.kind {
                Platform::Gpt => {
                    let (home, data) = (codex::home(&root, &account.id), own.join(CHATGPT));
                    let mut vars = pinned(Tool::Codex, &account.id, &home);
                    vars.push(("CODEX_ELECTRON_USER_DATA_PATH".into(), text(&data)));
                    codex::prepare_desktop(&home).map(|()| (data, vars))
                }
                Platform::Claude => {
                    let home = claude::home(&root, &account.id);
                    let mut vars = pinned(Tool::Claude, &account.id, &home);
                    vars.push(("LOCALAPPDATA".into(), text(&claude::local(&own))));
                    let data = claude::window(&own);
                    if let Some(place) = options.cowork(&program) {
                        // 放不了时只是 Cowork 的虚拟机启动不了，别的照常用
                        let _ = cowork::prepare(&place, &data);
                    }
                    claude::prepare(&home).map(|()| (data, vars))
                }
                Platform::Gemini => gemini::prepare(&own).map(|()| {
                    gemini::link_folders(&own);
                    let mut vars = gemini::desktop_vars(&own);
                    vars.extend(pinned(Tool::Agy, &account.id, &own.join(gemini::FOLDER)));
                    (own.join(ANTIGRAVITY), vars)
                }),
            }
            .map_err(|_| "账号的数据目录不能用，请重试")?
        };
        self.manager
            .open_desktop(&DesktopLaunch {
                label: format!("{} · {}", account.kind.name(), account.name),
                platform: account.kind,
                app: account.kind.app(),
                program,
                data,
                vars,
                url,
                link: self.own_browser(&account.id),
                at_home: (account.kind == Platform::Claude).then(|| self.tell_at_home(&account.id)),
                unguarded: (account.kind == Platform::Claude)
                    .then(|| self.tell_unguarded(&account.id)),
                remote: self.tell_remote(account.kind),
                account: account.id,
            })
            .map_err(|error| error.to_string())
    }

    /// 账号的网页版里点了「打开 Antigravity」或「打开 Claude」，例如刚登录完。不接住的话，会用用户
    /// 平时那份数据另开一个。是同一个平台的账号就交给它自己的窗口，别的账号没有，当成从外面打开的
    pub(crate) fn take_app_links(self: &Arc<Self>) {
        let core = Arc::downgrade(self);
        self.manager
            .set_app_linker(Arc::new(move |id: &str, kind: Platform, url: &str| {
                if let Some(core) = core.upgrade() {
                    core.take_app_link(id, kind, url);
                }
            }));
    }

    pub(crate) fn take_app_link(self: &Arc<Self>, id: &str, kind: Platform, url: &str) {
        const TWICE: Duration = Duration::from_secs(1);
        let now = Instant::now();
        // Claude 有两种安装包，两处都在看着，可能都收到
        let last = lock(&self.app_link).replace((url.into(), now));
        let again = last.is_some_and(|(last, at)| last == url && now.duration_since(at) < TWICE);
        if again && kind == Platform::Claude {
            return;
        }
        let own = {
            let inner = lock(&self.inner);
            let mut accounts = inner.saved.profiles.iter().flat_map(|item| &item.accounts);
            accounts.any(|account| account.id == id && account.kind == kind)
        };
        if !own {
            return self.tell_outside(kind);
        }
        let (core, id, url) = (self.clone(), id.to_owned(), url.to_owned());
        // 可能要先打开它，不能挡着后面的
        thread::spawn(move || {
            if let Err(message) = core.open_desktop_at(&id, Some(url)) {
                core.report_failure(Failed::Desktop, id, message);
            }
        });
    }

    /// 它会重试几次，只说一遍
    fn tell_at_home(self: &Arc<Self>, id: &str) -> Arc<dyn Fn() + Send + Sync> {
        const REPEAT: Duration = Duration::from_secs(5);
        let core: Weak<Self> = Arc::downgrade(self);
        let id = id.to_owned();
        let last: Mutex<Option<Instant>> = Mutex::new(None);
        Arc::new(move || {
            let now = Instant::now();
            let before = lock(&last).replace(now);
            if before.is_some_and(|at| now.duration_since(at) < REPEAT) {
                return;
            }
            if let Some(core) = core.upgrade() {
                core.report_failure(Failed::Home, id.clone(), "换一个文件夹".into());
                core.show();
            }
        })
    }

    fn tell_unguarded(self: &Arc<Self>, id: &str) -> Arc<dyn Fn() + Send + Sync> {
        let core: Weak<Self> = Arc::downgrade(self);
        let id = id.to_owned();
        Arc::new(move || {
            if let Some(core) = core.upgrade() {
                let why = "「直连Claude防护」没有开着".into();
                core.report_failure(Failed::Unguarded, id.clone(), why);
                core.raise_app_closed();
            }
        })
    }

    /// 应用会接着重试，只说一遍
    fn tell_remote(self: &Arc<Self>, kind: Platform) -> Arc<dyn Fn(Way) + Send + Sync> {
        const REPEAT: Duration = Duration::from_secs(30);
        let core: Weak<Self> = Arc::downgrade(self);
        let last: Mutex<Option<(Way, Instant)>> = Mutex::new(None);
        Arc::new(move |way| {
            let now = Instant::now();
            let before = lock(&last).replace((way, now));
            if before.is_some_and(|(old, at)| old == way && now.duration_since(at) < REPEAT) {
                return;
            }
            if let Some(core) = core.upgrade() {
                core.raise_remote(kind, way);
            }
        })
    }

    pub fn close_desktop(&self, id: &str) {
        self.manager.close_desktop(id);
    }

    /// 它点开的网页，包括登录页、`localhost` 和本机上的网页文件，直接用这个账号自己的浏览器打开，不用选
    fn own_browser(self: &Arc<Self>, id: &str) -> Linker {
        let core: Weak<Self> = Arc::downgrade(self);
        let id = id.to_owned();
        Arc::new(move |url: &str| {
            let Some(core) = core.upgrade() else {
                return;
            };
            let (id, url) = (id.clone(), url.to_owned());
            // 打开浏览器要核对几秒，不能挡着后面的
            thread::spawn(move || {
                if let Err(message) = core.open_account(&id, Some(&url)) {
                    core.report_failure(Failed::Link, id, message);
                }
            });
        })
    }
}

#[tauri::command]
pub async fn open_desktop(core: State<'_, Arc<Core>>, id: String) -> Result<(), String> {
    blocking(core, move |core| core.open_desktop(&id)).await
}

/// 最多等它退出 5 秒
#[tauri::command]
pub async fn close_desktop(core: State<'_, Arc<Core>>, id: String) -> Result<(), String> {
    blocking(core, move |core| {
        core.close_desktop(&id);
        Ok(())
    })
    .await
}
