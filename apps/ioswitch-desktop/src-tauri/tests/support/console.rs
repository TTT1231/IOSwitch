//! 往终端里敲命令：走控制台的真实输入路径，和用户按键盘一样由 Shell 自己读
#![allow(dead_code)]

use std::{
    fs,
    os::windows::io::AsRawHandle,
    path::Path,
    time::{Duration, Instant},
};

use windows_sys::Win32::{
    Foundation::{ERROR_INVALID_FUNCTION, ERROR_INVALID_HANDLE},
    System::Console::{
        AttachConsole, COORD, ENABLE_VIRTUAL_TERMINAL_INPUT, FreeConsole, GetConsoleMode,
        GetConsoleScreenBufferInfo, INPUT_RECORD, KEY_EVENT, ReadConsoleOutputCharacterW,
        SetConsoleCtrlHandler, WriteConsoleInputW,
    },
};

unsafe extern "system" fn ignore(_kind: u32) -> i32 {
    1
}

/// 回到测试进程原来的控制台。不回去的话，之后启动的控制台程序（例如模拟服务的 node）
/// 会被系统分配一个新的可见窗口
pub fn detach() {
    use windows_sys::Win32::System::Console::ATTACH_PARENT_PROCESS;
    // SAFETY: 只切换本测试进程所在的控制台
    unsafe {
        FreeConsole();
        AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

/// 连上终端所在的控制台。测试进程自己的输出是管道，离开原控制台不影响
pub fn attach(pid: u32) {
    // 程序刚启动、控制台还没建好时报 ERROR_INVALID_HANDLE，刚建好时偶尔报 ERROR_INVALID_FUNCTION，
    // 过一会儿再试。程序已经退出时报的是别的错误，不重试
    let end = Instant::now() + Duration::from_secs(5);
    // SAFETY: 只切换本测试进程所在的控制台
    unsafe {
        FreeConsole();
        while AttachConsole(pid) == 0 {
            let error = std::io::Error::last_os_error();
            let early = [ERROR_INVALID_HANDLE, ERROR_INVALID_FUNCTION]
                .iter()
                .any(|code| error.raw_os_error() == Some(*code as i32));
            assert!(early && Instant::now() < end, "连不上终端的控制台：{error}");
            std::thread::sleep(Duration::from_millis(100));
        }
        SetConsoleCtrlHandler(Some(ignore), 1);
    }
}

/// 按真实输入路径往终端里打字，最后按回车
pub fn type_into(pid: u32, line: &str) {
    attach(pid);
    let input = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("CONIN$")
        .unwrap();
    let mut records = vec![];
    for unit in line.encode_utf16().chain(Some(u16::from(b'\r'))) {
        for down in [1, 0] {
            // SAFETY: INPUT_RECORD 全零是有效值，再按键盘事件填写
            let mut record: INPUT_RECORD = unsafe { std::mem::zeroed() };
            record.EventType = KEY_EVENT as u16;
            // SAFETY: 写入联合体里的键盘事件
            unsafe {
                let key = &mut record.Event.KeyEvent;
                key.bKeyDown = down;
                key.wRepeatCount = 1;
                key.uChar.UnicodeChar = unit;
                if unit == u16::from(b'\r') {
                    key.wVirtualKeyCode = 0x0D;
                }
            }
            records.push(record);
        }
    }
    let mut written = 0;
    // SAFETY: 句柄是控制台输入，记录数组在调用期间有效
    let ok = unsafe {
        WriteConsoleInputW(
            input.as_raw_handle(),
            records.as_ptr(),
            records.len() as u32,
            &mut written,
        )
    };
    assert!(ok != 0, "输入失败：{}", std::io::Error::last_os_error());
    detach();
}

/// 终端里现在显示的字，到光标那一行为止
pub fn screen(pid: u32) -> String {
    attach(pid);
    let output = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("CONOUT$")
        .unwrap();
    let handle = output.as_raw_handle();
    let mut shown = String::new();
    // SAFETY: 句柄是控制台输出，缓冲区长度如实传入
    unsafe {
        let mut info = std::mem::zeroed();
        assert!(GetConsoleScreenBufferInfo(handle, &mut info) != 0);
        for row in 0..=info.dwCursorPosition.Y {
            let mut line = vec![0u16; info.dwSize.X as usize];
            let (at, mut read) = (COORD { X: 0, Y: row }, 0);
            ReadConsoleOutputCharacterW(
                handle,
                line.as_mut_ptr(),
                line.len() as u32,
                at,
                &mut read,
            );
            let mut line: Vec<char> = String::from_utf16_lossy(&line[..read as usize])
                .chars()
                .collect();
            // 汉字占两格，有的系统两格都给
            line.dedup_by(|a, b| a == b && !a.is_ascii());
            shown.extend(line);
            shown.push('\n');
        }
    }
    detach();
    shown
}

/// 等命令写好 `done`，之后 200 毫秒里控制台有没有停在 Git Bash 程序用的输入模式。
/// 要在命令运行时就开始看：异常只有几十毫秒
pub fn left_in_bash_mode(pid: u32, done: &Path) -> bool {
    attach(pid);
    let input = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("CONIN$")
        .unwrap();
    let end = Instant::now() + Duration::from_secs(60);
    let mut ready: Option<Instant> = None;
    let mut left = false;
    while ready.is_none_or(|at| at.elapsed() < Duration::from_millis(200)) {
        assert!(Instant::now() < end, "{} 没有写完", done.display());
        if ready.is_none() && fs::metadata(done).is_ok_and(|file| file.len() > 0) {
            ready = Some(Instant::now());
        }
        let mut mode = 0;
        // SAFETY: 句柄是控制台输入
        assert!(unsafe { GetConsoleMode(input.as_raw_handle(), &mut mode) } != 0);
        left |= ready.is_some() && mode & ENABLE_VIRTUAL_TERMINAL_INPUT != 0;
        std::thread::sleep(Duration::from_millis(1));
    }
    detach();
    left
}
