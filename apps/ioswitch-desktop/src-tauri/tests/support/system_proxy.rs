//! 只给当前验收进程模拟已启用的 Windows 系统代理。
//! 所有值都写进新建的临时键，再把本进程的 HKCU 指向它。子进程不继承这个映射。

use std::{env, ffi::OsString, ptr};

use windows_sys::{
    Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_CREATED_NEW_KEY, REG_DWORD,
        REG_OPTION_VOLATILE, REG_SZ, RRF_RT_REG_DWORD, RegCloseKey, RegCreateKeyExW,
        RegDeleteTreeW, RegGetValueW, RegOverridePredefKey, RegSetValueExW,
    },
    w,
};

const SETTINGS: &str = r"Software\Microsoft\Windows\CurrentVersion\Internet Settings";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: 只持有 RegCreateKeyExW 成功返回的句柄。
        unsafe { RegCloseKey(self.0) };
    }
}

fn create(parent: HKEY, path: &str) -> Key {
    let mut key = ptr::null_mut();
    let mut disposition = 0;
    // SAFETY: 路径以 0 结尾，输出参数有效。绝不复用已有键。
    let result = unsafe {
        RegCreateKeyExW(
            parent,
            wide(path).as_ptr(),
            0,
            ptr::null(),
            REG_OPTION_VOLATILE,
            KEY_READ | KEY_WRITE,
            ptr::null(),
            &mut key,
            &mut disposition,
        )
    };
    assert_eq!(result, 0, "创建临时注册表键失败");
    let key = Key(key);
    assert_eq!(disposition, REG_CREATED_NEW_KEY);
    key
}

pub struct SystemProxy {
    root: Vec<u16>,
    original: Vec<(&'static str, Option<OsString>)>,
}

impl SystemProxy {
    pub fn enable(port: u16) -> Self {
        let name = format!(
            r"Software\IOSwitch-ProxyTest-{:016x}",
            getrandom::u64().unwrap()
        );
        let root = create(HKEY_CURRENT_USER, &name);
        let mut guard = Self {
            root: wide(&name),
            original: vec![],
        };
        let settings = create(root.0, SETTINGS);
        let address = format!("127.0.0.1:{port}");
        let server = wide(&address);
        // SAFETY: 两次写入都限定在临时键的句柄下。长度按字节，字符串含结束符。
        unsafe {
            assert_eq!(
                RegSetValueExW(
                    settings.0,
                    w!("ProxyEnable"),
                    0,
                    REG_DWORD,
                    1u32.to_le_bytes().as_ptr(),
                    4,
                ),
                0
            );
            assert_eq!(
                RegSetValueExW(
                    settings.0,
                    w!("ProxyServer"),
                    0,
                    REG_SZ,
                    server.as_ptr().cast(),
                    size_of_val(server.as_slice()) as u32,
                ),
                0
            );
            assert_eq!(RegOverridePredefKey(HKEY_CURRENT_USER, root.0), 0);
        }

        // 同时让启动方带着别的代理。受管命令必须覆盖这些值。
        let url = format!("http://{address}");
        for (key, value) in [
            ("http_proxy", url.as_str()),
            ("https_proxy", &url),
            ("all_proxy", &url),
            ("no_proxy", "localhost,127.0.0.1"),
        ] {
            guard.original.push((key, env::var_os(key)));
            // SAFETY: Windows 验收每个用例一个进程，尚未启动桌面后端。
            unsafe { env::set_var(key, value) };
        }
        guard
    }

    // 通过和桌面端相同的 HKCU 入口回读。只查 ProxyServer 分不出代理是否启用。
    pub fn assert_enabled(&self) {
        let mut enabled = 0u32;
        let mut size = size_of_val(&enabled) as u32;
        // SAFETY: 两个名称均以 0 结尾，输出缓冲区为一个 DWORD。
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                wide(SETTINGS).as_ptr(),
                w!("ProxyEnable"),
                RRF_RT_REG_DWORD,
                ptr::null_mut(),
                (&raw mut enabled).cast(),
                &mut size,
            )
        };
        assert_eq!((status, enabled), (0, 1), "模拟系统代理未启用");
    }
}

impl Drop for SystemProxy {
    fn drop(&mut self) {
        // SAFETY: 后端已经停止。还原本进程的映射，只删除本次独占的新键。
        unsafe {
            for (key, value) in &self.original {
                match value {
                    Some(value) => env::set_var(key, value),
                    None => env::remove_var(key),
                }
            }
            let restored = RegOverridePredefKey(HKEY_CURRENT_USER, ptr::null_mut());
            let removed = RegDeleteTreeW(HKEY_CURRENT_USER, self.root.as_ptr());
            if !std::thread::panicking() {
                assert_eq!((restored, removed), (0, 0), "清理模拟系统代理失败");
            }
        }
    }
}
