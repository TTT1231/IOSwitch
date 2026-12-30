//! Gemini 账号用了多少 Token。Antigravity 和终端里的 `agy` 每个对话一个 SQLite，里面是 protobuf，
//! 格式一样，各放各的。两边加在一起。

use std::{
    fs,
    hash::{DefaultHasher, Hash as _, Hasher as _},
    path::Path,
};

use crate::{
    gemini,
    sqlite::Reader,
    usage::{Place, Places, Record, plain, short_id},
};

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

/// `gen_metadata` 里的一行，是一次请求。时间优先到第几步里找，找不到时用 `chat_start_metadata` 的。
/// 编号是 Antigravity 2.40.1 里 `CortexStepGeneratorMetadata` 的，`agy` 1.6.4 一样
fn request(data: &[u8]) -> Option<(Record, Option<i64>)> {
    let chat = bytes(data, 1)?;
    let usage = bytes(chat, 4)?;
    let id = text(usage, 11)
        .or_else(|| text(usage, 7))
        .or_else(|| text(usage, 12))?;
    let step = fields(data)
        .find(|(id, _)| *id == 2)
        .and_then(|(_, value)| match value {
            Field::Number(step) => Some(step),
            Field::Bytes(mut steps) => varint(&mut steps),
        })
        .and_then(|step| i64::try_from(step).ok());
    let took = |at| bytes(chat, at).map_or(0, time);
    let started = bytes(chat, 9)
        .and_then(|start| bytes(start, 4))
        .map_or(0, time);
    let record = Record {
        id: short_id(id),
        at: started,
        model: plain(
            text(chat, 21)
                .or_else(|| text(chat, 19))
                .unwrap_or_default(),
        ),
        // 新写进缓存的也是新输入
        fresh: number(usage, 2) + number(usage, 4),
        cached: number(usage, 5),
        // 含思考；有的版本把思考和回复分开写，取较大值免得漏算
        output: number(usage, 3).max(number(usage, 9) + number(usage, 10)),
        // 等第一个字，加上写完
        took: took(11) + took(12),
    };
    Some((record, step))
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
        if let Some(step) = step {
            reader.rows(
                "SELECT idx, metadata FROM steps WHERE idx = ?1",
                step,
                |_, data| {
                    at = bytes(data, 1).map(time);
                },
            )?;
        }
        // 不知道是哪天的就不算
        if let Some(at) = at.or_else(|| (record.at > 0).then_some(record.at)) {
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
    let conversations = ["antigravity", gemini::AGY]
        .map(|name| fs::read_dir(home.join(name).join("conversations")));
    for entry in conversations.into_iter().flatten().flatten().flatten() {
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

        look(&account, &mut places, &mut found);

        // `agy` 的在另一个目录里，名字一样也不会混
        let dir = account.join(r".gemini\antigravity-cli\conversations");
        fs::create_dir_all(&dir).unwrap();
        sqlite::run(&dir.join("a.db"), &format!("{tables}{}", turn(0, "c0"))).unwrap();
        assert_eq!(ids(&mut places), [short_id("c0")]);
        look(&account, &mut places, &mut found);

        // 没有 step 时间和 response_id 时，用 chat_start_metadata 的时间和 provider_assigned_message_id；
        // thinking + response 大于 output 时按两者之和算
        let fallback_usage = [
            num(2, 100),
            num(3, 50),
            num(9, 30),
            num(10, 50),
            part(12, b"p0"),
        ]
        .concat();
        let fallback_start = part(4, &[num(1, 1_798_000_050)].concat());
        let fallback_chat = [
            part(4, &fallback_usage),
            part(9, &fallback_start),
            part(21, b"Gemini 3.1 Pro"),
        ]
        .concat();
        let fallback_data = part(1, &fallback_chat);
        sqlite::run(
            &dir.join("b.db"),
            &format!(
                "{tables}{}",
                insert("gen_metadata", 0, "data", &fallback_data)
            ),
        )
        .unwrap();
        let mut extra = vec![];
        assert!(look(&account, &mut places, &mut extra));
        assert_eq!(extra.len(), 1);
        assert_eq!(extra[0].id, short_id("p0"));
        assert_eq!(extra[0].at, 1_798_000_050_000);
        assert_eq!(extra[0].output, 80);

        fs::remove_dir_all(account).unwrap();
    }
}
