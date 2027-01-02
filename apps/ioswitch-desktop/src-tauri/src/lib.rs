pub mod accounts;
pub mod app;
mod badge;
pub mod browser;
mod claude;
mod claude_usage;
pub mod cli;
mod codex;
mod desktop;
mod downloads;
mod gemini;
mod gemini_usage;
mod installs;
pub mod ipc;
pub mod lan;
pub mod links;
mod map;
pub mod network;
pub mod notice;
mod outside;
mod popup;
mod private;
pub mod proxies;
pub mod quota;
mod same;
mod sqlite;
pub mod terminals;
mod tray;
pub mod usage;

#[cfg(feature = "desktop-e2e")]
#[path = "../tests/e2e/fixture.rs"]
mod fixture;

#[cfg(test)]
use clean_env as _;
use std::sync::{Arc, Mutex};

use tauri::{Emitter as _, Manager as _};

/// 本地管道的句柄，退出时先停它接单，再停档
struct Pipe(Mutex<Option<ipc::Server>>);

/// 打开 `ioswitch` 命令用的本地管道。缺少 ioswitch.exe 或管道名被占用时只是用不了命令行
fn serve(core: &Arc<app::Core>) -> Option<ipc::Server> {
    let cli = core.network().settings().cli.clone()?;
    let name = ioswitch_terminal::pipe::default_name().ok()?;
    ipc::start(core.clone(), ipc::Options { name, cli }).ok()
}

pub fn run() {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if ioswitch_terminal::zone::invoked(&args) || ioswitch_terminal::language::invoked(&args) {
        return;
    }
    // 管理员确认后另起的这个只管安装，不打开窗口，也不碰正在运行的
    if let Some(code) = installs::invoked(&args) {
        std::process::exit(code as i32);
    }
    if !tray::single_instance() {
        return;
    }
    #[cfg(feature = "desktop-e2e")]
    fixture::fix_cursor();
    let application = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let core = app::Core::new(app.handle()).map_err(Box::<dyn std::error::Error>::from)?;
            app.manage(core.clone());
            app.manage(Pipe(Mutex::new(serve(&core))));
            let args = map::open_window(app, &core)?;
            tray::setup(app)?;
            let handle = app.handle().clone();
            core.set_show(move || {
                // 界面隔一阵才读一次状态，让它马上读，弹窗和窗口一起出来
                let _ = handle.emit_to("main", "refresh", ());
                tray::show(&handle);
            });
            let popup = popup::Popup::new(app.handle(), args)?;
            app.manage(popup.clone());
            core.watch_notices(Box::new(popup));
            core.watch_commands();
            core.watch_outside();
            core.watch_quotas();
            core.watch_same();
            core.watch_usage();
            // 启动内核和核对出口要几秒，不能挡住窗口
            let scheduler = core.clone();
            std::thread::spawn(move || core.resume());
            scheduler.schedule();
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            downloads::installed_apps,
            downloads::latest_apps,
            downloads::install_app,
            downloads::cancel_download,
            app::snapshot,
            app::activate,
            app::create_profile,
            app::rename_profile,
            app::delete_profile,
            app::set_line,
            app::refresh_subscription,
            app::recheck,
            app::traffic,
            app::recheck_security,
            app::launch_app,
            app::find_windows,
            app::install_fence,
            app::set_block_claude,
            app::set_shell,
            app::pick_program,
            app::pick_folder,
            app::import_proxies,
            app::pick_file,
            app::save_proxy,
            app::proxy_file,
            app::delete_proxy,
            app::update_proxy,
            app::test_proxy,
            app::quit,
            app::set_confirm_quit,
            app::set_follow_timezone,
            app::set_follow_system_language,
            app::set_ipapi_key,
            app::clear_ipapi_key,
            app::open_ipapi_signup,
            accounts::add_account,
            accounts::remove_account,
            accounts::set_account_browser,
            accounts::set_follow_language,
            accounts::set_block_trackers,
            accounts::set_browsers_dir,
            accounts::set_browser_program,
            accounts::set_webrtc_guard,
            accounts::open_web,
            accounts::used_browsers,
            cli::set_cli_account,
            desktop::open_desktop,
            desktop::close_desktop,
            outside::set_guard_app,
            quota::refresh_quota,
            usage::usage,
            links::choose_link,
            links::dismiss_link,
            lan::allow_lan,
            lan::dismiss_lan,
            lan::trust_device,
            lan::untrust_device,
            popup::notice_ready,
            popup::open_notice,
            popup::close_notice,
        ])
        .build(tauri::generate_context!())
        .expect("启动 Tauri 应用失败");
    application.run(|handle, event| {
        if let tauri::RunEvent::Exit = event {
            if let Some(server) = app::lock(&handle.state::<Pipe>().0).take() {
                server.stop();
            }
            handle.state::<Arc<app::Core>>().shutdown();
            network::stop_starting();
        }
    });
}
