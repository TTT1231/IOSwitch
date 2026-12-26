//! Codex 在 Windows 上用 PATH 里的第一个 `pwsh` 执行命令。微软商店版的在它不要管理员的沙箱里
//! 启动不了（`CreateProcessAsUserW failed: 5`），而受管终端里只能用这种沙箱，另一种断网保护管不到。
//! 所以第一个是商店版时，把 `cli/codex` 放到 PATH 前面：换成能用的，再启动用户原来的 codex。
//! 只改 Codex 自己看到的 PATH，用户敲 `pwsh` 还是原来的。
//! 这里只算用什么，不启动进程；命令行的 `codex` 模块负责执行。

use std::{
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
};

use crate::{env::value, ssh::other_dirs};

pub const NAME: &str = "codex";
/// ChatGPT 桌面应用自带的，在用户目录下
const BUNDLED: &str = r".cache\codex-runtimes\codex-primary-runtime\dependencies\native\powershell";

/// `cli/codex`，和 ioswitch.exe 放在一起
pub fn dir(cli: &Path) -> PathBuf {
    cli.with_file_name(NAME)
}

/// 用户自己的 codex：PATH 里除了 `skip` 之外的第一个，和要加在前面的参数。
/// npm 装的直接用 node 启动，经过 cmd 会改坏带换行和引号的参数
pub fn find(path: &OsStr, skip: &Path) -> Option<(PathBuf, Vec<OsString>)> {
    let node = |dir: &Path| {
        let own = Some(dir.join("node.exe")).filter(|file| file.is_file());
        own.or_else(|| crate::ssh::find("node", path, skip))
    };
    other_dirs(path, skip).find_map(|dir| {
        let program = dir.join("codex.exe");
        if program.is_file() {
            return Some((program, vec![]));
        }
        let script = dir.join("codex.cmd");
        if !script.is_file() {
            return None;
        }
        let main = dir.join(r"node_modules\@openai\codex\bin\codex.js");
        match node(&dir).filter(|_| main.is_file()) {
            Some(node) => Some((node, vec![main.into()])),
            None => Some((script, vec![])),
        }
    })
}

/// 微软商店装的程序放在这里，里面是一种特殊的链接，不能用 `is_file` 查
fn store(dir: &Path) -> bool {
    dir.components()
        .any(|part| part.as_os_str().eq_ignore_ascii_case("WindowsApps"))
}

fn has_pwsh(dir: &Path) -> bool {
    dir.is_absolute() && dir.join("pwsh.exe").symlink_metadata().is_ok()
}

/// Codex 该用的 PATH。第一个 `pwsh` 不是商店版时为空，不用改
pub fn path(env: &[(OsString, OsString)]) -> Option<OsString> {
    let dirs: Vec<_> = std::env::split_paths(value(env, "PATH")).collect();
    if !dirs
        .iter()
        .find(|dir| has_pwsh(dir))
        .is_some_and(|dir| store(dir))
    {
        return None;
    }
    let known = [("ProgramFiles", r"PowerShell\7"), ("USERPROFILE", BUNDLED)]
        .map(|(name, rest)| Path::new(value(env, name)).join(rest));
    let good = dirs.iter().chain(&known);
    let good = good.filter(|dir| !store(dir)).find(|dir| has_pwsh(dir));
    let dirs: Vec<_> = match good.cloned() {
        Some(good) => std::iter::once(good).chain(dirs).collect(),
        // 一个都没有时藏起商店版，Codex 会改用系统自带的
        None => dirs
            .into_iter()
            .filter(|dir| !(store(dir) && has_pwsh(dir)))
            .collect(),
    };
    std::env::join_paths(dirs).ok()
}

/// 装了 Codex，又会用到商店版时，才把 `cli/codex` 放到 PATH 最前
pub fn attach(env: &mut Vec<(OsString, OsString)>, dir: &Path) {
    let old = value(env, "PATH").to_owned();
    if !dir.join("codex.exe").is_file()
        || std::env::split_paths(&old).any(|item| item == dir)
        || path(env).is_none()
        || find(&old, dir).is_none()
    {
        return;
    }
    let mut front = dir.as_os_str().to_owned();
    front.push(";");
    front.push(old);
    env.retain(|(key, _)| !key.eq_ignore_ascii_case("PATH"));
    env.push(("PATH".into(), front));
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn store_powershell_is_replaced_for_codex_only() {
        let root = std::env::temp_dir().join(format!("ioswitch-pwsh-{}", std::process::id()));
        let file = |path: &str| {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "").unwrap();
        };
        let dir = |name: &str| root.join(name);
        let [apps, npm, own, files] = [r"Microsoft\WindowsApps", "npm", "codex", "files"].map(dir);
        file(r"Microsoft\WindowsApps\pwsh.exe");
        file(r"npm\codex.cmd");
        file(r"codex\codex.exe");
        let env = |dirs: &[&PathBuf]| -> Vec<(OsString, OsString)> {
            vec![
                ("Path".into(), std::env::join_paths(dirs).unwrap()),
                ("ProgramFiles".into(), files.clone().into()),
                ("USERPROFILE".into(), dir("home").into()),
            ]
        };
        let first = |env: &[(OsString, OsString)]| {
            let path = path(env).unwrap();
            std::env::split_paths(&path).collect::<Vec<_>>()
        };
        let mut now = env(&[&apps, &npm]);
        // 只有商店版，藏起来
        assert_eq!(first(&now), std::slice::from_ref(&npm));
        // ChatGPT 自带的，再是安装包装的，再是 PATH 里靠后的
        file(&format!(r"home\{BUNDLED}\pwsh.exe"));
        assert_eq!(
            first(&now),
            [dir("home").join(BUNDLED), apps.clone(), npm.clone()]
        );
        file(r"files\PowerShell\7\pwsh.exe");
        assert_eq!(first(&now)[0], files.join(r"PowerShell\7"));
        file(r"zip\pwsh.exe");
        let zip = dir("zip");
        assert_eq!(first(&env(&[&apps, &zip]))[0], zip);
        assert!(path(&env(&[&zip, &apps])).is_none(), "本来就能用的不改");

        attach(&mut now, &own);
        let shown = value(&now, "PATH").to_owned();
        assert_eq!(shown, std::env::join_paths([&own, &apps, &npm]).unwrap());
        attach(&mut now, &own);
        assert_eq!(value(&now, "PATH"), shown, "放了两次");
        for mut other in [env(&[&zip, &apps, &npm]), env(&[&apps])] {
            let before = other.clone();
            attach(&mut other, &own);
            assert_eq!(other, before, "用不着时不放");
        }

        let found = |dirs: &[&PathBuf]| find(&std::env::join_paths(dirs).unwrap(), &own);
        let script = (npm.join("codex.cmd"), vec![]);
        assert_eq!(found(&[&own, &npm]), Some(script));
        file(r"npm\node_modules\@openai\codex\bin\codex.js");
        file(r"node\node.exe");
        let main = npm.join(r"node_modules\@openai\codex\bin\codex.js");
        let node = dir("node");
        assert_eq!(
            found(&[&own, &npm, &node]),
            Some((node.join("node.exe"), vec![main.into()]))
        );
        fs::remove_dir_all(root).unwrap();
    }
}
