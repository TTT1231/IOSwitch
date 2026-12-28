//! 每个 Claude 账号有自己的一份 Claude Code 数据，放在账号目录的 `.claude` 里，和平时用户目录下的一样。
//! 终端里的 `claude`、VS Code 的插件和 Claude 桌面应用都用它。用户目录下的 `.claude` 和
//! `.claude.json` 不读也不改。

use std::{
    fs, io,
    path::{Path, PathBuf},
    time::Duration,
};

use ioswitch_terminal::{
    account::Tool,
    env::CLAUDE_HOME,
    links,
    process::{self, Entry, Process, same_file},
    vscode,
};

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

/// 记着完整路径的文件：装了哪些插件、在哪，和设置里写的程序。换数据的位置后要跟着改，不然插件用不了
pub(crate) fn records(account: &Path) -> Vec<PathBuf> {
    let home = account.join(FOLDER);
    let mut files = vec![home.join("settings.json"), home.join(".claude.json")];
    let plugins = fs::read_dir(home.join("plugins")).into_iter().flatten();
    files.extend(plugins.flatten().map(|entry| entry.path()));
    files.retain(|file| file.is_file() && file.extension().is_some_and(|ext| ext == "json"));
    files
}

/// 是后台服务，或者它开的控制台。会话由它们启动
fn is_service(args: &[String]) -> bool {
    args.first().is_some_and(|arg| arg == "daemon") || args.iter().any(|arg| arg == "--bg-pty-host")
}

/// 关掉这些账号的后台会话。它们由一个脱离了终端的服务带着，终端全关了还在，一直用着旧线路，
/// 数据也删不掉。运行的是用户自己装的程序，看不出是谁的，要看它启动时用的数据目录
pub(crate) fn stop_services(homes: &[PathBuf]) {
    let mine = |entry: &Entry| {
        let own = || {
            let args = links::arguments(&Process::open_query(entry.pid).ok()?)?;
            let home = links::variable(entry.pid, CLAUDE_HOME)?;
            let known = homes.iter().any(|own| same_file(own, Path::new(&home)));
            Some(is_service(&args) && known)
        };
        entry.name.eq_ignore_ascii_case("claude.exe") && own().unwrap_or(false)
    };
    // 关掉一个时另一个可能刚启动，关一遍再看一遍
    for _ in 0..3 {
        let all = process::snapshot().unwrap_or_default();
        let mut found: Vec<u32> = all
            .iter()
            .filter(|entry| mine(entry))
            .map(|entry| entry.pid)
            .collect();
        if found.is_empty() {
            return;
        }
        // 会话和会话启动的命令都在它们下面
        let mut at = 0;
        while let Some(parent) = found.get(at).copied() {
            let children = all.iter().filter(|entry| entry.parent == parent);
            let fresh: Vec<_> = children
                .map(|entry| entry.pid)
                .filter(|pid| !found.contains(pid))
                .collect();
            found.extend(fresh);
            at += 1;
        }
        let found: Vec<_> = found
            .into_iter()
            .filter_map(|pid| Process::open(pid).ok())
            .collect();
        for process in &found {
            process.kill(0);
        }
        for process in &found {
            let _ = process.wait(Some(Duration::from_secs(2)));
        }
    }
}

impl Core {
    pub(crate) fn stop_claude_services(&self) {
        let homes: Vec<_> = {
            let inner = lock(&self.inner);
            let root = self.browsers_root(&inner.saved);
            let accounts = inner.saved.profiles.iter().flat_map(|item| &item.accounts);
            accounts
                .filter(|account| account.kind == Platform::Claude)
                .map(|account| home(&root, &account.id))
                .collect()
        };
        if !homes.is_empty() {
            stop_services(&homes);
        }
    }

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
