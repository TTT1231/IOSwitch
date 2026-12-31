//! Gemini 账号用了多少 Token。Antigravity 和终端里的 `agy` 每个对话一个 SQLite，里面是 protobuf，
//! 格式一样，各放各的。两边加在一起。

use std::{
    fs,
    hash::{DefaultHasher, Hash as _, Hasher as _},
    io::Read as _,
    path::{Path, PathBuf},
};

use crate::{
    gemini,
    sqlite::Reader,
    usage::{Place, Places, Record, plain, short_id},
};

/// 补算标记：旧版 `Place.began` 对 Gemini 为空，升级后对现存 `.db` 从头补扫一次再恢复增量
const SCAN_VERSION: u64 = 2;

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

struct Parsed<'a> {
    ids: Vec<u64>,
    execution_id: &'a str,
    steps: Vec<i64>,
    started: u64,
    model: String,
    fresh: u64,
    cached: u64,
    output: u64,
    took: u64,
}

/// `gen_metadata` 里的一行，是一次请求。时间优先到关联步骤里找，找不到时用 `chat_start_metadata` 的。
/// 编号是 Antigravity 2.40.1 / 44.9.1 里 `CortexStepGeneratorMetadata` 的，`agy` 一样
fn request(data: &[u8]) -> Option<Parsed<'_>> {
    let chat = bytes(data, 1)?;
    let usage = bytes(chat, 4)?;
    // 新写进缓存的也是新输入
    let fresh = number(usage, 2) + number(usage, 4);
    let cached = number(usage, 5);
    // 含思考；有的版本把思考和回复分开写，取较大值免得漏算
    let output = number(usage, 3).max(number(usage, 9) + number(usage, 10));
    // 用量还没写完的占位行留待下次补读，免得游标直接越过它
    if fresh == 0 && cached == 0 && output == 0 {
        return None;
    }
    let mut ids = vec![];
    for field in [11, 7, 12] {
        if let Some(id) = text(usage, field).map(short_id)
            && !ids.contains(&id)
        {
            ids.push(id);
        }
    }
    let mut steps = vec![];
    for (id, value) in fields(data) {
        if id != 2 {
            continue;
        }
        match value {
            Field::Number(step) => {
                if let Ok(step) = i64::try_from(step) {
                    steps.push(step);
                }
            }
            Field::Bytes(mut packed) => {
                while let Some(step) = varint(&mut packed) {
                    if let Ok(step) = i64::try_from(step) {
                        steps.push(step);
                    }
                }
            }
        }
    }
    let took = |at| bytes(chat, at).map_or(0, time);
    let started = bytes(chat, 9)
        .and_then(|start| bytes(start, 4))
        .map_or(0, time);
    let model = plain(
        text(chat, 21)
            .or_else(|| text(chat, 19))
            .or_else(|| text(chat, 22))
            .unwrap_or_default(),
    );
    Some(Parsed {
        ids,
        execution_id: text(data, 4).unwrap_or_default(),
        steps,
        started,
        model,
        fresh,
        cached,
        output,
        // 等第一个字，加上写完
        took: took(11) + took(12),
    })
}

/// `CortexStepMetadata` 里的时间戳：优先 `created_at`，没有时依次回退到 `started_at`、`viewable_at`、
/// `finished_generating_at`、`completed_at`
fn step_time(data: &[u8]) -> Option<u64> {
    [1, 32, 6, 7, 8]
        .into_iter()
        .find_map(|at| bytes(data, at).map(time).filter(|t| *t > 0))
}

fn resolve_row(
    reader: &Reader,
    name: &str,
    index: u64,
    data: &[u8],
) -> Result<Option<Record>, i32> {
    let Some(parsed) = request(data) else {
        return Ok(None);
    };
    let mut at = None;
    for step in parsed.steps {
        reader.rows(
            "SELECT idx, metadata FROM steps WHERE idx = ?1",
            step,
            |_, meta| {
                if at.is_none() {
                    at = step_time(meta);
                }
            },
        )?;
        if at.is_some() {
            break;
        }
    }
    // 步骤和用量可能分两次提交，时间还没写好时下次从这行补读。
    let Some(at) = at.or_else(|| (parsed.started > 0).then_some(parsed.started)) else {
        return Ok(None);
    };
    // Gemini 响应不带 ResponseId 时三个 ID 字段全为空：
    // - 有 execution_id 时不带文件名和步骤时间，这样 ForkDB 拷贝对话、或时间从 chat_start_metadata 切到 steps 时都不会重复算；
    // - 有正式 ID 且有 execution_id 时把兜底 ID 放进 aliases，避免先无 ID 后补 ID 时重复算
    let exec_fallback = (!parsed.execution_id.is_empty())
        .then(|| short_id(&format!("gemini:exec:{}:{index}", parsed.execution_id)));
    let mut ids = parsed.ids.into_iter();
    let (id, aliases) = match ids.next() {
        Some(id) => {
            let mut aliases: Vec<u64> = ids.collect();
            if let Some(fallback) = exec_fallback
                && fallback != id
                && !aliases.contains(&fallback)
            {
                aliases.push(fallback);
            }
            (id, aliases)
        }
        None => {
            let id = exec_fallback.unwrap_or_else(|| {
                let anchor = if parsed.started > 0 {
                    parsed.started
                } else {
                    at
                };
                short_id(&format!("gemini:{name}:{index}:{anchor}"))
            });
            (id, vec![])
        }
    };
    Ok(Some(Record {
        id,
        aliases,
        at,
        model: parsed.model,
        fresh: parsed.fresh,
        cached: parsed.cached,
        output: parsed.output,
        took: parsed.took,
    }))
}

fn read_conversation_named(
    path: &Path,
    name: &str,
    place: &mut Place,
    found: &mut Vec<Record>,
) -> Result<(), i32> {
    let reader = Reader::open(path)?;
    let read = |from: u64| {
        let mut rows = vec![];
        let from = i64::try_from(from).unwrap_or(0);
        let sql = "SELECT idx, data FROM gen_metadata WHERE idx >= ?1 ORDER BY idx";
        reader.rows(sql, from, |at, data| {
            if let Ok(index) = u64::try_from(at) {
                rows.push((index, data.to_vec()));
            }
        })?;
        Ok::<_, i32>(rows)
    };
    // 升级自旧版扫描标记时从头补扫一次，找回之前被跳过的占位行或无 ResponseId 的请求
    let start = if place.began == Some(SCAN_VERSION) && place.last != 0 {
        place.offset
    } else {
        0
    };
    let mut rows = read(start)?;
    // 退回重新聊后，到下次扫描时可能已经超过旧行数。对照原来那一行的请求编号。
    if start > 0 {
        let same = match rows.first() {
            Some((index, data)) if *index == start => {
                resolve_row(&reader, name, *index, data)?.is_some_and(|r| r.id == place.last)
            }
            _ => false,
        };
        if !same {
            rows = read(0)?;
        }
    }
    place.offset = 0;
    place.last = 0;
    let mut pending = false;
    for (index, data) in rows {
        match resolve_row(&reader, name, index, &data)? {
            Some(record) => {
                // 只有前面全部行都已落定时才推进游标，保持锚点落在最后一个完整行上，避免回退漏检
                if !pending {
                    place.offset = index;
                    place.last = record.id;
                }
                found.push(record);
            }
            None => {
                pending = true;
            }
        }
    }
    place.began = Some(SCAN_VERSION);
    Ok(())
}

/// 数据库和它还没合并的改动，变了才读。它开着时目录里记的大小是旧的，要直接问文件；
/// WAL 检查点后可能原地复用同一大小的文件，额外把文件头（变更计数 / WAL 盐值）也算进去
fn stamp(path: &Path) -> u64 {
    let mut hash = DefaultHasher::new();
    let mut log = path.as_os_str().to_owned();
    log.push("-wal");
    for file in [path, Path::new(&log)] {
        let info = fs::metadata(file).ok();
        info.map(|info| (info.len(), info.modified().ok()))
            .hash(&mut hash);
        let mut head = [0u8; 32];
        let read = fs::File::open(file)
            .and_then(|mut f| f.read(&mut head))
            .unwrap_or(0);
        head[..read].hash(&mut hash);
    }
    hash.finish()
}

/// `conversations` 目录下所有 `.db` 文件，含子目录，不跟随符号链接
fn databases(root: &Path) -> Vec<PathBuf> {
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
            } else if kind.is_file() && path.extension().is_some_and(|ext| ext == "db") {
                found.push(path);
            }
        }
    }
    found
}

/// 读新写的，返回有没有往下读。`account` 是账号自己的目录（Antigravity 与 `agy` 合并计入同一账号）
pub(crate) fn look(account: &Path, places: &mut Places, found: &mut Vec<Record>) -> bool {
    let home = account.join(gemini::FOLDER);
    let name = |path: &Path| {
        let path = path.strip_prefix(&home).unwrap_or(path);
        path.to_string_lossy().into_owned()
    };
    let mut changed = false;
    for app in ["antigravity", gemini::AGY] {
        for path in databases(&home.join(app).join("conversations")) {
            let key = name(&path);
            let known = places.get(&key).cloned().unwrap_or_default();
            let stamp = stamp(&path);
            if known.stamp == stamp && known.began == Some(SCAN_VERSION) {
                continue;
            }
            let mut place = known;
            place.stamp = stamp;
            // 刚建好还没有表，或者正忙，下次再读
            if read_conversation_named(&path, &key, &mut place, found).is_ok() {
                changed = true;
                places.insert(key, place);
            }
        }
    }
    changed
}

#[cfg(test)]
pub(crate) mod tests {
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
        turn_with_tokens(at, id, [400, 600, 80])
    }

    pub(crate) fn turn_with_tokens(at: u64, id: &str, [fresh, cached, output]: [u64; 3]) -> String {
        let usage = [
            num(1, 1036),
            num(2, fresh),
            num(3, output),
            num(5, cached),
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

    fn read_conversation(
        path: &Path,
        place: &mut Place,
        found: &mut Vec<Record>,
    ) -> Result<(), i32> {
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        read_conversation_named(path, &name, place, found)
    }

    #[test]
    fn gemini_revisits_pending_steps_and_rewritten_rows() {
        let dir =
            std::env::temp_dir().join(format!("ioswitch-agy-rollback-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.db");
        let mut place = Place::default();
        let mut found = vec![];
        sqlite::run(
            &file,
            &format!(
                "CREATE TABLE gen_metadata (idx integer PRIMARY KEY, data blob);
             CREATE TABLE steps (idx integer PRIMARY KEY, metadata blob);
             {}{}{}DELETE FROM steps WHERE idx = 1;",
                turn(0, "r0"),
                turn(1, "r1"),
                turn(2, "r2")
            ),
        )
        .unwrap();
        read_conversation(&file, &mut place, &mut found).unwrap();
        assert_eq!(found.len(), 2);
        sqlite::run(&file, &turn(0, "r0")).unwrap();
        found.clear();
        read_conversation(&file, &mut place, &mut found).unwrap();
        assert!(found.iter().any(|r| r.id == short_id("r0")));
        sqlite::run(
            &file,
            &format!("{}{}{}", turn(1, "new1"), turn(2, "new2"), turn(3, "new3")),
        )
        .unwrap();
        found.clear();
        read_conversation(&file, &mut place, &mut found).unwrap();
        for id in ["new1", "new2", "new3"] {
            assert!(found.iter().any(|r| r.id == short_id(id)), "{id}");
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn gemini_handles_zero_token_placeholder_missing_ids_step_fallbacks_and_upgrade_backfill() {
        let account =
            std::env::temp_dir().join(format!("ioswitch-agy-fixes-{}", std::process::id()));
        let _ = fs::remove_dir_all(&account);
        let ag_dir = account.join(r".gemini\antigravity\conversations");
        let cli_dir = account.join(r".gemini\antigravity-cli\conversations");
        fs::create_dir_all(&ag_dir).unwrap();
        fs::create_dir_all(&cli_dir).unwrap();
        let tables = "PRAGMA journal_mode = WAL;
            CREATE TABLE gen_metadata (idx integer PRIMARY KEY, data blob);
            CREATE TABLE steps (idx integer PRIMARY KEY, metadata blob);";

        // 1. 并发/延迟写入：idx=0 先写 0 Token 占位行，idx=1 和 idx=2 先落盘；稍后 idx=0 补上 10_000 Token
        let delayed = ag_dir.join("delayed.db");
        let placeholder = {
            let usage = [num(1, 1036), part(11, b"late-0")].concat();
            let chat = [part(4, &usage), part(21, b"Gemini 3.1 Pro")].concat();
            let data = [part(2, &varint(1)), part(1, &chat)].concat();
            let time = part(1, &[num(1, 1_798_000_000)].concat());
            insert("gen_metadata", 0, "data", &data) + &insert("steps", 1, "metadata", &time)
        };
        sqlite::run(
            &delayed,
            &format!(
                "{tables}{}{}{}",
                placeholder,
                turn_with_tokens(1, "done-1", [2_000, 7_000, 1_000]),
                turn_with_tokens(2, "done-2", [2_000, 7_000, 1_000])
            ),
        )
        .unwrap();
        let (mut places, mut found) = (Places::new(), vec![]);
        assert!(look(&account, &mut places, &mut found));
        assert_eq!(found.len(), 2);
        // 占位行随后补齐用量，游标没有越过它，能被补读回来
        sqlite::run(
            &delayed,
            &turn_with_tokens(0, "late-0", [2_000, 7_500, 500]),
        )
        .unwrap();
        let mut later = vec![];
        assert!(look(&account, &mut places, &mut later));
        let late = later
            .iter()
            .find(|r| r.id == short_id("late-0"))
            .expect("延迟补写的 idx=0 被跳过");
        assert_eq!(late.fresh + late.cached + late.output, 10_000);

        // 2. 在存在未完成占位行后发生回退重写，之前的已完成行变更也能检出
        sqlite::run(
            &delayed,
            &format!(
                "{}{}",
                turn(0, "base-0"),
                insert(
                    "gen_metadata",
                    2,
                    "data",
                    &[part(2, &varint(5)), part(1, &part(4, &num(1, 1036)))].concat()
                )
            ),
        )
        .unwrap();
        let mut mid = vec![];
        assert!(look(&account, &mut places, &mut mid));
        sqlite::run(
            &delayed,
            &format!(
                "{}{}{}",
                turn(1, "rewritten-1"),
                turn(2, "rewritten-2"),
                turn(3, "rewritten-3")
            ),
        )
        .unwrap();
        let mut after_rollback = vec![];
        assert!(look(&account, &mut places, &mut after_rollback));
        for id in ["rewritten-1", "rewritten-2", "rewritten-3"] {
            assert!(
                after_rollback.iter().any(|r| r.id == short_id(id)),
                "回退重写后的 {id} 被跳过"
            );
        }
        // 读 WAL 库时 SQLite 可能更新 -wal，先让 delayed.db 稳定下来再测新文件
        look(&account, &mut places, &mut vec![]);

        // 3. 三个 ID 字段全空（Gemini 响应没带 ResponseId），但有真实用量与时间戳：
        //    Antigravity 和 agy 同名文件不会互相覆盖，且重复扫描 ID 稳定
        let no_id_turn = |idx: u64, exec: &str, secs: u64, tokens: [u64; 3]| {
            let [fresh, cached, output] = tokens;
            let usage = [num(1, 1036), num(2, fresh), num(3, output), num(5, cached)].concat();
            let chat = [part(4, &usage), part(22, b"gemini-3.1-pro-preview")].concat();
            // step_indices 有两个步骤，第一个缺失，第二个只有 finished_generating_at（field 7）
            let packed_steps = [varint(2 * idx + 1), varint(2 * idx + 2)].concat();
            let data = [
                part(1, &chat),
                part(2, &packed_steps),
                part(4, exec.as_bytes()),
            ]
            .concat();
            let meta = part(7, &[num(1, secs)].concat());
            insert("gen_metadata", idx, "data", &data)
                + &insert("steps", 2 * idx + 2, "metadata", &meta)
        };
        sqlite::run(
            &ag_dir.join("same.db"),
            &format!(
                "{tables}{}",
                no_id_turn(0, "exec-ag", 1_798_000_100, [1_000, 4_000, 200])
            ),
        )
        .unwrap();
        sqlite::run(
            &cli_dir.join("same.db"),
            &format!(
                "{tables}{}",
                no_id_turn(0, "exec-cli", 1_798_000_100, [1_500, 3_500, 300])
            ),
        )
        .unwrap();
        let mut no_id_records = vec![];
        assert!(look(&account, &mut places, &mut no_id_records));
        assert_eq!(no_id_records.len(), 2);
        assert_ne!(no_id_records[0].id, no_id_records[1].id);
        assert!(
            no_id_records
                .iter()
                .all(|r| r.model == "gemini-3.1-pro-preview" && r.at == 1_798_000_100_000)
        );
        // Antigravity + agy 同一账号合计
        let total: u64 = no_id_records
            .iter()
            .map(|r| r.fresh + r.cached + r.output)
            .sum();
        assert_eq!(total, 5_200 + 5_300);
        // 先让 WAL 库的 -wal 状态稳定下来
        look(&account, &mut places, &mut vec![]);

        // 4. 从旧版测试包升级（stamp 相同但 began=None、offset 已经在末尾）时，自动从头补扫一次历史漏项
        let key = r"antigravity\conversations\same.db".to_string();
        let current_stamp = places[&key].stamp;
        let mut old = Place::default();
        old.offset = 5;
        old.last = short_id("old-tail");
        old.stamp = current_stamp;
        old.began = None;
        places.insert(key.clone(), old);
        let mut backfilled = vec![];
        assert!(look(&account, &mut places, &mut backfilled));
        assert_eq!(backfilled.len(), 1);
        assert_eq!(backfilled[0].id, no_id_records[0].id);
        assert_eq!(places[&key].began, Some(SCAN_VERSION));
        // 补扫完成后不再重复扫
        let mut again = vec![];
        assert!(!look(&account, &mut places, &mut again));

        // 5. ForkDB 拷贝对话、时间戳从 chat_start_metadata 切到 steps、以及先无 ID 后补 ResponseId 都不重复算
        let forked = ag_dir.join("forked.db");
        fs::copy(ag_dir.join("same.db"), &forked).unwrap();
        let mut forked_records = vec![];
        assert!(look(&account, &mut places, &mut forked_records));
        assert_eq!(forked_records.len(), 1);
        assert_eq!(
            forked_records[0].id, no_id_records[0].id,
            "ForkDB 拷贝出的无 ResponseId 请求必须保持相同 ID 以去重"
        );

        let shift_db = ag_dir.join("shift.db");
        let shift_usage_no_id = [num(1, 1036), num(2, 500), num(3, 100), num(5, 2_000)].concat();
        let shift_start = part(4, &[num(1, 1_798_000_200)].concat());
        let shift_chat_no_id = [
            part(4, &shift_usage_no_id),
            part(9, &shift_start),
            part(21, b"Gemini Neon (High)"),
        ]
        .concat();
        let shift_data_no_id = [
            part(1, &shift_chat_no_id),
            part(2, &varint(1)),
            part(4, b"exec-shift"),
        ]
        .concat();
        sqlite::run(
            &shift_db,
            &format!(
                "{tables}{}",
                insert("gen_metadata", 0, "data", &shift_data_no_id)
            ),
        )
        .unwrap();
        let mut shift_first = vec![];
        assert!(look(&account, &mut places, &mut shift_first));
        let first_id = shift_first
            .iter()
            .find(|r| r.model == "Gemini Neon (High)")
            .unwrap()
            .id;
        // 随后 steps 落盘了更晚的时间戳，并且 response_id 也补全了
        let shift_usage_with_id = [
            num(1, 1036),
            num(2, 500),
            num(3, 100),
            num(5, 2_000),
            part(11, b"resp-shift"),
        ]
        .concat();
        let shift_chat_with_id = [
            part(4, &shift_usage_with_id),
            part(9, &shift_start),
            part(21, b"Gemini Neon (High)"),
        ]
        .concat();
        let shift_data_with_id = [
            part(1, &shift_chat_with_id),
            part(2, &varint(1)),
            part(4, b"exec-shift"),
        ]
        .concat();
        let step_meta = part(1, &[num(1, 1_798_000_205)].concat());
        sqlite::run(
            &shift_db,
            &format!(
                "{}{}",
                insert("gen_metadata", 0, "data", &shift_data_with_id),
                insert("steps", 1, "metadata", &step_meta)
            ),
        )
        .unwrap();
        let mut shift_second = vec![];
        assert!(look(&account, &mut places, &mut shift_second));
        let second = shift_second
            .iter()
            .find(|r| r.id == short_id("resp-shift"))
            .expect("补全 response_id 后应识别到正式 ID");
        assert!(
            second.aliases.contains(&first_id),
            "补全 response_id 后必须通过 aliases 合并先前的兜底 ID"
        );

        fs::remove_dir_all(account).unwrap();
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
            aliases: vec![],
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
        // 锚点保持在最后一个完整行 r0 上，重读 r0 和新写入的 r3（由 Book 去重）
        assert_eq!(ids(&mut places), ["r0", "r3"].map(short_id));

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
