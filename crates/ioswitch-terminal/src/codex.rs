//! 让 IOSwitch 以外的终端也用某个账号的 Codex 数据：写当前用户的 `CODEX_HOME`。
//! 写之前记下原来的，取消、删除账号和卸载时换回去；用户后来自己改过的不动。

use std::{io, sync::mpsc, thread, time::Duration};

use windows_sys::Win32::{
    Foundation::{ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_PATH_NOT_FOUND},
    System::Registry::{
        HKEY_CURRENT_USER, REG_EXPAND_SZ, REG_SZ, RRF_NOEXPAND, RRF_RT_REG_EXPAND_SZ,
        RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
    },
    UI::WindowsAndMessaging::{
        HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTINGCHANGE,
    },
};

use crate::env::CODEX_HOME;

/// 自己写的值。现在的值还和它一样，才算是自己写的
const OURS: &str = "CodexHome";
/// 用户原来的值，原来没有时不存在
const BEFORE: &str = "CodexHomeBefore";

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

/// 注册表里的一个文字值。`%VAR%` 原样保留，类型也要还原
#[derive(Clone, Debug, PartialEq, Eq)]
struct Text {
    value: String,
    kind: u32,
}

/// 变量和记录存在哪里
#[derive(Clone, Debug)]
pub struct Outside {
    environment: String,
    owner: String,
}

impl Default for Outside {
    fn default() -> Self {
        Self {
            environment: "Environment".into(),
            owner: r"Software\IOSwitch".into(),
        }
    }
}

impl Outside {
    /// 放在 `HKCU\<base>` 下面，只用于测试，不碰真正的环境变量
    pub fn testing(base: &str) -> Self {
        Self {
            environment: format!(r"{base}\Environment"),
            owner: format!(r"{base}\Owner"),
        }
    }

    /// 正在生效的、由自己写的目录。没写过，或用户后来改了，都为空
    pub fn current(&self) -> io::Result<Option<String>> {
        let Some(ours) = read(&self.owner, OURS)? else {
            return Ok(None);
        };
        let now = read(&self.environment, CODEX_HOME)?;
        Ok(now
            .filter(|now| now.value == ours.value)
            .map(|now| now.value))
    }

    /// 换成 `dir`。先记再写：中途断了，恢复时发现值对不上，什么也不动
    pub fn set(&self, dir: &str) -> io::Result<()> {
        // 已经是自己写的，原来的值早就记下了
        if self.current()?.is_none() {
            let before = read(&self.environment, CODEX_HOME)?;
            write(&self.owner, BEFORE, before.as_ref())?;
        }
        let ours = Text {
            value: dir.into(),
            kind: REG_SZ,
        };
        write(&self.owner, OURS, Some(&ours))?;
        write(&self.environment, CODEX_HOME, Some(&ours))?;
        announce();
        Ok(())
    }

    /// 换回原来的
    pub fn restore(&self) -> io::Result<()> {
        if self.current()?.is_some() {
            let before = read(&self.owner, BEFORE)?;
            write(&self.environment, CODEX_HOME, before.as_ref())?;
            announce();
        }
        write(&self.owner, OURS, None)?;
        write(&self.owner, BEFORE, None)
    }
}

fn read(key: &str, name: &str) -> io::Result<Option<Text>> {
    let (key, name) = (wide(key), wide(name));
    let mut buffer = vec![0u16; 512];
    loop {
        let mut kind = 0;
        let mut size = (buffer.len() * 2) as u32;
        // SAFETY: 名字以 0 结尾，缓冲区长度按字节如实传入
        let code = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND,
                &mut kind,
                buffer.as_mut_ptr().cast(),
                &mut size,
            )
        };
        match code {
            0 => {
                let len = buffer.iter().position(|c| *c == 0).unwrap_or(buffer.len());
                return Ok(Some(Text {
                    value: String::from_utf16_lossy(&buffer[..len]),
                    kind,
                }));
            }
            ERROR_MORE_DATA => buffer = vec![0; size as usize / 2 + 1],
            ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => return Ok(None),
            code => return Err(io::Error::from_raw_os_error(code as i32)),
        }
    }
}

/// 没给值就删掉
fn write(key: &str, name: &str, text: Option<&Text>) -> io::Result<()> {
    let (key, name) = (wide(key), wide(name));
    // SAFETY: 名字和数据都以 0 结尾，长度按字节如实传入
    let code = unsafe {
        match text {
            Some(Text { value, kind }) => {
                let data = wide(value);
                RegSetKeyValueW(
                    HKEY_CURRENT_USER,
                    key.as_ptr(),
                    name.as_ptr(),
                    if *kind == REG_EXPAND_SZ {
                        REG_EXPAND_SZ
                    } else {
                        REG_SZ
                    },
                    data.as_ptr().cast(),
                    (data.len() * 2) as u32,
                )
            }
            None => RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr()),
        }
    };
    match code {
        0 => Ok(()),
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND if text.is_none() => Ok(()),
        code => Err(io::Error::from_raw_os_error(code as i32)),
    }
}

/// 通知资源管理器等程序，之后新开的终端才用得上。在别的线程里发：有窗口不响应时不一直等
fn announce() {
    let (sent, done) = mpsc::channel();
    thread::spawn(move || {
        let area = wide("Environment");
        let mut result = 0;
        // SAFETY: 字符串以 0 结尾，在调用期间有效
        unsafe {
            SendMessageTimeoutW(
                HWND_BROADCAST,
                WM_SETTINGCHANGE,
                0,
                area.as_ptr() as isize,
                SMTO_ABORTIFHUNG,
                100,
                &mut result,
            )
        };
        let _ = sent.send(());
    });
    let _ = done.recv_timeout(Duration::from_secs(1));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 测试用的键，用完删掉
    struct Temp(String, Outside);

    impl Temp {
        fn new(name: &str) -> Self {
            let base = format!(
                r"Software\IOSwitch-test-codex-{}-{name}",
                std::process::id()
            );
            let outside = Outside::testing(&base);
            Self(base, outside)
        }

        fn value(&self) -> Option<Text> {
            read(&self.1.environment, CODEX_HOME).unwrap()
        }

        fn user_sets(&self, value: &str, kind: u32) -> Text {
            let text = Text {
                value: value.into(),
                kind,
            };
            write(&self.1.environment, CODEX_HOME, Some(&text)).unwrap();
            text
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            use windows_sys::Win32::System::Registry::RegDeleteTreeW;
            // SAFETY: 名字以 0 结尾
            unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, wide(&self.0).as_ptr()) };
        }
    }

    #[test]
    fn nothing_before_leaves_nothing_after() {
        let key = Temp::new("empty");
        assert_eq!(key.1.current().unwrap(), None);
        key.1.restore().unwrap();
        key.1.set(r"C:\账号\a").unwrap();
        assert_eq!(key.1.current().unwrap().as_deref(), Some(r"C:\账号\a"));
        key.1.set(r"C:\账号\b").unwrap();
        assert_eq!(key.value().unwrap().value, r"C:\账号\b");
        key.1.restore().unwrap();
        assert_eq!(key.value(), None);
        assert_eq!(read(&key.1.owner, OURS).unwrap(), None);
    }

    /// 换过几个账号，恢复的仍是用户最早的值，`%VAR%` 和类型都不变
    #[test]
    fn the_original_value_comes_back_unchanged() {
        let key = Temp::new("before");
        let before = key.user_sets(r"%USERPROFILE%\codex", REG_EXPAND_SZ);
        key.1.set("a").unwrap();
        key.1.set("b").unwrap();
        key.1.restore().unwrap();
        assert_eq!(key.value(), Some(before));
    }

    /// 用户后来自己改过的不覆盖。再次勾选时，恢复的是用户改后的值
    #[test]
    fn later_changes_by_the_user_are_kept() {
        let key = Temp::new("changed");
        key.user_sets("old", REG_SZ);
        key.1.set("a").unwrap();
        let mine = key.user_sets("mine", REG_SZ);
        assert_eq!(key.1.current().unwrap(), None);
        key.1.restore().unwrap();
        assert_eq!(key.value(), Some(mine.clone()));
        key.1.set("b").unwrap();
        key.1.restore().unwrap();
        assert_eq!(key.value(), Some(mine));
        // 用户删掉的也算改过
        key.1.set("c").unwrap();
        write(&key.1.environment, CODEX_HOME, None).unwrap();
        key.1.restore().unwrap();
        assert_eq!(key.value(), None);
    }
}
