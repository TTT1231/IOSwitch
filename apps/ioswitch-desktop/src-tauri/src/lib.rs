pub mod app;
pub mod network;
pub mod proxies;
mod tray;

#[cfg(feature = "desktop-e2e")]
#[path = "../tests/e2e/fixture.rs"]
mod fixture;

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
    #[cfg_attr(not(feature = "desktop-e2e"), allow(unused_mut))]
    let mut context = tauri::generate_context!();
    #[cfg(feature = "desktop-e2e")]
    fixture::keep_aside(context.config_mut());
    let application = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let core = app::Core::new(app.handle()).map_err(Box::<dyn std::error::Error>::from)?;
            app.manage(core.clone());
            tray::setup(app)?;
            #[cfg(feature = "desktop-e2e")]
            fixture::show_aside(app)?;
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
        ])
        .build(context)
        .expect("启动 Tauri 应用失败");
    application.run(|handle, event| {
        if let tauri::RunEvent::Exit = event {
            handle.state::<Arc<app::Core>>().shutdown();
        }
    });
}
