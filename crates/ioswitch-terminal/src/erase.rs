//! 删掉账号的数据。里面常有指向别处的链接，例如项目的 `node_modules` 和 Windows 自己建的，
//! 只去掉链接，不动它们指向的内容。安装程序自带的 `RmDir /r` 会顺着链接删，所以卸载时也用这里的。

use std::{
    fs, io,
    path::{Path, PathBuf},
};
#[cfg(windows)]
use std::{
    thread,
    time::{Duration, Instant},
};

use serde_json::Value;

#[cfg(windows)]
use crate::cowork;

/// 放账号数据的文件夹，在用户目录下或用户自己选的位置里
pub const FOLDER: &str = ".ioswitch";
/// 单独开的 VS Code 的数据，也在用户目录下的那个里
const EDITOR: &str = "vscode";
/// 正在删的账号，编号后面加上它
pub const DELETING: &str = "deleting";
/// `ioswitch __erase <用户目录下的 .ioswitch> <profiles.json>`：卸载时勾了删除数据
pub const COMMAND: &str = "__erase";

/// 账号的编号，也是它的文件夹名
pub fn valid_id(id: &str) -> bool {
    id.len() == 8 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

/// 删掉整个文件夹。Windows 会在 Antigravity 的用户目录里建 `INetCache\Content.IE5` 这种链接，
/// 不让列出里面的内容，`remove_dir_all` 碰到就停下，登录数据会留在后面，所以要先单独去掉链接
pub fn delete(dir: &Path) -> io::Result<()> {
    fs::remove_dir_all(dir).or_else(|_| {
        unlink(dir)?;
        fs::remove_dir_all(dir)
    })
}

/// 去掉目录里的全部链接，不动它们指向的内容
fn unlink(dir: &Path) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let (path, kind) = {
            let entry = entry?;
            (entry.path(), entry.file_type()?)
        };
        if kind.is_symlink() {
            fs::remove_dir(&path).or_else(|_| fs::remove_file(&path))?;
        } else if kind.is_dir() {
            unlink(&path)?;
        }
    }
    Ok(())
}

/// 用户自己选的位置
fn moved(profiles: &Path) -> Option<PathBuf> {
    let saved: Value = serde_json::from_slice(&fs::read(profiles).ok()?).ok()?;
    let dir = PathBuf::from(saved.get("browsers_dir")?.as_str()?);
    (dir.is_absolute() && ours(&dir)).then_some(dir)
}

fn ours(dir: &Path) -> bool {
    dir.file_name().is_some_and(|name| name == FOLDER)
}

/// 不跟着链接过去的文件夹
fn is_folder(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(data) => Ok(data.is_dir()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// 全部账号的数据。用户目录下的整个删，自己选的位置里只删账号的文件夹；用户目录下的是链接时，
/// 是为了省 C 盘空间搬走的，和自己选的一样。有删不掉的也接着删别的，返回第一个错误。
///
/// 放 `profiles.json` 的文件夹由安装程序自己用 `RmDir /r` 删，先去掉里面的链接
pub fn accounts(home: &Path, profiles: &Path) -> io::Result<()> {
    if !home.is_absolute() || !ours(home) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut first = Ok(());
    let mut note = |result: io::Result<()>| {
        if first.is_ok() {
            first = result;
        }
    };
    let linked = fs::symlink_metadata(home).is_ok_and(|data| data.file_type().is_symlink());
    let chosen = moved(profiles).filter(|dir| dir != home);
    for dir in chosen.into_iter().chain(linked.then(|| home.into())) {
        for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            let id = path.file_stem().unwrap_or_default().to_string_lossy();
            let account = path.extension().is_none_or(|end| end == DELETING) && valid_id(&id);
            let editor = linked && dir == home && path.ends_with(EDITOR);
            if (account || editor) && is_folder(&path).unwrap_or(false) {
                note(delete(&path));
            }
        }
        // 只删得掉空的和链接
        let _ = fs::remove_dir(dir);
    }
    match is_folder(home) {
        Ok(true) => note(delete(home)),
        Ok(false) => {}
        Err(error) => note(Err(error)),
    }
    if let Some(data) = profiles.parent().filter(|dir| dir.is_dir()) {
        note(unlink(data));
    }
    first
}

/// 卸载时没删掉的
#[cfg(windows)]
#[derive(Debug, PartialEq, Eq)]
pub enum Left {
    Accounts,
    /// 只剩 Cowork 虚拟机的文件
    Machines,
}

/// 卸载时勾了删除数据：先删账号的数据，再删 Cowork 虚拟机的文件，那边看账号的数据没了才删。
/// `places` 是可能放着虚拟机的位置。虚拟机刚关掉时还占着文件，以后没有机会再删，所以最多等 `wait`
#[cfg(windows)]
pub fn everything(
    home: &Path,
    profiles: &Path,
    places: &[PathBuf],
    wait: Duration,
) -> Result<(), Left> {
    let accounts = accounts(home, profiles);
    let end = Instant::now() + wait;
    let machines = loop {
        let done = cowork::sweep(places);
        if done || Instant::now() >= end {
            break done;
        }
        thread::sleep(Duration::from_millis(500));
    };
    match (accounts, machines) {
        (Err(_), _) => Err(Left::Accounts),
        (Ok(()), false) => Err(Left::Machines),
        (Ok(()), true) => Ok(()),
    }
}

#[cfg(all(test, windows))]
mod tests {
    use std::process::Command;

    use super::*;

    fn link(at: &Path, to: &Path) {
        let done = Command::new("cmd")
            .args(["/d", "/c", "mklink", "/J"])
            .args([at, to])
            .output()
            .unwrap();
        assert!(done.status.success(), "{done:?}");
    }

    /// 卸载时账号的数据都删掉，链接指向的、用户放在旁边的都不动
    #[test]
    fn only_the_accounts_are_erased() {
        let root = std::env::temp_dir().join(format!("ioswitch-erase-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let file = |path: &str| {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "x").unwrap();
        };
        let (home, other) = (root.join(r"me\.ioswitch"), root.join(r"disk\.ioswitch"));
        for path in [
            r"me\.ioswitch\01234567\.codex\auth.json",
            r"me\.ioswitch\vscode\User\settings.json",
            r"me\keep.txt",
            r"disk\.ioswitch\89abcdef\.claude\.credentials.json",
            r"disk\.ioswitch\89abcde0.deleting\x",
            r"disk\.ioswitch\my files\keep.txt",
            r"project\node_modules\keep.txt",
        ] {
            file(path);
        }
        let project = root.join(r"project\node_modules");
        link(&home.join(r"01234567\node_modules"), &project);
        link(&other.join(r"89abcdef\node_modules"), &project);
        link(&other.join("76543210"), &project);
        let data = root.join("data");
        fs::create_dir(&data).unwrap();
        link(&data.join("link"), &project);
        let profiles = data.join("profiles.json");
        let save = |dir: &Path| {
            let text = serde_json::json!({ "browsers_dir": dir }).to_string();
            fs::write(&profiles, text).unwrap();
        };

        // 名字不对的不是我们的，不能删
        save(&root.join("me"));
        assert!(accounts(&root.join("me"), &profiles).is_err());
        accounts(&home, &profiles).unwrap();
        assert!(!home.exists() && root.join(r"me\keep.txt").exists());

        save(&other);
        accounts(&home, &profiles).unwrap();
        assert!(!other.join("89abcdef").exists() && !other.join("89abcde0.deleting").exists());
        assert!(other.join(r"my files\keep.txt").exists());
        assert!(project.join("keep.txt").exists(), "顺着链接删到了别处");
        assert!(!data.join("link").exists());
        fs::remove_dir(other.join("76543210")).unwrap();

        // 用户自己把 .ioswitch 搬到别的盘，原处留一个链接
        file(r"disk\.ioswitch\01234567\.codex\auth.json");
        file(r"disk\.ioswitch\vscode\User\settings.json");
        fs::remove_file(&profiles).unwrap();
        link(&home, &other);
        accounts(&home, &profiles).unwrap();
        assert!(fs::symlink_metadata(&home).is_err(), "链接留下了");
        assert!(!other.join("01234567").exists() && !other.join("vscode").exists());
        assert!(other.join(r"my files\keep.txt").exists());
        fs::remove_dir_all(root).unwrap();
    }

    /// 虚拟机的文件在账号数据外面，账号删掉后才跟着删，刚关掉还占着的等它放开。
    /// 平时的 Claude 和账号还在的不动
    #[test]
    fn machines_go_with_their_accounts() {
        use std::os::windows::fs::OpenOptionsExt;

        let root = std::env::temp_dir().join(format!("ioswitch-machines-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let (home, place) = (root.join(r"me\.ioswitch"), root.join("Roaming"));
        let kept = root.join(r"elsewhere\89abcdef\Claude-89abcdef");
        let data = home.join(r"01234567\Claude-01234567");
        for data in [&data, &kept] {
            fs::create_dir_all(data).unwrap();
            cowork::prepare(&place, data).unwrap();
            fs::write(data.join(r"vm_bundles\rootfs.vhdx"), "image").unwrap();
        }
        for usual in ["Claude", "Claude-3p", "Claude-00000000"] {
            let files = place.join(usual).join("vm_bundles");
            fs::create_dir_all(&files).unwrap();
            fs::write(files.join("rootfs.vhdx"), "image").unwrap();
        }
        let disk = |name: &str| place.join(name).join(r"vm_bundles\rootfs.vhdx");
        let hold = || {
            let mut file = fs::File::options();
            file.read(true).share_mode(0);
            file.open(disk("Claude-01234567")).unwrap()
        };
        let places = [place.clone(), root.join("nowhere")];
        let erase = |wait| everything(&home, &root.join("profiles.json"), &places, wait);

        let held = hold();
        assert_eq!(erase(Duration::ZERO), Err(Left::Machines));
        assert!(!home.exists() && disk("Claude-01234567").exists());
        let wait = thread::spawn(move || {
            thread::sleep(Duration::from_millis(700));
            drop(held);
        });
        assert_eq!(erase(Duration::from_secs(20)), Ok(()));
        wait.join().unwrap();
        assert!(!place.join("Claude-01234567").exists());
        for name in ["Claude-89abcdef", "Claude", "Claude-3p", "Claude-00000000"] {
            assert!(disk(name).exists(), "{name} 不该删");
        }
        fs::remove_dir_all(root).unwrap();
    }
}
