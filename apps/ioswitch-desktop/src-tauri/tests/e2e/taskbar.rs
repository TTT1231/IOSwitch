//! 界面验收在单独的 Windows 桌面里跑，见 scripts/aside.ts。那里没有 Explorer，由验收进程代替任务栏接收托盘图标。
use std::{
    ptr,
    sync::{Mutex, MutexGuard, PoisonError, mpsc},
    thread,
};
use windows_sys::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, WPARAM},
        System::{
            DataExchange::COPYDATASTRUCT,
            StationsAndDesktops::{GetThreadDesktop, GetUserObjectInformationW, UOI_NAME},
            Threading::GetCurrentThreadId,
        },
        UI::WindowsAndMessaging::*,
    },
    core::w,
};

/// 当前进程在不在 crates/aside 新建的桌面里
fn inside() -> bool {
    let mut name = [0u16; 128];
    // SAFETY: 缓冲区大小如实传入，线程的桌面句柄不用关闭
    let ok = unsafe {
        GetUserObjectInformationW(
            GetThreadDesktop(GetCurrentThreadId()),
            UOI_NAME,
            name.as_mut_ptr().cast(),
            size_of_val(&name) as u32,
            ptr::null_mut(),
        )
    };
    ok != 0 && String::from_utf16_lossy(&name).starts_with("ioswitch-aside-")
}

/// 应用登记的托盘图标。编号和回调消息由应用自己给出
#[derive(Clone, Copy)]
pub struct Icon {
    window: u32,
    id: u32,
    pub callback: u32,
}

static ICONS: Mutex<Vec<Icon>> = Mutex::new(vec![]);

fn icons() -> MutexGuard<'static, Vec<Icon>> {
    ICONS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// 这个窗口登记的图标
pub fn icon(window: HWND) -> Option<Icon> {
    // 窗口句柄只有低 32 位有效
    let window = window as usize as u32;
    icons().iter().find(|v| v.window == window).copied()
}

/// Shell_NotifyIcon 和 Shell_NotifyIconGetRect 把请求用 WM_COPYDATA 发给任务栏，句柄都是 32 位。
fn receive(kind: usize, data: &[u8]) -> Option<LRESULT> {
    let word = |at: usize| Some(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?));
    match kind {
        // 签名、操作，后面是 NOTIFYICONDATA：大小、窗口、编号、标志、回调消息
        1 => {
            let icon = Icon {
                window: word(12)?,
                id: word(16)?,
                callback: word(24)?,
            };
            let same = |v: &Icon| (v.window, v.id) == (icon.window, icon.id);
            let mut icons = icons();
            match word(4)? {
                0 if !icons.iter().any(same) => icons.push(icon),
                1 if icons.iter().any(same) => {}
                2 if icons.iter().any(same) => icons.retain(|v| !same(v)),
                _ => return None,
            }
            Some(1)
        }
        // 签名、要位置还是大小、结构大小、对齐，后面是窗口和编号。坐标和宽高各占 16 位
        3 => {
            let (window, id) = (word(16)?, word(20)?);
            icons()
                .iter()
                .any(|v| (v.window, v.id) == (window, id))
                .then_some(16 << 16 | 16)
        }
        _ => None,
    }
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if msg != WM_COPYDATA {
        // SAFETY: 原样转交系统给的参数
        return unsafe { DefWindowProcW(hwnd, msg, w, l) };
    }
    // SAFETY: WM_COPYDATA 的数据在处理期间有效，长度由系统核对过
    let (kind, data) = unsafe {
        let copy = &*(l as *const COPYDATASTRUCT);
        if copy.lpData.is_null() {
            return 0;
        }
        let bytes = std::slice::from_raw_parts(copy.lpData.cast::<u8>(), copy.cbData as usize);
        (copy.dwData, bytes)
    };
    receive(kind, data).unwrap_or(0)
}

/// 开始代替任务栏，随验收进程一起结束。不在单独的桌面里就不做，免得影响用户的任务栏
pub fn start() -> bool {
    if !inside() {
        return false;
    }
    let (ready, started) = mpsc::channel();
    thread::spawn(move || {
        // SAFETY: 窗口类和窗口属于本线程，字符串以 0 结尾，消息循环一直跑到进程结束
        unsafe {
            let class = WNDCLASSW {
                lpfnWndProc: Some(proc),
                lpszClassName: w!("Shell_TrayWnd"),
                ..Default::default()
            };
            RegisterClassW(&class);
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                class.lpszClassName,
                ptr::null(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null(),
            );
            let _ = ready.send(!hwnd.is_null());
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0 {
                DispatchMessageW(&msg);
            }
        }
    });
    started.recv().unwrap_or(false)
}
