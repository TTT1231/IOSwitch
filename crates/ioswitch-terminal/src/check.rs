//! 等待方怎么处理检查程序的两次报告。桌面端和普通连接的 CLI 用同一套判断。

use crate::{
    env::{self, Fit, Issue, Problem},
    protocol::{LaunchReply, Stage},
};

/// 修正后仍有冲突时的提示
pub const CONFLICT: &str = "代理设置冲突，未能连接。请检查启动脚本和代理设置后重试";
/// 启动请求对不上或已经用过
pub const EXPIRED: &str = "这次终端启动请求已失效";

/// 第一次复核只提醒，随后由 Shell 自己修正；第二次复核必须和档案代理完全一致
pub fn review(stage: Stage, env: &[(String, String)], port: u16) -> LaunchReply {
    let assessment = env::assess(env, port);
    match stage {
        Stage::Profile => {
            let mut notes = assessment.issues;
            if assessment.fit == Fit::Unset {
                notes = ["http_proxy", "https_proxy"]
                    .map(|name| Issue {
                        name: name.into(),
                        problem: Problem::Missing,
                    })
                    .to_vec();
            }
            LaunchReply::Continue { notes }
        }
        Stage::Final if assessment.fit == Fit::Matched => LaunchReply::Continue { notes: vec![] },
        Stage::Final => LaunchReply::Deny {
            message: CONFLICT.into(),
        },
    }
}

/// 检查程序打印的提醒
pub fn notes_text(notes: &[Issue]) -> Option<String> {
    if notes.is_empty() {
        return None;
    }
    let mut text = String::from("启动脚本改动了代理设置，已在本终端恢复为档案代理：");
    for note in notes {
        text.push_str("\n  ");
        text.push_str(&note.describe());
    }
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn targets(port: u16) -> Vec<(String, String)> {
        env::targets(port)
            .into_iter()
            .map(|(key, value)| (key.into(), value))
            .collect()
    }

    #[test]
    fn untouched_profile_needs_no_notes() {
        assert_eq!(
            review(Stage::Profile, &targets(7890), 7890),
            LaunchReply::Continue { notes: vec![] }
        );
    }

    #[test]
    fn profile_changes_are_noted_then_must_be_fixed() {
        let mut env = targets(7890);
        env[0].1 = "http://10.0.0.1:1".into();
        let LaunchReply::Continue { notes } = review(Stage::Profile, &env, 7890) else {
            panic!("第一次复核只提醒");
        };
        assert_eq!(notes[0].name, "http_proxy");
        assert!(
            notes_text(&notes)
                .unwrap()
                .contains("http_proxy 指向其他代理")
        );
        assert_eq!(
            review(Stage::Final, &env, 7890),
            LaunchReply::Deny {
                message: CONFLICT.into()
            }
        );
        assert_eq!(
            review(Stage::Final, &targets(7890), 7890),
            LaunchReply::Continue { notes: vec![] }
        );
    }

    #[test]
    fn cleared_proxy_is_noted() {
        let LaunchReply::Continue { notes } =
            review(Stage::Profile, &[] as &[(String, String)], 7890)
        else {
            panic!();
        };
        assert_eq!(notes.len(), 2);
        assert!(
            review(Stage::Final, &[] as &[(String, String)], 7890)
                != LaunchReply::Continue { notes: vec![] }
        );
    }
}
