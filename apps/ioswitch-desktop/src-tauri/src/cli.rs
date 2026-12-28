//! 默认 CLI 账号：终端里敲 `claude`、`codex`、`agy` 时用谁。每次敲都来问，换了以后退出再敲就是新的。
//! 正在跑的不动，它自己又启动的同一个命令也还是原来的账号，编号由包装程序带过来。

use std::{collections::HashMap, ffi::OsString, path::PathBuf, sync::Arc, thread, time::Duration};

use ioswitch_terminal::{
    account::{self, Tool},
    commands::{self, Places},
    process::Process,
    vscode,
};
use serde::Serialize;
use tauri::State;

use crate::{
    accounts::{Account, Platform},
    app::{Core, SavedProfile, blocking, lock},
    claude, codex, gemini,
};

/// 多久看一次有没有装上或卸载
const LOOK: Duration = Duration::from_secs(2);
const GONE: &str = "这个账号已经不存在";

impl Platform {
    /// 终端里用这个平台账号的命令
    pub(crate) fn tool(self) -> Tool {
        match self {
            Self::Gpt => Tool::Codex,
            Self::Claude => Tool::Claude,
            Self::Gemini => Tool::Agy,
        }
    }

    fn of_tool(tool: Tool) -> Self {
        match tool {
            Tool::Claude => Self::Claude,
            Tool::Codex => Self::Gpt,
            Tool::Agy => Self::Gemini,
        }
    }
}

impl SavedProfile {
    /// 这个平台的默认 CLI 账号记在哪
    pub(crate) fn cli_slot(&mut self, kind: Platform) -> &mut Option<String> {
        match kind {
            Platform::Gpt => &mut self.cli,
            Platform::Claude => &mut self.claude_cli,
            Platform::Gemini => &mut self.gemini_cli,
        }
    }

    pub(crate) fn cli_id(&self, kind: Platform) -> Option<&str> {
        match kind {
            Platform::Gpt => self.cli.as_deref(),
            Platform::Claude => self.claude_cli.as_deref(),
            Platform::Gemini => self.gemini_cli.as_deref(),
        }
    }

    /// 这个平台的默认 CLI 账号
    pub(crate) fn cli_account(&self, kind: Platform) -> Option<&Account> {
        self.of_kind(self.cli_id(kind)?, kind).ok()
    }

    pub(crate) fn of_kind(&self, id: &str, kind: Platform) -> Result<&Account, String> {
        self.accounts
            .iter()
            .find(|account| account.id == id && account.kind == kind)
            .ok_or_else(|| GONE.into())
    }
}

/// 哪个终端在用哪个账号。只记在内存里
#[derive(Default)]
pub(crate) struct Uses {
    /// 每个终端里，这个命令上次用的账号
    last: HashMap<(String, Tool), String>,
    running: Vec<Running>,
}

struct Running {
    tool: Tool,
    account: String,
    /// 在终端里敲的才有。VS Code 和桌面应用里的、它自己又启动的没有
    terminal: Option<String>,
    /// 包装程序，和它启动的命令一起退出
    process: Process,
}

/// 还在用别的账号的
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Using {
    pub name: String,
    pub terminals: usize,
    pub vscode: bool,
}

/// 换好以后要告诉用户的。没装的不提
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Switched {
    pub using: Vec<Using>,
    /// 没在终端里登录过，第一次敲这个命令时要登录
    pub sign_in: Option<&'static str>,
}

fn var(name: &str) -> OsString {
    std::env::var_os(name).unwrap_or_default()
}

impl Core {
    /// 用户自己装的，桌面端看得到的
    fn found(&self, name: &str) -> bool {
        let path = commands::join(&var("PATH"), commands::saved_path());
        let (home, local) = (var("USERPROFILE"), var("LOCALAPPDATA"));
        let places = Places {
            path: &path,
            home: &home,
            local: &local,
        };
        let cli = self.manager.settings().cli.clone().unwrap_or_default();
        commands::find(name, &places, &cli.with_file_name(name)).is_some()
    }

    /// 电脑上装没装这个命令。终端的配置才加进 PATH 的，看有没有放上包装程序
    fn installed(&self, name: &str) -> bool {
        let later = self.manager.settings().later.as_deref();
        let put = later.map(|later| later.join(name).join(name).with_extension("exe"));
        put.is_some_and(|exe| exe.is_file()) || self.found(name)
    }

    /// 后来才装的放上包装程序，卸载了的拿走。见 `ioswitch_terminal::commands`
    pub fn look_commands(&self) {
        let settings = self.manager.settings();
        if let (Some(later), Some(cli)) = (&settings.later, &settings.cli) {
            let _ = commands::sync(later, cli.parent().unwrap_or(cli), |name| self.found(name));
        }
    }

    pub fn watch_commands(self: &Arc<Self>) {
        self.look_commands();
        let core = Arc::downgrade(self);
        thread::spawn(move || {
            loop {
                thread::sleep(LOOK);
                let Some(core) = core.upgrade() else {
                    return;
                };
                // 没有档案在运行就没有终端
                if core.manager.run().is_some() {
                    core.look_commands();
                }
            }
        });
    }

    /// 这个账号给 `tool` 用的数据，没有就建好
    fn tool_account(&self, tool: Tool, own: &Account) -> Result<account::Account, String> {
        const BROKEN: &str = "账号的数据目录不能用，请重试";
        let _data = self.use_web_data();
        let _codex = self.use_codex();
        let root = self.ready_browsers_dir()?;
        // 拿到锁之前可能刚删掉，不能又建出来
        {
            let inner = lock(&self.inner);
            let mut all = inner.saved.profiles.iter().flat_map(|item| &item.accounts);
            if !all.any(|account| account.id == own.id) {
                return Err(GONE.into());
            }
        }
        let dir = match tool {
            Tool::Claude => {
                let home = claude::home(&root, &own.id);
                claude::prepare(&home).map_err(|_| BROKEN)?;
                home
            }
            Tool::Codex => {
                let home = codex::home(&root, &own.id);
                codex::prepare(&home).map_err(|_| BROKEN)?;
                home
            }
            Tool::Agy => {
                let home = root.join(&own.id);
                gemini::prepare(&home).map_err(|_| BROKEN)?;
                home.join(gemini::FOLDER)
            }
        };
        Ok(account::Account {
            id: own.id.clone(),
            name: own.name.clone(),
            dir,
        })
    }

    /// 敲了 `tool`，用哪个账号。`pinned` 是启动它的程序正在用的。返回真是换了账号，要说一声
    pub(crate) fn use_tool(
        &self,
        profile: &str,
        tool: Tool,
        pinned: Option<&str>,
        terminal: Option<&str>,
        caller: &Process,
    ) -> Result<(account::Account, bool), String> {
        let kind = Platform::of_tool(tool);
        let own = {
            let inner = lock(&self.inner);
            let profile = inner.saved.find(profile)?;
            match pinned {
                Some("") => {
                    return Err(format!(
                        "VS Code 打开时还没有默认的 {} 账号，全部关掉后重新打开",
                        kind.name()
                    ));
                }
                Some(id) => profile.of_kind(id, kind).cloned().map_err(|_| {
                    format!("{} 正在用的账号已经删除，请全部退出后重新打开", tool.name())
                })?,
                None => profile.cli_account(kind).cloned().ok_or_else(|| {
                    format!(
                        "没有默认的 {} 账号，在 IOSwitch 里添加一个，或把已有的设为默认 CLI 账号",
                        kind.name()
                    )
                })?,
            }
        };
        let account = self.tool_account(tool, &own)?;
        let terminal = terminal.filter(|_| pinned.is_none()).map(String::from);
        let mut uses = lock(&self.uses);
        let last = terminal
            .clone()
            .and_then(|terminal| uses.last.insert((terminal, tool), own.id.clone()));
        uses.running.retain(|running| running.process.alive());
        if let Ok(process) = caller.try_clone() {
            uses.running.push(Running {
                tool,
                account: own.id.clone(),
                terminal,
                process,
            });
        }
        Ok((account, last.is_some_and(|last| last != own.id)))
    }

    /// 这个账号的命令还在跑。它们不一定一直占着文件，光看文件会把数据删掉又被建回来
    pub(crate) fn running_tools(&self, id: &str) -> bool {
        let mut uses = lock(&self.uses);
        uses.running.retain(|running| running.process.alive());
        uses.running.iter().any(|running| running.account == id)
    }

    /// 打开 VS Code 时用的几个账号。没有默认账号的，位置放在一个文件下面，谁也建不出来，
    /// 插件不会退回用户原来的数据
    pub(crate) fn tool_accounts(
        &self,
        profile: &str,
    ) -> Result<Vec<(Tool, account::Account)>, String> {
        let find = |tool| {
            let inner = lock(&self.inner);
            let profile = inner.saved.find(profile)?;
            let own = profile.cli_account(Platform::of_tool(tool)).cloned();
            Ok::<_, String>(own)
        };
        Tool::ALL
            .into_iter()
            .map(|tool| {
                let account = match find(tool)? {
                    Some(own) => self.tool_account(tool, &own)?,
                    None => account::Account {
                        dir: self.nowhere(tool),
                        ..account::Account::default()
                    },
                };
                Ok((tool, account))
            })
            .collect()
    }

    pub(crate) fn nowhere(&self, tool: Tool) -> PathBuf {
        self.profiles_file
            .join(format!("no-default-{}-account", tool.name()))
    }

    /// 在终端里登录过没有。只看登录文件在不在，不读内容
    fn signed_in(&self, tool: Tool, id: &str) -> bool {
        let own = self.browsers_root(&lock(&self.inner).saved).join(id);
        match tool {
            Tool::Claude => own.join(claude::FOLDER).join(".credentials.json").is_file(),
            Tool::Codex => own.join(codex::FOLDER).join("auth.json").is_file(),
            Tool::Agy => gemini::agy_signed_in(&own),
        }
    }

    /// 换档案里这个账号所属平台的默认 CLI 账号。正在跑的不断，之后敲的用新的
    pub fn set_cli_account(&self, profile: &str, id: &str) -> Result<Switched, String> {
        let tool = lock(&self.inner).edit(&self.profiles_file, |saved| {
            let saved = saved.find_mut(profile)?;
            let mut accounts = saved.accounts.iter();
            let kind = accounts.find(|account| account.id == id).ok_or(GONE)?.kind;
            *saved.cli_slot(kind) = Some(id.into());
            Ok(kind.tool())
        })?;
        let installed = self.installed(tool.name());
        Ok(Switched {
            using: self.still_using(tool, id, installed),
            sign_in: (installed && !self.signed_in(tool, id)).then_some(tool.name()),
        })
    }

    /// 还在用别的账号的终端和 VS Code
    fn still_using(&self, tool: Tool, now: &str, installed: bool) -> Vec<Using> {
        let mut using: Vec<Using> = vec![];
        let mut add = |name: String, terminals: usize, vscode: bool| match using
            .iter_mut()
            .find(|item| item.name == name)
        {
            Some(item) => {
                item.terminals += terminals;
                item.vscode |= vscode;
            }
            None => using.push(Using {
                name,
                terminals,
                vscode,
            }),
        };
        let mut running: Vec<(String, String)> = {
            let mut uses = lock(&self.uses);
            uses.running.retain(|running| running.process.alive());
            let others = uses
                .running
                .iter()
                .filter(|running| running.tool == tool && running.account != now);
            others
                .filter_map(|running| Some((running.account.clone(), running.terminal.clone()?)))
                .collect()
        };
        running.sort();
        running.dedup();
        {
            let inner = lock(&self.inner);
            let accounts = || inner.saved.profiles.iter().flat_map(|item| &item.accounts);
            for (id, _) in running {
                if let Some(account) = accounts().find(|account| account.id == id) {
                    add(account.name.clone(), 1, false);
                }
            }
        }
        let home = var("USERPROFILE");
        if let Some(opened) = vscode::opened(&vscode::data(&home))
            && let Some(account) = opened.account(tool)
            && !account.id.is_empty()
            && account.id != now
            && (installed || vscode::plugged(tool, &home))
            // 从 `ioswitch -c` 打开的里面用不了 Claude Code
            && !(opened.plain && tool == Tool::Claude)
        {
            add(account.name.clone(), 0, true);
        }
        using
    }
}

#[tauri::command]
pub async fn set_cli_account(
    core: State<'_, Arc<Core>>,
    profile: String,
    id: String,
) -> Result<Switched, String> {
    blocking(core, move |core| core.set_cli_account(&profile, &id)).await
}
