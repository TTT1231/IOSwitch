//! GPT、Claude 和 Gemini 账号用了多少 Token。从它们写在本机的对话记录里统计，只取数字、模型名和时间，
//! 不存对话内容。这里读 Codex 的，Claude 的在 `claude_usage.rs`，Gemini 的在 `gemini_usage.rs`。
//!
//! 每次请求有自己的编号，接着聊、分出来的对话和压缩过的旧记录里会再出现一次，按编号去重；
//! 同一次请求分多行写出时（如 Claude Code 的流式分块），保留最完整的那一条。
//! 统计好的另外存一份，删了对话也不会变少。

use std::{
    collections::{BTreeMap, HashMap},
    fs,
    io::{self, BufRead, BufReader, Seek as _, SeekFrom, Write as _},
    path::{Path, PathBuf},
    sync::Arc,
    thread,
    time::Duration,
};

use ioswitch_terminal::zone::Local;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use tauri::State;

use crate::{
    accounts::Platform,
    app::{Core, blocking, lock, now_ms},
    claude_usage, codex, gemini_usage,
    quota::{millis, sessions},
};

const LOOK: Duration = Duration::from_secs(5);
const DAY: i64 = 24 * 60 * 60 * 1000;
/// 分模型的留 90 天，每天的总数留一年，给活跃度用。多留几天，格子图从整周开始
const DETAIL: i64 = 90;
const KEPT: i64 = 372;
/// 一行一次请求，只往后加
const RECORDS: &str = "usage.csv";
/// 每个对话记录读到哪了
const PLACES: &str = "usage.json";
/// 算输出速度时只取足够长的样本，免得几个字的回复或瞬间返回把速度拉偏
const SPEED_MIN_OUTPUT: u64 = 64;
const SPEED_MIN_MS: u64 = 500;

/// 一次请求
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Record {
    pub id: u64,
    /// 毫秒
    pub at: u64,
    pub model: String,
    /// 不算缓存的输入
    pub fresh: u64,
    pub cached: u64,
    pub output: u64,
    /// 模型回复用了多久，毫秒。不含执行命令和等用户确认
    pub took: u64,
}

impl Record {
    fn line(&self) -> String {
        let Self {
            id,
            at,
            model,
            fresh,
            cached,
            output,
            took,
        } = self;
        format!("{id:016x},{at},{model},{fresh},{cached},{output},{took}\n")
    }

    fn parse(line: &str) -> Option<Self> {
        let mut parts = line.split(',');
        let id = u64::from_str_radix(parts.next()?, 16).ok()?;
        let at = parts.next()?.parse().ok()?;
        let model = parts.next()?.into();
        let mut number = || parts.next()?.parse().ok();
        Some(Self {
            id,
            at,
            model,
            fresh: number()?,
            cached: number()?,
            output: number()?,
            took: number()?,
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Place {
    /// 读到第几个字节，压缩过的是整个文件的大小，数据库是第几行
    pub offset: u64,
    /// 正在等模型回复，从什么时候开始的
    pub began: Option<u64>,
    /// 正在接着读的同一条请求的编号，用来给多行流式记录算总耗时
    pub last: u64,
    /// 数据库上次读的是哪个版本
    pub stamp: u64,
}

pub(crate) type Places = HashMap<String, Place>;

/// 对话记录里用得上的部分，别的都跳过
#[derive(Deserialize)]
struct Line<'a> {
    timestamp: &'a str,
    #[serde(rename = "type")]
    kind: &'a str,
    #[serde(default)]
    payload: Payload,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Payload {
    #[serde(rename = "type")]
    kind: Option<String>,
    role: Option<String>,
    response_id: Option<String>,
    model: Option<String>,
    usage: Option<Tokens>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Tokens {
    input_tokens: u64,
    cached_input_tokens: u64,
    output_tokens: u64,
}

pub(crate) fn short_id(id: &str) -> u64 {
    let hash = Sha256::digest(id);
    u64::from_be_bytes(std::array::from_fn(|at| hash[at]))
}

/// 存成一行，不能带逗号和换行
pub(crate) fn plain(model: &str) -> String {
    model.replace([',', '\n', '\r'], " ")
}

/// 模型开始回复之前的最后一件事：用户发话，或者命令、工具有了结果
fn starts(line: &Line<'_>) -> bool {
    let kind = line.payload.kind.as_deref().unwrap_or_default();
    match line.kind {
        "event_msg" => kind == "task_started",
        "response_item" => {
            kind.ends_with("_output")
                || kind == "message" && line.payload.role.as_deref() != Some("assistant")
        }
        _ => false,
    }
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
        let Some(at) = millis(line.timestamp) else {
            continue;
        };
        if starts(&line) {
            place.began = Some(at);
        }
        if line.kind != "token_usage_record" {
            continue;
        }
        let Payload {
            response_id: Some(id),
            usage: Some(usage),
            model,
            ..
        } = line.payload
        else {
            continue;
        };
        let model = model.unwrap_or_default();
        found.push(Record {
            id: short_id(&id),
            at,
            model: plain(&model),
            fresh: usage.input_tokens.saturating_sub(usage.cached_input_tokens),
            cached: usage.cached_input_tokens,
            output: usage.output_tokens,
            took: place
                .began
                .take()
                .map_or(0, |began| at.saturating_sub(began)),
        });
    }
}

/// 单次请求的输出速度，单位 0.1 Token/秒。样本太短时不算
fn speed_tenth(record: &Record) -> Option<u32> {
    if record.output < SPEED_MIN_OUTPUT || record.took < SPEED_MIN_MS {
        return None;
    }
    let tenth = (u128::from(record.output) * 10_000 + u128::from(record.took) / 2)
        / u128::from(record.took);
    u32::try_from(tenth).ok().filter(|&value| value > 0)
}

#[derive(Default)]
struct Bucket {
    fresh: u64,
    cached: u64,
    output: u64,
    /// 各档速度（0.1 Token/秒）出现了几次，前端按任意范围合并算中位数
    speeds: BTreeMap<u32, u32>,
}

impl Bucket {
    fn add(&mut self, record: &Record) {
        self.fresh += record.fresh;
        self.cached += record.cached;
        self.output += record.output;
        if let Some(speed) = speed_tenth(record) {
            *self.speeds.entry(speed).or_default() += 1;
        }
    }
}

/// 同一次请求分多行写出时，后面的行有更完整的用量或耗时
fn richer(old: &Record, new: &Record) -> bool {
    (new.output, new.fresh, new.cached, new.took) > (old.output, old.fresh, old.cached, old.took)
}

/// 一个账号的
#[derive(Default)]
struct Book {
    dir: PathBuf,
    records: Vec<Record>,
    index: HashMap<u64, usize>,
    places: Places,
}

/// 读新写的，返回有没有往下读
fn look(account: &Path, places: &mut Places, found: &mut Vec<Record>) -> bool {
    let mut changed = false;
    for (path, info) in sessions(&account.join(codex::FOLDER)) {
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let known = places.get(&name).cloned().unwrap_or_default();
        if known.offset == info.len() {
            continue;
        }
        let packed = name.ends_with(".zst");
        // 变短了是重写过
        let mut place = if packed || known.offset > info.len() {
            Place::default()
        } else {
            known.clone()
        };
        let read = fs::File::open(&path).and_then(|mut file| {
            if packed {
                let unpacked = ruzstd::decoding::StreamingDecoder::new(BufReader::new(file))
                    .map_err(io::Error::other)?;
                return read(BufReader::new(unpacked), &mut place, found);
            }
            file.seek(SeekFrom::Start(place.offset))?;
            read(BufReader::new(file), &mut place, found)
        });
        if packed {
            // 坏了的也不再读
            place = Place {
                offset: info.len(),
                ..Place::default()
            };
        } else if read.is_err() {
            continue;
        }
        if place != known {
            changed = true;
            places.insert(name, place);
        }
    }
    changed
}

impl Book {
    fn open(dir: &Path, now: u64) -> Self {
        let text = fs::read_to_string(dir.join(RECORDS)).unwrap_or_default();
        let all: Vec<_> = text.lines().filter_map(Record::parse).collect();
        let oldest = now.saturating_sub((KEPT * DAY) as u64);
        let count = all.len();
        let mut records: Vec<Record> = vec![];
        let mut index = HashMap::new();
        for record in all {
            if record.at < oldest {
                continue;
            }
            match index.get(&record.id).copied() {
                Some(at) => {
                    if richer(&records[at], &record) {
                        records[at] = record;
                    }
                }
                None => {
                    index.insert(record.id, records.len());
                    records.push(record);
                }
            }
        }
        if records.len() < count {
            // 先写到旁边再换上，写一半断电也不丢
            let next = dir.join("usage.tmp");
            let text: String = records.iter().map(Record::line).collect();
            let _ = fs::write(&next, text).and_then(|()| fs::rename(next, dir.join(RECORDS)));
        }
        let places = fs::read(dir.join(PLACES)).ok();
        Self {
            dir: dir.into(),
            records,
            index,
            places: places
                .and_then(|text| serde_json::from_slice(&text).ok())
                .unwrap_or_default(),
        }
    }

    /// 读新写的。先存数字再存读到哪，中间断了只是下次重读，编号会去重
    fn look(&mut self, kind: Platform) -> io::Result<()> {
        let mut found = vec![];
        let changed = match kind {
            Platform::Gemini => gemini_usage::look(&self.dir, &mut self.places, &mut found),
            Platform::Claude => claude_usage::look(&self.dir, &mut self.places, &mut found),
            Platform::Gpt => look(&self.dir, &mut self.places, &mut found),
        };
        // 同一次扫描里同一条请求可能出现多行（流式分块），先合并成最完整的一条
        let mut merged: Vec<Record> = vec![];
        let mut seen: HashMap<u64, usize> = HashMap::new();
        for record in found {
            match seen.get(&record.id).copied() {
                Some(at) => {
                    if richer(&merged[at], &record) {
                        merged[at] = record;
                    }
                }
                None => {
                    seen.insert(record.id, merged.len());
                    merged.push(record);
                }
            }
        }
        let mut write = vec![];
        for record in merged {
            match self.index.get(&record.id).copied() {
                Some(at) => {
                    if richer(&self.records[at], &record) {
                        write.push(record);
                    }
                }
                None => write.push(record),
            }
        }
        if !write.is_empty() {
            let text: String = write.iter().map(Record::line).collect();
            let mut file = fs::File::options()
                .create(true)
                .append(true)
                .open(self.dir.join(RECORDS))?;
            file.write_all(text.as_bytes())?;
            for record in write {
                match self.index.get(&record.id).copied() {
                    Some(at) => self.records[at] = record,
                    None => {
                        self.index.insert(record.id, self.records.len());
                        self.records.push(record);
                    }
                }
            }
        }
        if changed {
            fs::write(self.dir.join(PLACES), serde_json::to_vec(&self.places)?)?;
        }
        Ok(())
    }

    fn count(&self, local: &Local, now: u64) -> Usage {
        let (today, _) = local.day_and_hour(now);
        let mut rows = BTreeMap::<(i64, u32, &str), Bucket>::new();
        let mut days = BTreeMap::<i64, Bucket>::new();
        for record in &self.records {
            let (day, hour) = local.day_and_hour(record.at);
            let ago = today - day;
            if !(0..KEPT).contains(&ago) {
                continue;
            }
            days.entry(day).or_default().add(record);
            if ago < DETAIL {
                // 只有今天按小时看
                let hour = if ago == 0 { hour } else { 0 };
                rows.entry((day, hour, &record.model))
                    .or_default()
                    .add(record);
            }
        }
        let rows = rows.into_iter().map(|((day, hour, model), bucket)| Row {
            day,
            hour,
            model: model.into(),
            fresh: bucket.fresh,
            cached: bucket.cached,
            output: bucket.output,
            speeds: bucket.speeds.into_iter().collect(),
        });
        let days = days.into_iter().map(|(day, bucket)| Day {
            day,
            fresh: bucket.fresh,
            cached: bucket.cached,
            output: bucket.output,
            speeds: bucket.speeds.into_iter().collect(),
        });
        Usage {
            rows: rows.collect(),
            days: days.collect(),
        }
    }
}

/// 一天里一个模型的，今天的再按小时分
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Row {
    /// 从 1970 年 1 月 1 日起的第几天，按电脑原来的时区算
    pub day: i64,
    pub hour: u32,
    pub model: String,
    pub fresh: u64,
    pub cached: u64,
    pub output: u64,
    /// 合格样本的速度分布，每项是 `(0.1 Token/秒, 次数)`
    pub speeds: Vec<(u32, u32)>,
}

/// 一天里全部模型的
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Day {
    pub day: i64,
    pub fresh: u64,
    pub cached: u64,
    pub output: u64,
    /// 合格样本的速度分布，每项是 `(0.1 Token/秒, 次数)`
    pub speeds: Vec<(u32, u32)>,
}

#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct Usage {
    pub rows: Vec<Row>,
    /// 最近一年每天的
    pub days: Vec<Day>,
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub today: i64,
    pub hour: u32,
    pub accounts: HashMap<String, Usage>,
}

#[derive(Default)]
pub(crate) struct Books {
    all: HashMap<String, Book>,
}

impl Core {
    /// 节点会改 Windows 的时区，用量按电脑原来的算
    fn local_zone(&self) -> Local {
        let zone = self.manager.settings().zone.as_ref();
        Local::new(zone.and_then(|zone| zone.original()).as_ref())
    }

    /// 读一遍新写的对话记录
    pub fn look_usage(&self) {
        // 读的时候不能换存放位置
        let _data = self.use_web_data();
        let (root, all) = self.counted_accounts();
        let now = now_ms();
        let mut books = lock(&self.usage);
        books
            .all
            .retain(|id, _| all.iter().any(|(own, _)| own == id));
        for (id, kind) in all {
            let dir = root.join(&id);
            if !dir.is_dir() {
                continue;
            }
            let book = books.all.entry(id.clone()).or_default();
            if book.dir != dir {
                *book = Book::open(&dir, now);
            }
            // 存不下来时下次再读一遍
            let _ = book.look(kind);
        }
    }

    /// 全部 GPT、Claude 和 Gemini 账号的用量
    pub fn usage(&self) -> Report {
        let (local, now) = (self.local_zone(), now_ms());
        let (today, hour) = local.day_and_hour(now);
        let books = lock(&self.usage);
        let accounts = books
            .all
            .iter()
            .map(|(id, book)| (id.clone(), book.count(&local, now)));
        Report {
            today,
            hour,
            accounts: accounts.collect(),
        }
    }

    pub fn watch_usage(self: &Arc<Self>) {
        let core = Arc::downgrade(self);
        thread::spawn(move || {
            while let Some(core) = core.upgrade() {
                core.look_usage();
                drop(core);
                thread::sleep(LOOK);
            }
        });
    }
}

#[tauri::command]
pub async fn usage(core: State<'_, Arc<Core>>) -> Result<Report, String> {
    blocking(core, |core| Ok(core.usage())).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(time: &str, kind: &str, payload: &str) -> String {
        format!(r#"{{"timestamp":"2026-12-26T{time}Z","type":"{kind}","payload":{payload}}}"#)
            + "\n"
    }

    fn reply(time: &str, id: &str, model: &str, tokens: [u64; 3]) -> String {
        let [input, cached, output] = tokens;
        let usage = format!(
            r#"{{"response_id":"{id}","model":"{model}","usage":{{"input_tokens":{input},"cached_input_tokens":{cached},"output_tokens":{output},"total_tokens":0}}}}"#
        );
        line(time, "token_usage_record", &usage)
    }

    fn at(time: &str) -> u64 {
        millis(&format!("2026-12-26T{time}Z")).unwrap()
    }

    #[test]
    fn every_request_counts_once_and_waiting_for_tools_does_not() {
        let dir = std::env::temp_dir().join(format!("ioswitch-usage-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let chats = dir.join(codex::FOLDER).join("sessions/2026/12/26");
        fs::create_dir_all(&chats).unwrap();
        let first = chats.join("rollout-a.jsonl");
        let start = [
            line(
                "10:00:00.000",
                "response_item",
                r#"{"type":"message","role":"user","content":[{"text":"保密"}]}"#,
            ),
            line(
                "10:00:02.000",
                "response_item",
                r#"{"type":"message","role":"assistant"}"#,
            ),
            reply("10:00:04.000", "r1", "gpt-a", [1000, 600, 80]),
            // 命令跑了一分钟
            line(
                "10:01:04.000",
                "response_item",
                r#"{"type":"custom_tool_call_output","output":"x"}"#,
            ),
            reply("10:01:05.000", "r2", "gpt,b", [2000, 2000, 20]),
        ]
        .concat();
        // 最后一行还没写完
        fs::write(&first, format!("{start}{{\"timestamp\"")).unwrap();
        let now = at("12:00:00.000");
        let mut book = Book::open(&dir, now);
        book.look(Platform::Gpt).unwrap();
        let took: Vec<_> = book.records.iter().map(|record| record.took).collect();
        assert_eq!(took, [4000, 1000]);

        let rest = reply("10:02:00.000", "r3", "gpt-a", [10, 0, 5]);
        fs::write(&first, format!("{start}{rest}")).unwrap();
        // 分出来的对话带着原来的记录
        let forked = start + &reply("11:00:00.000", "r4", "gpt-a", [1, 0, 1]);
        fs::write(chats.join("rollout-b.jsonl"), &forked).unwrap();
        book.look(Platform::Gpt).unwrap();
        assert_eq!(book.records.len(), 4);

        // 压缩过的旧记录，和原来的一样，多一条没读过的
        let packed = forked + &reply("11:30:00.000", "r5", "gpt-a", [3, 0, 4]);
        let level = ruzstd::encoding::CompressionLevel::Fastest;
        let packed = ruzstd::encoding::compress_to_vec(packed.as_bytes(), level);
        fs::write(chats.join("rollout-b.jsonl.zst"), packed).unwrap();
        fs::write(chats.join("rollout-c.jsonl.zst"), "坏的").unwrap();
        fs::remove_file(chats.join("rollout-b.jsonl")).unwrap();
        book.look(Platform::Gpt).unwrap();

        // 重新打开，对话全删了，数字还在
        fs::remove_dir_all(dir.join(codex::FOLDER)).unwrap();
        let mut book = Book::open(&dir, now);
        book.look(Platform::Gpt).unwrap();
        let local = Local::utc();
        let usage = book.count(&local, now);
        let day = i64::try_from(now).unwrap() / DAY;
        let [whole] = &usage.days[..] else {
            panic!("{:?}", usage.days);
        };
        assert_eq!(whole.day, day);
        assert_eq!(whole.fresh + whole.output, 400 + 80 + 20 + 15 + 2 + 7);
        let sum = |pick: fn(&Row) -> u64| usage.rows.iter().map(pick).sum::<u64>();
        assert_eq!(whole.cached, sum(|row| row.cached));
        // 只有 r1（80 token / 4000ms = 20.0 token/s）达到样本门槛
        assert_eq!(whole.speeds, [(200, 1)]);
        let models: Vec<_> = usage
            .rows
            .iter()
            .map(|row| {
                (
                    row.hour,
                    row.model.as_str(),
                    row.fresh,
                    row.cached,
                    row.output,
                )
            })
            .collect();
        assert_eq!(
            models,
            [
                (10, "gpt b", 0, 2000, 20),
                (10, "gpt-a", 410, 600, 85),
                (11, "gpt-a", 4, 0, 5)
            ]
        );
        for file in [RECORDS, PLACES] {
            let text = fs::read_to_string(dir.join(file)).unwrap();
            assert!(!text.contains("保密"), "存了对话内容");
        }

        // 过了几天就不按小时分了，过了一年的不留
        let later = now + 5 * DAY as u64;
        assert!(
            book.count(&local, later)
                .rows
                .iter()
                .all(|row| row.hour == 0)
        );
        assert_eq!(
            Book::open(&dir, now + (KEPT * DAY) as u64 + 1)
                .records
                .len(),
            0
        );
        assert_eq!(fs::read_to_string(dir.join(RECORDS)).unwrap(), "");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn streaming_updates_keep_the_richest_record_and_compact_on_open() {
        let dir =
            std::env::temp_dir().join(format!("ioswitch-usage-claude-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let chats = dir.join(r".claude\projects\work");
        fs::create_dir_all(&chats).unwrap();
        let file = chats.join("a.jsonl");
        let first = concat!(
            r#"{"type":"user","timestamp":"2026-12-26T10:00:00.000Z"}"#,
            "\n",
            r#"{"type":"assistant","timestamp":"2026-12-26T10:00:02.000Z","message":{"id":"msg_1","model":"claude-opus-4-6","usage":{"input_tokens":100,"cache_creation_input_tokens":200,"cache_read_input_tokens":500,"output_tokens":10}}}"#,
            "\n",
        );
        fs::write(&file, first).unwrap();
        let now = at("12:00:00.000");
        let mut book = Book::open(&dir, now);
        book.look(Platform::Claude).unwrap();
        assert_eq!(book.records.len(), 1);
        assert_eq!((book.records[0].output, book.records[0].took), (10, 2000));

        // 同一请求后续流式块有更大的 output 和耗时，覆盖旧值；旧分块再次出现时不回退
        let more = concat!(
            r#"{"type":"assistant","timestamp":"2026-12-26T10:00:05.000Z","message":{"id":"msg_1","model":"claude-opus-4-6","usage":{"input_tokens":100,"cache_creation_input_tokens":200,"cache_read_input_tokens":500,"output_tokens":180}}}"#,
            "\n",
        );
        fs::write(&file, format!("{first}{more}")).unwrap();
        fs::write(chats.join("forked.jsonl"), first).unwrap();
        book.look(Platform::Claude).unwrap();
        assert_eq!(book.records.len(), 1);
        assert_eq!(
            (
                book.records[0].fresh,
                book.records[0].cached,
                book.records[0].output,
                book.records[0].took,
            ),
            (300, 500, 180, 5000)
        );
        // 磁盘上先追加，重新打开时自动合并去重
        assert_eq!(
            fs::read_to_string(dir.join(RECORDS))
                .unwrap()
                .lines()
                .count(),
            2
        );
        let reopened = Book::open(&dir, now);
        assert_eq!(reopened.records.len(), 1);
        assert_eq!(reopened.records[0].output, 180);
        assert_eq!(
            fs::read_to_string(dir.join(RECORDS))
                .unwrap()
                .lines()
                .count(),
            1
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn output_speed_filters_short_samples_and_keeps_distribution() {
        let now = at("12:00:00.000");
        let make = |id: u64, output: u64, took: u64| Record {
            id,
            at: now,
            model: "gpt-x".into(),
            fresh: 100,
            cached: 0,
            output,
            took,
        };
        let book = Book {
            records: vec![
                // 输出不足 64，跳过
                make(1, 63, 1000),
                // 耗时不足 0.5 秒或无耗时，跳过
                make(2, 100, 499),
                make(3, 100, 0),
                // 刚好过门槛：64 / 0.5s = 128.0 token/s
                make(4, 64, 500),
                // 正常请求两次：100 / 2.0s = 50.0 token/s
                make(5, 100, 2000),
                make(6, 100, 2000),
                // 异常卡顿：100 / 20.0s = 5.0 token/s
                make(7, 100, 20_000),
            ],
            ..Book::default()
        };
        let usage = book.count(&Local::utc(), now);
        assert_eq!(usage.days[0].speeds, [(50, 1), (500, 2), (1280, 1)]);
        assert_eq!(usage.rows[0].speeds, [(50, 1), (500, 2), (1280, 1)]);
    }
}
