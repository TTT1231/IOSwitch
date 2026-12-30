//! Claude 账号用了多少 Token。终端里的 `claude`、VS Code 插件和 Claude 桌面应用的 Code 页
//! 都把对话按行写成 JSONL，放在账号目录 `.claude\projects` 下（子代理在里面的 `subagents`）。
//! 同一次 API 请求（同一个 `message.id` / `requestId`）会分多行写出，后面的行带着更完整的输出 Token，
//! 由 `usage.rs` 按编号更新覆盖。

use std::{
    fs,
    io::{self, BufRead, BufReader, Seek as _, SeekFrom},
    path::{Path, PathBuf},
};

use serde::Deserialize;

use crate::{
    claude,
    quota::millis,
    usage::{Place, Places, Record, plain, short_id},
};

/// 合成的报错或本地提示，不是实际请求
const SYNTHETIC: &str = "<synthetic>";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Line<'a> {
    #[serde(default)]
    timestamp: &'a str,
    #[serde(rename = "type", default)]
    kind: &'a str,
    #[serde(default)]
    is_meta: bool,
    #[serde(default)]
    is_api_error_message: bool,
    request_id: Option<String>,
    message: Option<Message>,
}

#[derive(Deserialize)]
struct Message {
    id: Option<String>,
    model: Option<String>,
    usage: Option<Usage>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct CacheCreation {
    ephemeral_5m_input_tokens: u64,
    ephemeral_1h_input_tokens: u64,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Usage {
    input_tokens: u64,
    cache_creation_input_tokens: u64,
    cache_creation: CacheCreation,
    cache_read_input_tokens: u64,
    output_tokens: u64,
}

fn parse_time(text: &str) -> Option<u64> {
    millis(text).or_else(|| {
        let utc = text.strip_suffix("+00:00")?;
        millis(&format!("{utc}Z"))
    })
}

/// 接着往下读。最后一行可能还没写完，留到下次
fn read(from: impl BufRead, place: &mut Place, found: &mut Vec<Record>) -> io::Result<()> {
    let mut from = from;
    let mut line = vec![];
    loop {
        line.clear();
        let size = from.read_until(b'\n', &mut line)?;
        if line.last() != Some(&b'\n') {
            return Ok(());
        }
        place.offset += size as u64;
        let Ok(line) = serde_json::from_slice::<Line>(&line) else {
            continue;
        };
        let Some(at) = parse_time(line.timestamp) else {
            continue;
        };
        if line.kind == "user" {
            if !line.is_meta {
                place.began = Some(at);
                place.last = 0;
            }
            continue;
        }
        if line.kind != "assistant" || line.is_api_error_message {
            continue;
        }
        let Some(message) = line.message else {
            continue;
        };
        let model = message.model.as_deref().unwrap_or_default();
        if model == SYNTHETIC {
            continue;
        }
        let Some(usage) = message.usage else {
            continue;
        };
        let Some(raw_id) = message
            .id
            .as_deref()
            .filter(|id| !id.is_empty())
            .or_else(|| line.request_id.as_deref().filter(|id| !id.is_empty()))
        else {
            continue;
        };
        let cache_write = usage.cache_creation_input_tokens.max(
            usage.cache_creation.ephemeral_5m_input_tokens
                + usage.cache_creation.ephemeral_1h_input_tokens,
        );
        // 新写进缓存的也是新输入
        let fresh = usage.input_tokens + cache_write;
        let cached = usage.cache_read_input_tokens;
        let output = usage.output_tokens;
        if fresh == 0 && cached == 0 && output == 0 {
            continue;
        }
        let id = short_id(raw_id);
        // 同一次请求的分块共用这次的开始时间，换了请求但中间没有新的用户输入时不把等待算进去
        let took = if place.last == 0 || place.last == id {
            place.last = id;
            place.began.map_or(0, |began| at.saturating_sub(began))
        } else {
            place.began = None;
            0
        };
        found.push(Record {
            id,
            at,
            model: plain(model),
            fresh,
            cached,
            output,
            took,
        });
    }
}

/// `.claude\projects` 下所有 JSONL 对话记录，含子代理，不跟随符号链接
fn transcripts(root: &Path) -> Vec<(PathBuf, fs::Metadata)> {
    let mut found = vec![];
    let mut rest = vec![root.to_path_buf()];
    while let Some(dir) = rest.pop() {
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_symlink() {
                continue;
            }
            let path = entry.path();
            if kind.is_dir() {
                rest.push(path);
            } else if kind.is_file()
                && path.extension().is_some_and(|ext| ext == "jsonl")
                && let Ok(info) = entry.metadata()
            {
                found.push((path, info));
            }
        }
    }
    found
}

/// 读新写的，返回有没有往下读。`account` 是账号自己的目录
pub(crate) fn look(account: &Path, places: &mut Places, found: &mut Vec<Record>) -> bool {
    let root = account.join(claude::FOLDER).join("projects");
    let mut changed = false;
    for (path, info) in transcripts(&root) {
        let name = path
            .strip_prefix(&root)
            .unwrap_or(&path)
            .to_string_lossy()
            .into_owned();
        let known = places.get(&name).cloned().unwrap_or_default();
        if known.offset == info.len() {
            continue;
        }
        // 变短了是重写过
        let mut place = if known.offset > info.len() {
            Place::default()
        } else {
            known.clone()
        };
        let done = fs::File::open(&path).and_then(|mut file| {
            file.seek(SeekFrom::Start(place.offset))?;
            read(BufReader::new(file), &mut place, found)
        });
        if done.is_err() {
            continue;
        }
        if place != known {
            changed = true;
            places.insert(name, place);
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(time: &str, meta: bool) -> String {
        format!(
            r#"{{"type":"user","isMeta":{meta},"timestamp":"2026-12-26T{time}Z","message":{{"role":"user","content":"保密"}}}}"#
        ) + "\n"
    }

    fn assistant(
        time: &str,
        id: &str,
        req: &str,
        model: &str,
        tokens: [u64; 4],
        extra: &str,
    ) -> String {
        let [input, write, read, output] = tokens;
        format!(
            r#"{{"type":"assistant","timestamp":"2026-12-26T{time}Z","requestId":"{req}","message":{{"id":"{id}","model":"{model}","usage":{{"input_tokens":{input},"cache_creation_input_tokens":{write},"cache_read_input_tokens":{read},"output_tokens":{output}}}}}{extra}}}"#
        ) + "\n"
    }

    #[test]
    fn claude_code_transcripts_and_subagents_are_counted() {
        let account =
            std::env::temp_dir().join(format!("ioswitch-claude-usage-{}", std::process::id()));
        let _ = fs::remove_dir_all(&account);
        let project = account.join(r".claude\projects\work");
        let sub = project.join(r"s1\subagents");
        fs::create_dir_all(&sub).unwrap();

        let file = project.join("s1.jsonl");
        // 同一次请求分两块写出：先思考（输出 25），后回复（输出 120），跨两次扫描也要保留开始时间
        let part1 = [
            user("10:00:00.000", false),
            // 元数据不覆盖开始时间
            user("10:00:01.000", true),
            assistant(
                "10:00:02.000",
                "msg_1",
                "req_1",
                "claude-opus-4-6",
                [100, 300, 600, 25],
                "",
            ),
            // 合成消息与报错消息都跳过
            assistant(
                "10:00:02.500",
                "msg_syn",
                "req_syn",
                "<synthetic>",
                [1, 0, 0, 1],
                "",
            ),
            assistant(
                "10:00:02.600",
                "msg_err",
                "req_err",
                "claude-opus-4-6",
                [1, 0, 0, 1],
                r#","isApiErrorMessage":true"#,
            ),
        ]
        .concat();
        // 最后一行还没写完
        fs::write(&file, format!("{part1}{{\"type\":\"assistant\"")).unwrap();

        let (mut places, mut found) = (Places::new(), vec![]);
        assert!(look(&account, &mut places, &mut found));
        assert_eq!(found.len(), 1);
        assert_eq!(
            (
                found[0].id,
                found[0].fresh,
                found[0].cached,
                found[0].output,
                found[0].took
            ),
            (short_id("msg_1"), 400, 600, 25, 2000)
        );
        assert!(!look(&account, &mut places, &mut found));

        // 写完同一请求的最终块，再跑一分钟工具后进行下一轮
        let part2 = [
            assistant(
                "10:00:05.000",
                "msg_1",
                "req_1",
                "claude-opus-4-6",
                [100, 300, 600, 120],
                "",
            ),
            user("10:01:05.000", false),
            assistant(
                "10:01:06.500",
                "msg_2",
                "req_2",
                "claude-sonnet-4-6",
                [50, 0, 200, 30],
                "",
            ),
            // 中间没有新用户输入的新请求，不把之前的等待算进去
            assistant(
                "10:05:00.000",
                "",
                "req_3",
                "claude-sonnet-4-6",
                [10, 0, 0, 5],
                "",
            ),
        ]
        .concat();
        fs::write(&file, format!("{part1}{part2}")).unwrap();

        // 子代理在 subagents 目录里，且支持 +00:00 和嵌套 cache_creation
        let sub_line = concat!(
            r#"{"type":"user","timestamp":"2026-12-26T10:02:00.000+00:00"}"#,
            "\n",
            r#"{"type":"assistant","timestamp":"2026-12-26T10:02:03.000+00:00","message":{"id":"msg_sub","model":"claude-haiku-4-5","usage":{"input_tokens":20,"cache_creation":{"ephemeral_5m_input_tokens":10,"ephemeral_1h_input_tokens":40},"cache_read_input_tokens":80,"output_tokens":15}}}"#,
            "\n",
        );
        fs::write(sub.join("agent-1.jsonl"), sub_line).unwrap();

        let mut next = vec![];
        assert!(look(&account, &mut places, &mut next));
        let summary: Vec<_> = next
            .iter()
            .map(|r| (r.id, r.model.as_str(), r.fresh, r.cached, r.output, r.took))
            .collect();
        assert!(summary.contains(&(short_id("msg_1"), "claude-opus-4-6", 400, 600, 120, 5000)));
        assert!(summary.contains(&(short_id("msg_2"), "claude-sonnet-4-6", 50, 200, 30, 1500)));
        assert!(summary.contains(&(short_id("req_3"), "claude-sonnet-4-6", 10, 0, 5, 0)));
        assert!(summary.contains(&(short_id("msg_sub"), "claude-haiku-4-5", 70, 80, 15, 3000)));
        assert_eq!(summary.len(), 4);

        fs::remove_dir_all(account).unwrap();
    }
}
