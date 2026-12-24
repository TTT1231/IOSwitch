//! aside <命令行>：新建一个 Windows 桌面，在里面运行命令，输出和退出码原样传回。
//! 命令和它启动的程序打开的窗口都留在那个桌面里，用户看不到，也不会被抢焦点；全部退出后系统自动删掉它。
//! 那里不接收真实的键盘和鼠标，也没有任务栏。由 scripts/aside.ts 调用。
#![cfg(windows)]

use std::{env, io, process::ExitCode, ptr};
use windows_sys::Win32::{
    Foundation::{CloseHandle, GENERIC_ALL},
    System::{
        Console::{
            GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
            SetConsoleCtrlHandler,
        },
        StationsAndDesktops::{CloseDesktop, CreateDesktopW},
        Threading::{
            CreateProcessW, GetExitCodeProcess, INFINITE, PROCESS_INFORMATION,
            STARTF_USESTDHANDLES, STARTUPINFOW, WaitForSingleObject,
        },
    },
};

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

/// 按 Ctrl+C 时命令自己会收到，这里等它退出
unsafe extern "system" fn wait_for_command(_kind: u32) -> i32 {
    1
}

fn run(command: &str) -> io::Result<u32> {
    // 界面验收按这个名字确认自己在单独的桌面里，见 tests/e2e/taskbar.rs
    let mut name = wide(&format!("ioswitch-aside-{}", std::process::id()));
    let mut line = wide(command);
    // SAFETY: 字符串都以 0 结尾，结构体和句柄在调用期间有效，用完各关闭一次
    unsafe {
        let desktop = CreateDesktopW(
            name.as_ptr(),
            ptr::null(),
            ptr::null(),
            0,
            GENERIC_ALL,
            ptr::null(),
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
