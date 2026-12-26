//! 账号的 ChatGPT 桌面应用：打开、停止，和它点开的网页。启动和关闭在 `network/desktop.rs`。

use std::{
    ffi::OsString,
    sync::{Arc, Weak},
    thread,
};

use tauri::State;

use crate::{
    accounts::{Failed, Platform},
    app::{Core, blocking, lock},
    browser::files,
    codex,
    network::{DesktopLaunch, Linker},
};

/// 窗口自己的数据，和这个账号的浏览器数据并排
const FOLDER: &str = "chatgpt";

impl Core {
    /// 打开当前档案里一个 GPT 账号的 ChatGPT。已经打开时回到原来的窗口
    pub fn open_desktop(self: &Arc<Self>, id: &str) -> Result<(), String> {
        self.open_desktop_with(id, vec![])
    }

    /// `open` 是要转交给它的链接或文件夹
    pub(crate) fn open_desktop_with(
        self: &Arc<Self>,
        id: &str,
        open: Vec<OsString>,
    ) -> Result<(), String> {
        let account = {
            let inner = lock(&self.inner);
            let current = inner.saved.current.as_deref().unwrap_or_default();
            inner.saved.find(current)?.gpt(id)?.clone()
        };
        let options = &self.manager.settings().desktop;
        let program = options
            .find()
            .ok_or("没有找到 ChatGPT，请先从微软商店安装")?;
        if !files::valid_id(&account.id) {
            return Err("账号记录不对，请删除后重新添加".into());
        }
        // 打开过程中不能换存放位置
        let _data = self.use_web_data();
        let root = self.ready_browsers_dir()?;
        let home = codex::home(&root, &account.id);
        {
            let _codex = self.use_codex();
            codex::prepare(&home).map_err(|_| "账号的数据目录不能用，请重试")?;
        }
        self.manager
            .open_desktop(&DesktopLaunch {
                label: format!("{} · {}", Platform::Gpt.name(), account.name),
                program,
                home,
                data: root.join(&account.id).join(FOLDER),
                open,
                link: self.own_browser(&account.id),
                account: account.id,
            })
            .map_err(|error| error.to_string())
    }

    pub fn close_desktop(&self, id: &str) {
        self.manager.close_desktop(id);
    }

    /// 它点开的外部网页，包括登录页，直接用这个账号自己的浏览器打开，不用选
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
