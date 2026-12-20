//! `ioswitch __inuse <文件>`：更新和卸载前，安装程序用临时目录里的维护副本查询旧 CLI 是否还在用。
//! 按文件的确切路径问 Restart Manager，不按进程名结束任何程序。
//! 退出码：0 没有被占用，3 被占用，1 查询失败。

use std::{ffi::OsString, process::ExitCode, ptr};

use windows_sys::Win32::{
    Foundation::{ERROR_MORE_DATA, ERROR_SUCCESS},
    System::RestartManager::{
        CCH_RM_SESSION_KEY, RM_PROCESS_INFO, RmEndSession, RmGetList, RmRegisterResources,
        RmStartSession,
    },
};

pub const IN_USE: u8 = 3;

/// 占用这个文件的进程号
pub fn holders(path: &std::path::Path) -> std::io::Result<Vec<u32>> {
    let mut session = 0;
    let mut key = [0u16; CCH_RM_SESSION_KEY as usize + 1];
    // SAFETY: 输出缓冲区长度符合要求
    let code = unsafe { RmStartSession(&mut session, 0, key.as_mut_ptr()) };
    if code != ERROR_SUCCESS {
        return Err(std::io::Error::from_raw_os_error(code as i32));
    }
    let result = (|| {
        let file: Vec<u16> = path.as_os_str().encode_wide_null();
        let files = [file.as_ptr()];
        // SAFETY: 只登记一个以 0 结尾的路径
        let code = unsafe {
            RmRegisterResources(session, 1, files.as_ptr(), 0, ptr::null(), 0, ptr::null())
        };
        if code != ERROR_SUCCESS {
            return Err(std::io::Error::from_raw_os_error(code as i32));
        }
        let mut infos: Vec<RM_PROCESS_INFO> = vec![];
        loop {
            let mut needed = 0;
            let mut count = infos.len() as u32;
            let mut reasons = 0;
            // SAFETY: 缓冲区长度如实传入
            let code = unsafe {
                RmGetList(
                    session,
                    &mut needed,
                    &mut count,
                    if infos.is_empty() {
                        ptr::null_mut()
                    } else {
                        infos.as_mut_ptr()
                    },
                    &mut reasons,
                )
            };
            if code == ERROR_SUCCESS {
                return Ok(infos[..count as usize]
                    .iter()
                    .map(|info| info.Process.dwProcessId)
                    .collect());
            }
            if code != ERROR_MORE_DATA {
                return Err(std::io::Error::from_raw_os_error(code as i32));
            }
            // SAFETY: RM_PROCESS_INFO 全零是有效值
            infos = vec![unsafe { std::mem::zeroed() }; needed as usize + 1];
        }
    })();
    // SAFETY: 结束本次会话
    unsafe { RmEndSession(session) };
    result
}

trait EncodeWideNull {
    fn encode_wide_null(&self) -> Vec<u16>;
}

impl EncodeWideNull for std::ffi::OsStr {
    fn encode_wide_null(&self) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        self.encode_wide().chain(Some(0)).collect()
    }
}

pub fn run(args: &[OsString]) -> ExitCode {
    let Some(path) = args.first() else {
        return ExitCode::from(2);
    };
    match holders(std::path::Path::new(path)) {
        Ok(pids) if pids.is_empty() => ExitCode::SUCCESS,
        Ok(_) => {
            eprintln!("请在使用 IOSwitch 的普通子 Shell 中输入 exit，然后重试");
            ExitCode::from(IN_USE)
        }
        Err(error) => {
            eprintln!("无法确认 ioswitch 是否还在使用：{error}");
            ExitCode::from(1)
        }
    }
}
