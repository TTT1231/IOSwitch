//! 每个 Claude 账号有自己的一份 Claude Code 数据，放在账号目录的 `.claude` 里，和平时用户目录下的一样。
//! 终端里的 `claude`、VS Code 的插件和 Claude 桌面应用都用它。用户目录下的 `.claude` 和
//! `.claude.json` 不读也不改。

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use ioswitch_terminal::{account::Tool, vscode};

use crate::{
    accounts::Platform,
    app::{Core, lock},
};

pub(crate) const FOLDER: &str = ".claude";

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
    match vscode::include(&text, "claudeMdExcludes", &format!("{own}/.claude/**")) {
        Some(next) if next != text => {
            let temp = file.with_extension("json.ioswitch");
            fs::write(&temp, next)?;
            fs::rename(temp, file)
        }
        _ => Ok(()),
    }
}

impl Core {
    /// 终端打开时的 `CLAUDE_CONFIG_DIR`，给不经过 `cli/claude` 的用，例如 `npx`。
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
