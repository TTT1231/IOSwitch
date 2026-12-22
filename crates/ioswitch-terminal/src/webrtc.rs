//! Chrome 的 WebRTC 策略。Chrome 只认系统策略，写入要管理员确认。
//! 桌面端打开网页版前写，关掉「WebRTC 防护」或卸载时删；只删自己写的。

use std::{
    ffi::OsStr,
    io,
    os::windows::{ffi::OsStrExt, process::CommandExt},
    path::PathBuf,
    process::Command,
    ptr,
};

use windows_sys::Win32::{
    Foundation::{
        CloseHandle, ERROR_CANCELLED, ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_PATH_NOT_FOUND,
        WAIT_OBJECT_0,
    },
    System::{
        Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
        Registry::{
            HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW,
            RegGetValueW, RegSetKeyValueW,
        },
        Threading::{CREATE_NO_WINDOW, GetExitCodeProcess, WaitForSingleObject},
    },
    UI::{
        Shell::{SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW},
        WindowsAndMessaging::SW_HIDE,
    },
};

use crate::process::user_sid;

const NAME: &str = "WebRtcIPHandling";
const VALUE: &str = "disable_non_proxied_udp";
const CHROME: &str = r"SOFTWARE\Policies\Google\Chrome";
const OWNER: &str = r"Software\IOSwitch";
const OWNER_NAME: &str = "ChromeWebRtcPolicy";
/// reg.exe 只写一个值，正常一秒内结束
const REG_LIMIT_MS: u32 = 15_000;

fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain(Some(0)).collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Root {
    /// 整台电脑，优先于当前用户
    Machine,
    User,
}

impl Root {
    fn raw(self) -> HKEY {
        match self {
            Self::Machine => HKEY_LOCAL_MACHINE,
            Self::User => HKEY_CURRENT_USER,
        }
    }
}

/// 读一个文字值，不存在时为空
pub fn read_text(root: Root, key: &str, name: &str) -> io::Result<Option<String>> {
    let (key, name) = (wide(key), wide(name));
    let mut buffer = vec![0u16; 256];
    loop {
        let mut size = (buffer.len() * 2) as u32;
        // SAFETY: 名字以 0 结尾，缓冲区长度按字节如实传入
        let code = unsafe {
            RegGetValueW(
                root.raw(),
                key.as_ptr(),
                name.as_ptr(),
                RRF_RT_REG_SZ,
                ptr::null_mut(),
                buffer.as_mut_ptr().cast(),
                &mut size,
            )
        };
        match code {
            0 => {
                let len = buffer.iter().position(|c| *c == 0).unwrap_or(buffer.len());
                return Ok(Some(String::from_utf16_lossy(&buffer[..len])));
            }
            ERROR_MORE_DATA => buffer = vec![0; size as usize / 2 + 1],
            ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => return Ok(None),
            code => return Err(io::Error::from_raw_os_error(code as i32)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Missing,
    /// 已经是要的值，不管是谁写的
    Guarded,
    /// 被别的策略占用
    Taken,
}

#[derive(Debug)]
pub enum Problem {
    /// 用户取消了管理员确认
    Cancelled,
    Failed(io::Error),
}

impl From<io::Error> for Problem {
    fn from(error: io::Error) -> Self {
        Self::Failed(error)
    }
}

/// 策略写在哪里。测试换成普通的键，不碰真正的策略
#[derive(Clone, Debug)]
pub struct Policy {
    key: String,
    owner: String,
    /// 测试写的是普通键，不用管理员
    real: bool,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            key: CHROME.into(),
            owner: OWNER.into(),
            real: true,
        }
    }
}

impl Policy {
    /// 放在 `HKCU\<base>` 下面，只用于测试
    pub fn testing(base: &str) -> Self {
        Self {
            key: format!(r"{base}\Chrome"),
            owner: format!(r"{base}\Owner"),
            real: false,
        }
    }

    pub fn state(&self) -> io::Result<State> {
        let mut found = None;
        if self.real {
            found = read_text(Root::Machine, &self.key, NAME)?;
        }
        if found.is_none() {
            found = read_text(Root::User, &self.key, NAME)?;
        }
        Ok(match found.as_deref() {
            None => State::Missing,
            Some(VALUE) => State::Guarded,
            Some(_) => State::Taken,
        })
    }

    /// 没有策略时写入，并记下是自己写的。已有的策略不动
    pub fn enable(&self) -> Result<State, Problem> {
        if self.state()? != State::Missing {
            return Ok(self.state()?);
        }
        self.reg("add", &["/t", "REG_SZ", "/d", VALUE])?;
        let state = self.state()?;
        if state == State::Guarded {
            self.own(true)?;
        }
        Ok(state)
    }

    /// 删掉自己写的策略。不是自己写的，或者值被改过，都保留
    pub fn disable(&self) -> Result<(), Problem> {
        if read_text(Root::User, &self.owner, OWNER_NAME)?.is_none() {
            return Ok(());
        }
        if read_text(Root::User, &self.key, NAME)?.as_deref() == Some(VALUE) {
            self.reg("delete", &[])?;
            if read_text(Root::User, &self.key, NAME)?.is_some() {
                return Err(io::Error::other("策略没有删掉").into());
            }
        }
        Ok(self.own(false)?)
    }

    fn own(&self, on: bool) -> io::Result<()> {
        let (key, name) = (wide(&self.owner), wide(OWNER_NAME));
        // SAFETY: 名字和数据都以 0 结尾，长度按字节如实传入
        let code = unsafe {
            if on {
                let data = wide(VALUE);
                RegSetKeyValueW(
                    HKEY_CURRENT_USER,
                    key.as_ptr(),
                    name.as_ptr(),
                    REG_SZ,
                    data.as_ptr().cast(),
                    (data.len() * 2) as u32,
                )
            } else {
                RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr())
            }
        };
        match code {
            0 | ERROR_FILE_NOT_FOUND => Ok(()),
            code => Err(io::Error::from_raw_os_error(code as i32)),
        }
    }

    /// 用系统自带的 reg.exe 改策略。确认时输入的可能是另一个管理员账号，
    /// 所以写到当前用户的 SID 下，不写 HKCU
    fn reg(&self, action: &str, rest: &[&str]) -> Result<(), Problem> {
        let program = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or("C:\\Windows".into()))
            .join(r"System32\reg.exe");
        let key = if self.real {
            format!(r"HKU\{}\{}", user_sid()?, self.key)
        } else {
            format!(r"HKCU\{}", self.key)
        };
        let mut args = vec![action, &key, "/v", NAME];
        args.extend(rest);
        args.push("/f");
        let code = if self.real {
            // 参数里没有空格和引号以外的特殊字符，逐个加引号即可
            let line: Vec<String> = args.iter().map(|arg| format!("\"{arg}\"")).collect();
            elevated(&program, &line.join(" "))?
        } else {
            Command::new(&program)
                .args(&args)
                .creation_flags(CREATE_NO_WINDOW)
                .output()?
                .status
                .code()
                .unwrap_or(1) as u32
        };
        if code != 0 {
            return Err(io::Error::other(format!("reg.exe 退出码 {code}")).into());
        }
        Ok(())
    }
}

/// 请求管理员确认后运行，返回退出码
fn elevated(program: &std::path::Path, args: &str) -> Result<u32, Problem> {
    let (verb, file, args) = (wide("runas"), wide(program), wide(args));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: verb.as_ptr(),
        lpFile: file.as_ptr(),
        lpParameters: args.as_ptr(),
        nShow: SW_HIDE,
        ..Default::default()
    };
    // SAFETY: 字符串都以 0 结尾并活到调用结束；进程句柄只关闭一次
    unsafe {
        let com = CoInitializeEx(ptr::null(), COINIT_APARTMENTTHREADED as u32);
        let started = ShellExecuteExW(&mut info);
        let error = io::Error::last_os_error();
        if com >= 0 {
            CoUninitialize();
        }
        if started == 0 {
            return Err(if error.raw_os_error() == Some(ERROR_CANCELLED as i32) {
                Problem::Cancelled
            } else {
                error.into()
            });
        }
        if info.hProcess.is_null() {
            return Err(io::Error::other("没有启动 reg.exe").into());
        }
        let mut code = 1;
        let done = WaitForSingleObject(info.hProcess, REG_LIMIT_MS) == WAIT_OBJECT_0;
        if done {
            GetExitCodeProcess(info.hProcess, &mut code);
        }
        CloseHandle(info.hProcess);
        if !done {
            return Err(io::Error::from(io::ErrorKind::TimedOut).into());
        }
        Ok(code)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Area(String);

    impl Area {
        fn new(name: &str) -> (Self, Policy) {
            let base = format!(r"Software\IOSwitch-test-{}-{name}", std::process::id());
            let policy = Policy::testing(&base);
            (Self(base), policy)
        }

        fn reg(&self, args: &[&str]) {
            let status = Command::new("reg.exe").args(args).output().unwrap().status;
            assert!(status.success());
        }

        fn write(&self, value: &str) {
            let key = format!(r"HKCU\{}\Chrome", self.0);
            self.reg(&["add", &key, "/v", NAME, "/t", "REG_SZ", "/d", value, "/f"]);
        }
    }

    impl Drop for Area {
        fn drop(&mut self) {
            let _ = Command::new("reg.exe")
                .args(["delete", &format!(r"HKCU\{}", self.0), "/f"])
                .output();
        }
    }

    #[test]
    fn writes_once_and_removes_only_its_own() {
        let (_area, policy) = Area::new("own");
        assert_eq!(policy.state().unwrap(), State::Missing);
        assert_eq!(policy.enable().unwrap(), State::Guarded);
        assert_eq!(policy.enable().unwrap(), State::Guarded);
        policy.disable().unwrap();
        assert_eq!(policy.state().unwrap(), State::Missing);
    }

    #[test]
    fn keeps_policies_written_by_others() {
        let (area, policy) = Area::new("other");
        area.write(VALUE);
        assert_eq!(policy.enable().unwrap(), State::Guarded);
        policy.disable().unwrap();
        assert_eq!(policy.state().unwrap(), State::Guarded);
        area.write("default");
        assert_eq!(policy.enable().unwrap(), State::Taken);
        policy.disable().unwrap();
        assert_eq!(policy.state().unwrap(), State::Taken);
    }

    #[test]
    fn keeps_its_own_policy_after_someone_changed_it() {
        let (area, policy) = Area::new("changed");
        policy.enable().unwrap();
        area.write("default");
        policy.disable().unwrap();
        assert_eq!(policy.state().unwrap(), State::Taken);
    }
}
