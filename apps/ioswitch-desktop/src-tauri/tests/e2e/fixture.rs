//! 只编入 desktop-e2e。沿用应用的窗口、托盘、IPC、启动和退出路径。
//! 验收进程只能打开驱动已建立的临时档案，不能回退到用户目录。
use std::{env, path::PathBuf};
use windows_sys::{
    Win32::{
        Foundation::POINT,
        System::Memory::{PAGE_READWRITE, VirtualProtect},
    },
    core::BOOL,
};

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

/// 验收用的桌面不接收输入，系统不给鼠标位置，托盘库会因此丢掉点击。只在这里换成固定位置，
/// 图标、菜单和点击的处理仍是原来的代码。
pub fn fix_cursor() {
    unsafe extern "system" fn position(point: *mut POINT) -> BOOL {
        // SAFETY: 调用方按 GetCursorPos 的约定传入有效指针
        unsafe { point.write(POINT { x: 16, y: 16 }) };
        1
    }
    unsafe extern "C" {
        /// 本程序导入表里 GetCursorPos 的地址
        #[link_name = "__imp_GetCursorPos"]
        static mut IMPORT: unsafe extern "system" fn(*mut POINT) -> BOOL;
    }
    // SAFETY: 启动时还没有别的线程调用它，改写后恢复原来的保护
    unsafe {
        let import = &raw mut IMPORT;
        let size = size_of::<usize>();
        let mut old = 0;
        assert_ne!(
            VirtualProtect(import.cast(), size, PAGE_READWRITE, &mut old),
            0
        );
        import.write_volatile(position);
        VirtualProtect(import.cast(), size, old, &mut old);
    }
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
