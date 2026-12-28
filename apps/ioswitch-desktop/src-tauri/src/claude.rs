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
    env::{CLAUDE_HOME, proxy_url},
    links,
    process::{self, Entry, Process, same_file},
    vscode,
};
use serde_json::{Map, Value, json};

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
    let next = vscode::include(&text, "claudeMdExcludes", &format!("{own}/.claude/**"));
    // 桌面应用里的换掉了，见 `local`。Code 页里运行的命令还用原来的，不然找不到装在里面的程序和缓存
    let next = match std::env::var("LOCALAPPDATA") {
        Ok(local) => next.and_then(|text| vscode::set_variable(&text, "LOCALAPPDATA", &local)),
        Err(_) => next,
    };
    match next {
        Some(next) if next != text => {
            let temp = file.with_extension("json.ioswitch");
            fs::write(&temp, next)?;
            fs::rename(temp, file)
        }
        _ => Ok(()),
    }
}

/// 桌面应用从 `%LOCALAPPDATA%\Claude-3p` 读本机配置，全电脑共用，只能换掉这个变量才能每个账号一份。
/// `account` 是账号自己的目录
pub(crate) fn local(account: &Path) -> PathBuf {
    account.join("Local")
}

/// 把桌面应用和 Cowork 的虚拟机都固定到档案的代理。虚拟机由 Claude 的后台服务代为联网，
/// 不认 `--proxy-server` 和环境变量，不设就跟着 Windows 的系统代理走。
/// 官方文档：<https://claude.com/docs/third-party/claude-desktop/network-proxy.md>
pub(crate) fn pin_proxy(local: &Path, port: u16) -> io::Result<()> {
    const OURS: &str = "00000000-0000-4000-8000-000000000001";
    let dir = local.join(r"Claude-3p\configLibrary");
    fs::create_dir_all(&dir)?;
    let read = |file: &Path| -> Map<String, Value> {
        let text = fs::read_to_string(file).unwrap_or_default();
        serde_json::from_str(&text).unwrap_or_default()
    };
    let write = |file: &Path, value: Value| {
        let next = file.with_extension("json.ioswitch");
        fs::write(&next, value.to_string())?;
        fs::rename(next, file)
    };
    // 用户在它的设置窗口里存过的，只改代理这一项
    let index = dir.join("_meta.json");
    let used = read(&index)
        .get("appliedId")
        .and_then(Value::as_str)
        .filter(|id| id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-'))
        .map(|id| dir.join(id).with_extension("json"))
        .filter(|file| file.is_file());
    let file = match used {
        Some(file) => file,
        None => {
            let entry = json!({ "id": OURS, "name": "IOSwitch" });
            write(&index, json!({ "appliedId": OURS, "entries": [entry] }))?;
            dir.join(OURS).with_extension("json")
        }
    };
    let mut all = read(&file);
    all.remove("egressProxyPacUrl");
    all.insert("egressProxyUrl".into(), proxy_url(port).into());
    // 更新由 Windows 的系统服务下载，不带断网标记，也不走上面的代理，会用真实 IP 连 Claude 的下载服务器
    all.insert("disableAutoUpdates".into(), true.into());
    write(&file, all.into())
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

    /// 终端打开时的 `CLAUDE_CONFIG_DIR`，给不经过 `cli/claude` 又没拦住的用。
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_app_is_pinned_to_the_profile() {
        let local = std::env::temp_dir().join(format!("ioswitch-pin-{}", std::process::id()));
        let dir = local.join(r"Claude-3p\configLibrary");
        let read = |file: &str| -> Value {
            serde_json::from_slice(&fs::read(dir.join(file)).unwrap()).unwrap()
        };
        let used = || {
            let id = read("_meta.json")["appliedId"].as_str().unwrap().to_owned();
            read(&format!("{id}.json"))
        };
        for port in [7890, 7891] {
            pin_proxy(&local, port).unwrap();
            let url = format!("http://127.0.0.1:{port}");
            let wanted = json!({ "egressProxyUrl": url, "disableAutoUpdates": true });
            assert_eq!(used(), wanted);
        }
        // 用户自己存过的配置留着
        let own = "11111111-2222-3333-4444-555555555555";
        let index = json!({ "appliedId": own, "entries": [{ "id": own, "name": "我的" }] });
        fs::write(dir.join("_meta.json"), index.to_string()).unwrap();
        let mine = json!({ "egressProxyPacUrl": "x", "disableAutoUpdates": false, "a": 1 });
        fs::write(dir.join(format!("{own}.json")), mine.to_string()).unwrap();
        pin_proxy(&local, 7892).unwrap();
        assert_eq!(read("_meta.json"), index);
        let url = "http://127.0.0.1:7892";
        let wanted = json!({ "a": 1, "disableAutoUpdates": true, "egressProxyUrl": url });
        assert_eq!(used(), wanted);
        fs::remove_dir_all(local).unwrap();
    }
}
