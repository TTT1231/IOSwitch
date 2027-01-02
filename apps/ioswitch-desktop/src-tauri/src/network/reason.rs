//! 报错原文里有路径、节点和账号的名字，不能写进日志。这里把它换成固定的代码，
//! 再取出系统错误编号和退出码。界面上怎么说见 `src/errors.ts`，也是按文字认。

use ioswitch_log::{Event, Value};

/// 从上到下取第一条匹配的。`true` 是程序自己没做成，要连同前后的细节一起存下来；
/// 其余的是用户的选择、节点不通这些平常事
const TABLE: &[(&str, &str, bool)] = &[
    // 平常事
    ("档案已停止", "profile_changed", false),
    ("当前没有激活的档案", "no_profile", false),
    ("请先激活档案", "no_profile", false),
    ("正在退出", "quitting", false),
    ("没有管理员确认", "elevation_declined", false),
    ("请先在设置里打开「Claude防护」", "claude_guard_off", false),
    ("请先关掉打开着的 Claude", "app_open", false),
    ("请先在设置里填 ipapi 密钥", "ipapi_key_missing", false),
    ("ipapi 密钥无效", "ipapi_key_invalid", false),
    ("密钥格式不对", "ipapi_key_invalid", false),
    ("地区不支持", "node_region", false),
    ("节点有很大风险", "node_risky", false),
    ("节点查询失败", "node_unchecked", false),
    ("节点还在检查", "node_checking", false),
    ("连不上这个节点", "exit_unreachable", false),
    ("查不到出口 IP", "exit_unreachable", false),
    ("无法通过档案线路访问检测服务", "exit_unreachable", false),
    ("检测服务没有返回", "exit_invalid", false),
    ("出口不是 IPv4", "exit_invalid", false),
    ("节点的 IP 变了", "exit_changed", false),
    ("出口 IP 与档案不一致", "exit_changed", false),
    ("出口核对失败：期望", "exit_changed", false),
    ("已不存在", "gone", false),
    ("已经不存在", "gone", false),
    ("已被删除", "gone", false),
    ("已存在", "name_taken", false),
    ("已有同名", "name_taken", false),
    ("正在更新", "busy", false),
    ("正在安装", "busy", false),
    ("正在启动", "busy", false),
    ("已取消", "cancelled", false),
    ("请先安装", "not_installed", false),
    ("没有找到", "not_found", false),
    ("找不到", "not_found", false),
    ("需要重新登录", "signed_out", false),
    ("还没有登录", "signed_out", false),
    ("太频繁", "rate_limited", false),
    ("过于频繁", "rate_limited", false),
    ("没有可用节点", "no_nodes", false),
    ("不是 Clash 配置", "not_a_config", false),
    ("别的软件改了 Claude", "claude_policy_changed", false),
    ("数据正在使用", "data_in_use", false),
    // 断网保护
    ("还没有安装断网保护", "fence_missing", false),
    ("断网保护没有生效", "fence_open", true),
    ("断网保护检查失败", "fence_unreadable", true),
    ("断网保护没有检查完", "fence_unfinished", true),
    ("断网保护没有装上", "fence_install_failed", true),
    // 终端
    ("没有等到终端打开", "terminal_no_answer", true),
    ("打不开终端程序", "terminal_host_failed", true),
    ("打不开终端窗口", "terminal_console_failed", true),
    ("无法接管终端窗口", "terminal_not_adopted", true),
    (
        "无法确认终端在 IOSwitch 管理下",
        "terminal_not_managed",
        true,
    ),
    ("终端没有启动 Shell", "terminal_no_shell", true),
    ("启动脚本执行太久", "terminal_scripts_slow", true),
    ("启动脚本执行完之前退出了", "terminal_shell_exited", true),
    ("代理设置冲突", "terminal_proxy_conflict", false),
    ("终端启动请求已失效", "terminal_expired", true),
    ("权限不同", "elevation_differs", false),
    ("缺少 ioswitch.exe", "cli_missing", true),
    // 网页版和桌面应用
    ("没有用这个账号的数据", "app_wrong_data", true),
    ("核对超时", "web_check_slow", true),
    ("WebRTC 防护未开启", "webrtc_unguarded", true),
    ("WebRTC 设置被其他策略占用", "webrtc_policy_taken", false),
    ("浏览器数据目录不能用", "browser_data_unusable", true),
    ("没能打开，请重试", "app_not_started", true),
    // 内核和配置
    ("已被其他程序占用", "port_taken", true),
    ("内核启动后立即退出", "core_exited", true),
    ("内核没有按时", "core_slow", true),
    ("内核不接受", "config_rejected", true),
    ("管理接口", "controller_failed", true),
    ("进程没有退出", "processes_left", true),
    ("配置无效", "config_invalid", false),
    ("没能改 Windows 的时区", "timezone_failed", true),
    ("没能改 Windows 的语言", "language_failed", true),
    ("无法保存", "save_failed", true),
    ("没有改成", "change_failed", true),
    ("没能切换", "change_failed", true),
];

pub(crate) struct Reason {
    pub code: &'static str,
    pub odd: bool,
    os: Option<i64>,
    exit: Option<i64>,
}

impl Reason {
    pub fn of(message: &str) -> Self {
        let found = TABLE.iter().find(|(text, ..)| message.contains(text));
        let (code, odd) = found.map_or(("other", true), |(_, code, odd)| (code, *odd));
        Self {
            code,
            odd,
            os: number(message, "(os error "),
            exit: number(message, "（退出码 "),
        }
    }

    pub fn describe(&self, event: Event) -> Event {
        let event = event.code(self.code);
        let numbers = [("os_error", self.os), ("exit_code", self.exit)];
        numbers
            .into_iter()
            .filter_map(|(name, number)| Some((name, number?)))
            .fold(event, |event, (name, number)| {
                event.detail(name, Value::from(number))
            })
    }
}

/// `before` 后面的数，十进制或 0x 开头的
fn number(message: &str, before: &str) -> Option<i64> {
    let (_, rest) = message.split_once(before)?;
    let end = rest.find([')', '）'])?;
    let text = &rest[..end];
    match text.strip_prefix("0x") {
        Some(hex) => i64::from_str_radix(hex, 16).ok(),
        None => text.parse().ok(),
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, path::Path};

    use super::*;

    #[test]
    fn errors_become_codes_and_numbers() {
        let cases = [
            (
                "应用启动失败：PowerShell：打不开终端程序 C:\\Users\\me\\x.exe（拒绝访问。 (os error 5)）",
                "terminal_host_failed",
                Some(5),
                None,
            ),
            (
                "应用启动失败：Cmd：终端在启动脚本执行完之前退出了（退出码 0xC0000005）",
                "terminal_shell_exited",
                None,
                Some(0xC000_0005),
            ),
            ("Edge 没能打开，请重试", "app_not_started", None, None),
            (
                "档案已停止或切换，ChatGPT 没有打开",
                "profile_changed",
                None,
                None,
            ),
            (
                "出口核对失败：期望 1.2.3.4，实际 5.6.7.8",
                "exit_changed",
                None,
                None,
            ),
            ("something unexpected", "other", None, None),
        ];
        for (message, code, os, exit) in cases {
            let reason = Reason::of(message);
            assert_eq!(
                (reason.code, reason.os, reason.exit),
                (code, os, exit),
                "{message}"
            );
        }
    }

    /// 报错的文字改了，这里要跟着改，不然都成了 `other`
    #[test]
    fn every_text_is_still_used_somewhere() {
        fn read(dir: &Path, all: &mut String) {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    read(&path, all);
                } else if path.extension().is_some_and(|ext| ext == "rs")
                    && !path.ends_with("reason.rs")
                {
                    all.push_str(&fs::read_to_string(path).unwrap());
                }
            }
        }
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut all = String::new();
        read(&root.join("src"), &mut all);
        read(
            &root.join("../../../crates/ioswitch-terminal/src"),
            &mut all,
        );
        // 前后两段分开写的
        let joined = ["出口核对失败：期望"];
        for (text, ..) in TABLE {
            assert!(
                all.contains(text) || joined.contains(text),
                "没有这句了：{text}"
            );
        }
    }
}
