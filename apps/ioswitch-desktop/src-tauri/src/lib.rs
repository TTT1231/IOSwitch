pub mod app;
pub mod network;
pub mod proxies;
pub mod tests;
mod tray;

use std::sync::Arc;

use tauri::Manager as _;

/// 返回应用名与版本，前端启动时调用以确认 IPC 可用
#[tauri::command]
fn app_info(app: tauri::AppHandle) -> String {
    let info = app.package_info();
    format!("{} v{} 已就绪", info.name, info.version)
}

pub fn run() {
    if !tray::single_instance() {
        return;
    }
    let application = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let core = app::Core::new(app.handle()).map_err(Box::<dyn std::error::Error>::from)?;
            app.manage(core.clone());
            tray::setup(app)?;
            // 启动内核和核对出口要几秒，不能挡住窗口
            let scheduler = core.clone();
            std::thread::spawn(move || core.resume());
            scheduler.schedule();
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            app_info,
            app::snapshot,
            app::activate,
            app::create_profile,
            app::rename_profile,
            app::delete_profile,
            app::set_line,
            app::refresh_subscription,
            app::launch_app,
            app::import_proxies,
            app::pick_file,
            app::save_proxy,
            app::delete_proxy,
            app::update_proxy,
            app::test_proxy,
            app::run_tests,
        ])
        .build(tauri::generate_context!())
        .expect("启动 Tauri 应用失败");
    application.run(|handle, event| {
        if let tauri::RunEvent::Exit = event {
            handle.state::<Arc<app::Core>>().shutdown();
        }
    });
}
