//! 真实验收统一使用三种结果。未执行必须返回非零退出码。
use serde::Serialize;
use std::process::{Command, ExitCode};

/// 仅记录提交和是否有本地改动。运行现成二进制时可能没有检出仓库。
pub fn revision() -> serde_json::Value {
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .arg("--no-optional-locks")
            .args(args)
            .output()
            .ok()?;
        out.status.success().then_some(out.stdout)
    };
    let commit = git(&["rev-parse", "--verify", "HEAD"])
        .and_then(|v| String::from_utf8(v).ok())
        .map(|s| s.trim().to_owned());
    let dirty = git(&["status", "--porcelain"]).map(|v| !v.is_empty());
    serde_json::json!({"commit":commit,"dirty":dirty})
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    Passed,
    Failed,
    Unexecuted,
}

impl Verdict {
    pub fn label(self) -> &'static str {
        match self {
            Self::Passed => "通过",
            Self::Failed => "失败",
            Self::Unexecuted => "未执行",
        }
    }

    /// 失败优先，其次未执行。
    pub fn worse(self, other: Self) -> Self {
        let rank = |v| match v {
            Self::Passed => 0,
            Self::Unexecuted => 1,
            Self::Failed => 2,
        };
        if rank(other) > rank(self) {
            other
        } else {
            self
        }
    }
}

impl From<Verdict> for ExitCode {
    fn from(verdict: Verdict) -> Self {
        match verdict {
            Verdict::Passed => ExitCode::SUCCESS,
            Verdict::Failed => ExitCode::FAILURE,
            Verdict::Unexecuted => ExitCode::from(2),
        }
    }
}
