//! aside <命令行>：新建一个 Windows 桌面，在里面运行命令，输出和退出码原样传回。
//! 命令和它启动的程序打开的窗口都留在那个桌面里，用户看不到，也不会被抢焦点；全部退出后系统自动删掉它。
//! 那里不接收真实的键盘和鼠标，也没有任务栏。由 scripts/aside.ts 调用。
#![cfg(windows)]

use std::{env, io, process::ExitCode, ptr};
use windows_sys::Win32::{
    Foundation::{CloseHandle, ERROR_INSUFFICIENT_BUFFER, GENERIC_ALL},
    Security::{DACL_SECURITY_INFORMATION, SECURITY_ATTRIBUTES},
    System::{
        Console::{
            GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
            SetConsoleCtrlHandler,
        },
        StationsAndDesktops::{CloseDesktop, CreateDesktopW, GetThreadDesktop},
        Threading::{
            CreateProcessW, GetCurrentThreadId, GetExitCodeProcess, INFINITE, PROCESS_INFORMATION,
            STARTF_USESTDHANDLES, STARTUPINFOW, WaitForSingleObject,
        },
    },
};

#[link(name = "user32")]
unsafe extern "system" {
    fn GetUserObjectSecurity(
        obj: *mut core::ffi::c_void,
        requested: *const u32,
        sd: *mut core::ffi::c_void,
        length: u32,
        needed: *mut u32,
    ) -> i32;
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

/// 沿用当前桌面的访问控制。默认桌面允许应用容器（S-1-15-2-1、S-1-15-2-2）和受限进程（RC）访问，
/// 不带它时 CreateDesktopW 只给当前用户和管理员，浏览器把联网进程放进容器后会因 user32 初始化失败崩溃（0xC0000142）
fn current_desktop_dacl() -> io::Result<Vec<usize>> {
    // SAFETY: GetThreadDesktop 返回当前线程所属桌面的句柄，不需要关闭；缓冲区按指针对齐并如实传入长度
    unsafe {
        let current = GetThreadDesktop(GetCurrentThreadId());
        if current.is_null() {
            return Err(io::Error::last_os_error());
        }
        let info = DACL_SECURITY_INFORMATION;
        let mut needed = 0u32;
        GetUserObjectSecurity(current, &info, ptr::null_mut(), 0, &mut needed);
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32) || needed == 0 {
            return Err(error);
        }
        let mut buffer = vec![0usize; (needed as usize).div_ceil(size_of::<usize>())];
        let ok = GetUserObjectSecurity(
            current,
            &info,
            buffer.as_mut_ptr().cast(),
            size_of_val(&buffer[..]) as u32,
            &mut needed,
        );
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(buffer)
    }
}

/// 按 Ctrl+C 时命令自己会收到，这里等它退出
unsafe extern "system" fn wait_for_command(_kind: u32) -> i32 {
    1
}

fn run(command: &str) -> io::Result<u32> {
    // 界面验收按这个名字确认自己在单独的桌面里，见 tests/e2e/taskbar.rs
    let mut name = wide(&format!("ioswitch-aside-{}", std::process::id()));
    let mut line = wide(command);
    let mut dacl = current_desktop_dacl()?;
    let security = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: dacl.as_mut_ptr().cast(),
        bInheritHandle: 0,
    };
    // SAFETY: 字符串都以 0 结尾，结构体和句柄在调用期间有效，用完各关闭一次
    unsafe {
        let desktop = CreateDesktopW(
            name.as_ptr(),
            ptr::null(),
            ptr::null(),
            0,
            GENERIC_ALL,
            &security,
        );
        if desktop.is_null() {
            return Err(io::Error::last_os_error());
        }
        let startup = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            lpDesktop: name.as_mut_ptr(),
            dwFlags: STARTF_USESTDHANDLES,
            hStdInput: GetStdHandle(STD_INPUT_HANDLE),
            hStdOutput: GetStdHandle(STD_OUTPUT_HANDLE),
            hStdError: GetStdHandle(STD_ERROR_HANDLE),
            ..Default::default()
        };
        let mut info = PROCESS_INFORMATION::default();
        let started = CreateProcessW(
            ptr::null(),
            line.as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            1,
            0,
            ptr::null(),
            ptr::null(),
            &startup,
            &mut info,
        );
        let result = if started == 0 {
            Err(io::Error::last_os_error())
        } else {
            // 启动之后才设，否则命令会继承
            SetConsoleCtrlHandler(Some(wait_for_command), 1);
            let mut code = 1;
            WaitForSingleObject(info.hProcess, INFINITE);
            GetExitCodeProcess(info.hProcess, &mut code);
            CloseHandle(info.hThread);
            CloseHandle(info.hProcess);
            Ok(code)
        };
        CloseDesktop(desktop);
        result
    }
}

fn main() -> ExitCode {
    let Some(command) = env::args().nth(1) else {
        eprintln!("用法：aside <命令行>");
        return ExitCode::from(2);
    };
    match run(&command) {
        // 崩溃时的退出码超过一个字节，只要还算失败就行
        Ok(code) => ExitCode::from(u8::try_from(code).unwrap_or(1)),
        Err(error) => {
            eprintln!("没能在单独的桌面里运行：{error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn desktop_dacl(desktop: *mut core::ffi::c_void) -> io::Result<Vec<u8>> {
        let info = DACL_SECURITY_INFORMATION;
        let mut needed = 0u32;
        // SAFETY: 桌面句柄有效，先查长度再读
        unsafe {
            GetUserObjectSecurity(desktop, &info, ptr::null_mut(), 0, &mut needed);
            let mut buffer = vec![0usize; (needed as usize).div_ceil(size_of::<usize>())];
            if GetUserObjectSecurity(
                desktop,
                &info,
                buffer.as_mut_ptr().cast(),
                size_of_val(&buffer[..]) as u32,
                &mut needed,
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), needed as usize).to_vec())
        }
    }

    #[test]
    fn created_desktop_keeps_current_desktop_dacl() {
        let mut dacl = current_desktop_dacl().unwrap();
        let security = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: dacl.as_mut_ptr().cast(),
            bInheritHandle: 0,
        };
        let name = wide(&format!("ioswitch-aside-test-{}", std::process::id()));
        // SAFETY: 名字以 0 结尾，描述符和句柄在调用期间有效，用完关闭
        unsafe {
            let current = GetThreadDesktop(GetCurrentThreadId());
            let expected = desktop_dacl(current).unwrap();
            let desktop = CreateDesktopW(
                name.as_ptr(),
                ptr::null(),
                ptr::null(),
                0,
                GENERIC_ALL,
                &security,
            );
            assert!(!desktop.is_null(), "{}", io::Error::last_os_error());
            let actual = desktop_dacl(desktop).unwrap();
            CloseDesktop(desktop);
            assert_eq!(actual, expected);
        }
    }
}
