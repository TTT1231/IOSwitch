//! 只编入 desktop-e2e。沿用应用的窗口、托盘、IPC、启动和退出路径。
//! 验收进程只能打开驱动已建立的临时档案，不能回退到用户目录。
use std::{env, path::PathBuf};
use tauri::Manager as _;

pub fn run_id() -> String {
    let name = env::var("IOSWITCH_E2E_RUN").expect("需要由桌面验收命令启动");
    let (time, pid) = name
        .strip_prefix("ioswitch-e2e-")
        .and_then(|v| v.split_once('-'))
        .expect("无效的验收编号");
    assert!(time.parse::<u128>().is_ok() && pid.parse::<u32>().is_ok());
    name
}

pub fn directory(_app: &tauri::AppHandle) -> Result<PathBuf, String> {
    let dir = env::temp_dir().join(run_id()).join("desktop");
    if !dir.join("profiles.json").is_file() {
        return Err("缺少独立验收档案".into());
    }
    Ok(dir)
}

/// 先不显示窗口，等 `show_aside` 移到屏幕外。不进任务栏，也不接收焦点，跑验收时可以继续工作。
pub fn keep_aside(config: &mut tauri::Config) {
    for window in &mut config.app.windows {
        window.visible = false;
        window.focus = false;
        window.focusable = false;
        window.skip_taskbar = true;
    }
}

/// 创建窗口时，不在任何显示器内的坐标会被忽略，只能创建后再移。
pub fn show_aside(app: &tauri::App) -> tauri::Result<()> {
    for window in app.webview_windows().values() {
        window.set_position(tauri::PhysicalPosition::new(-20000, -20000))?;
        window.show()?;
    }
    Ok(())
}

pub fn shell_program() -> PathBuf {
    PathBuf::from(env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into()))
        .join(r"System32\WindowsPowerShell\v1.0\powershell.exe")
}

// 由真实的“终端”菜单启动。仅传入固定的验收客户端，不向终端发送按键。
pub fn shell_args() -> Result<Vec<String>, String> {
    let client = env::current_exe()
        .map_err(|_| "无法定位验收客户端")?
        .with_file_name("examples")
        .join("terminal.exe");
    if !client.is_file() {
        return Err("缺少验收客户端".into());
    }
    let path = client.to_string_lossy().replace('\'', "''");
    Ok(vec![
        "-NoLogo".into(),
        "-NoProfile".into(),
        "-NonInteractive".into(),
        "-Command".into(),
        format!("& '{path}' --desktop-client"),
    ])
}
