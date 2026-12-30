//! 终端里的 `claude`、`codex` 和 `agy` 用哪个账号。每次敲的时候，包装程序都问一次桌面端默认账号是谁，
//! 所以换了默认账号，退出再敲就是新的。
//!
//! 启动时把账号记在环境变量里：它自己又启动的同一个命令照着用，不会中途换人。VS Code 也这样，
//! 里面的插件和终端始终是打开它时的账号。

use std::{ffi::OsString, path::PathBuf};

use serde::{Deserialize, Serialize};

use crate::{agy, claude, codex, env};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tool {
    Claude,
    Codex,
    Agy,
}

/// 哪个终端，在里面再开的 Shell 也算它。VS Code 和桌面应用里没有
pub const TERMINAL: &str = "IOSWITCH_TERMINAL";
/// 包装程序启动过哪几个命令，用逗号隔开。里面没有的是绕过包装程序启动的，见 `direct`
pub const STARTED: &str = "IOSWITCH_STARTED";
/// 文件名里不能有它，用来隔开编号和位置
const SPLIT: char = '*';

/// 一个账号和它的数据在哪。没有默认账号时编号是空的，位置谁也建不出来
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub id: String,
    pub name: String,
    pub dir: PathBuf,
}

impl Tool {
    pub const ALL: [Self; 3] = [Self::Claude, Self::Codex, Self::Agy];

    /// 设置里安装的命令，各档案共用
    pub fn installed(self) -> Option<PathBuf> {
        let dir = PathBuf::from(std::env::var_os("USERPROFILE")?)
            .join(".ioswitch/tools")
            .join(self.name());
        let exe = dir.join(match self {
            Self::Codex => "codex-x86_64-pc-windows-msvc.exe",
            Self::Agy => "agy.exe",
            Self::Claude => "claude.exe",
        });
        (dir.is_absolute() && dir.join("version").is_file() && exe.is_file()).then_some(exe)
    }

    /// 敲的命令
    pub fn name(self) -> &'static str {
        match self {
            Self::Claude => claude::NAME,
            Self::Codex => codex::NAME,
            Self::Agy => agy::NAME,
        }
    }

    /// 记着账号的环境变量
    pub fn pin(self) -> &'static str {
        match self {
            Self::Claude => "IOSWITCH_CLAUDE_ACCOUNT",
            Self::Codex => "IOSWITCH_CODEX_ACCOUNT",
            Self::Agy => "IOSWITCH_AGY_ACCOUNT",
        }
    }

    /// VS Code 里用这个账号的插件
    pub fn plugin(self) -> Option<&'static str> {
        match self {
            Self::Claude => Some("anthropic.claude-code"),
            Self::Codex => Some("openai.chatgpt"),
            Self::Agy => None,
        }
    }

    /// 让它用这个账号要设的变量，值为空的要删掉。`agy` 另外还要加参数
    pub fn vars(self, account: &Account) -> Vec<(&'static str, Option<OsString>)> {
        let mut vars = vec![(self.pin(), Some(pinned(account)))];
        match self {
            Self::Claude => vars.extend([
                (env::CLAUDE_HOME, Some(account.dir.clone().into())),
                (
                    env::CLAUDE_PROFILES,
                    Some(account.dir.join(r"ioswitch\anthropic").into()),
                ),
            ]),
            Self::Codex => vars.extend([
                (env::CODEX_HOME, Some(account.dir.clone().into())),
                (env::CODEX_SQLITE, None),
            ]),
            Self::Agy => vars.push((agy::FILES, Some("true".into()))),
        }
        vars
    }
}

fn pinned(account: &Account) -> OsString {
    let mut text = OsString::from(format!("{}{SPLIT}", account.id));
    text.push(&account.dir);
    text
}

/// 环境变量里记着的账号，没有名字
pub fn unpin(text: &str) -> Option<Account> {
    let (id, dir) = text.split_once(SPLIT)?;
    Some(Account {
        id: id.into(),
        name: String::new(),
        dir: dir.into(),
    })
}

pub fn has_started(started: &str, tool: Tool) -> bool {
    started.split(',').any(|name| name == tool.name())
}

/// 在 [`STARTED`] 里加上 `tool`
pub fn add_started(started: &str, tool: Tool) -> String {
    match started {
        "" => tool.name().into(),
        _ if has_started(started, tool) => started.into(),
        _ => format!("{started},{}", tool.name()),
    }
}

/// 新的环境里不能留着的
pub(crate) fn is_own(key: &str) -> bool {
    key.eq_ignore_ascii_case(TERMINAL)
        || key.eq_ignore_ascii_case(STARTED)
        || Tool::ALL
            .iter()
            .any(|tool| key.eq_ignore_ascii_case(tool.pin()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accounts_survive_the_environment() {
        let account = Account {
            id: "01234567".into(),
            name: String::new(),
            dir: r"C:\用户 名\.ioswitch\01234567\.codex".into(),
        };
        let vars = Tool::Codex.vars(&account);
        let text = vars[0].1.clone().unwrap();
        assert_eq!(unpin(text.to_str().unwrap()), Some(account));
        assert_eq!(unpin(""), None);
        assert!(vars.contains(&(env::CODEX_SQLITE, None)));
        let started = add_started(&add_started("", Tool::Claude), Tool::Agy);
        assert_eq!(add_started(&started, Tool::Claude), "claude,agy");
        assert!(has_started(&started, Tool::Agy) && !has_started(&started, Tool::Codex));
        for (name, _) in vars.iter().take(1) {
            assert!(is_own(&name.to_lowercase()));
        }
    }
}
