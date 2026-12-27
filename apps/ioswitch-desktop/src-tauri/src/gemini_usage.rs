//! Gemini 账号用了多少 Token。终端里的 `gemini` 把对话记成一行一条的 JSON，
//! Antigravity 每个对话一个 SQLite，里面是 protobuf。两边加在一起。

use std::{
    fs,
    hash::{DefaultHasher, Hash as _, Hasher as _},
    io::{self, BufRead, BufReader, Seek as _, SeekFrom},
    path::{Path, PathBuf},
};

use serde::Deserialize;

use crate::{
    gemini,
    quota::millis,
    sqlite::Reader,
    usage::{Place, Places, Record, plain, short_id},
};

/// 对话记录里用得上的部分，别的都跳过
#[derive(Deserialize)]
struct Message {
    id: String,
    timestamp: String,
    #[serde(rename = "type")]
    kind: String,
    model: Option<String>,
    tokens: Option<Tokens>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Tokens {
    /// 含缓存
    input: u64,
    cached: u64,
    /// 不含思考
    output: u64,
    thoughts: u64,
    tool: u64,
}

impl Message {
    /// 调用工具时同一条会再写几遍，编号不变
    fn count(self, place: &mut Place, found: &mut Vec<Record>) {
        let Some(at) = millis(&self.timestamp) else {
            return;
        };
        match (self.kind.as_str(), self.tokens) {
            // 用户说的，或者工具的结果
            ("user", _) => place.began = Some(at),
            ("gemini", Some(tokens)) => found.push(Record {
                id: short_id(&self.id),
                at,
                model: plain(&self.model.unwrap_or_default()),
                fresh: tokens.input.saturating_sub(tokens.cached) + tokens.tool,
                cached: tokens.cached,
                output: tokens.output + tokens.thoughts,
                took: place
                    .began
                    .take()
                    .map_or(0, |began| at.saturating_sub(began)),
            }),
            _ => {}
        }
    }
}

/// 老版本整个对话是一个 JSON
#[derive(Deserialize)]
struct Chat {
    messages: Vec<Message>,
}

/// 每个项目一个文件夹，子代理的在下一层
fn chats(home: &Path) -> Vec<(PathBuf, fs::Metadata)> {
    let mut found = vec![];
    let projects = fs::read_dir(home.join("tmp"));
    let mut rest: Vec<_> = projects
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path().join("chats"))
        .collect();
    while let Some(dir) = rest.pop() {
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            let (path, Ok(info)) = (entry.path(), entry.metadata()) else {
                continue;
            };
            if info.is_dir() {
                rest.push(path);
            } else if path
                .extension()
                .is_some_and(|ext| ext == "jsonl" || ext == "json")
            {
                found.push((path, info));
            }
        }
    }
    found
}

/// 接着往下读。最后一行可能还没写完，留到下次
fn read_chat(path: &Path, place: &mut Place, found: &mut Vec<Record>) -> io::Result<()> {
    let mut file = fs::File::open(path)?;
    if path.extension().is_some_and(|ext| ext == "json") {
        let size = file.metadata()?.len();
        let chat: Chat = serde_json::from_reader(BufReader::new(file))?;
        for message in chat.messages {
            message.count(place, found);
        }
        place.offset = size;
        return Ok(());
    }
    file.seek(SeekFrom::Start(place.offset))?;
    let mut file = BufReader::new(file);
    let mut line = vec![];
    loop {
        line.clear();
        let size = file.read_until(b'\n', &mut line)?;
        if line.last() != Some(&b'\n') {
            return Ok(());
        }
        place.offset += size as u64;
        if let Ok(message) = serde_json::from_slice::<Message>(&line) {
            message.count(place, found);
        }
    }
}

enum Field<'a> {
    Number(u64),
    Bytes(&'a [u8]),
}

fn varint(data: &mut &[u8]) -> Option<u64> {
    let mut value = 0;
    for shift in (0..64).step_by(7) {
        let (first, rest) = data.split_first()?;
        *data = rest;
        value |= u64::from(first & 0x7f) << shift;
        if first & 0x80 == 0 {
            return Some(value);
        }
    }
    None
}

/// protobuf 里的一项。看不懂就当到头了
fn field<'a>(data: &mut &'a [u8]) -> Option<(u64, Field<'a>)> {
    let key = varint(data)?;
    let size = match key & 7 {
        0 => return Some((key >> 3, Field::Number(varint(data)?))),
        1 => 8,
        2 => usize::try_from(varint(data)?).ok()?,
        5 => 4,
        _ => return None,
    };
    let (value, rest) = data.split_at_checked(size)?;
    *data = rest;
    Some((key >> 3, Field::Bytes(value)))
}

fn fields(mut data: &[u8]) -> impl Iterator<Item = (u64, Field<'_>)> {
    std::iter::from_fn(move || field(&mut data))
}

fn bytes(data: &[u8], at: u64) -> Option<&[u8]> {
    fields(data).find_map(|(id, value)| match value {
        Field::Bytes(value) if id == at => Some(value),
        _ => None,
    })
}

/// 没写的就是 0
fn number(data: &[u8], at: u64) -> u64 {
    let found = fields(data).find_map(|(id, value)| match value {
        Field::Number(value) if id == at => Some(value),
        _ => None,
    });
    found.unwrap_or(0)
}

fn text(data: &[u8], at: u64) -> Option<&str> {
    let text = std::str::from_utf8(bytes(data, at)?).ok()?;
    (!text.is_empty()).then_some(text)
}

/// 秒和纳秒，换成毫秒
fn time(data: &[u8]) -> u64 {
    number(data, 1).saturating_mul(1000) + number(data, 2) / 1_000_000
}

/// `gen_metadata` 里的一行，是一次请求。时间要到第几步里找。
/// 编号是 Antigravity 2.40.1 里 `CortexStepGeneratorMetadata` 的
fn request(data: &[u8]) -> Option<(Record, i64)> {
    let chat = bytes(data, 1)?;
    let usage = bytes(chat, 4)?;
    let id = text(usage, 11).or_else(|| text(usage, 7))?;
    let step = match fields(data).find(|(id, _)| *id == 2)?.1 {
        Field::Number(step) => step,
        Field::Bytes(mut steps) => varint(&mut steps)?,
    };
    let took = |at| bytes(chat, at).map_or(0, time);
    let record = Record {
        id: short_id(id),
        at: 0,
        model: plain(
            text(chat, 21)
                .or_else(|| text(chat, 19))
                .unwrap_or_default(),
        ),
        // 新写进缓存的也是新输入
        fresh: number(usage, 2) + number(usage, 4),
        cached: number(usage, 5),
        // 含思考
        output: number(usage, 3),
        // 等第一个字，加上写完
        took: took(11) + took(12),
    };
    Some((record, i64::try_from(step).ok()?))
}

/// 最后一行可能还在写，下次再读一遍，编号会去重
fn read_conversation(path: &Path, place: &mut Place, found: &mut Vec<Record>) -> Result<(), i32> {
    let reader = Reader::open(path)?;
    let mut requests = vec![];
    let mut read = |from: u64| -> Result<Option<u64>, i32> {
        let from = i64::try_from(from).unwrap_or(0);
        let sql = "SELECT idx, data FROM gen_metadata WHERE idx >= ?1 ORDER BY idx";
        let mut last = None;
        reader.rows(sql, from, |at, data| {
            last = u64::try_from(at).ok();
            requests.extend(request(data));
        })?;
        Ok(last)
    };
    let mut last = read(place.offset)?;
    // 退回到前面重新聊，行数变少了
    if place.offset > 0 && last.is_none() {
        last = read(0)?;
    }
    place.offset = last.unwrap_or(0);
    for (mut record, step) in requests {
        let mut at = None;
        reader.rows(
            "SELECT idx, metadata FROM steps WHERE idx = ?1",
            step,
            |_, data| {
                at = bytes(data, 1).map(time);
            },
        )?;
        // 不知道是哪天的就不算
        if let Some(at) = at {
            record.at = at;
            found.push(record);
        }
    }
    Ok(())
}

/// 数据库和它还没合并的改动，变了才读。它开着时目录里记的大小是旧的，要直接问文件
fn stamp(path: &Path) -> u64 {
    let mut hash = DefaultHasher::new();
    let mut log = path.as_os_str().to_owned();
    log.push("-wal");
    for file in [path, Path::new(&log)] {
        let info = fs::metadata(file).ok();
        info.map(|info| (info.len(), info.modified().ok()))
            .hash(&mut hash);
    }
    hash.finish()
}

/// 读新写的，返回有没有往下读。`account` 是账号自己的目录
pub(crate) fn look(account: &Path, places: &mut Places, found: &mut Vec<Record>) -> bool {
    let home = account.join(gemini::FOLDER);
    let name = |path: &Path| {
        let path = path.strip_prefix(&home).unwrap_or(path);
        path.to_string_lossy().into_owned()
    };
    let mut changed = false;
    for (path, info) in chats(&home) {
        let known = places.get(&name(&path)).cloned().unwrap_or_default();
        if known.offset == info.len() {
            continue;
        }
        // 变短了是重写过
        let mut place =
            if known.offset > info.len() || path.extension().is_some_and(|ext| ext == "json") {
                Place::default()
            } else {
                known.clone()
            };
        if read_chat(&path, &mut place, found).is_ok() && place != known {
            changed = true;
            places.insert(name(&path), place);
        }
    }
    let conversations = fs::read_dir(home.join(r"antigravity\conversations"));
    for entry in conversations.into_iter().flatten().flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|ext| ext != "db") {
            continue;
        }
        let known = places.get(&name(&path)).cloned().unwrap_or_default();
        let stamp = stamp(&path);
        if known.stamp == stamp {
            continue;
        }
        let mut place = Place { stamp, ..known };
        // 刚建好还没有表，或者正忙，下次再读
        if read_conversation(&path, &mut place, found).is_ok() {
            changed = true;
            places.insert(name(&path), place);
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sqlite;

    fn varint(mut value: u64) -> Vec<u8> {
        let mut data = vec![];
        while value > 0x7f {
            data.push(value as u8 | 0x80);
            value >>= 7;
        }
        data.push(value as u8);
        data
    }

    fn num(id: u64, value: u64) -> Vec<u8> {
        [varint(id << 3), varint(value)].concat()
    }

    fn part(id: u64, data: &[u8]) -> Vec<u8> {
        [
            varint(id << 3 | 2),
            varint(data.len() as u64),
            data.to_vec(),
        ]
        .concat()
    }

    fn insert(table: &str, at: u64, column: &str, data: &[u8]) -> String {
        let hex: String = data.iter().map(|byte| format!("{byte:02x}")).collect();
        format!("INSERT OR REPLACE INTO {table} (idx, {column}) VALUES ({at}, x'{hex}');")
    }

    /// 和 Antigravity 2.40.1 写的一样：输入 400，缓存 600，输出 80，等了 1.5 秒，写了 0.5 秒
    fn turn(at: u64, id: &str) -> String {
        let usage = [
            num(1, 1036),
            num(2, 400),
            num(3, 80),
            num(5, 600),
            num(9, 30),
            part(11, id.as_bytes()),
        ]
        .concat();
        let chat = [
            part(1, "保密".as_bytes()),
            part(4, &usage),
            part(11, &[num(1, 1), num(2, 500_000_000)].concat()),
            part(12, &num(2, 500_000_000)),
            part(19, b"gemini-test"),
            part(21, b"Gemini 3.1 Pro"),
        ]
        .concat();
        let step = 2 * at + 1;
        // 第几步是挤在一起写的
        let data = [part(2, &varint(step)), part(1, &chat)].concat();
        let time = part(
            1,
            &[num(1, 1_798_000_000 + at), num(2, 250_000_000)].concat(),
        );
        insert("gen_metadata", at, "data", &data) + &insert("steps", step, "metadata", &time)
    }

    #[test]
    fn antigravity_requests_are_counted_with_their_time() {
        let account = std::env::temp_dir().join(format!("ioswitch-agy-{}", std::process::id()));
        let _ = fs::remove_dir_all(&account);
        let dir = account.join(r".gemini\antigravity\conversations");
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.db");
        let (mut places, mut found) = (Places::new(), vec![]);
        // 刚建好还没有表
        fs::write(&file, "").unwrap();
        assert!(!look(&account, &mut places, &mut found));

        let tables = "PRAGMA journal_mode = WAL;
            CREATE TABLE gen_metadata (idx integer PRIMARY KEY, data blob);
            CREATE TABLE steps (idx integer PRIMARY KEY, metadata blob);";
        sqlite::run(
            &file,
            &format!("{tables}{}{}", turn(0, "r0"), turn(1, "r1")),
        )
        .unwrap();
        assert!(look(&account, &mut places, &mut found));
        assert_eq!(found.len(), 2);
        let first = Record {
            id: short_id("r0"),
            at: 1_798_000_000_250,
            model: "Gemini 3.1 Pro".into(),
            fresh: 400,
            cached: 600,
            output: 80,
            took: 2000,
        };
        assert_eq!(found[0], first);
        // 读的时候可能留下 -wal，之后没变就不再读
        look(&account, &mut places, &mut found);
        assert!(!look(&account, &mut places, &mut found));

        let ids = |places: &mut Places| {
            let mut found = vec![];
            assert!(look(&account, places, &mut found));
            found.iter().map(|record| record.id).collect::<Vec<_>>()
        };
        // 只读新的，和可能没写完的最后一行
        sqlite::run(&file, &turn(2, "r2")).unwrap();
        assert_eq!(ids(&mut places), ["r1", "r2"].map(short_id));
        // 退回到第一句重新聊；坏的和还没有用量的那行跳过
        let broken = insert("gen_metadata", 1, "data", b"\x0a\xff\xff");
        sqlite::run(
            &file,
            &format!("DELETE FROM gen_metadata WHERE idx > 0;{broken}"),
        )
        .unwrap();
        assert_eq!(ids(&mut places), [short_id("r0")]);
        sqlite::run(&file, &turn(1, "r3")).unwrap();
        assert_eq!(ids(&mut places), [short_id("r3")]);
        fs::remove_dir_all(account).unwrap();
    }

    #[test]
    fn gemini_chats_are_counted_without_waiting_for_tools() {
        let account = std::env::temp_dir().join(format!("ioswitch-gemini-{}", std::process::id()));
        let _ = fs::remove_dir_all(&account);
        let chats = account.join(r".gemini\tmp\work\chats");
        fs::create_dir_all(chats.join("parent")).unwrap();
        let line = |id: &str, time: &str, rest: &str| {
            format!("{{\"id\":\"{id}\",\"timestamp\":\"2026-12-27T{time}Z\",{rest}}}")
        };
        let reply = |id: &str, time: &str, rest: &str| {
            let tokens = r#""tokens":{"input":1000,"output":50,"cached":600,"thoughts":30,"tool":0,"total":1080}"#;
            line(
                id,
                time,
                &format!(r#""type":"gemini","model":"gemini-2.5-flash",{tokens}{rest}"#),
            )
        };
        let user =
            |id: &str, time: &str| line(id, time, r#""type":"user","content":[{"text":"保密"}]"#);
        let text = [
            r#"{"sessionId":"s","projectHash":"h","kind":"main"}"#.into(),
            user("u1", "10:00:00.000"),
            r#"{"$set":{"lastUpdated":"2026-12-27T10:00:00.000Z"}}"#.into(),
            reply("g1", "10:00:03.000", ""),
            // 工具跑了一分钟，跑完把同一条再写一遍
            reply("g1", "10:00:03.000", r#","toolCalls":[{"id":"x"}]"#),
            user("u2", "10:01:03.000"),
            reply("g2", "10:01:05.000", ""),
        ]
        .join("\n");
        let file = chats.join("session-a.jsonl");
        // 最后一行还没写完
        fs::write(&file, &text).unwrap();
        let (mut places, mut found) = (Places::new(), vec![]);
        assert!(look(&account, &mut places, &mut found));
        found.dedup_by_key(|record| record.id);
        assert_eq!(found.len(), 1);
        fs::write(&file, text + "\n").unwrap();
        assert!(look(&account, &mut places, &mut found));
        let took: Vec<_> = found.iter().map(|record| record.took).collect();
        assert_eq!(took, [3000, 2000]);
        assert_eq!(
            (found[1].fresh, found[1].cached, found[1].output),
            (400, 600, 80)
        );
        assert!(!look(&account, &mut places, &mut found));

        // 子代理的，和老版本的
        fs::write(
            chats.join(r"parent\b.jsonl"),
            reply("g3", "10:02:00.000", "") + "\n",
        )
        .unwrap();
        let old = format!(
            r#"{{"sessionId":"s","messages":[{}]}}"#,
            reply("g4", "10:03:00.000", "")
        );
        fs::write(chats.join("session-old.json"), old).unwrap();
        assert!(look(&account, &mut places, &mut found));
        assert_eq!(found.len(), 4);
        fs::remove_dir_all(account).unwrap();
    }
}
