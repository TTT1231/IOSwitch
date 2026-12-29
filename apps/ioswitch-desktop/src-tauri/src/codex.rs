//! 每个 GPT 账号有自己的一份 Codex 数据，和它的浏览器数据放在一起。终端里的 `codex`
//! 用档案的默认 CLI 账号，由 `CODEX_HOME` 指过去。用户目录下的 `.codex` 不读也不改。
//!
//! 账号目录照着用户目录排：`.codex`、`Documents\Codex`、`Documents\ChatGPT`，用过的人一看就懂。

use std::{
    fs,
    io::{self, Read as _, Write as _},
    path::{Path, PathBuf},
    sync::{Arc, MutexGuard},
    time::Duration,
};

use ioswitch_terminal::process::{self, Process};
use toml_edit::{DocumentMut, Item, TableLike};

use crate::{
    accounts::Platform,
    app::{Core, lock},
    claude,
    network::Homes,
    private,
    quota::sessions,
    sqlite,
};

pub(crate) const FOLDER: &str = ".codex";
/// 后台服务运行的程序，在 `.codex` 里
const SERVICE: &str = r"packages\app-server-daemon";
/// 后台服务的状态和套接字。不是只给本人的，`codex` 报 `path is not private to the current user`
/// 就退出，自己不会改回来。换到别的盘、从备份恢复都会变
const SOLE: [&str; 2] = ["app-server-daemon", "app-server-control"];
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

/// 新账号的配置
fn config() -> String {
    // MCP 的登录默认存在 Windows 凭据管理器里，不分目录，几个账号会共用
    format!(
        "cli_auth_credentials_store = \"file\"\nmcp_oauth_credentials_store = \"file\"\n\
         \n[windows]\nsandbox = \"{SANDBOX}\"\n"
    )
}

/// 目录不存在时 `codex` 不肯启动，要先建好。已经有的配置只管沙箱和信不信任用户目录
pub(crate) fn prepare(home: &Path) -> io::Result<()> {
    let user = std::env::var_os("USERPROFILE").map(PathBuf::from);
    prepare_for(home, user.as_deref())
}

fn prepare_for(home: &Path, user: Option<&Path>) -> io::Result<()> {
    let file = home.join("config.toml");
    fs::create_dir_all(home)?;
    for dir in SOLE.map(|name| home.join(name)) {
        // 还没有的由 `codex` 自己建。改不了时它会自己报错
        if fs::symlink_metadata(&dir).is_ok_and(|meta| meta.is_dir())
            && !private::is_sole(&dir).unwrap_or(false)
        {
            let _ = private::make_sole(&dir);
        }
    }
    let mut options = fs::File::options();
    match options.write(true).create_new(true).open(&file) {
        Ok(mut file) => file.write_all(config().as_bytes())?,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => plain_sandbox(&file)?,
        Err(error) => return Err(error),
    }
    match user {
        Some(user) => distrust(&file, user),
        None => Ok(()),
    }
}

/// 终端默认在用户目录打开。`codex` 会把当前文件夹下的 `.codex` 当成项目配置，信任了用户目录，
/// 就把原来的 `.codex` 读进来了，所以固定不信任
fn distrust(file: &Path, user: &Path) -> io::Result<()> {
    const LEVEL: &str = "trust_level";
    const NO: &str = "untrusted";
    let user = user.to_string_lossy();
    edit(file, "projects", |projects| {
        // Codex 自己记的是小写
        let mut known: Vec<String> = projects
            .iter()
            .map(|(key, _)| key.to_owned())
            .filter(|key| key.to_lowercase() == user.to_lowercase())
            .collect();
        if known.is_empty() {
            known.push(user.clone().into_owned());
        }
        let mut changed = false;
        for key in known {
            let level = projects.get(&key).and_then(|item| item.get(LEVEL));
            if level.and_then(Item::as_str) != Some(NO) {
                let mut own = toml_edit::Table::new();
                own.insert(LEVEL, toml_edit::value(NO));
                projects.insert(&key, Item::Table(own));
                changed = true;
            }
        }
        Ok(changed)
    })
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

/// 把 `text` 里的旧位置换成新位置，不分大小写，没有时返回空。JSON 和 TOML 里的反斜杠会写成
/// 两个，JSON 里再套一层是四个，也有写成 `/` 的
fn replace(text: &[u8], old: &str, new: &str) -> Option<Vec<u8>> {
    let mut now = None;
    for slash in [r"\", r"\\", r"\\\\", "/"] {
        let [old, new] = [old, new].map(|path| path.replace('\\', slash));
        let (old, text) = (old.as_bytes(), now.as_deref().unwrap_or(text));
        let mut done: Vec<u8> = vec![];
        let (mut at, mut kept) = (0, 0);
        while let Some(found) = text.get(at..at + old.len()) {
            // 后面还有字的是别的文件夹
            let whole = !text
                .get(at + old.len())
                .is_some_and(u8::is_ascii_alphanumeric);
            // 先比第一个字，对话记录可能有几百 MB
            if found[0].eq_ignore_ascii_case(&old[0]) && whole && found.eq_ignore_ascii_case(old) {
                done.extend_from_slice(&text[kept..at]);
                done.extend_from_slice(new.as_bytes());
                at += old.len();
                kept = at;
            } else {
                at += 1;
            }
        }
        if kept > 0 {
            done.extend_from_slice(&text[kept..]);
            now = Some(done);
        }
    }
    now
}

/// 改一个文件里记的位置，修改时间不变：额度和对话列表按它排先后
fn repath_file(file: &Path, old: &str, new: &str) -> io::Result<()> {
    let packed = file.extension().is_some_and(|ext| ext == "zst");
    let mut text = vec![];
    if packed {
        let read = io::BufReader::new(fs::File::open(file)?);
        let unpacked = ruzstd::decoding::StreamingDecoder::new(read)
            .map_err(io::Error::other)
            .and_then(|mut read| read.read_to_end(&mut text));
        // 坏了的本来就打不开
        if unpacked.is_err() {
            return Ok(());
        }
    } else {
        text = fs::read(file)?;
    }
    let Some(mut text) = replace(&text, old, new) else {
        return Ok(());
    };
    if file.extension().is_some_and(|ext| ext == "toml") {
        // 位置里有引号时可能写坏，那就留着旧的，`codex` 至少还能打开
        let good = std::str::from_utf8(&text).is_ok_and(|text| text.parse::<DocumentMut>().is_ok());
        if !good {
            return Ok(());
        }
    }
    if packed {
        let level = ruzstd::encoding::CompressionLevel::Fastest;
        text = ruzstd::encoding::compress_to_vec(text.as_slice(), level);
    }
    let time = file.metadata()?.modified()?;
    let mut name = file.as_os_str().to_owned();
    name.push(".ioswitch");
    let next = PathBuf::from(name);
    let done = fs::write(&next, &text)
        .and_then(|()| {
            fs::File::options()
                .write(true)
                .open(&next)?
                .set_modified(time)
        })
        .and_then(|()| fs::rename(&next, file));
    if done.is_err() {
        let _ = fs::remove_file(next);
    }
    done
}

/// 配置和界面记的项目，还有对话记录。接着聊以前的对话时，`codex` 用对话记录里的文件夹，
/// 不看数据库
fn repath_files(home: &Path, old: &str, new: &str) -> io::Result<()> {
    let mut files: Vec<_> = sessions(home).into_iter().map(|(path, _)| path).collect();
    for entry in fs::read_dir(home).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == "config.toml" || name.starts_with(".codex-global-state.json") {
            files.push(entry.path());
        }
    }
    let mut rest = vec![home.join("ambient-suggestions"), home.join("plugins")];
    while let Some(dir) = rest.pop() {
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            let name = entry.file_name();
            // 链接不跟过去，那边可能是别处的文件
            if entry.file_type()?.is_dir() {
                rest.push(entry.path());
            } else if name == ".mcp.json" || name == "ambient-suggestions.json" {
                files.push(entry.path());
            }
        }
    }
    files
        .iter()
        .try_for_each(|file| repath_file(file, old, new))?;
    repath_worktrees(home, old, new)
}

/// Codex 给项目另开的 Git 工作树，在 `worktrees\编号\项目名` 里。它和项目互相记着对方的位置，
/// 断了就提交不了，项目那边过一阵还会把它当成已经删掉的清理掉
fn repath_worktrees(home: &Path, old: &str, new: &str) -> io::Result<()> {
    let list = |dir: PathBuf| fs::read_dir(dir).into_iter().flatten().flatten();
    for tree in list(home.join("worktrees")).flat_map(|entry| list(entry.path())) {
        let link = tree.path().join(".git");
        if !link.is_file() {
            continue;
        }
        repath_file(&link, old, new)?;
        let text = fs::read_to_string(&link).unwrap_or_default();
        let Some(project) = text.trim().strip_prefix("gitdir: ") else {
            continue;
        };
        // 项目可能在别的硬盘上，没插时改不了
        let back = Path::new(project).join("gitdir");
        if back.is_file() {
            repath_file(&back, old, new)?;
        }
    }
    Ok(())
}

/// 数据库里的。整个库删掉它会重建，但改过的名字、置顶和分组就没了
fn repath_databases(home: &Path, old: &str, new: &str) -> io::Result<()> {
    let text = |path: &str| path.replace('\'', "''");
    let (old, new) = (text(old), text(new));
    let list = |dir: PathBuf| fs::read_dir(dir).into_iter().flatten().flatten();
    for entry in list(home.into()).chain(list(home.join("sqlite"))) {
        let name = entry.file_name().to_string_lossy().into_owned();
        // 直接写着位置的，和夹在一段 JSON 里的。文件名里的数字随 Codex 的版本变
        type Columns<'a> = &'a [(&'a str, &'a str)];
        let (columns, json): (Columns, Columns) =
            if name.starts_with("state_") && name.ends_with(".sqlite") {
                (
                    &[
                        ("threads", "rollout_path"),
                        ("threads", "cwd"),
                        ("project_roots", "path"),
                    ],
                    &[("threads", "sandbox_policy")],
                )
            } else if name == ".codex-global-state.sqlite" {
                // ChatGPT 左边的项目列表在这里
                (&[], &[("settings", "value")])
            } else if name.starts_with("thread_history_") && name.ends_with(".sqlite") {
                // 对话里的文件链接
                (&[], &[("thread_items", "item_json")])
            } else if name == "codex.db" {
                (&[("local_thread_catalog", "cwd")], &[])
            } else {
                continue;
            };
        let update = |sql: &str| match sqlite::run(&entry.path(), sql) {
            // 以后的版本可能不这么记了
            Ok(()) | Err(sqlite::ERROR) => Ok(()),
            Err(code) => Err(io::Error::other(format!("{name} 改不了（{code}）"))),
        };
        for (table, column) in columns {
            // 继续过的对话，Codex 会改成带前缀的写法
            for prefix in ["", r"\\?\"] {
                let old = format!("{prefix}{old}");
                update(&format!(
                    "UPDATE {table} SET {column} = '{new}' || substr({column}, length('{old}') + 1) \
                     WHERE substr({column}, 1, length('{old}') + 1) = '{old}\\' COLLATE NOCASE"
                ))?;
            }
        }
        for (table, column) in json {
            for slash in [r"\\", r"\\\\", "/"] {
                let [old, new] = [&old, &new].map(|path| path.replace('\\', slash));
                update(&format!(
                    "UPDATE {table} SET {column} = replace({column}, '{old}', '{new}') \
                     WHERE instr({column}, '{old}')"
                ))?;
            }
        }
    }
    Ok(())
}

/// 账号数据从 `from` 搬到 `to` 以后，改 Codex、ChatGPT 和 Claude Code 记着的位置。它们记的是完整路径，
/// 不改的话项目找不到，接着聊以前的对话时还在旧文件夹里干活
pub(crate) fn repath(from: &Path, to: &Path) -> io::Result<()> {
    let own = |root: &Path, id: &std::ffi::OsStr| root.join(id).to_string_lossy().into_owned();
    let real = real(from).filter(|real| real != from);
    for account in fs::read_dir(to).into_iter().flatten().flatten() {
        let home = account.path().join(FOLDER);
        let id = account.file_name();
        let new = own(to, &id);
        for from in [Some(from), real.as_deref()].into_iter().flatten() {
            let old = own(from, &id);
            repath_databases(&home, &old, &new)?;
            repath_files(&home, &old, &new)?;
            for file in claude::records(&account.path()) {
                repath_file(&file, &old, &new)?;
            }
        }
    }
    Ok(())
}

/// Git 和 Codex 会把缩写（`RUNNER~1`）和链接换成真正的位置再记下来，两种写法都要找。
/// 已经搬空的文件夹可能不在了，看它的上一层
fn real(path: &Path) -> Option<PathBuf> {
    let full = fs::canonicalize(path)
        .or_else(|_| {
            let up = fs::canonicalize(path.parent().unwrap_or(path))?;
            io::Result::Ok(up.join(path.file_name().unwrap_or_default()))
        })
        .ok()?;
    let full = full.to_string_lossy().into_owned();
    Some(full.strip_prefix(r"\\?\").unwrap_or(&full).into())
}

impl Core {
    /// 建目录和删目录互斥，免得账号刚删掉又被建出来。先拿浏览器数据的锁，再拿它，最后锁 `inner`
    pub(crate) fn use_codex(&self) -> MutexGuard<'_, ()> {
        lock(&self.codex)
    }

    /// 终端打开时的 `CODEX_HOME`，给不经过 `cli/codex` 的用，例如 `npx`。没有默认账号时是一个不存在的目录
    pub fn codex_home(&self, profile: &str) -> PathBuf {
        let _data = self.use_web_data();
        let _codex = self.use_codex();
        let (id, root) = {
            let inner = lock(&self.inner);
            let account = inner
                .saved
                .find(profile)
                .ok()
                .and_then(|profile| profile.cli_account(Platform::Gpt));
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

    /// 应用全部关闭时，Codex 和 Claude Code 的后台服务也关掉
    pub(crate) fn stop_services_too(self: &Arc<Self>) {
        let core = Arc::downgrade(self);
        self.manager.set_after(move || {
            if let Some(core) = core.upgrade() {
                core.stop_claude_services();
                core.stop_codex_services();
            }
        });
    }

    /// 终端打开时从这里问 `CODEX_HOME` 和 `CLAUDE_CONFIG_DIR` 设成什么
    pub(crate) fn serve_homes(self: &Arc<Self>) {
        let core = Arc::downgrade(self);
        self.manager.set_homes(Arc::new(move |profile: &str| {
            let core = core.upgrade()?;
            core.look_commands();
            Some(Homes {
                codex: core.codex_home(profile),
                claude: core.claude_home(profile),
            })
        }));
    }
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
            prepare_for(&dir, None).unwrap();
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
        prepare_for(&dir, None).unwrap();
        let fresh = fs::read_to_string(&file).unwrap();
        assert_eq!(after(&fresh), fresh, "新配置里已经有了");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_service_folders_are_only_for_the_user() {
        let home = std::env::temp_dir().join(format!("ioswitch-sole-{}", std::process::id()));
        fs::create_dir_all(home.join(SOLE[0])).unwrap();
        fs::write(home.join(SOLE[0]).join("daemon.pid"), "x").unwrap();
        assert!(!private::is_sole(&home.join(SOLE[0])).unwrap());
        prepare_for(&home, None).unwrap();
        assert!(private::is_sole(&home.join(SOLE[0])).unwrap());
        assert_eq!(
            fs::read(home.join(SOLE[0]).join("daemon.pid")).unwrap(),
            b"x"
        );
        assert!(!home.join(SOLE[1]).exists(), "没有的不用建");
        assert!(!private::is_sole(&home).unwrap(), "别的不动");
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn the_user_folder_is_never_trusted() {
        let root = std::env::temp_dir().join(format!("ioswitch-trust-{}", std::process::id()));
        let (dir, user) = (root.join("a.b"), root.join("Me"));
        let file = dir.join("config.toml");
        let level = |key: &Path| {
            prepare_for(&dir, Some(&user)).unwrap();
            let text = fs::read_to_string(&file).unwrap();
            let config: DocumentMut = text.parse().unwrap();
            let own = config.get("projects")?.get(&*key.to_string_lossy())?;
            Some(own["trust_level"].as_str().unwrap().to_owned())
        };
        assert_eq!(level(&user).as_deref(), Some("untrusted"));
        let text = fs::read_to_string(&file).unwrap();
        level(&user);
        assert_eq!(fs::read_to_string(&file).unwrap(), text);

        // 用户在 Codex 里选了信任，下次换回来。别的项目不动
        let lower = PathBuf::from(user.to_string_lossy().to_lowercase());
        let trusted = format!(
            "[projects.'{}']\ntrust_level = \"trusted\"\n\n[projects.'d:\\x']\ntrust_level = \"trusted\"\n",
            lower.display()
        );
        fs::write(&file, trusted).unwrap();
        assert_eq!(level(&lower).as_deref(), Some("untrusted"));
        assert_eq!(level(Path::new(r"d:\x")).as_deref(), Some("trusted"));
        fs::remove_dir_all(root).unwrap();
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
        // 界面的项目列表，和能写哪些文件夹，都是一段 JSON
        let json = |root: &Path| {
            let own = root.join(id).to_string_lossy().replace('\'', "''");
            format!(
                r#"["{}\\p", "{}/p", "D:\\x"]"#,
                own.replace('\\', r"\\"),
                own.replace('\\', "/")
            )
        };
        let global = new.join(".codex-global-state.sqlite");
        let old = json(&from);
        sqlite::run(
            &global,
            &format!("CREATE TABLE settings (key TEXT, value TEXT); INSERT INTO settings VALUES ('local-projects', '{old}')"),
        )
        .unwrap();
        run(&format!("ALTER TABLE threads ADD sandbox_policy TEXT; UPDATE threads SET sandbox_policy = '{old}'")).unwrap();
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
        let left = |file: &Path, table: &str, column: &str| {
            let sql = format!(
                "CREATE TEMP TABLE c (n CHECK (n = 0)); INSERT INTO c SELECT count(*) FROM {table} \
                 WHERE {column} <> '{}'",
                json(&to)
            );
            sqlite::run(file, &sql)
        };
        assert_eq!(left(&global, "settings", "value"), Ok(()));
        assert_eq!(left(&file, "threads", "sandbox_policy"), Ok(()));
        // 不是数据库的算失败，由调用方退回去
        fs::write(new.join("state_6.sqlite"), "x".repeat(4096)).unwrap();
        assert!(repath(&from, &to).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn moving_the_data_keeps_git_worktrees_connected() {
        let root = std::env::temp_dir().join(format!("ioswitch-tree-{}", std::process::id()));
        let (from, to) = (root.join("from"), root.join("to"));
        let id = "01234567";
        let git = |dir: &Path, args: &[&str]| {
            let mut git = std::process::Command::new("git");
            let git = git
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .arg("-C");
            let done = git.arg(dir).args(args).output().unwrap();
            let text = String::from_utf8_lossy(&done.stderr);
            assert!(done.status.success(), "{args:?} {text}");
            String::from_utf8(done.stdout).unwrap()
        };
        // 一个项目在账号目录里，一个在别处
        let inside = |root: &Path| root.join(id).join(r"Documents\ChatGPT\p");
        let outside = root.join("outside");
        let tree = |root: &Path, name: &str| home(root, id).join("worktrees").join(name).join("p");
        for (project, name) in [(&inside(&from), "a"), (&outside, "b")] {
            fs::create_dir_all(project).unwrap();
            git(project, &["init", "-q"]);
            git(project, &["commit", "-q", "--allow-empty", "-m", "x"]);
            let tree = tree(&from, name).to_string_lossy().into_owned();
            git(project, &["worktree", "add", "-q", &tree]);
        }
        fs::rename(&from, &to).unwrap();
        repath(&from, &to).unwrap();
        for (project, name) in [(&inside(&to), "a"), (&outside, "b")] {
            let tree = tree(&to, name);
            git(&tree, &["commit", "-q", "--allow-empty", "-m", "y"]);
            let known = git(project, &["worktree", "list", "--porcelain"]);
            let wanted = tree.to_string_lossy().replace('\\', "/");
            assert!(
                known.contains(&wanted) && !known.contains("prunable"),
                "{known}"
            );
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn moving_the_data_updates_projects_and_chat_records() {
        let root = std::env::temp_dir().join(format!("ioswitch-repath-{}", std::process::id()));
        let (from, to) = (root.join("from"), root.join("to there"));
        let id = "01234567";
        let new = home(&to, id);
        let chats = new.join(r"sessions\2026\12\27");
        let suggest = new.join(r"ambient-suggestions\x");
        let claude = to.join(id).join(r".claude\plugins");
        for dir in [&chats, &suggest, &new.join(r"plugins\a\b"), &claude] {
            fs::create_dir_all(dir).unwrap();
        }
        // 各种写法都有：普通的、JSON 里的、再套一层的、斜杠的、带前缀的、大小写不同的
        let text = |root: &Path| {
            let own = root.join(id).to_string_lossy().into_owned();
            let [two, four] = [2, 4].map(|n| own.replace('\\', &"\\".repeat(n)));
            let line = own.replace('\\', "/");
            format!("{own}\\Documents\n\"{two}\"\n{four}\\\\\\\\a\n<{line}/b>\n\\\\?\\{own}\\c\n")
        };
        // 别的文件夹不动，名字开头一样的也不动
        let other = format!(r"{}9\x D:\我的\{id}", from.join(id).display());
        let (before, after) = (text(&from) + &other, text(&to) + &other);
        let time = std::time::SystemTime::now() - Duration::from_secs(86_400);
        let files = [
            new.join(".codex-global-state.json"),
            new.join(".codex-global-state.json.bak"),
            new.join(r"plugins\a\b\.mcp.json"),
            suggest.join("ambient-suggestions.json"),
            chats.join("rollout-a.jsonl"),
            to.join(id).join(".claude/settings.json"),
            to.join(id).join(".claude/plugins/installed_plugins.json"),
        ];
        for file in &files {
            fs::write(file, &before).unwrap();
            let file = fs::File::options().write(true).open(file).unwrap();
            file.set_modified(time).unwrap();
        }
        let upper = chats.join("rollout-b.jsonl");
        fs::write(&upper, from.join(id).to_string_lossy().to_uppercase()).unwrap();
        // 压缩过的旧对话，和坏掉的
        let level = ruzstd::encoding::CompressionLevel::Fastest;
        let packed = chats.join("rollout-c.jsonl.zst");
        fs::write(
            &packed,
            ruzstd::encoding::compress_to_vec(before.as_bytes(), level),
        )
        .unwrap();
        let broken = chats.join("rollout-d.jsonl.zst");
        fs::write(&broken, &before).unwrap();
        let project = |root: &Path| {
            let own = root.join(id).to_string_lossy().into_owned();
            format!("[projects.'{own}\\p']\ntrust_level = \"trusted\"\n")
        };
        let config = new.join("config.toml");
        fs::write(&config, project(&from)).unwrap();

        repath(&from, &to).unwrap();
        for file in &files {
            assert_eq!(
                fs::read_to_string(file).unwrap(),
                after,
                "{}",
                file.display()
            );
            assert_eq!(file.metadata().unwrap().modified().unwrap(), time);
        }
        assert_eq!(
            fs::read_to_string(&upper).unwrap(),
            to.join(id).to_string_lossy()
        );
        let mut text = String::new();
        ruzstd::decoding::StreamingDecoder::new(&*fs::read(&packed).unwrap())
            .unwrap()
            .read_to_string(&mut text)
            .unwrap();
        assert_eq!(text, after);
        assert_eq!(fs::read_to_string(&broken).unwrap(), before);
        assert_eq!(fs::read_to_string(&config).unwrap(), project(&to));
        assert_eq!(fs::read_dir(&chats).unwrap().count(), 4, "留下了临时文件");

        // 搬不成要退回去时，再改回来
        fs::rename(&to, &from).unwrap();
        repath(&to, &from).unwrap();
        for file in &files {
            let file = from.join(id).join(file.strip_prefix(to.join(id)).unwrap());
            assert_eq!(fs::read_to_string(file).unwrap(), before);
        }
        fs::rename(&from, &to).unwrap();
        repath(&from, &to).unwrap();

        // 新位置里有引号，写进去配置会坏，那就不动
        let quoted = root.join("it's");
        fs::rename(&to, &quoted).unwrap();
        repath(&to, &quoted).unwrap();
        let config = fs::read_to_string(home(&quoted, id).join("config.toml")).unwrap();
        assert_eq!(config, project(&to));
        fs::remove_dir_all(root).unwrap();
    }
}
