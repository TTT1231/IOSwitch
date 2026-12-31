//! 每家 1000 次请求，旧版已经保存前 400 次，却把整份对话标成已读。
use super::*;
use crate::sqlite;
use serde_json::json;
use std::{env, fmt::Write as _, process::Command};

const START: u64 = 1_798_000_000;
const NOW: u64 = (START + 3600) * 1000;
const CASES: [(Platform, [u64; 3]); 3] = [
    (Platform::Gpt, [450_000, 9_500_000, 50_000]),
    (Platform::Claude, [1_800_000, 7_500_000, 700_000]),
    (Platform::Gemini, [2_000_000, 7_600_000, 400_000]),
];

// 每两笔合计 2 万，逐笔再比对时间和用量，避免漏算和重复刚好相抵。
fn tokens(kind: Platform, i: u64) -> [u64; 3] {
    let [input, cached, output] = match kind {
        Platform::Gpt => [450, 9500, 50],
        Platform::Claude => [1800, 7500, 700],
        Platform::Gemini => [2000, 7600, 400],
    };
    let delta = (i / 2) % 100;
    [
        input,
        if i.is_multiple_of(2) {
            cached + delta
        } else {
            cached - delta
        },
        output,
    ]
}

fn seed(dir: &Path, kind: Platform) -> (PathBuf, PathBuf) {
    let (path, copy, model) = match kind {
        Platform::Gpt => (
            ".codex/sessions/rollout-test.jsonl",
            ".codex/archived_sessions/rollout-copy.jsonl",
            "gpt-test",
        ),
        Platform::Claude => (
            ".claude/projects/test/main.jsonl",
            ".claude/projects/test/main/subagents/agent-copy.jsonl",
            "claude-test",
        ),
        Platform::Gemini => (
            ".gemini/antigravity/conversations/main.db",
            ".gemini/antigravity-cli/conversations/copy.db",
            "Gemini 3.1 Pro",
        ),
    };
    let (path, copy) = (dir.join(path), dir.join(copy));
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::create_dir_all(copy.parent().unwrap()).unwrap();
    let mut csv = String::new();
    let mut log = String::new();
    let mut sql = String::from(
        "BEGIN;
        CREATE TABLE gen_metadata (idx integer PRIMARY KEY, data blob);
        CREATE TABLE steps (idx integer PRIMARY KEY, metadata blob);",
    );
    let mut cumulative = 0;
    for i in 0..1000 {
        let id = format!("response-{i}");
        let [fresh, cached, output] = tokens(kind, i);
        let at = (START + i) * 1000 + 250;
        let timestamp = format!(
            "2026-12-23T04:{:02}:{:02}.250Z",
            (1600 + i) / 60,
            (1600 + i) % 60
        );
        if i < 400 {
            writeln!(
                csv,
                "{:016x},{at},{model},{fresh},{cached},{output},0",
                short_id(&id)
            )
            .unwrap();
        }
        let mut emit = |value| writeln!(log, "{value}").unwrap();
        match kind {
            Platform::Gpt => {
                cumulative += cached;
                let usage = json!({"input_tokens":fresh+cached, "cached_input_tokens":cached,
                                   "output_tokens":output, "reasoning_output_tokens":20});
                let total = json!({"input_tokens":fresh*(i+1)+cumulative, "cached_input_tokens":cumulative,
                                   "output_tokens":output*(i+1)});
                let snapshot = json!({"timestamp":timestamp, "type":"event_msg", "payload":{
                    "type":"token_count", "info":{"last_token_usage":usage, "total_token_usage":total}
                }});
                let detail = json!({"timestamp":timestamp, "type":"token_usage_record", "payload":{
                    "response_id":id, "model":model, "usage":usage, "thread_token_usage":total
                }});
                emit(
                    json!({"timestamp":timestamp, "type":"turn_context", "payload":{"model":model,"turn_id":id}}),
                );
                // 200 笔只有旧快照，其余混写两种格式，额外重发一次快照。
                if i.is_multiple_of(2) {
                    emit(snapshot.clone());
                }
                if !(400..600).contains(&i) {
                    emit(detail);
                }
                emit(snapshot.clone());
                emit(snapshot);
            }
            Platform::Claude => {
                let request = format!("req-{i}");
                emit(
                    json!({"timestamp":timestamp,"type":"assistant","requestId":request,"message":{
                        "model":model,"usage":{"input_tokens":fresh-300,"cache_creation_input_tokens":300,
                        "cache_read_input_tokens":cached,"output_tokens":1}
                    }}),
                );
                emit(
                    json!({"timestamp":timestamp,"type":"assistant","requestId":request,"message":{
                        "id":id,"model":model,"usage":{"output_tokens":output}
                    }}),
                );
            }
            Platform::Gemini => {
                sql.push_str(&gemini_usage::tests::turn_with_tokens(
                    i,
                    &id,
                    [fresh, cached, output],
                ));
            }
        }
    }
    let (key, offset) = match kind {
        Platform::Gemini => {
            sqlite::run(&path, &(sql + "COMMIT;")).unwrap();
            (r"antigravity\conversations\main.db", 999)
        }
        Platform::Gpt | Platform::Claude => {
            fs::write(&path, &log).unwrap();
            let key = if kind == Platform::Gpt {
                "rollout-test.jsonl"
            } else {
                r"test\main.jsonl"
            };
            (key, log.len())
        }
    };
    fs::write(dir.join(RECORDS), csv).unwrap();
    fs::write(
        dir.join(PLACES),
        json!({(key): {"offset":offset}}).to_string(),
    )
    .unwrap();
    (path, copy)
}

fn check(book: &Book, kind: Platform, expected: [u64; 3], stage: &str, count: usize) {
    let report = book.count(&Local::utc(), NOW);
    let [day] = &report.days[..] else {
        panic!("{kind:?} {stage} 日期不对")
    };
    let actual = [day.fresh, day.cached, day.output];
    let rows = report.rows.iter().fold([0; 3], |[a, b, c], r| {
        [a + r.fresh, b + r.cached, c + r.output]
    });
    assert_eq!(actual, expected, "{kind:?} {stage}");
    assert_eq!(rows, expected, "{kind:?} {stage} 模型汇总");
    let mut records: Vec<_> = book.records.iter().collect();
    records.sort_by_key(|r| r.at);
    assert_eq!(records.len(), count);
    for (i, r) in records.into_iter().enumerate() {
        assert_eq!(
            r.at,
            (START + i as u64) * 1000 + 250,
            "{kind:?} {stage} 第 {i} 笔"
        );
        assert_eq!(
            [r.fresh, r.cached, r.output],
            tokens(kind, i as u64),
            "{kind:?} {stage} 第 {i} 笔"
        );
    }
    println!(
        "{kind:?} {stage}: {count} requests, {actual:?}, total={}",
        actual.iter().sum::<u64>()
    );
}

#[test]
fn ten_million_per_platform() {
    const CHILD: &str = "IOSWITCH_TEST_USAGE_REOPEN";
    if let Ok(id) = env::var(CHILD) {
        let root = env::temp_dir().join(format!(
            "ioswitch-ten-million-{}",
            id.parse::<u64>().unwrap()
        ));
        for (kind, expected) in CASES {
            let mut book = Book::open(&root.join(kind.name()), NOW);
            assert_eq!(book.places.len(), 2);
            let file = book.dir.join(RECORDS);
            let saved = fs::read_to_string(&file).unwrap();
            assert_eq!(saved.lines().count(), 1000, "{kind:?} 重启后落盘笔数");
            check(&book, kind, expected, "restart", 1000);
            book.look(kind).unwrap();
            check(&book, kind, expected, "restart + scan", 1000);
            assert!(
                fs::read_to_string(file).unwrap() == saved,
                "{kind:?} 重启后重复写入"
            );
        }
        return;
    }
    let id = getrandom::u64().unwrap().to_string();
    let root = env::temp_dir().join(format!("ioswitch-ten-million-{id}"));
    fs::create_dir(&root).unwrap();
    for (kind, expected) in CASES {
        let dir = root.join(kind.name());
        let (path, copy) = seed(&dir, kind);
        let mut book = Book::open(&dir, NOW);
        assert!(book.places.is_empty(), "升级时没有丢弃旧版读取位置");
        assert_eq!(expected.iter().sum::<u64>(), 10_000_000);
        check(&book, kind, expected.map(|v| v * 2 / 5), "before", 400);
        book.look(kind).unwrap();
        check(&book, kind, expected, "upgrade", 1000);
        let saved = fs::read(dir.join(RECORDS)).unwrap();
        for _ in 0..5 {
            book.look(kind).unwrap();
        }
        check(&book, kind, expected, "5 scans", 1000);
        // 补算只能从原文件读，此时再加入一份完整副本，模拟归档、子代理和另一客户端。
        fs::copy(path, copy).unwrap();
        book.look(kind).unwrap();
        assert_eq!(book.places.len(), 2);
        check(&book, kind, expected, "duplicate copy", 1000);
        for _ in 0..3 {
            book.places.clear();
            book.look(kind).unwrap();
            check(&book, kind, expected, "full rescan", 1000);
        }
        assert!(
            fs::read(dir.join(RECORDS)).unwrap() == saved,
            "{kind:?} 重扫改写了统计文件"
        );
    }
    let child = Command::new(env::current_exe().unwrap())
        .args([
            "--exact",
            "usage::ten_million::ten_million_per_platform",
            "--nocapture",
        ])
        .env(CHILD, id)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&child.stdout);
    println!("{stdout}");
    assert!(
        child.status.success() && stdout.matches("restart + scan").count() == 3,
        "{}",
        String::from_utf8_lossy(&child.stderr)
    );
    fs::remove_dir_all(root).unwrap();
}
