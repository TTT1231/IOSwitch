//! 别的软件或公司给 Claude 桌面应用设的策略。它优先于本机配置：设了代理，甚至只设了更新，
//! [`crate::claude::pin_proxy`] 写的代理就不算了，Cowork 的虚拟机会走到别处。
//! 官方文档：<https://claude.com/docs/third-party/claude-desktop/mdm.md>

use std::{io, ptr};

use windows_sys::Win32::{
    Foundation::{
        ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS, ERROR_PATH_NOT_FOUND,
    },
    System::Registry::{
        HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, RegCloseKey, RegEnumValueW,
        RegOpenKeyExW,
    },
};

const CLAUDE: &str = r"SOFTWARE\Policies\Claude";

/// 整台电脑和当前用户的策略里设了哪些项
pub(super) fn claude() -> io::Result<Vec<String>> {
    let mut names = names(HKEY_LOCAL_MACHINE, CLAUDE)?;
    names.extend(self::names(HKEY_CURRENT_USER, CLAUDE)?);
    Ok(names)
}

/// 能不能打开。哪些项无害会随 Claude 的版本变，所以有一项就不打开
pub(super) fn check(found: io::Result<Vec<String>>) -> Result<(), &'static str> {
    let Ok(names) = found else {
        return Err("没能检查 Claude 桌面应用的代理，没有打开，请重试");
    };
    if names.is_empty() {
        return Ok(());
    }
    let proxy = |name: &String| name.to_ascii_lowercase().starts_with("egressproxy");
    Err(match names.iter().any(proxy) {
        true => "别的软件改了 Claude 桌面应用的代理，没有打开。请先退出那个软件再试",
        false => "别的软件改了 Claude 桌面应用的设置，没有打开。请先退出那个软件再试",
    })
}

/// 这个键下面有哪些值，不看子键。没有这个键时为空
fn names(root: HKEY, path: &str) -> io::Result<Vec<String>> {
    let failed = |code: u32| Err(io::Error::from_raw_os_error(code as i32));
    let path: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
    let mut key = ptr::null_mut();
    // SAFETY: 路径以 0 结尾，输出指针有效
    match unsafe { RegOpenKeyExW(root, path.as_ptr(), 0, KEY_READ, &mut key) } {
        0 => {}
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => return Ok(vec![]),
        code => return failed(code),
    }
    let mut found = vec![];
    // 值的名字最长 16383 个字符
    let mut name = vec![0u16; 16384];
    let result = loop {
        let mut len = name.len() as u32;
        // SAFETY: 键已打开，缓冲区长度如实传入，不读值的内容
        let code = unsafe {
            RegEnumValueW(
                key,
                found.len() as u32,
                name.as_mut_ptr(),
                &mut len,
                ptr::null(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        match code {
            0 | ERROR_MORE_DATA => found.push(String::from_utf16_lossy(&name[..len as usize])),
            ERROR_NO_MORE_ITEMS => break Ok(found),
            code => break failed(code),
        }
    };
    // SAFETY: 只关闭一次
    unsafe { RegCloseKey(key) };
    result
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;

    #[test]
    fn any_policy_keeps_the_app_closed() {
        let set = |names: &[&str]| check(Ok(names.iter().map(|name| (*name).into()).collect()));
        assert_eq!(set(&[]), Ok(()));
        for proxy in ["egressProxyUrl", "egressProxyPacUrl"] {
            assert!(
                set(&["disableAutoUpdates", proxy])
                    .unwrap_err()
                    .contains("的代理")
            );
        }
        // 只设了更新，本机配置里的代理也不算了
        assert!(set(&["disableAutoUpdates"]).unwrap_err().contains("的设置"));
        assert!(check(Err(io::Error::other("x"))).is_err());
    }

    #[test]
    fn values_are_listed_without_subkeys() {
        let key = format!(r"Software\IOSwitch-test-policy-{}", std::process::id());
        let reg = |args: &[&str]| {
            let full = format!(r"HKCU\{key}");
            let mut done = Command::new("reg.exe");
            done.arg(args[0]).arg(full).args(&args[1..]);
            assert!(done.output().unwrap().status.success(), "{args:?}");
        };
        let found = || names(HKEY_CURRENT_USER, &key).unwrap();
        assert!(found().is_empty(), "没有这个键");
        reg(&[
            "add",
            "/v",
            "egressProxyUrl",
            "/d",
            "http://127.0.0.1:1",
            "/f",
        ]);
        reg(&[
            "add",
            "/v",
            "disableAutoUpdates",
            "/t",
            "REG_DWORD",
            "/d",
            "1",
            "/f",
        ]);
        let mut all = found();
        all.sort();
        assert_eq!(all, ["disableAutoUpdates", "egressProxyUrl"]);
        reg(&["delete", "/f"]);
    }
}
