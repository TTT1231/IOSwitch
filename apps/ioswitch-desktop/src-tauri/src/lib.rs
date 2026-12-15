pub mod app;
pub mod network;
pub mod tests;

use std::sync::Arc;

use tauri::Manager as _;

/// 返回应用名与版本，前端启动时调用以确认 IPC 可用
#[tauri::command]
fn app_info(app: tauri::AppHandle) -> String {
    let info = app.package_info();
    format!("{} v{} 已就绪", info.name, info.version)
}

pub fn run() {
    if !single_instance() {
        return;
    }
    let application = tauri::Builder::default()
        .setup(|app| {
            let core = app::Core::new(app.handle())
                .map_err(|error| Box::<dyn std::error::Error>::from(error))?;
            app.manage(core);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            app_info,
            app::snapshot,
            app::activate,
            app::stop_profile,
            app::launch_app,
            app::reload_config,
            app::set_source,
            app::run_tests,
        ])
        .build(tauri::generate_context!())
        .expect("启动 Tauri 应用失败");
    application.run(|handle, event| {
        if let tauri::RunEvent::Exit = event {
            let core = handle.state::<Arc<app::Core>>();
            let _ = core.stop();
        }
    });
}

fn single_instance() -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::{
        Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError},
        System::Threading::CreateMutexW,
        UI::WindowsAndMessaging::{MB_ICONINFORMATION, MB_OK, MessageBoxW},
    };
    let name: Vec<u16> = std::ffi::OsStr::new("Local\\ioswitch-desktop")
        .encode_wide()
        .chain(Some(0))
        .collect();
    // SAFETY: 名称以 0 结尾，句柄在进程存活期间保持打开
    let handle = unsafe { CreateMutexW(std::ptr::null(), 1, name.as_ptr()) };
    if handle.is_null() {
        return true;
    }
    // SAFETY: GetLastError 只读取调用线程的错误码
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        // SAFETY: 句柄由 CreateMutexW 创建
        unsafe { CloseHandle(handle) };
        let text: Vec<u16> = "ioswitch 已经在运行。\0".encode_utf16().collect();
        let caption: Vec<u16> = "ioswitch\0".encode_utf16().collect();
        // SAFETY: 两个字符串都以 0 结尾
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                text.as_ptr(),
                caption.as_ptr(),
                MB_OK | MB_ICONINFORMATION,
            );
        }
        return false;
    }
    true
}
