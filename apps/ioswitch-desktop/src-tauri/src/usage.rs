//! GPT、Claude 和 Gemini 账号用了多少 Token。从它们写在本机的对话记录里统计，只取数字、模型名和时间，
//! 不存对话内容。这里读 Codex 的，Claude 的在 `claude_usage.rs`，Gemini 的在 `gemini_usage.rs`。
//!
//! 每次请求有自己的编号，接着聊、分出来的对话和压缩过的旧记录里会再出现一次，按编号去重；
//! 同一次请求分多行写出时（如 Claude Code 的流式分块），合并不同分块上的输入和输出。
//! 统计好的另外存一份，删了对话也不会变少。

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    io::{self, BufRead, BufReader, Read as _, Seek as _, SeekFrom, Write as _},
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
    /// 同一请求早期分块里只有备用编号，后续分块才给出正式编号
    pub aliases: Vec<u64>,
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
            aliases,
            at,
            model,
            fresh,
            cached,
            output,
            took,
        } = self;
        let mut line = format!("{id:016x},{at},{model},{fresh},{cached},{output},{took}");
        for alias in aliases {
            line.push_str(&format!(",{alias:016x}"));
        }
        line.push('\n');
        line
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
            aliases: parts
                .filter_map(|s| u64::from_str_radix(s, 16).ok())
                .collect(),
        })
    }

    fn merge(&mut self, other: &Self) {
        // 输入和输出可能分块给出。输入与其中的缓存量必须取自同一份，不能分别取最大值。
        let input = |r: &Self| (r.fresh.saturating_add(r.cached), r.cached);
        if input(other) > input(self) {
            self.fresh = other.fresh;
            self.cached = other.cached;
        }
        if other.output > self.output {
            self.output = other.output;
            self.at = other.at;
        }
        self.took = self.took.max(other.took);
        if self.model.is_empty() {
            self.model.clone_from(&other.model);
        }
        for &alias in &other.aliases {
            if alias != self.id && !self.aliases.contains(&alias) {
                self.aliases.push(alias);
            }
        }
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
    /// 文件上次读的是哪个版本
    pub stamp: u64,
    /// 增量读取前核对上次读到的位置，避免把重写当成追加
    boundary: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    codex: Option<Box<CodexProgress>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct CodexProgress {
    model: String,
    turn: Option<u64>,
    total: Option<Tokens>,
    pending: Option<(u64, Tokens)>,
    detailed: Option<Tokens>,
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
    turn_id: Option<String>,
    thread_token_usage: Option<Tokens>,
    info: Option<Info>,
}

#[derive(Deserialize)]
struct Info {
    total_token_usage: Tokens,
    last_token_usage: Option<Tokens>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Tokens {
    input_tokens: u64,
    cached_input_tokens: u64,
    output_tokens: u64,
}

impl Tokens {
    fn record(self, id: u64, at: u64, model: &str, began: Option<u64>) -> Record {
        let cached = self.cached_input_tokens.min(self.input_tokens);
        Record {
            id,
            aliases: vec![],
            at,
            model: plain(model),
            fresh: self.input_tokens - cached,
            cached,
            output: self.output_tokens,
            took: began.map_or(0, |start| at.saturating_sub(start)),
        }
    }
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
fn read(from: &mut dyn BufRead, place: &mut Place, found: &mut Vec<Record>) -> io::Result<()> {
    let mut line = vec![];
    loop {
        line.clear();
        let size = from.read_until(b'\n', &mut line)?;
        if size == 0 {
            return Ok(());
        }
        // 没有换行但整条 JSON 已写完也算。保留位置，下次从同一行重读。
        if line.last() == Some(&b'\n') {
            place.offset += size as u64;
        }
        let Ok(line) = serde_json::from_slice::<Line>(&line) else {
            continue;
        };
        let Some(at) = millis(line.timestamp) else {
            continue;
        };
        let state = place.codex.get_or_insert_with(Default::default);
        if let Some(turn) = line.payload.turn_id.as_deref().map(short_id)
            && matches!(line.kind, "turn_context" | "event_msg")
            && state.turn != Some(turn)
        {
            state.turn = Some(turn);
            state.pending = None;
            state.detailed = None;
        }
        if line.kind == "turn_context" {
            state.model = plain(line.payload.model.as_deref().unwrap_or_default());
        }
        if starts(&line) {
            place.began = Some(at);
            state.pending = None;
            state.detailed = None;
        }
        if line.kind == "event_msg" && line.payload.kind.as_deref() == Some("token_count") {
            let Some(info) = line.payload.info else {
                continue;
            };
            let total = info.total_token_usage;
            // 只更新额度也会重发上一笔。累计数没变时不能再加 last_token_usage。
            let previous = state.total.replace(total);
            if previous == Some(total) {
                state.detailed = None;
                continue;
            }
            let Some(usage) = info.last_token_usage else {
                continue;
            };
            if state.detailed.take() == Some(usage) {
                continue;
            }
            if usage.input_tokens == 0 && usage.output_tokens == 0 {
                continue;
            }
            // 旧版没有 response_id。分支、归档中复制过来的原始时间和累计数不变。
            let id = short_id(&format!(
                "codex:{:?}:{at}:{}:{}",
                state.turn, total.input_tokens, total.output_tokens
            ));
            state.pending = Some((id, usage));
            found.push(usage.record(id, at, &state.model, place.began.take()));
            continue;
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
        if id.is_empty() {
            continue;
        }
        let mut record = usage.record(
            short_id(&id),
            at,
            model.as_deref().unwrap_or(&state.model),
            place.began.take(),
        );
        state.detailed = Some(usage);
        if let Some((alias, prior)) = state.pending.take()
            && prior == usage
        {
            record.aliases.push(alias);
            state.detailed = None;
        }
        if let Some(total) = line.payload.thread_token_usage
            && state.detailed.is_some()
        {
            state.total = Some(total);
        }
        found.push(record);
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

/// 一个账号的
#[derive(Default)]
struct Book {
    dir: PathBuf,
    records: Vec<Record>,
    index: HashMap<u64, usize>,
    aliases: HashMap<u64, u64>,
    dirty: HashSet<u64>,
    progress_dirty: bool,
    places: Places,
}

fn boundary(file: &mut fs::File, offset: u64) -> io::Result<u64> {
    let mut tail = [0; 1024];
    let len = offset.min(tail.len() as u64) as usize;
    file.seek(SeekFrom::Start(offset - len as u64))?;
    file.read_exact(&mut tail[..len])?;
    let hash = Sha256::digest(&tail[..len]);
    Ok(u64::from_be_bytes(std::array::from_fn(|i| hash[i])))
}

/// GPT 与 Claude 共用增量读取。同名的归档、项目和分支各记各的位置。
pub(crate) fn scan_logs(
    root: &Path,
    files: Vec<(PathBuf, fs::Metadata)>,
    places: &mut Places,
    found: &mut Vec<Record>,
    read: fn(&mut dyn BufRead, &mut Place, &mut Vec<Record>) -> io::Result<()>,
) -> bool {
    let mut changed = false;
    for (path, info) in files {
        let name = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .into_owned();
        let stamp = info
            .modified()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |time| time.as_nanos() as u64);
        let known = places.get(&name).cloned().unwrap_or_default();
        if known.offset == info.len() && known.stamp == stamp {
            continue;
        }
        let mut place = Place::default();
        let result = fs::File::open(&path).and_then(|mut file| {
            if name.ends_with(".zst") {
                let unpacked = ruzstd::decoding::StreamingDecoder::new(BufReader::new(file))
                    .map_err(io::Error::other)?;
                read(&mut BufReader::new(unpacked), &mut place, found)?;
                place.offset = info.len();
                return Ok(());
            }
            if known.offset > 0
                && known.offset < info.len()
                && boundary(&mut file, known.offset)? == known.boundary
            {
                place = known.clone();
            } else {
                file.seek(SeekFrom::Start(0))?;
            }
            read(&mut BufReader::new(&mut file), &mut place, found)?;
            place.boundary = boundary(&mut file, place.offset)?;
            Ok(())
        });
        if result.is_err() {
            continue;
        }
        place.stamp = stamp;
        if place != known {
            changed = true;
            places.insert(name, place);
        }
    }
    changed
}

fn look(account: &Path, places: &mut Places, found: &mut Vec<Record>) -> bool {
    let home = account.join(codex::FOLDER);
    scan_logs(&home, sessions(&home), places, found, read)
}

// 旧版只有文件位置。升级后重读一次还能找到的记录，原有统计按请求编号合并。
#[derive(Serialize, Deserialize)]
struct Progress<T = Places> {
    files: T,
}

impl Book {
    /// 磁盘回放和本次扫描走同一条去重路径。备用编号只匹配缺少正式编号的旧记录。
    fn add(&mut self, mut record: Record) {
        if let Some(id) = self.aliases.get(&record.id) {
            record.id = *id;
        }
        let id = record.id;
        let mut next = 0;
        while let Some(&alias) = record.aliases.get(next) {
            next += 1;
            if alias == id {
                continue;
            }
            self.aliases.insert(alias, id);
            if let Some(slot) = self.index.remove(&alias) {
                let partial = self.records.swap_remove(slot);
                if let Some(moved) = self.records.get(slot) {
                    self.index.insert(moved.id, slot);
                }
                record.merge(&partial);
                self.dirty.remove(&alias);
                self.dirty.insert(id);
            }
        }
        if let Some(&slot) = self.index.get(&id) {
            let saved = &mut self.records[slot];
            let old = saved.clone();
            saved.merge(&record);
            if *saved == old {
                return;
            }
        } else {
            self.index.insert(id, self.records.len());
            self.records.push(record);
        }
        self.dirty.insert(id);
    }

    fn open(dir: &Path, now: u64) -> Self {
        let mut book = Self {
            dir: dir.into(),
            ..Self::default()
        };
        let text = fs::read_to_string(dir.join(RECORDS)).unwrap_or_default();
        let oldest = now.saturating_sub((KEPT * DAY) as u64);
        let mut count = 0;
        for line in text.lines() {
            count += 1;
            if let Some(record) = Record::parse(line).filter(|r| r.at >= oldest) {
                book.add(record);
            }
        }
        book.dirty.clear();
        if book.records.len() < count || (!text.is_empty() && !text.ends_with('\n')) {
            let next = dir.join("usage.tmp");
            let text: String = book.records.iter().map(Record::line).collect();
            let _ = fs::write(&next, text).and_then(|()| fs::rename(next, dir.join(RECORDS)));
        }
        if !text.is_empty()
            && let Ok(bytes) = fs::read(dir.join(PLACES))
            && let Ok(progress) = serde_json::from_slice::<Progress>(&bytes)
        {
            book.places = progress.files;
        }
        book
    }

    fn look(&mut self, kind: Platform) -> io::Result<()> {
        let mut found = vec![];
        let changed = match kind {
            Platform::Gemini => gemini_usage::look(&self.dir, &mut self.places, &mut found),
            Platform::Claude => claude_usage::look(&self.dir, &mut self.places, &mut found),
            Platform::Gpt => look(&self.dir, &mut self.places, &mut found),
        };
        self.progress_dirty |= changed;
        for record in found {
            self.add(record);
        }
        // 先存数字再存位置。写入失败时即使文件没有新增内容，下次也继续补写。
        if !self.dirty.is_empty() {
            let mut slots: Vec<_> = self.dirty.iter().map(|id| self.index[id]).collect();
            slots.sort_unstable();
            let text: String = slots
                .into_iter()
                .map(|slot| self.records[slot].line())
                .collect();
            let mut file = fs::File::options()
                .create(true)
                .append(true)
                .open(self.dir.join(RECORDS))?;
            let len = file.metadata()?.len();
            if let Err(error) = file.write_all(text.as_bytes()) {
                let _ = file.set_len(len);
                return Err(error);
            }
            self.dirty.clear();
        }
        if self.progress_dirty {
            let next = self.dir.join("usage-progress.tmp");
            fs::write(
                &next,
                serde_json::to_vec(&Progress {
                    files: &self.places,
                })?,
            )?;
            fs::rename(next, self.dir.join(PLACES))?;
            self.progress_dirty = false;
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
    pub profile: Option<String>,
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

    /// 和扫描按同一顺序拿锁。等旧扫描结束再清理，后续扫描只能拿到新名单。
    pub(crate) fn prune_account_stats(&self) {
        let mut books = lock(&self.usage);
        let inner = lock(&self.inner);
        let ids: HashSet<_> = inner
            .saved
            .profiles
            .iter()
            .flat_map(|p| &p.accounts)
            .map(|a| &a.id)
            .collect();
        books.all.retain(|id, _| ids.contains(id));
        lock(&self.quotas).retain_accounts(&ids);
    }

    /// 读一遍新写的对话记录
    pub fn look_usage(&self) {
        // 读的时候不能换存放位置
        let _data = self.use_web_data();
        let mut books = lock(&self.usage);
        let (root, all) = self.counted_accounts();
        let now = now_ms();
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
            // 存不下来时留在内存，下次补写
            let _ = book.look(kind);
        }
    }

    /// 只汇总当前正在运行的档案，停止时仍记住的上次档案不算。
    pub fn usage(&self) -> Report {
        let (local, now) = (self.local_zone(), now_ms());
        let (today, hour) = local.day_and_hour(now);
        let books = lock(&self.usage);
        let run = self.manager.run();
        let (profile, ids) = {
            let inner = lock(&self.inner);
            let active = run
                .as_ref()
                .filter(|run| inner.saved.current.as_ref() == Some(&run.profile))
                .and_then(|run| inner.saved.find(&run.profile).ok());
            let ids = active
                .into_iter()
                .flat_map(|p| &p.accounts)
                .map(|a| a.id.clone())
                .collect::<Vec<_>>();
            (active.map(|p| p.id.clone()), ids)
        };
        let accounts = ids.into_iter().filter_map(|id| {
            let book = books.all.get(&id)?;
            Some((id, book.count(&local, now)))
        });
        Report {
            profile,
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
mod ten_million;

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

    fn fixture(name: &str, folder: &str) -> (PathBuf, PathBuf) {
        let dir =
            std::env::temp_dir().join(format!("ioswitch-usage-{name}-{}", std::process::id()));
        let chats = dir.join(folder);
        fs::create_dir_all(&chats).unwrap();
        (dir, chats)
    }

    #[test]
    fn old_codex_snapshots_and_new_response_records_count_once() {
        let (dir, chats) = fixture("mixed", ".codex/sessions");
        let file = chats.join("rollout-mixed.jsonl");
        let count = |time, n: u64| {
            let payload = serde_json::json!({
                "type": "token_count",
                "info": {
                    "total_token_usage": {"input_tokens": n*100, "cached_input_tokens": n*80, "output_tokens": n*10},
                    "last_token_usage": {"input_tokens": 100, "cached_input_tokens": 80, "output_tokens": 10, "reasoning_output_tokens": 8}
                }
            });
            line(time, "event_msg", &payload.to_string())
        };
        let old = [
            line("10:00:00", "turn_context", r#"{"model":"gpt-old"}"#),
            count("10:00:01", 1),
            count("10:00:02", 1),
            count("10:00:03", 2),
        ]
        .concat();
        fs::write(&file, &old).unwrap();
        let now = at("12:00:00");
        let mut book = Book::open(&dir, now);
        book.look(Platform::Gpt).unwrap();
        assert_eq!(book.records.len(), 2);
        assert_eq!(book.records[0].model, "gpt-old");
        let more = [
            old.clone(),
            line("10:01:00", "event_msg", r#"{"type":"task_started"}"#),
            count("10:01:01", 3),
        ]
        .concat();
        fs::write(&file, &more).unwrap();
        book.look(Platform::Gpt).unwrap();
        let mut book = Book::open(&dir, now);
        let detailed = [
            more,
            reply("10:01:02", "r3", "gpt-new", [100, 80, 10]),
            count("10:01:03", 3),
            reply("10:01:04", "r4", "gpt-new", [100, 80, 10]),
            count("10:01:05", 4),
        ]
        .concat();
        fs::write(&file, detailed).unwrap();
        fs::write(chats.join("rollout-copy.jsonl"), old).unwrap();
        book.look(Platform::Gpt).unwrap();
        let book = Book::open(&dir, now);
        assert_eq!(book.records.len(), 4);
        let day = &book.count(&Local::utc(), now).days[0];
        assert_eq!((day.fresh, day.cached, day.output), (80, 320, 40));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn claude_partial_blocks_keep_input_and_link_request_to_message() {
        let (dir, chats) = fixture("chunks", ".claude/projects/work");
        let file = chats.join("a.jsonl");
        let block = |time, id: Option<&str>, usage: serde_json::Value| {
            format!(
                "{}\n",
                serde_json::json!({
                    "type":"assistant","timestamp":time,"requestId":"request-1",
                    "message":{"id":id,"model":"claude-test","usage":usage}
                })
            )
        };
        let first = block(
            "2026-12-26T10:00:00Z",
            None,
            serde_json::json!({
                "input_tokens":40,"cache_creation_input_tokens":10,"cache_read_input_tokens":700,"output_tokens":8
            }),
        );
        fs::write(&file, &first).unwrap();
        let now = at("12:00:00");
        let mut book = Book::open(&dir, now);
        book.look(Platform::Claude).unwrap();
        let last = block(
            "2026-12-26T10:00:01Z",
            Some("m1"),
            serde_json::json!({"output_tokens":90}),
        );
        fs::write(&file, format!("{first}{last}")).unwrap();
        book.look(Platform::Claude).unwrap();
        let mut book = Book::open(&dir, now);
        fs::write(chats.join("copy.jsonl"), first).unwrap();
        book.look(Platform::Claude).unwrap();
        assert_eq!(book.records.len(), 1);
        let day = &book.count(&Local::utc(), now).days[0];
        assert_eq!((day.fresh, day.cached, day.output), (50, 700, 90));
        let next = block("2026-12-26T10:00:02Z", Some("m2"), serde_json::json!({
            "input_tokens":30,"cache_creation":null,"cache_read_input_tokens":null,"output_tokens":3
        })).replace("request-1", "request-2");
        fs::write(chats.join("next.jsonl"), next).unwrap();
        book.look(Platform::Claude).unwrap();
        assert_eq!(book.records.len(), 2);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn gemini_progressive_ids_and_copies_from_both_clients_merge() {
        let (dir, chats) = fixture("gemini-ids", ".gemini/antigravity/conversations");
        let cli = dir.join(".gemini/antigravity-cli/conversations");
        fs::create_dir_all(&cli).unwrap();
        let db = chats.join("a.db");
        let copied = cli.join("copy.db");
        let now = at("12:00:00");
        let mut book = Book::open(&dir, now);
        // 同一行先有服务商编号，随后补齐请求编号和响应编号。
        let create = "CREATE TABLE gen_metadata (idx integer PRIMARY KEY, data blob);
            CREATE TABLE steps (idx integer PRIMARY KEY, metadata blob);
            INSERT INTO steps VALUES (1,x'0a0608a1a0bed906');";
        let row = |ids: &str| {
            let usage = format!("100a18092814{ids}");
            let size = usage.len() / 2;
            format!(
                "INSERT OR REPLACE INTO gen_metadata VALUES(0,x'10010a{:02x}22{size:02x}{usage}');",
                size + 2
            )
        };
        let first = format!("{create}{}", row("620161"));
        crate::sqlite::run(&db, &first).unwrap();
        book.look(Platform::Gemini).unwrap();
        assert_eq!(book.records.len(), 1);
        for ids in ["3a0162620161", "5a01633a0162"] {
            crate::sqlite::run(&db, &row(ids)).unwrap();
            book.look(Platform::Gemini).unwrap();
        }
        crate::sqlite::run(&copied, &first).unwrap();
        book.look(Platform::Gemini).unwrap();
        assert_eq!(book.records.len(), 1);
        assert_eq!(book.records[0].id, short_id("c"));
        let mut reopened = Book::open(&dir, now);
        reopened.look(Platform::Gemini).unwrap();
        assert_eq!(reopened.records.len(), 1);
        let r = &reopened.records[0];
        assert_eq!(r.at, at("10:00:01"));
        assert_eq!((r.fresh, r.cached, r.output), (10, 20, 9));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rewritten_and_archived_logs_backfill_existing_usage_once() {
        let (dir, chats) = fixture("rewritten", ".codex/sessions");
        let file = chats.join("rollout-a.jsonl");
        let archived = dir.join(".codex/archived_sessions");
        fs::create_dir_all(&archived).unwrap();
        let entry = |id| reply("10:00:01", id, "gpt", [100, 80, 10]);
        fs::write(&file, entry("r1")).unwrap();
        fs::write(archived.join("rollout-a.jsonl"), entry("r2")).unwrap();
        let now = at("12:00:00");
        // 旧版保存的用量和文件位置。已删对话的 r0 不能丢。
        fs::write(
            dir.join(RECORDS),
            format!("{:016x},{now},gpt,20,80,10,0\n", short_id("r0")),
        )
        .unwrap();
        fs::write(
            dir.join(PLACES),
            serde_json::json!({"rollout-a.jsonl":{"offset":entry("r1").len()}}).to_string(),
        )
        .unwrap();
        let mut book = Book::open(&dir, now);
        book.look(Platform::Gpt).unwrap();
        assert_eq!(book.records.len(), 3);
        fs::write(&file, entry("r3")).unwrap();
        fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1000))
            .unwrap();
        book.look(Platform::Gpt).unwrap();
        assert_eq!(book.records.len(), 4);
        fs::write(&file, entry("r4") + entry("r5").trim_end()).unwrap();
        book.look(Platform::Gpt).unwrap();
        let mut book = Book::open(&dir, now);
        fs::write(&file, entry("r4") + &entry("r5")).unwrap();
        book.look(Platform::Gpt).unwrap();
        assert_eq!(book.records.len(), 6);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failed_usage_write_retries_without_losing_the_request() {
        let (dir, chats) = fixture("retry", ".codex/sessions");
        let now = at("12:00:00");
        fs::write(
            chats.join("rollout-a.jsonl"),
            reply("10:00:01", "r1", "gpt", [10, 0, 5]),
        )
        .unwrap();
        let mut book = Book::open(&dir, now);
        fs::create_dir(dir.join(RECORDS)).unwrap();
        assert!(book.look(Platform::Gpt).is_err());
        fs::remove_dir(dir.join(RECORDS)).unwrap();
        book.look(Platform::Gpt).unwrap();
        assert_eq!(Book::open(&dir, now).records.len(), 1);
        fs::remove_dir_all(dir).unwrap();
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
            aliases: vec![],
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
