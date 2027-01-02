//! 队列、后台写盘，和故障前后的诊断。

use std::{
    collections::{HashMap, VecDeque},
    io, mem,
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, MutexGuard},
    thread,
    time::{Duration, Instant, SystemTime},
};

use crate::{
    event::{Category, Event, Id, Level, Origin, Value},
    file::{self, Files},
};

/// 写不进去时再试几次，隔多久。杀毒软件常会占住刚写过的文件一小会
const TRIES: u32 = 3;
const PAUSE: Duration = Duration::from_millis(200);
/// 最多同时合并多少种重复的事件，再多的逐条记
const KINDS: usize = 256;

pub struct Options {
    dir: PathBuf,
    session: Id,
    /// 单个文件最多多少字节
    file: u64,
    /// 最多积压多少条没写的
    queue: usize,
    /// 平时留在内存里的细节，最多多久、多少字节
    before: Duration,
    memory: usize,
    /// 出了故障后再记多久的细节
    after: Duration,
    /// 同一种故障隔多久才再存一次细节
    quiet: Duration,
    /// 反复出现的同一件事隔多久写一条合计
    merge: Duration,
    /// 磁盘剩余空间低于这么多字节时先不写
    spare: u64,
    free: fn(&Path) -> io::Result<u64>,
}

impl Options {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            session: Id::random(),
            file: 1024 * 1024,
            queue: 4096,
            before: Duration::from_secs(5 * 60),
            memory: 4 * 1024 * 1024,
            after: Duration::from_secs(30),
            quiet: Duration::from_secs(10 * 60),
            merge: Duration::from_secs(5 * 60),
            spare: 512 * 1024 * 1024,
            free: file::free,
        }
    }

    /// 和别的进程算同一次运行
    pub fn session(mut self, id: Id) -> Self {
        self.session = id;
        self
    }
}

/// 可以随意复制，写进同一处
#[derive(Clone)]
pub struct Log(Arc<Shared>);

struct Shared {
    options: Options,
    producer: Id,
    state: Mutex<State>,
    /// 有东西要写，或者要停了
    wake: Condvar,
    /// 写完了一批
    done: Condvar,
}

struct State {
    sequence: u64,
    queue: VecDeque<Entry>,
    /// 出故障时从 `ring` 里拿出来的，不占 `queue` 的名额
    saved: Vec<Entry>,
    ring: Ring,
    capture: Option<Capture>,
    recent: HashMap<(&'static str, &'static str), (Instant, Id)>,
    repeats: HashMap<String, Repeat>,
    lost: Option<Lost>,
    busy: bool,
    phase: Phase,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Open,
    Closing,
    Closed,
}

struct Entry {
    sequence: u64,
    event: Event,
}

/// 正在记故障之后的细节
struct Capture {
    incident: Id,
    began: Instant,
}

/// 已经写过一条的事件，之后又出现的先记数
struct Repeat {
    since: Instant,
    /// 还没写的次数、其中第一次和最后一次
    count: u64,
    first: Event,
    last: SystemTime,
}

/// 没能写进文件的
struct Lost {
    count: u64,
    from: SystemTime,
    to: SystemTime,
    reason: Value,
}

impl Lost {
    fn event(&self) -> Event {
        let took = self.to.duration_since(self.from).unwrap_or_default();
        Event::new(
            Category::Runtime,
            Level::Warn,
            "logging",
            "log_coverage_gap",
            "Some log events were lost",
        )
        .at(self.from)
        .duration(took)
        .count(self.count)
        .detail("reason", self.reason.clone())
    }
}

/// 最近的细节，按时间和大小丢掉旧的
struct Ring {
    entries: VecDeque<(Instant, Entry)>,
    weight: usize,
    /// 从这时起的都还在
    since: Instant,
}

impl Ring {
    fn push(&mut self, entry: Entry, options: &Options) {
        let now = Instant::now();
        self.weight += entry.event.weight();
        self.entries.push_back((now, entry));
        while let Some((at, entry)) = self.entries.front()
            && (self.weight > options.memory || now - *at > options.before)
        {
            self.weight -= entry.event.weight();
            self.since = *at;
            self.entries.pop_front();
        }
    }

    /// 全部拿走，连同实际留了多久的
    fn take(&mut self, options: &Options) -> (Vec<Entry>, Duration) {
        let now = Instant::now();
        let kept = (now - self.since).min(options.before);
        self.since = now;
        self.weight = 0;
        let fresh = |(at, _): &(Instant, Entry)| now - *at <= options.before;
        let entries = mem::take(&mut self.entries);
        let entries = entries.into_iter().filter(fresh).map(|(_, it)| it);
        (entries.collect(), kept)
    }
}

impl State {
    fn entry(&mut self, event: Event) -> Entry {
        self.sequence += 1;
        Entry {
            sequence: self.sequence,
            event,
        }
    }

    /// 快满时留四分之一给警告和错误
    fn push(&mut self, event: Event, limit: usize) {
        let entry = self.entry(event);
        let limit = match entry.event.level {
            Level::Trace | Level::Debug | Level::Info => limit - limit / 4,
            _ => limit,
        };
        if self.queue.len() < limit {
            self.queue.push_back(entry);
        } else {
            self.lose(entry.event.times(), "log_queue_overflow".into());
        }
    }

    fn lose(&mut self, count: u64, reason: Value) {
        if count == 0 {
            return;
        }
        let now = SystemTime::now();
        let lost = self.lost.get_or_insert(Lost {
            count: 0,
            from: now,
            to: now,
            reason,
        });
        lost.count += count;
        lost.to = now;
    }

    /// 故障之后记够了，或者要停了
    fn finish(&mut self, after: Duration) {
        let closing = self.phase != Phase::Open;
        let over = |capture: &mut Capture| closing || capture.began.elapsed() >= after;
        let Some(capture) = self.capture.take_if(over) else {
            return;
        };
        let took = capture.began.elapsed();
        let mut event = Event::new(
            Category::Diagnostic,
            Level::Info,
            "logging",
            "diagnostic_capture_completed",
            "Diagnostic capture completed",
        )
        .detail("requested_post_seconds", after.as_secs())
        .detail("actual_post_seconds", took.min(after).as_secs())
        .detail("post_capture_complete", took >= after);
        event.incident = Some(capture.incident);
        let entry = self.entry(event);
        self.queue.push_back(entry);
    }

    /// 到时间的重复事件写一条合计。这段时间没再出现的，下次出现时当作新的
    fn settle(&mut self, merge: Duration, limit: usize) {
        let closing = self.phase != Phase::Open;
        let over = |_: &String, repeat: &mut Repeat| closing || repeat.since.elapsed() >= merge;
        let over: Vec<_> = self.repeats.extract_if(over).collect();
        for (kind, mut repeat) in over {
            if repeat.count == 0 {
                continue;
            }
            self.push(repeat.first.clone().total(repeat.count, repeat.last), limit);
            repeat.count = 0;
            repeat.since = Instant::now();
            self.repeats.insert(kind, repeat);
        }
    }

    fn idle(&self) -> bool {
        self.queue.is_empty() && self.saved.is_empty() && !self.busy
    }
}

impl Log {
    /// 开始记录。目录建不了、线程起不来也照常返回，只是记不下来
    pub fn start(options: Options) -> Self {
        let log = Self::build(options, Phase::Open);
        let shared = log.0.clone();
        let started = thread::Builder::new()
            .name("log".into())
            .spawn(move || shared.work());
        if started.is_err() {
            log.0.lock().phase = Phase::Closed;
        }
        log
    }

    /// 什么都不记
    pub fn off() -> Self {
        Self::build(Options::new(""), Phase::Closed)
    }

    fn build(options: Options, phase: Phase) -> Self {
        Self(Arc::new(Shared {
            options,
            producer: Id::random(),
            state: Mutex::new(State {
                sequence: 0,
                queue: VecDeque::new(),
                saved: vec![],
                ring: Ring {
                    entries: VecDeque::new(),
                    weight: 0,
                    since: Instant::now(),
                },
                capture: None,
                recent: HashMap::new(),
                repeats: HashMap::new(),
                lost: None,
                busy: false,
                phase,
            }),
            wake: Condvar::new(),
            done: Condvar::new(),
        }))
    }

    /// 这次运行的编号，交给子进程就能连起来
    pub fn session(&self) -> &Id {
        &self.0.options.session
    }

    /// 记一条，不等写盘。trace 和 debug 平时只留在内存里
    pub fn record(&self, mut event: Event) {
        let options = &self.0.options;
        let mut state = self.0.lock();
        if state.phase != Phase::Open {
            return;
        }
        if event.level <= Level::Debug {
            event.category = Category::Diagnostic;
            let Some(capture) = &state.capture else {
                let entry = state.entry(event);
                state.ring.push(entry, options);
                return;
            };
            event.incident = Some(capture.incident.clone());
        }
        state.push(event, options.queue);
        drop(state);
        self.0.wake.notify_one();
    }

    /// 记一件可能反复出现的事。第一次马上写，之后一样的合起来，隔一阵写一条，带着次数。
    /// 事件自己写明了几次的，按几次算
    pub fn repeat(&self, event: Event) {
        let options = &self.0.options;
        let mut state = self.0.lock();
        if state.phase != Phase::Open {
            return;
        }
        let (kind, times) = (event.kind(), event.times());
        if let Some(repeat) = state.repeats.get_mut(&kind) {
            repeat.last = event.at;
            if repeat.count == 0 {
                repeat.first = event;
            } else {
                repeat.first.merge(&event);
            }
            repeat.count += times;
            return;
        }
        if state.repeats.len() < KINDS {
            let repeat = Repeat {
                since: Instant::now(),
                count: 0,
                last: event.at,
                first: event.clone(),
            };
            state.repeats.insert(kind, repeat);
        }
        state.push(event, options.queue);
        drop(state);
        self.0.wake.notify_one();
    }

    /// 记一次故障，并存下前后的细节。返回故障编号。
    /// 还在记上一次的细节时算同一次故障；同一种故障反复出现时不重复存细节
    pub fn incident(&self, mut event: Event) -> Id {
        let options = &self.0.options;
        let mut state = self.0.lock();
        if state.phase != Phase::Open {
            return Id::random();
        }
        let kind = (event.component, event.name);
        state
            .recent
            .retain(|_, (at, _)| at.elapsed() < options.quiet);
        let known = match &state.capture {
            Some(capture) => Some(capture.incident.clone()),
            None => state.recent.get(&kind).map(|(_, id)| id.clone()),
        };
        let fresh = known.is_none();
        let id = known.unwrap_or_else(Id::random);
        event.incident = Some(id.clone());
        state.push(event, options.queue);
        if fresh {
            let now = Instant::now();
            state.recent.insert(kind, (now, id.clone()));
            state.capture = Some(Capture {
                incident: id.clone(),
                began: now,
            });
            let (mut before, kept) = state.ring.take(options);
            let mut started = Event::new(
                Category::Diagnostic,
                Level::Info,
                "logging",
                "diagnostic_capture_started",
                "Diagnostic capture started",
            )
            .detail("cause_component", kind.0)
            .detail("cause_event", kind.1)
            .detail("requested_pre_seconds", options.before.as_secs())
            .detail("available_pre_seconds", kept.as_secs())
            .detail("pre_capture_complete", kept >= options.before)
            .detail("requested_post_seconds", options.after.as_secs());
            started.incident = Some(id.clone());
            for entry in &mut before {
                entry.event.incident = Some(id.clone());
            }
            let started = state.entry(started);
            // 上一次的还没写出去，说明写盘卡住了，不再往内存里堆
            if state.saved.is_empty() {
                state.saved.push(started);
                state.saved.append(&mut before);
            } else {
                state.lose(before.len() as u64 + 1, "log_queue_overflow".into());
            }
        }
        drop(state);
        self.0.wake.notify_one();
        id
    }

    /// 等已经记下的写完，最多等这么久。返回写完没有
    pub fn flush(&self, limit: Duration) -> bool {
        self.wait(limit, |state| state.phase == Phase::Closed || state.idle())
    }

    /// 写完后停止，最多等这么久。之后再记的都不要。返回写完没有
    pub fn close(&self, limit: Duration) -> bool {
        {
            let mut state = self.0.lock();
            if state.phase == Phase::Open {
                state.phase = Phase::Closing;
            }
        }
        self.0.wake.notify_one();
        self.wait(limit, |state| state.phase == Phase::Closed)
    }

    fn wait(&self, limit: Duration, ready: impl Fn(&State) -> bool) -> bool {
        let state = self.0.lock();
        let waited = self
            .0
            .done
            .wait_timeout_while(state, limit, |state| !ready(state));
        !waited
            .unwrap_or_else(|error| error.into_inner())
            .1
            .timed_out()
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        // 别的线程崩溃时更要能记
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn work(&self) {
        let mut files = Files::new(self.options.dir.clone(), self.options.file);
        loop {
            let (mut batch, lost, closing) = self.next();
            let result = self.write(&mut files, &mut batch, lost.as_ref());
            let mut state = self.lock();
            if let Err(reason) = result {
                if let Some(lost) = lost {
                    // 更早丢的放在前面，时间和原因以它为准
                    let later = state.lost.replace(lost);
                    if let Some(later) = later {
                        state.lose(later.count, later.reason);
                    }
                }
                let left = batch.iter().map(|entry| entry.event.times()).sum();
                state.lose(left, reason);
            }
            state.busy = false;
            if closing && state.idle() {
                state.phase = Phase::Closed;
            }
            let closed = state.phase == Phase::Closed;
            drop(state);
            self.done.notify_all();
            if closed {
                return;
            }
        }
    }

    /// 等到有东西要写
    fn next(&self) -> (VecDeque<Entry>, Option<Lost>, bool) {
        let after = self.options.after;
        let mut state = self.lock();
        loop {
            state.finish(after);
            state.settle(self.options.merge, self.options.queue);
            let closing = state.phase != Phase::Open;
            if closing || !state.queue.is_empty() || !state.saved.is_empty() {
                let mut batch = VecDeque::from(mem::take(&mut state.saved));
                batch.append(&mut state.queue);
                state.busy = true;
                return (batch, state.lost.take(), closing);
            }
            let capture = state
                .capture
                .as_ref()
                .map(|capture| after.saturating_sub(capture.began.elapsed()));
            let repeats = state.repeats.values();
            let left = repeats
                .map(|repeat| self.options.merge.saturating_sub(repeat.since.elapsed()))
                .chain(capture)
                .min();
            state = match left {
                Some(left) => match self.wake.wait_timeout(state, left) {
                    Ok((state, _)) => state,
                    Err(error) => error.into_inner().0,
                },
                None => match self.wake.wait(state) {
                    Ok(state) => state,
                    Err(error) => error.into_inner(),
                },
            };
        }
    }

    /// 写完的从 `batch` 里去掉，剩下的就是没写成的。返回没写成的原因
    fn write(
        &self,
        files: &mut Files,
        batch: &mut VecDeque<Entry>,
        lost: Option<&Lost>,
    ) -> Result<(), Value> {
        if batch.is_empty() && lost.is_none() {
            return Ok(());
        }
        if (self.options.free)(&self.options.dir).is_ok_and(|free| free < self.options.spare) {
            return Err("log_disk_space_low".into());
        }
        let mut left = TRIES;
        loop {
            left -= 1;
            match self.append(files, batch, lost) {
                Ok(()) => return Ok(()),
                Err(_) if left > 0 => thread::sleep(PAUSE),
                Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                    return Err("log_permission_denied".into());
                }
                Err(_) => return Err("log_write_failed".into()),
            }
        }
    }

    fn append(
        &self,
        files: &mut Files,
        batch: &mut VecDeque<Entry>,
        lost: Option<&Lost>,
    ) -> io::Result<()> {
        let turn = files.turn()?;
        let mut sealed = false;
        while let Some(Entry { sequence, event }) = batch.front() {
            sealed |= files.append(&turn, event.category, &self.line(event, *sequence))?;
            batch.pop_front();
        }
        let gap = lost.map(Lost::event);
        let broken = sealed.then(|| {
            Event::new(
                Category::Runtime,
                Level::Warn,
                "logging",
                "log_file_corrupted",
                "A log file ended with an incomplete record and was sealed",
            )
        });
        for event in gap.into_iter().chain(broken) {
            let sequence = self.lock().entry(event.clone()).sequence;
            files.append(&turn, event.category, &self.line(&event, sequence))?;
        }
        Ok(())
    }

    fn line(&self, event: &Event, sequence: u64) -> Vec<u8> {
        let origin = Origin {
            session: &self.options.session,
            producer: &self.producer,
            sequence,
        };
        event.line(origin, self.options.file as usize)
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        sync::atomic::{AtomicU64, Ordering},
    };

    use serde_json::Value as Json;

    use super::*;
    use crate::Operation;

    const LONG: Duration = Duration::from_secs(20);

    struct Dir(PathBuf);

    impl Dir {
        fn new() -> Self {
            let id = getrandom::u64().unwrap();
            Self(std::env::temp_dir().join(format!("ioswitch-log-{id:x}")))
        }

        fn options(&self) -> Options {
            Options {
                spare: 0,
                ..Options::new(&self.0)
            }
        }

        fn read(&self, category: Category) -> Vec<Json> {
            let Ok(files) = fs::read_dir(self.0.join(category.name())) else {
                return vec![];
            };
            let mut files: Vec<_> = files.map(|file| file.unwrap().path()).collect();
            files.sort();
            files
                .iter()
                .flat_map(|file| {
                    let text = fs::read_to_string(file).unwrap();
                    let lines = text.lines().map(|line| serde_json::from_str(line).unwrap());
                    lines.collect::<Vec<Json>>()
                })
                .collect()
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn event(level: Level, name: &'static str) -> Event {
        Event::new(Category::Network, level, "test", name, "Test")
    }

    fn names(lines: &[Json]) -> Vec<&str> {
        lines
            .iter()
            .map(|line| line["event"].as_str().unwrap())
            .collect()
    }

    #[test]
    fn events_of_one_operation_can_be_put_back_together() {
        let dir = Dir::new();
        let log = Log::start(dir.options());
        let operation = Operation::new("window");
        for (step, name) in [(true, "begin"), (false, "other"), (true, "end")] {
            let _step = step.then(|| operation.enter());
            log.record(event(Level::Info, name));
        }
        assert!(log.close(LONG));
        log.record(event(Level::Error, "late"));
        let mut lines = dir.read(Category::Network);
        assert_eq!(names(&lines), ["begin", "other", "end"]);
        assert!(
            lines
                .iter()
                .all(|line| line["session_id"] == log.session().as_str())
        );
        let sequences: Vec<_> = lines.iter().map(|it| it["sequence"].as_u64()).collect();
        assert_eq!(sequences, [Some(1), Some(2), Some(3)]);
        assert!(lines[1].get("operation_id").is_none() && lines[1].get("trigger").is_none());
        lines.retain(|line| line["operation_id"] == operation.id.as_str());
        assert_eq!(names(&lines), ["begin", "end"]);
        assert!(lines.iter().all(|line| line["trigger"] == "window"));
    }

    /// 在不同的操作里反复出现的照样合起来，只是说不出是哪一次
    #[test]
    fn repeats_from_different_operations_are_merged() {
        let dir = Dir::new();
        let log = Log::start(dir.options());
        for _ in 0..5 {
            let _step = Operation::new("window").enter();
            log.repeat(event(Level::Warn, "failed"));
        }
        assert!(log.close(LONG));
        let lines = dir.read(Category::Network);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[0]["operation_id"].is_string());
        assert_eq!(lines[1]["observed_count"], 4);
        assert!(lines[1].get("operation_id").is_none());
    }

    #[test]
    fn repeats_are_merged_without_losing_count() {
        let dir = Dir::new();
        let log = Log::start(Options {
            merge: Duration::from_millis(300),
            ..dir.options()
        });
        let failed = |code| event(Level::Warn, "failed").code(code);
        for _ in 0..100 {
            log.repeat(failed("timeout"));
        }
        log.repeat(failed("refused"));
        // 第一次马上就写，种类不同的各写各的
        assert!(log.flush(LONG));
        let lines = dir.read(Category::Network);
        assert!(lines.len() >= 2, "{lines:?}");
        assert!(lines[0].get("observed_count").is_none());
        // 之后没有新的也会自己写合计
        let total = |lines: &[Json]| {
            let same = lines.iter().filter(|line| line["error_code"] == "timeout");
            same.map(|line| line["observed_count"].as_u64().unwrap_or(1))
                .sum::<u64>()
        };
        let end = Instant::now() + LONG;
        while total(&dir.read(Category::Network)) < 100 {
            assert!(Instant::now() < end, "没有写合计");
            thread::sleep(Duration::from_millis(20));
        }
        // 停止时不丢还没写的
        log.repeat(failed("timeout"));
        // 已经写明有几次的
        log.repeat(failed("timeout").count(7));
        assert!(log.close(LONG));
        let lines = dir.read(Category::Network);
        assert_eq!(total(&lines), 108);
        assert!(lines.len() < 10, "没有合并：{}", lines.len());
        let mut merged = lines.iter().filter(|it| it["observed_count"].is_u64());
        assert!(merged.all(|line| line["last_seen"].is_string()));
    }

    #[test]
    fn details_are_saved_only_around_a_failure() {
        let dir = Dir::new();
        let log = Log::start(Options {
            after: Duration::from_millis(300),
            ..dir.options()
        });
        log.record(event(Level::Trace, "before"));
        log.record(event(Level::Info, "usual"));
        assert!(log.flush(LONG));
        assert!(dir.read(Category::Diagnostic).is_empty());

        let id = log.incident(event(Level::Error, "broken"));
        // 故障之前的马上就写，不等后面的
        assert!(log.flush(LONG));
        let lines = dir.read(Category::Diagnostic);
        assert_eq!(names(&lines), ["diagnostic_capture_started", "before"]);
        assert_eq!(lines[0]["details"]["pre_capture_complete"], false);
        assert_eq!(lines[0]["details"]["cause_event"], "broken");

        log.record(event(Level::Debug, "after"));
        // 连锁反应，算同一次
        assert_eq!(log.incident(event(Level::Error, "fallout")), id);
        let end = Instant::now() + LONG;
        while dir.read(Category::Diagnostic).len() < 4 {
            assert!(Instant::now() < end, "没有按时结束");
            thread::sleep(Duration::from_millis(20));
        }
        // 反复出现的不再存一遍
        log.record(event(Level::Trace, "later"));
        assert_eq!(log.incident(event(Level::Error, "broken")), id);
        assert!(log.close(LONG));
        let lines = dir.read(Category::Diagnostic);
        let expected = [
            "diagnostic_capture_started",
            "before",
            "after",
            "diagnostic_capture_completed",
        ];
        assert_eq!(names(&lines), expected);
        assert!(lines.iter().all(|line| line["incident_id"] == id.as_str()));
        assert_eq!(lines[3]["details"]["post_capture_complete"], true);
        let lines = dir.read(Category::Network);
        assert_eq!(names(&lines), ["usual", "broken", "fallout", "broken"]);
    }

    #[test]
    fn stopping_early_says_the_capture_is_incomplete() {
        let dir = Dir::new();
        let log = Log::start(dir.options());
        log.incident(event(Level::Error, "broken"));
        assert!(log.close(LONG));
        let lines = dir.read(Category::Diagnostic);
        assert_eq!(lines[1]["details"]["post_capture_complete"], false);
        assert_eq!(lines[1]["details"]["actual_post_seconds"], 0);
    }

    #[test]
    fn details_in_memory_are_limited_by_size_and_age() {
        let dir = Dir::new();
        let mut options = dir.options();
        options.memory = 20 * event(Level::Trace, "step").weight();
        let log = Log::start(options);
        for _ in 0..1000 {
            log.record(event(Level::Trace, "step"));
        }
        {
            let state = log.0.lock();
            assert_eq!(state.ring.entries.len(), 20);
            assert!(state.ring.weight <= log.0.options.memory);
        }
        log.close(LONG);

        let options = Options {
            before: Duration::from_millis(50),
            ..dir.options()
        };
        let mut ring = Ring {
            entries: VecDeque::new(),
            weight: 0,
            since: Instant::now(),
        };
        let entry = |sequence| Entry {
            sequence,
            event: event(Level::Trace, "step"),
        };
        ring.push(entry(1), &options);
        thread::sleep(Duration::from_millis(80));
        ring.push(entry(2), &options);
        let (kept, covered) = ring.take(&options);
        assert_eq!(kept.iter().map(|it| it.sequence).collect::<Vec<_>>(), [2]);
        assert_eq!(covered, options.before);
    }

    /// 写盘卡住时不等它，留出位置给错误，恢复后写明少了多少
    #[test]
    fn a_full_queue_keeps_errors_and_counts_what_it_lost() {
        let dir = Dir::new();
        let files = Files::new(dir.0.clone(), 1024);
        let turn = files.turn().unwrap();
        let log = Log::start(Options {
            queue: 8,
            ..dir.options()
        });
        let began = Instant::now();
        for _ in 0..100 {
            log.record(event(Level::Info, "usual"));
        }
        log.record(event(Level::Error, "broken"));
        assert!(began.elapsed() < Duration::from_secs(1));
        drop(turn);
        assert!(log.close(LONG));
        let lines = dir.read(Category::Network);
        let usual = lines.iter().filter(|it| it["event"] == "usual").count() as u64;
        assert!(names(&lines).contains(&"broken"));
        // 后台线程可能分几批写，每批各记各的
        let gaps = dir.read(Category::Runtime);
        let lost = gaps.iter().map(|gap| {
            assert_eq!(gap["event"], "log_coverage_gap");
            assert_eq!(gap["details"]["reason"], "log_queue_overflow");
            gap["observed_count"].as_u64().unwrap()
        });
        assert_eq!(lost.sum::<u64>(), 100 - usual);
        assert!(usual < 100);
    }

    #[test]
    fn stops_writing_when_the_disk_is_nearly_full_and_resumes() {
        static FREE: AtomicU64 = AtomicU64::new(5);
        let dir = Dir::new();
        let log = Log::start(Options {
            spare: 10,
            free: |_| Ok(FREE.load(Ordering::Relaxed)),
            ..dir.options()
        });
        log.record(event(Level::Info, "one"));
        assert!(log.flush(LONG));
        log.record(event(Level::Info, "two"));
        assert!(log.flush(LONG));
        assert!(!dir.0.exists());
        FREE.store(10, Ordering::Relaxed);
        log.record(event(Level::Info, "three"));
        assert!(log.close(LONG));
        assert_eq!(names(&dir.read(Category::Network)), ["three"]);
        let gap = dir.read(Category::Runtime);
        assert_eq!(gap[0]["observed_count"], 2);
        assert_eq!(gap[0]["details"]["reason"], "log_disk_space_low");
    }

    #[test]
    fn says_when_it_sealed_a_broken_file() {
        let dir = Dir::new();
        fs::create_dir_all(dir.0.join("network")).unwrap();
        fs::write(dir.0.join("network/network-2020-01-01-001.jsonl"), "{\"n").unwrap();
        let log = Log::start(dir.options());
        log.record(event(Level::Info, "usual"));
        assert!(log.close(LONG));
        assert_eq!(names(&dir.read(Category::Runtime)), ["log_file_corrupted"]);
    }

    /// 该放目录的地方是个文件，怎么都写不进去
    #[test]
    fn nowhere_to_write_does_not_hold_anyone_up() {
        let dir = Dir::new();
        fs::create_dir_all(&dir.0).unwrap();
        let taken = dir.0.join("taken");
        fs::write(&taken, "").unwrap();
        for log in [
            Log::start(Options {
                spare: 0,
                ..Options::new(&taken)
            }),
            Log::off(),
        ] {
            let began = Instant::now();
            for _ in 0..100 {
                log.record(event(Level::Error, "broken"));
                log.incident(event(Level::Error, "broken"));
            }
            assert!(began.elapsed() < Duration::from_secs(1));
            assert!(log.close(LONG));
        }
        assert_eq!(fs::read(&taken).unwrap(), b"");
    }
}
