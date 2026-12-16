// 发布版不弹出控制台窗口，开发版保留以便查看日志
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    ioswitch_desktop_lib::run()
}
