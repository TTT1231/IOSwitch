//! 关闭窗口后留在托盘继续运行。只有从托盘退出才会停止内核和应用。

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use tauri::{
    App, AppHandle, Manager as _, WindowEvent,
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, WAIT_OBJECT_0},
    System::Threading::{
        CreateEventW, CreateMutexW, EVENT_MODIFY_STATE, INFINITE, OpenEventW, SetEvent,
        WaitForSingleObject,
    },
    UI::WindowsAndMessaging::{
        ASFW_ANY, AllowSetForegroundWindow, IDOK, MB_DEFBUTTON2, MB_ICONWARNING, MB_OKCANCEL,
        MB_SETFOREGROUND, MB_TOPMOST, MessageBoxW,
    },
};

use crate::app::Core;

const LOCK: &str = "Local\\ioswitch-desktop";
const SHOW: &str = "Local\\ioswitch-desktop-show";

fn object_name(name: &str) -> Vec<u16> {
    #[cfg(feature = "desktop-e2e")]
    let name = &format!("{name}-{}", crate::fixture::run_id());
    wide(name)
}

pub fn setup(app: &App) -> tauri::Result<()> {
    let open = MenuItem::with_id(app, "open", "打开", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "退出", true, None::<&str>)?;
    let mut tray = TrayIconBuilder::with_id("main")
        .tooltip("ioswitch")
        .menu(&Menu::with_items(app, &[&open, &quit])?)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "open" => show(app),
            "quit" => ask_quit(app),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(app)?;

    if let Some(window) = app.get_webview_window("main") {
        let target = window.clone();
        window.on_window_event(move |event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = target.hide();
            }
        });
    }
    wait_for_reopen(app.handle().clone());
    Ok(())
}

fn show(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        #[cfg(not(feature = "desktop-e2e"))]
        let _ = window.set_focus();
    }
}

/// 弹窗会等待用户，放在单独的线程，不挡住界面和托盘
fn ask_quit(app: &AppHandle) {
    static ASKING: AtomicBool = AtomicBool::new(false);
    if ASKING.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    std::thread::spawn(move || {
        let apps = app.state::<Arc<Core>>().running_apps();
        if confirm(&quit_text(&apps)) {
            app.exit(0);
        }
        ASKING.store(false, Ordering::SeqCst);
    });
}

fn quit_text(apps: &[String]) -> String {
    if apps.is_empty() {
        "退出 ioswitch？".into()
    } else {
        format!(
            "退出 ioswitch？\n\n{} 等正在运行的内容会全部关闭",
            apps.join("、")
        )
    }
}

/// 桌面验收会自动点击弹窗，不需要挡在别的窗口前面
const IN_FRONT: u32 = if cfg!(feature = "desktop-e2e") {
    0
} else {
    MB_TOPMOST | MB_SETFOREGROUND
};

fn confirm(text: &str) -> bool {
    let text = wide(text);
    let caption = wide("ioswitch");
    // SAFETY: 两个字符串都以 0 结尾，在调用期间有效
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            caption.as_ptr(),
            MB_OKCANCEL | MB_ICONWARNING | MB_DEFBUTTON2 | IN_FRONT,
        ) == IDOK
    }
}

/// 已经在运行时，让原来的窗口显示出来，并返回 false
pub fn single_instance() -> bool {
    let name = object_name(LOCK);
    // SAFETY: 名称以 0 结尾，句柄在进程存活期间保持打开
    unsafe {
        let handle = CreateMutexW(std::ptr::null(), 1, name.as_ptr());
        if handle.is_null() || GetLastError() != ERROR_ALREADY_EXISTS {
            return true;
        }
        CloseHandle(handle);
        let event = OpenEventW(EVENT_MODIFY_STATE, 0, object_name(SHOW).as_ptr());
        if !event.is_null() {
            // 原来的窗口在后台，需要先允许它抢到前面
            AllowSetForegroundWindow(ASFW_ANY);
            SetEvent(event);
            CloseHandle(event);
        }
    }
    false
}

/// 再次打开 ioswitch 时，把隐藏的窗口显示出来
fn wait_for_reopen(app: AppHandle) {
    struct Event(HANDLE);
    // SAFETY: 事件句柄可以在任意线程等待
    unsafe impl Send for Event {}
    // SAFETY: 名称以 0 结尾，自动重置的事件在进程存活期间保持打开
    let event = Event(unsafe { CreateEventW(std::ptr::null(), 0, 0, object_name(SHOW).as_ptr()) });
    if event.0.is_null() {
        return;
    }
    std::thread::spawn(move || {
        let event = event;
        // SAFETY: 句柄一直有效
        while unsafe { WaitForSingleObject(event.0, INFINITE) } == WAIT_OBJECT_0 {
            show(&app);
        }
    });
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}
