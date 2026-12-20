//! `ioswitch -s` 的输出：先列桌面端和档案，再列当前终端。
//! 「档案运行正常」「代理配置匹配」「当前终端受管」是三件事，分开显示。
//! 握手成功或代理变量匹配都不能说明请求经过了档案出口，只有确认受管才显示断线保护已启用

use ioswitch_terminal::{
    env::{Assessment, Fit},
    protocol::{CoreState, LineState, Status, Validity},
};

/// 标签按显示宽度补齐，中文占两格
fn row(label: &str, value: &str) -> String {
    let width: usize = label
        .chars()
        .map(|c| if c.is_ascii() { 1 } else { 2 })
        .sum();
    format!(
        "  {label}{}{value}\n",
        " ".repeat(12usize.saturating_sub(width).max(2))
    )
}

pub struct Rendered {
    pub stdout: String,
    /// 提醒和恢复建议，写到标准错误
    pub hints: Vec<String>,
    /// 状态查询本身是否成功
    pub ok: bool,
}

/// 连不上桌面端时只显示能确认的部分
pub fn unavailable(message: &str) -> Rendered {
    Rendered {
        stdout: format!("IOSwitch\n{}", row("桌面端", "未连接")),
        hints: vec![message.into()],
        ok: false,
    }
}

pub fn render(status: &Status, local: Option<&Assessment>) -> Rendered {
    let mut out = String::from("IOSwitch\n");
    let mut hints = vec![];
    out += &row(
        "桌面端",
        if status.resuming {
            "正在启动"
        } else {
            "运行中"
        },
    );
    let running = status
        .profile
        .as_ref()
        .filter(|profile| profile.core == CoreState::Running);
    match &status.profile {
        None => {
            out += &row("当前档案", "无");
            hints.push("请先在 IOSwitch 里激活档案".into());
        }
        Some(profile) => {
            out += &row("当前档案", &profile.name);
            out += &row("当前节点", &profile.node);
            if let Some(port) = profile.proxy_port {
                out += &row("代理入口", &format!("127.0.0.1:{port}"));
            }
            let core = match profile.core {
                CoreState::Running => "正常",
                CoreState::Starting => "正在启动",
                CoreState::Stopped => "已停止",
                CoreState::Failed => "启动失败",
            };
            out += &row("内核状态", core);
            if profile.line == LineState::Disconnected {
                out += &row("线路状态", "网络已断开");
                hints.push("节点或中转已不在订阅里，请在 IOSwitch 里换节点或更新代理".into());
            }
            match profile.core {
                CoreState::Starting => hints.push("档案正在启动，请稍后重试".into()),
                CoreState::Stopped => hints.push("请先在 IOSwitch 里激活档案".into()),
                CoreState::Failed => hints.push(
                    profile
                        .error
                        .clone()
                        .unwrap_or_else(|| "档案没有启动，请在 IOSwitch 里重试".into()),
                ),
                CoreState::Running => {}
            }
        }
    }

    out += "\n当前终端\n";
    let fit = local.map(|local| local.fit);
    let config = match (running, fit) {
        (None, _) | (_, None) => "无法核对",
        (_, Some(Fit::Matched)) => "已匹配",
        (_, Some(Fit::Unset)) => "未配置",
        (_, Some(Fit::Partial)) => "部分配置",
        (_, Some(Fit::Conflict)) => "有冲突",
    };
    out += &row("代理配置", config);
    out += &row(
        "受管状态",
        if status.caller_managed {
            "已受管"
        } else {
            "未受管"
        },
    );
    let protected = status.caller_managed && running.is_some() && fit == Some(Fit::Matched);
    out += &row("断线保护", if protected { "已启用" } else { "未启用" });
    if running.is_some()
        && let Some(local) = local
        && matches!(local.fit, Fit::Partial | Fit::Conflict)
    {
        let mut text = String::from("当前终端的代理设置和档案不一致：");
        for issue in &local.issues {
            text.push_str("\n  ");
            text.push_str(&issue.describe());
        }
        hints.push(text);
    }
    if let Some(connection) = &status.connection {
        out += &row(
            "原连接档案",
            connection.profile.as_deref().unwrap_or("已删除"),
        );
        let validity = match connection.validity {
            Validity::Current => "有效",
            Validity::OtherProfile => "与当前档案不匹配",
            Validity::Expired => "原连接已失效",
        };
        out += &row("连接状态", validity);
        if connection.validity != Validity::Current {
            hints.push("请先输入 exit 返回原终端，再执行 ioswitch -c".into());
        }
    }
    Rendered {
        stdout: out,
        hints,
        ok: true,
    }
}

#[cfg(test)]
mod tests {
    use ioswitch_terminal::{
        env,
        protocol::{ConnectionStatus, ProfileStatus},
    };

    use super::*;

    fn status(line: LineState) -> Status {
        Status {
            version: "0.1.0".into(),
            resuming: false,
            profile: Some(ProfileStatus {
                name: "档案 A".into(),
                node: "US01".into(),
                core: CoreState::Running,
                line,
                proxy_port: Some(7890),
                error: None,
            }),
            caller_managed: false,
            connection: None,
        }
    }

    fn matched() -> Assessment {
        let env: Vec<(String, String)> = env::targets(7890)
            .into_iter()
            .map(|(key, value)| (key.into(), value))
            .collect();
        env::assess(&env, 7890)
    }

    #[test]
    fn plain_connection_matches_but_is_not_managed() {
        let shown = render(&status(LineState::Normal), Some(&matched())).stdout;
        assert_eq!(
            shown,
            "IOSwitch
  桌面端      运行中
  当前档案    档案 A
  当前节点    US01
  代理入口    127.0.0.1:7890
  内核状态    正常

当前终端
  代理配置    已匹配
  受管状态    未受管
  断线保护    未启用
"
        );
    }

    #[test]
    fn protection_needs_identity_and_matching_proxy() {
        let mut managed = status(LineState::Normal);
        managed.caller_managed = true;
        let shown = render(&managed, Some(&matched())).stdout;
        assert!(shown.contains("受管状态    已受管"));
        assert!(shown.contains("断线保护    已启用"));
        let changed = env::assess(&[("http_proxy", "http://10.0.0.1:1")], 7890);
        let rendered = render(&managed, Some(&changed));
        assert!(rendered.stdout.contains("受管状态    已受管"));
        assert!(rendered.stdout.contains("断线保护    未启用"));
        assert!(
            rendered
                .hints
                .iter()
                .any(|hint| hint.contains("http_proxy"))
        );
    }

    #[test]
    fn missing_line_is_separate_from_core() {
        let shown = render(&status(LineState::Disconnected), Some(&matched())).stdout;
        assert!(shown.contains("内核状态    正常"));
        assert!(shown.contains("线路状态    网络已断开"));
    }

    #[test]
    fn stale_connection_asks_to_exit_first() {
        let mut switched = status(LineState::Normal);
        switched.profile.as_mut().unwrap().name = "档案 B".into();
        switched.connection = Some(ConnectionStatus {
            profile: Some("档案 A".into()),
            validity: Validity::OtherProfile,
        });
        let rendered = render(&switched, Some(&matched()));
        assert!(rendered.stdout.contains("当前档案    档案 B"));
        assert!(rendered.stdout.contains("原连接档案  档案 A"));
        assert!(rendered.stdout.contains("连接状态    与当前档案不匹配"));
        assert!(rendered.hints.iter().any(|hint| hint.contains("exit")));
        switched.connection.as_mut().unwrap().validity = Validity::Expired;
        assert!(
            render(&switched, Some(&matched()))
                .stdout
                .contains("原连接已失效")
        );
    }

    #[test]
    fn no_profile_and_desktop_down_are_distinguished() {
        let mut idle = status(LineState::Normal);
        idle.profile = None;
        let rendered = render(&idle, None);
        assert!(rendered.stdout.contains("当前档案    无"));
        assert!(rendered.ok);
        let down = unavailable("IOSwitch 没有运行，请先打开 IOSwitch");
        assert!(!down.ok);
        assert!(down.stdout.contains("桌面端      未连接"));
    }
}
