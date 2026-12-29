//! Cowork 的虚拟机文件放在哪。Claude 的后台服务只在固定的位置按窗口数据的文件夹名去找，找不到就
//! 启动不了虚拟机；那里面有链接，它也拒绝。所以文件放在它认的位置，账号的数据里留一个指过去的链接。
//! 登录和对话仍在账号自己的数据里。

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use crate::junction;

/// 窗口数据的文件夹名，后面是账号编号
pub const NAME: &str = "Claude-";
/// 虚拟机的文件都在窗口数据的这个文件夹里，有好几个 GB
const FILES: &str = "vm_bundles";
/// 记着是哪份窗口数据的，那份没了就能删
const OWNER: &str = "ioswitch.txt";

/// 商店安装包装的 Claude 用的位置
pub fn store() -> Option<PathBuf> {
    let local = PathBuf::from(std::env::var_os("LOCALAPPDATA")?);
    Some(local.join(r"Packages\Claude_pzs8sxrjxfjjc\LocalCache\Roaming"))
}

/// 另一种安装包用的位置
pub fn own() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(PathBuf::from)
}

/// `place` 是服务去找的位置，`data` 是账号的窗口数据。每次打开前都调用
pub fn prepare(place: &Path, data: &Path) -> io::Result<()> {
    let home = place.join(data.file_name().ok_or(io::ErrorKind::InvalidInput)?);
    let (files, link) = (home.join(FILES), data.join(FILES));
    fs::create_dir_all(&home)?;
    fs::write(home.join(OWNER), data.as_os_str().as_encoded_bytes())?;
    // 直接下载在这里的，服务从来没有用上过。搬不过去就重新下载
    if fs::symlink_metadata(&link).is_ok_and(|meta| meta.is_dir())
        && (files.exists() || fs::rename(&link, &files).is_err())
    {
        fs::remove_dir_all(&link)?;
    }
    fs::create_dir_all(&files)?;
    junction::point(&link, &files)
}

/// 窗口数据搬到了 `data`，名字没变
pub fn follow(places: &[PathBuf], data: &Path) {
    for place in places {
        let owner = data.file_name().map(|name| place.join(name).join(OWNER));
        if let Some(owner) = owner.filter(|file| file.is_file()) {
            let _ = fs::write(owner, data.as_os_str().as_encoded_bytes());
        }
    }
}

/// 删掉窗口数据已经没了的那些，返回是不是都删掉了。虚拟机关掉后一分钟内还占着文件，没删掉的下次再删
pub fn sweep(places: &[PathBuf]) -> bool {
    let mut done = true;
    for entry in places
        .iter()
        .flat_map(|place| fs::read_dir(place).into_iter().flatten().flatten())
    {
        let ours = entry.file_name().to_string_lossy().starts_with(NAME);
        if !ours || !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let home = entry.path();
        let Ok(owner) = fs::read_to_string(home.join(OWNER)) else {
            continue;
        };
        let owner = Path::new(&owner);
        // 放数据的盘可能只是没插上
        let drive = owner.ancestors().last().is_some_and(Path::is_dir);
        let gone =
            fs::symlink_metadata(owner).is_err_and(|error| error.kind() == io::ErrorKind::NotFound);
        if owner.is_absolute() && drive && gone {
            // 记号留到最后，不然下次认不出来
            let files = home.join(FILES);
            done &= (!files.exists() || fs::remove_dir_all(&files).is_ok())
                && fs::remove_dir_all(&home).is_ok();
        }
    }
    done
}

#[cfg(test)]
mod tests {
    use std::os::windows::fs::OpenOptionsExt;

    use super::*;

    struct Temp(PathBuf);

    impl Temp {
        fn new(name: &str) -> Self {
            let dir = format!("ioswitch cowork {name} 测试 {}", std::process::id());
            let dir = std::env::temp_dir().join(dir);
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn is_link(path: &Path) -> bool {
        fs::symlink_metadata(path).unwrap().file_type().is_symlink()
    }

    /// 服务从磁盘文件一路往上看到窗口数据的文件夹，有一个是链接就拒绝
    #[test]
    fn the_service_finds_plain_folders() {
        let temp = Temp::new("plain");
        let place = temp.0.join("place");
        let data = temp.0.join(r"01234567\Claude-01234567");
        // 以前下载在账号数据里的搬过去，不用重新下载
        let old = data.join(r"vm_bundles\claudevm.bundle");
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("rootfs.vhdx"), "image").unwrap();
        for _ in 0..2 {
            prepare(&place, &data).unwrap();
            let disk = place.join(r"Claude-01234567\vm_bundles\claudevm.bundle\rootfs.vhdx");
            assert_eq!(fs::read_to_string(&disk).unwrap(), "image");
            assert!(disk.ancestors().take(4).all(|path| !is_link(path)));
            assert!(is_link(&data.join(FILES)));
        }
        fs::write(old.join("sessiondata.vhdx"), "").unwrap();
        let seen = place.join(r"Claude-01234567\vm_bundles\claudevm.bundle\sessiondata.vhdx");
        assert!(seen.is_file());
        // 换了安装包，位置跟着变
        let other = temp.0.join("other");
        prepare(&other, &data).unwrap();
        fs::write(data.join(r"vm_bundles\new"), "").unwrap();
        assert!(other.join(r"Claude-01234567\vm_bundles\new").is_file());
    }

    /// 账号没了才删它的，不是 IOSwitch 建的不动
    #[test]
    fn only_files_of_removed_accounts_are_swept() {
        let temp = Temp::new("sweep");
        let places = [temp.0.join("place")];
        let data = |id: &str| temp.0.join(id).join(format!("Claude-{id}"));
        for id in ["01234567", "89abcdef", "00000000"] {
            prepare(&places[0], &data(id)).unwrap();
        }
        let usual = places[0].join(r"Claude-3p\vm_bundles");
        fs::create_dir_all(&usual).unwrap();
        fs::remove_dir_all(temp.0.join("01234567")).unwrap();
        // 搬了位置的
        fs::rename(temp.0.join("89abcdef"), temp.0.join("moved")).unwrap();
        follow(&places, &temp.0.join(r"moved\Claude-89abcdef"));
        // 虚拟机还没关完，占着文件
        let held = places[0].join(r"Claude-01234567\vm_bundles\rootfs.vhdx");
        fs::write(&held, "").unwrap();
        let open = fs::File::options()
            .read(true)
            .share_mode(0)
            .open(&held)
            .unwrap();
        assert!(!sweep(&places) && held.exists());
        drop(open);
        assert!(sweep(&places));
        assert!(!places[0].join("Claude-01234567").exists());
        assert!(places[0].join("Claude-89abcdef").exists());
        assert!(places[0].join("Claude-00000000").exists() && usual.exists());
    }
}
