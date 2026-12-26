//! 每个 GPT 账号有自己的一份 Codex 数据，和它的浏览器数据放在一起。终端里的 `codex`
//! 用档案的默认 CLI 账号，由 `CODEX_HOME` 指过去。原来的 `.codex` 不读也不改。

use std::{
    fs,
    io::{self, Write as _},
    path::{Path, PathBuf},
    sync::{Arc, MutexGuard},
};

use tauri::State;

use crate::{
    accounts::{Account, Platform},
    app::{Core, Saved, SavedProfile, blocking, lock},
    sqlite,
};

const FOLDER: &str = "codex-home";
/// 从来不建。指到这里时 `codex` 会报错退出，不会退回用户目录下的 `.codex`
const NOWHERE: &str = "no-default-codex-account";
const OUTSIDE: &str = "没能改 IOSwitch 以外的终端，请重试";

fn home(root: &Path, id: &str) -> PathBuf {
    root.join(id).join(FOLDER)
}

/// 新账号的配置。`user` 是用户目录
fn config(user: Option<&Path>) -> String {
    // MCP 的登录默认存在 Windows 凭据管理器里，不分目录，几个账号会共用
    let mut text = String::from(
        "cli_auth_credentials_store = \"file\"\nmcp_oauth_credentials_store = \"file\"\n",
    );
    // 终端默认在用户目录打开。`codex` 会把当前文件夹下的 `.codex` 当成项目配置，
    // 信任了用户目录，就把原来的 `.codex` 读进来了
    if let Some(user) = user {
        let user = user.to_string_lossy().replace('\\', r"\\");
        text.push_str(&format!(
            "\n[projects.\"{user}\"]\ntrust_level = \"untrusted\"\n"
        ));
    }
    text
}

/// 目录不存在时 `codex` 不肯启动，要先建好。已经有的配置不动
fn prepare(home: &Path) -> io::Result<()> {
    fs::create_dir_all(home)?;
    let mut options = fs::File::options();
    match options
        .write(true)
        .create_new(true)
        .open(home.join("config.toml"))
    {
        Ok(mut file) => {
            let user = std::env::var_os("USERPROFILE").map(PathBuf::from);
            file.write_all(config(user.as_deref()).as_bytes())
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error),
    }
}

/// 账号数据从 `from` 搬到 `to` 以后，改 Codex 记着的对话位置。它记的是完整路径，
/// 不改的话以前的对话都打不开。整个库删掉它会重建，但改过的名字、置顶和分组就没了
pub(crate) fn repath(from: &Path, to: &Path) -> Result<(), i32> {
    let text = |path: &Path| path.to_string_lossy().replace('\'', "''");
    for account in fs::read_dir(to).into_iter().flatten().flatten() {
        let old = from.join(account.file_name()).join(FOLDER);
        let new = account.path().join(FOLDER);
        for entry in fs::read_dir(&new).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            // 文件名里的数字随 Codex 的版本变
            if !(name.starts_with("state_") && name.ends_with(".sqlite")) {
                continue;
            }
            let new = text(&new);
            // 继续过的对话，Codex 会改成带前缀的写法
            for prefix in ["", r"\\?\"] {
                let old = format!("{prefix}{}", text(&old));
                let sql = format!(
                    "UPDATE threads SET rollout_path = '{new}' || substr(rollout_path, length('{old}') + 1) \
                     WHERE substr(rollout_path, 1, length('{old}') + 1) = '{old}\\' COLLATE NOCASE"
                );
                match sqlite::run(&entry.path(), &sql) {
                    // 以后的版本可能不这么记了
                    Ok(()) | Err(sqlite::ERROR) => {}
                    Err(code) => return Err(code),
                }
            }
        }
    }
    Ok(())
}

impl SavedProfile {
    /// 默认 CLI 账号
    pub(crate) fn cli_account(&self) -> Option<&Account> {
        let id = self.cli.as_deref()?;
        self.accounts
            .iter()
            .find(|account| account.id == id && account.kind == Platform::Gpt)
    }

    /// 可以当默认 CLI 账号的
    pub(crate) fn gpt(&self, id: &str) -> Result<&Account, String> {
        self.accounts
            .iter()
            .find(|account| account.id == id && account.kind == Platform::Gpt)
            .ok_or_else(|| "这个账号已经不存在".into())
    }
}

impl Core {
    /// 建目录和删目录互斥，免得账号刚删掉又被建出来。先拿浏览器数据的锁，再拿它，最后锁 `inner`
    pub(crate) fn use_codex(&self) -> MutexGuard<'_, ()> {
        lock(&self.codex)
    }

    /// 这个档案的终端用的 `CODEX_HOME`。没有默认账号时是一个不存在的目录
    pub fn codex_home(&self, profile: &str) -> PathBuf {
        let _data = self.use_web_data();
        let _codex = self.use_codex();
        let (id, root) = {
            let inner = lock(&self.inner);
            let account = inner
                .saved
                .find(profile)
                .ok()
                .and_then(SavedProfile::cli_account);
            let Some(account) = account else {
                return self.data_dir.join(NOWHERE);
            };
            (account.id.clone(), self.browsers_root(&inner.saved))
        };
        // 硬盘没插或建不了时目录不存在，由 `codex` 报错，别的命令照常用
        if self.ready_browsers_dir().is_ok() {
            let _ = prepare(&home(&root, &id));
        }
        home(&root, &id)
    }

    /// 换档案的默认 CLI 账号。之后新开的终端用它，已经开着的不变
    pub fn set_cli_account(&self, profile: &str, id: &str) -> Result<(), String> {
        let _data = self.use_web_data();
        let _codex = self.use_codex();
        let old = {
            let mut inner = lock(&self.inner);
            let saved = inner.saved.find(profile)?;
            saved.gpt(id)?;
            let old = saved.cli_account().map(|account| account.id.clone());
            inner.edit(&self.profiles_file, |saved| {
                saved.find_mut(profile)?.cli = Some(id.into());
                Ok(())
            })?;
            old
        };
        let used = self.outside();
        if used.is_some() && used == old {
            return self.go_outside(Some(id));
        }
        Ok(())
    }

    /// 默认 CLI 账号要不要也用于 IOSwitch 以外的终端
    pub fn set_cli_outside(&self, profile: &str, on: bool) -> Result<(), String> {
        let _data = self.use_web_data();
        let _codex = self.use_codex();
        if !on {
            return self.go_outside(None);
        }
        let id = {
            let inner = lock(&self.inner);
            let account = inner.saved.find(profile)?.cli_account();
            account.ok_or("先选一个默认 CLI 账号")?.id.clone()
        };
        self.go_outside(Some(&id))
    }

    /// IOSwitch 以外的终端现在用哪个账号。查的是 Windows 里的环境变量，不另外保存，
    /// 用户自己改过就不算
    pub(crate) fn outside_account(&self, saved: &Saved) -> Option<String> {
        let now = self.manager.settings().codex.as_ref()?.current().ok()??;
        let root = self.browsers_root(saved);
        saved
            .profiles
            .iter()
            .flat_map(|profile| &profile.accounts)
            .find(|account| home(&root, &account.id).to_string_lossy() == now)
            .map(|account| account.id.clone())
    }

    pub(crate) fn outside(&self) -> Option<String> {
        self.outside_account(&lock(&self.inner).saved)
    }

    /// 让 IOSwitch 以外的终端换成这个账号，没给就恢复原样
    pub(crate) fn go_outside(&self, id: Option<&str>) -> Result<(), String> {
        let outside = self.manager.settings().codex.as_ref().ok_or(OUTSIDE)?;
        let Some(id) = id else {
            return outside.restore().map_err(|_| OUTSIDE.into());
        };
        let home = home(&self.ready_browsers_dir()?, id);
        prepare(&home)
            .and_then(|()| outside.set(&home.to_string_lossy()))
            .map_err(|_| OUTSIDE.into())
    }

    /// 终端打开时从这里问用哪个目录
    pub(crate) fn serve_codex(self: &Arc<Self>) {
        let core = Arc::downgrade(self);
        self.manager.set_codex(Arc::new(move |profile: &str| {
            core.upgrade().map(|core| core.codex_home(profile))
        }));
    }
}

#[tauri::command]
pub async fn set_cli_account(
    core: State<'_, Arc<Core>>,
    profile: String,
    id: String,
) -> Result<(), String> {
    blocking(core, move |core| core.set_cli_account(&profile, &id)).await
}

#[tauri::command]
pub async fn set_cli_outside(
    core: State<'_, Arc<Core>>,
    profile: String,
    on: bool,
) -> Result<(), String> {
    blocking(core, move |core| core.set_cli_outside(&profile, on)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moving_the_data_keeps_old_chats_reachable() {
        let root = std::env::temp_dir().join(format!("ioswitch-codex-it's-{}", std::process::id()));
        let (from, to) = (root.join("原来"), root.join("新 位置"));
        let id = "0123456789abcdef0123456789abcdef";
        let new = home(&to, id);
        fs::create_dir_all(&new).unwrap();
        let path = |root: &Path| {
            let file = home(root, id).join(r"sessions\a.jsonl");
            file.to_string_lossy().replace('\'', "''")
        };
        let file = new.join("state_5.sqlite");
        let run = |sql: &str| sqlite::run(&file, sql);
        run("CREATE TABLE threads (rollout_path TEXT, name TEXT)").unwrap();
        // 大小写不同的也是同一个位置，别处的不动
        let upper = path(&from).to_uppercase();
        for (path, name) in [
            (path(&from).as_str(), "一"),
            (upper.as_str(), "二"),
            (r"C:\别处\a.jsonl", "三"),
            (&format!(r"\\?\{}", path(&from)), "四"),
        ] {
            run(&format!("INSERT INTO threads VALUES ('{path}', '{name}')")).unwrap();
        }
        // 没有这张表的跳过
        sqlite::run(&new.join("state_9.sqlite"), "CREATE TABLE x (y)").unwrap();

        // 数目不对时约束不通过，执行失败
        let at = |path: &str, name: &str| {
            run(&format!(
                "CREATE TEMP TABLE c (n CHECK (n = 1)); INSERT INTO c SELECT count(*) FROM threads \
                 WHERE name = '{name}' AND rollout_path = '{path}' COLLATE NOCASE"
            ))
            .is_ok()
        };
        repath(&from, &to).unwrap();
        assert!(["一", "二", "四"].iter().all(|name| at(&path(&to), name)));
        assert!(at(r"C:\别处\a.jsonl", "三"));
        // 不是数据库的算失败，由调用方退回去
        fs::write(new.join("state_6.sqlite"), "x".repeat(4096)).unwrap();
        assert!(repath(&from, &to).is_err());
        fs::remove_dir_all(root).unwrap();
    }
}
