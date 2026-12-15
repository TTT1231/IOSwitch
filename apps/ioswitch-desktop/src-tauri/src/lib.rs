/// 返回应用名与版本，前端启动时调用以确认 IPC 可用
#[tauri::command]
fn app_info(app: tauri::AppHandle) -> String {
    let info = app.package_info();
    format!("{} v{} 已就绪", info.name, info.version)
}

pub fn run() {
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![app_info])
        .run(tauri::generate_context!())
        .expect("启动 Tauri 应用失败");
}
