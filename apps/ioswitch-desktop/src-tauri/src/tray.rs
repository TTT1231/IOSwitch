//! 关闭窗口后留在托盘继续运行。只有从托盘退出才会停止内核和应用。

use std::sync::Arc;

use ioswitch_terminal::protocol::QUIT_EVENT;
use tauri::{
    App, AppHandle, Emitter as _, Manager as _, WindowEvent,
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, WAIT_OBJECT_0},
    System::Threading::{
        CreateEventW, CreateMutexW, EVENT_MODIFY_STATE, INFINITE, OpenEventW, SetEvent,
        WaitForSingleObject,
    },
    UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow},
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
    let show = MenuItem::with_id(app, "open", "打开", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "退出", true, None::<&str>)?;
    let mut tray = TrayIconBuilder::with_id("main")
        .tooltip("IOSwitch")
        .menu(&Menu::with_items(app, &[&show, &quit])?)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "open" => open(app),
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
                open(tray.app_handle());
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
    // 再次打开 IOSwitch 时，把隐藏的窗口显示出来
    on_event(SHOW, app.handle().clone(), open);
    // 更新或卸载时已经在安装程序里确认过，不再问
    on_event(QUIT_EVENT, app.handle().clone(), |app| app.exit(0));
    Ok(())
}

/// 用户自己打开的，不是有事要说才出来的
fn open(app: &AppHandle) {
    app.state::<Arc<Core>>().opened();
    show(app);
}

pub fn show(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

/// 在窗口里确认，和其他弹窗一样。勾过“不再提醒”就直接退出
fn ask_quit(app: &AppHandle) {
    let core = app.state::<Arc<Core>>();
    if !core.confirm_quit() {
        app.exit(0);
        return;
    }
    show(app);
    let _ = app.emit_to("main", "ask-quit", core.running_apps());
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

/// 别的进程触发这个事件时执行
fn on_event(name: &str, app: AppHandle, act: fn(&AppHandle)) {
    struct Event(HANDLE);
    // SAFETY: 事件句柄可以在任意线程等待
    unsafe impl Send for Event {}
    // SAFETY: 名称以 0 结尾，自动重置的事件在进程存活期间保持打开
    let event = Event(unsafe { CreateEventW(std::ptr::null(), 0, 0, object_name(name).as_ptr()) });
    if event.0.is_null() {
        return;
    }
    std::thread::spawn(move || {
        let event = event;
        // SAFETY: 句柄一直有效
        while unsafe { WaitForSingleObject(event.0, INFINITE) } == WAIT_OBJECT_0 {
            act(&app);
        }
    });
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}
