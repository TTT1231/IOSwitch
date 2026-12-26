//! 每个 GPT 账号有自己的一份 Codex 数据，和它的浏览器数据放在一起。终端里的 `codex`
//! 用档案的默认 CLI 账号，由 `CODEX_HOME` 指过去。用户目录下的 `.codex` 不读也不改。
//!
//! 账号目录照着用户目录排：`.codex`、`Documents\Codex`、`Documents\ChatGPT`，用过的人一看就懂。

use std::{
    fs,
    io::{self, Write as _},
    path::{Path, PathBuf},
    sync::{Arc, MutexGuard},
    time::Duration,
};

use ioswitch_terminal::process::{self, Process};
use tauri::State;
use toml_edit::{DocumentMut, Item, TableLike};

use crate::{
    accounts::{Account, Platform},
    app::{Core, SavedProfile, blocking, lock},
    sqlite,
};

pub(crate) const FOLDER: &str = ".codex";
/// 后台服务运行的程序，在 `.codex` 里
const SERVICE: &str = r"packages\app-server-daemon";
/// ChatGPT 新建的项目和不选项目的对话放哪。它默认放在用户的「文档」里，不看 `CODEX_HOME`，
/// 不设的话几个账号和从外面打开的会混在一起
const WORK: [(&str, &str); 2] = [
    ("defaultProjectParent", r"Documents\ChatGPT"),
    ("projectlessWorkspaceRoot", r"Documents\Codex"),
];
/// Codex 执行命令用的沙箱。另一种（elevated）换成别的 Windows 用户运行，带不上断网标记，
/// 会直连外网；那几个用户整台电脑共用，几个账号还会互相影响
const SANDBOX: &str = "unelevated";
/// 从来不建。指到这里时 `codex` 会报错退出，不会退回用户目录下的 `.codex`
const NOWHERE: &str = "no-default-codex-account";

pub(crate) fn home(root: &Path, id: &str) -> PathBuf {
    root.join(id).join(FOLDER)
}

/// 账号的数据放在这里，`codex` 打不打得开。它的后台服务要在里面建套接字，整条路径最多 107 个
/// 字节，用 0.180.0 试过，多一个就报 `path must be shorter than SUN_LEN`
pub(crate) fn fits(root: &Path) -> bool {
    const SOCKET: &str = r"app-server-control\app-server-control.sock";
    home(root, "01234567").join(SOCKET).to_string_lossy().len() <= 107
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
    text.push_str(&format!("\n[windows]\nsandbox = \"{SANDBOX}\"\n"));
    text
}

/// 目录不存在时 `codex` 不肯启动，要先建好。已经有的配置只管沙箱那一项
pub(crate) fn prepare(home: &Path) -> io::Result<()> {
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
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            plain_sandbox(&home.join("config.toml"))
        }
        Err(error) => Err(error),
    }
}

/// 打开 ChatGPT 前用，比终端多设工作文件夹。用户在 ChatGPT 里自己换过的不动，
/// 换了数据存放位置的，原来设的要跟着改
pub(crate) fn prepare_desktop(home: &Path) -> io::Result<()> {
    prepare(home)?;
    let account = home.parent().unwrap_or(home);
    let own = Path::new(account.file_name().unwrap_or_default());
    edit(&home.join("config.toml"), "desktop", |desktop| {
        let mut changed = false;
        for (key, folder) in WORK {
            let path = account.join(folder);
            let now = desktop.get(key).and_then(Item::as_str).map(Path::new);
            if now.is_some_and(|now| !now.ends_with(own.join(folder))) {
                continue;
            }
            fs::create_dir_all(&path)?;
            if now != Some(&path) {
                desktop.insert(key, toml_edit::value(&*path.to_string_lossy()));
                changed = true;
            }
        }
        Ok(changed)
    })
}

/// 已有的配置只管这一项。ChatGPT 和 `codex` 会劝用户换成要管理员的沙箱，换了就换回来，
/// 不然命令能绕过断网保护
fn plain_sandbox(file: &Path) -> io::Result<()> {
    edit(file, "windows", |windows| {
        if windows.get("sandbox").and_then(Item::as_str) == Some(SANDBOX) {
            return Ok(false);
        }
        windows.insert("sandbox", toml_edit::value(SANDBOX));
        Ok(true)
    })
}

/// 改配置里的一个表，`change` 返回有没有改。写坏了的配置不动，`codex` 自己会报错
fn edit(
    file: &Path,
    table: &str,
    change: impl FnOnce(&mut dyn TableLike) -> io::Result<bool>,
) -> io::Result<()> {
    let text = fs::read_to_string(file)?;
    let Ok(mut config) = text.parse::<DocumentMut>() else {
        return Ok(());
    };
    let item = config[table].or_insert(toml_edit::table());
    let Some(item) = item.as_table_like_mut() else {
        return Ok(());
    };
    if !change(item)? {
        return Ok(());
    }
    let next = file.with_extension("toml.ioswitch");
    fs::write(&next, config.to_string())?;
    fs::rename(next, file)
}

/// 关掉这个账号的 Codex 后台服务。几个终端里的 `codex` 共用它，它自己脱离了终端，
/// 终端全关了还在：一直用着旧线路，账号的数据也删不掉、搬不走。
/// 它运行的是复制到账号目录里的程序，按位置认
pub(crate) fn stop_service(root: &Path, id: &str) {
    let own = home(root, id).join(SERVICE);
    if !own.is_dir() {
        return;
    }
    let own = format!("{}\\", own.display()).to_lowercase();
    let mine = |pid: &u32| {
        let image = Process::open_query(*pid).ok()?.image().ok()?;
        let image = image.to_string_lossy().to_lowercase();
        image.starts_with(&own).then(|| Process::open(*pid).ok())?
    };
    // 有两个进程互相看着，关一遍再看一遍
    for _ in 0..3 {
        let found: Vec<_> = process::pids()
            .unwrap_or_default()
            .iter()
            .filter_map(mine)
            .collect();
        if found.is_empty() {
            return;
        }
        for process in &found {
            process.kill(0);
        }
        for process in &found {
            let _ = process.wait(Some(Duration::from_secs(2)));
        }
    }
}

/// 账号数据从 `from` 搬到 `to` 以后，改 Codex 记着的对话位置和工作文件夹。它记的是完整路径，
/// 不改的话以前的对话都打不开。整个库删掉它会重建，但改过的名字、置顶和分组就没了
pub(crate) fn repath(from: &Path, to: &Path) -> Result<(), i32> {
    let text = |path: &Path| path.to_string_lossy().replace('\'', "''");
    for account in fs::read_dir(to).into_iter().flatten().flatten() {
        let old = from.join(account.file_name());
        let new = account.path();
        for entry in fs::read_dir(new.join(FOLDER))
            .into_iter()
            .flatten()
            .flatten()
        {
            let name = entry.file_name().to_string_lossy().into_owned();
            // 文件名里的数字随 Codex 的版本变
            if !(name.starts_with("state_") && name.ends_with(".sqlite")) {
                continue;
            }
            let new = text(&new);
            // 继续过的对话，Codex 会改成带前缀的写法
            for (column, prefix) in [
                ("rollout_path", ""),
                ("rollout_path", r"\\?\"),
                ("cwd", ""),
                ("cwd", r"\\?\"),
            ] {
                let old = format!("{prefix}{}", text(&old));
                let sql = format!(
                    "UPDATE threads SET {column} = '{new}' || substr({column}, length('{old}') + 1) \
                     WHERE substr({column}, 1, length('{old}') + 1) = '{old}\\' COLLATE NOCASE"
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
        let mut inner = lock(&self.inner);
        inner.saved.find(profile)?.gpt(id)?;
        inner.edit(&self.profiles_file, |saved| {
            saved.find_mut(profile)?.cli = Some(id.into());
            Ok(())
        })
    }

    pub(crate) fn stop_codex_services(&self) {
        let (root, ids) = self.gpt_accounts();
        for id in ids {
            stop_service(&root, &id);
        }
    }

    /// 换数据的位置前，后台服务复制的那份程序也不要了：里面有写死完整路径的链接，
    /// 搬过去就断了。`codex` 下次会重新放，有几百 MB，也不用跟着搬
    pub(crate) fn drop_codex_services(&self) {
        self.stop_codex_services();
        let (root, ids) = self.gpt_accounts();
        for id in ids {
            let _ = fs::remove_dir_all(home(&root, &id).join(SERVICE));
        }
    }

    /// 应用全部关闭时，Codex 的后台服务也关掉
    pub(crate) fn stop_services_too(self: &Arc<Self>) {
        let core = Arc::downgrade(self);
        self.manager.set_after(move || {
            if let Some(core) = core.upgrade() {
                core.stop_codex_services();
            }
        });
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_sandbox_is_kept_in_existing_configs() {
        let dir = std::env::temp_dir().join(format!("ioswitch-sandbox-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("config.toml");
        let after = |text: &str| {
            fs::write(&file, text).unwrap();
            prepare(&dir).unwrap();
            fs::read_to_string(&file).unwrap()
        };
        let kept = "# 我的\nmodel = \"x\"\n";
        assert_eq!(
            after(kept),
            format!("{kept}\n[windows]\nsandbox = \"unelevated\"\n")
        );
        let other = "[windows]\nsandbox = \"elevated\" # 改过\nx = 1\n";
        let fixed = after(other);
        assert!(
            fixed.contains("sandbox = \"unelevated\"") && fixed.contains("x = 1"),
            "{fixed}"
        );
        assert_eq!(after(&fixed), fixed);
        for broken in ["model = ", "windows = 1\n"] {
            assert_eq!(after(broken), broken);
        }
        fs::remove_file(&file).unwrap();
        prepare(&dir).unwrap();
        let fresh = fs::read_to_string(&file).unwrap();
        assert_eq!(after(&fresh), fresh, "新配置里已经有了");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn chatgpt_works_inside_the_account_folder() {
        let root = std::env::temp_dir().join(format!("ioswitch-work-{}", std::process::id()));
        let read = |home: &Path| {
            let text = fs::read_to_string(home.join("config.toml")).unwrap();
            let config: DocumentMut = text.parse().unwrap();
            WORK.map(|(key, _)| PathBuf::from(config["desktop"][key].as_str().unwrap()))
        };
        let folders = |home: &Path| WORK.map(|(_, folder)| home.parent().unwrap().join(folder));
        let first = home(&root.join("原来"), "a");
        prepare_desktop(&first).unwrap();
        assert_eq!(read(&first), folders(&first));
        assert!(folders(&first).iter().all(|path| path.is_dir()));
        let text = fs::read_to_string(first.join("config.toml")).unwrap();
        prepare_desktop(&first).unwrap();
        assert_eq!(fs::read_to_string(first.join("config.toml")).unwrap(), text);

        // 搬走以后跟着改，自己换过的不动
        let moved = home(&root.join("新 位置"), "a");
        fs::create_dir_all(&moved).unwrap();
        fs::write(moved.join("config.toml"), &text).unwrap();
        prepare_desktop(&moved).unwrap();
        assert_eq!(read(&moved), folders(&moved));
        let own = "[desktop]\ndefaultProjectParent = 'D:\\我的'\nx = 1\n";
        fs::write(moved.join("config.toml"), own).unwrap();
        prepare_desktop(&moved).unwrap();
        let [project, chat] = read(&moved);
        assert_eq!(project, Path::new(r"D:\我的"));
        assert_eq!(chat, folders(&moved)[1]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn moving_the_data_keeps_old_chats_reachable() {
        let root = std::env::temp_dir().join(format!("ioswitch-codex-it's-{}", std::process::id()));
        let (from, to) = (root.join("原来"), root.join("新 位置"));
        let id = "01234567";
        let new = home(&to, id);
        fs::create_dir_all(&new).unwrap();
        let path = |root: &Path| {
            let file = home(root, id).join(r"sessions\a.jsonl");
            file.to_string_lossy().replace('\'', "''")
        };
        let file = new.join("state_5.sqlite");
        let run = |sql: &str| sqlite::run(&file, sql);
        run("CREATE TABLE threads (rollout_path TEXT, name TEXT, cwd TEXT)").unwrap();
        // 大小写不同的也是同一个位置，别处的不动
        let upper = path(&from).to_uppercase();
        for (path, name) in [
            (path(&from).as_str(), "一"),
            (upper.as_str(), "二"),
            (r"C:\别处\a.jsonl", "三"),
            (&format!(r"\\?\{}", path(&from)), "四"),
        ] {
            run(&format!(
                "INSERT INTO threads VALUES ('{path}', '{name}', '{path}')"
            ))
            .unwrap();
        }
        // 没有这张表的跳过
        sqlite::run(&new.join("state_9.sqlite"), "CREATE TABLE x (y)").unwrap();

        // 数目不对时约束不通过，执行失败
        let at = |path: &str, name: &str| {
            run(&format!(
                "CREATE TEMP TABLE c (n CHECK (n = 1)); INSERT INTO c SELECT count(*) FROM threads \
                 WHERE name = '{name}' AND rollout_path = '{path}' COLLATE NOCASE \
                 AND cwd = rollout_path"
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
