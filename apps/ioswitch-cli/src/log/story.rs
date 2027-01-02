//! 把一条条日志连起来：哪几条是同一件事、影响了谁、后来恢复没有。
//! 只连日志里写明有关的，时间相近的不算。

use std::collections::{BTreeMap, BTreeSet, HashMap};

use ioswitch_log::read::Record;
use serde_json::{Value as Json, json};

/// 左边的问题，同一个对象后来有了中间的就是恢复了。最后是按哪几项认同一个对象
const RECOVERY: &[(&str, &[&str], &[&str])] = &[
    (
        "profile_stopped_by_failure",
        &["profile_activated"],
        &["profile_id"],
    ),
    (
        "profile_activation_failed",
        &["profile_activated"],
        &["profile_id"],
    ),
    (
        "profile_not_resumed",
        &["profile_activated"],
        &["profile_id"],
    ),
    (
        "line_unreachable",
        &["line_recovered", "node_back"],
        &["profile_id"],
    ),
    ("node_missing", &["node_back"], &["profile_id"]),
    (
        "app_open_failed",
        &["app_opened", "app_shown"],
        &["kind", "app", "account"],
    ),
    (
        "subscription_downloaded",
        &["subscription_downloaded"],
        &["proxy"],
    ),
    (
        "subscription_refresh_failed",
        &["subscription_refreshed"],
        &["profile_id", "hop"],
    ),
    ("fence_rules_lost", &["fence_rules_back"], &[]),
    ("fence_self_test", &["fence_self_test"], &[]),
    (
        "exit_check_attempt_failed",
        &["exit_check_recovered", "exit_confirmed"],
        &[],
    ),
    ("command", &["command"], &["command"]),
    ("cli_request", &["cli_request"], &["request"]),
];

/// 说的是日志自己不全
const GAPS: [&str; 4] = [
    "log_coverage_gap",
    "log_file_corrupted",
    "wfp_collection_unavailable",
    "wfp_events_lost",
];

/// 只说有一步没成，原因在别的记录里
const VAGUE: [&str; 3] = ["command", "cli_request", "problem_shown"];
/// 说的是这件事最后怎么样
const FINAL: [&str; 5] = [
    "app_open_failed",
    "profile_activation_failed",
    "profile_stopped_by_failure",
    "proxied_shell_closed",
    "proxied_shell_refused",
];

/// 一件事里的一项，顶层没有就看附加信息
fn item<'a>(record: &'a Record, name: &str) -> &'a Json {
    match record.get(name) {
        Json::Null => record.detail(name),
        value => value,
    }
}

fn failed(record: &Record) -> bool {
    record.text("result") == "failed"
}

fn troubled(record: &Record) -> bool {
    let event = record.text("event");
    (record.weight() >= 3 || failed(record))
        // 拦下来是防护在起作用，不是出了问题
        && record.text("security_status") != "blocked"
        && record.text("category") != "diagnostic"
        && event != "protection_state"
        && !GAPS.contains(&event)
}

/// 出过的一个问题。同样的合在一起，说的是最近那次
pub struct Problem<'a> {
    /// 最能说明问题的一条
    pub head: &'a Record,
    /// 同一次操作里的全部记录
    pub steps: Vec<&'a Record>,
    /// 第一次在什么时候，一共几次
    pub first: &'a str,
    pub count: u64,
    pub end: End<'a>,
}

pub enum End<'a> {
    Recovered(&'a Record),
    /// 恢复时会记，现在还没有
    Unseen,
    /// 说不上恢复，例如上次崩溃了
    None,
}

/// 受影响的一个应用，和它后来怎么样
pub struct Affected {
    pub app: Json,
    pub state: &'static str,
}

pub fn problems(records: &[Record]) -> Vec<Problem<'_>> {
    let mut operations: HashMap<&str, Vec<&Record>> = HashMap::new();
    for record in records {
        if !record.text("operation_id").is_empty() {
            let steps = operations.entry(record.text("operation_id"));
            steps.or_default().push(record);
        }
    }
    // 同一次操作的是一件事。不知道是哪次操作的，同样的算一件
    let mut order = vec![];
    let mut groups: HashMap<String, Vec<&Record>> = HashMap::new();
    for record in records.iter().filter(|record| troubled(record)) {
        let key = match record.text("operation_id") {
            "" => alike(record),
            operation => operation.into(),
        };
        let group = groups.entry(key.clone()).or_default();
        if group.is_empty() {
            order.push(key);
        }
        group.push(record);
    }
    let mut found: Vec<Problem<'_>> = vec![];
    let mut known: HashMap<String, usize> = HashMap::new();
    for key in order {
        let group = &groups[&key];
        let rank = |record: &&&Record| {
            let event = record.text("event");
            let telling = match event {
                _ if VAGUE.contains(&event) => 0,
                _ if FINAL.contains(&event) => 2,
                _ => 1,
            };
            (telling.min(1), record.weight(), telling)
        };
        let Some(head) = group.iter().max_by_key(rank) else {
            continue;
        };
        let (steps, count) = match operations.get(key.as_str()) {
            Some(steps) => (steps.clone(), head.times()),
            None => (group.clone(), group.iter().map(|it| it.times()).sum()),
        };
        let problem = Problem {
            head,
            steps,
            first: group[0].at(),
            count,
            end: End::None,
        };
        match known.get(&alike(head)) {
            Some(&at) => {
                let before = &found[at];
                let (first, count) = (before.first.min(problem.first), before.count + count);
                found[at] = Problem {
                    first,
                    count,
                    ..problem
                };
            }
            None => {
                known.insert(alike(head), found.len());
                found.push(problem);
            }
        }
    }
    for problem in &mut found {
        problem.end = end(problem, records);
    }
    found.sort_by(|a, b| b.head.last().cmp(a.head.last()));
    found
}

/// 同一个对象的同一种问题
fn alike(record: &Record) -> String {
    [
        "event",
        "error_code",
        "profile_id",
        "kind",
        "app",
        "account",
    ]
    .iter()
    .chain(&["proxy", "command", "request", "stage", "program"])
    .map(|name| item(record, name).to_string())
    .collect::<Vec<_>>()
    .join("|")
}

fn end<'a>(problem: &Problem<'a>, records: &'a [Record]) -> End<'a> {
    let head = problem.head;
    let incident = |record: &Record| {
        let id = record.text("incident_id");
        !id.is_empty() && problem.steps.iter().any(|it| it.text("incident_id") == id)
    };
    let rule = RECOVERY
        .iter()
        .find(|(event, ..)| *event == head.text("event"));
    let same = |record: &Record| {
        rule.is_some_and(|(_, done, keys)| {
            done.contains(&record.text("event"))
                && !failed(record)
                && keys.iter().all(|key| item(record, key) == item(head, key))
        })
    };
    let told = |record: &&Record| {
        record.at() > head.last()
            && (same(record) || (record.detail("recovered") == true && incident(record)))
    };
    match (records.iter().find(told), rule) {
        (Some(record), _) => End::Recovered(record),
        (None, Some(_)) => End::Unseen,
        (None, None) => End::None,
    }
}

/// 名单里的一个应用
fn app(record: &Record) -> Json {
    let names = ["kind", "app", "platform", "account"];
    let known = names
        .iter()
        .filter(|name| !record.detail(name).is_null())
        .map(|name| ((*name).to_owned(), record.detail(name).clone()));
    let id = (
        "application_id".into(),
        record.get("application_id").clone(),
    );
    Json::Object(known.chain([id]).collect())
}

impl Problem<'_> {
    /// 影响了哪些应用
    pub fn affected(&self, records: &[Record]) -> Vec<Affected> {
        let mut all: BTreeMap<String, Affected> = BTreeMap::new();
        let mut add = |app: Json, state| {
            let id = app["application_id"].to_string();
            all.insert(id, Affected { app, state });
        };
        for step in &self.steps {
            for app in step.detail("affected").as_array().into_iter().flatten() {
                add(app.clone(), "affected");
            }
        }
        for step in &self.steps {
            match step.text("event") {
                "app_open_failed" => add(app(step), "not_opened"),
                "app_closed" if failed(step) => add(app(step), "still_running"),
                "app_closed" => add(app(step), "closed"),
                _ => {}
            }
        }
        // IOSwitch 自己突然没了，当时开着的由 Windows 一起结束
        if self.head.text("event") == "previous_run_interrupted" {
            let session = self.head.detail("previous_session_id");
            let same = records.iter().filter(|it| it.get("session_id") == session);
            for app in open(same) {
                add(app, "ended_with_ioswitch");
            }
        }
        all.into_values().collect()
    }

    pub fn json(&self, records: &[Record]) -> Json {
        let affected = self.affected(records).into_iter().map(|mut it| {
            it.app["state"] = it.state.into();
            it.app
        });
        let steps = self.steps.iter().filter(|step| !same(step, self.head));
        json!({
            "head": self.head,
            "first": self.first,
            "count": self.count,
            "affected": affected.collect::<Vec<_>>(),
            "recovery": match self.end {
                End::Recovered(record) => json!({"state": "recovered", "record": record}),
                End::Unseen => json!({"state": "not_seen"}),
                End::None => json!({"state": "not_applicable"}),
            },
            "other_steps": steps.collect::<Vec<_>>(),
        })
    }
}

pub fn same(a: &Record, b: &Record) -> bool {
    std::ptr::eq(a, b)
}

/// 打开了、还没有关掉记录的应用
pub fn open<'a>(records: impl IntoIterator<Item = &'a Record>) -> Vec<Json> {
    let mut all: Vec<(&str, Json)> = vec![];
    let mut session = "";
    for record in records {
        let id = record.text("application_id");
        match record.text("event") {
            // 上一次的都跟着结束了
            "app_started" if record.text("session_id") != session => {
                session = record.text("session_id");
                all.clear();
            }
            "app_opened" => all.push((id, app(record))),
            "app_closed" => all.retain(|(known, _)| *known != id),
            _ => {}
        }
    }
    all.into_iter().map(|(_, app)| app).collect()
}

/// IOSwitch 打开着的一段时间
pub struct Run<'a> {
    pub id: &'a str,
    pub started: Option<&'a Record>,
    /// 正常退出的，或者下次打开时说明的
    pub ended: Option<&'a Record>,
}

pub fn runs(records: &[Record]) -> Vec<Run<'_>> {
    let mut all: Vec<Run<'_>> = vec![];
    for record in records {
        let id = match record.text("event") {
            "app_started" | "app_stopped" => record.text("session_id"),
            "previous_run_interrupted" => record
                .detail("previous_session_id")
                .as_str()
                .unwrap_or_default(),
            _ => continue,
        };
        let at = all.iter().position(|run| run.id == id);
        let at = at.unwrap_or_else(|| {
            all.push(Run {
                id,
                started: None,
                ended: None,
            });
            all.len() - 1
        });
        match record.text("event") {
            "app_started" => all[at].started = Some(record),
            _ => all[at].ended = Some(record),
        }
    }
    all
}

impl Run<'_> {
    pub fn json(&self) -> Json {
        json!({"session_id": self.id, "started": self.started, "ended": self.ended})
    }
}

#[derive(Default)]
pub struct Safety<'a> {
    /// 拦下的，按原因各多少次
    pub blocked: BTreeMap<&'a str, u64>,
    pub confirmed: Vec<&'a Record>,
    pub suspected: Vec<&'a Record>,
    /// 最近一次说装着哪些防护
    pub protection: Option<&'a Record>,
}

pub fn safety(records: &[Record]) -> Safety<'_> {
    let mut found = Safety::default();
    for record in records {
        match record.text("security_status") {
            "blocked" => {
                let reason = record.detail("reason").as_str().unwrap_or("unknown");
                *found.blocked.entry(reason).or_default() += record.times();
            }
            "confirmed_leak" => found.confirmed.push(record),
            "suspected_leak" => found.suspected.push(record),
            _ => {}
        }
        if record.text("event") == "protection_state" {
            found.protection = Some(record);
        }
    }
    found
}

impl Safety<'_> {
    pub fn json(&self) -> Json {
        json!({
            "blocked_by_reason": self.blocked,
            "confirmed_leaks": self.confirmed,
            "suspected_leaks": self.suspected,
            "protection": self.protection,
        })
    }
}

/// 日志自己说没记全的
pub fn gaps(records: &[Record]) -> Vec<&Record> {
    let partial = |record: &Record| {
        record.text("event") == "wfp_collection_started" && record.text("result") == "partial"
    };
    records
        .iter()
        .filter(|record| GAPS.contains(&record.text("event")) || partial(record))
        .collect()
}

/// 一个编号连着哪些记录
pub struct Link {
    /// 它是什么的编号
    pub kind: &'static str,
    operations: BTreeSet<String>,
    incidents: BTreeSet<String>,
    applications: BTreeSet<String>,
    sessions: BTreeSet<String>,
    events: BTreeSet<String>,
}

impl Link {
    /// `direct` 是出现过这个编号的记录
    pub fn of(id: &str, direct: &[Record]) -> Option<Self> {
        direct.first()?;
        let named = |name: &str| direct.iter().any(|record| record.text(name) == id);
        let all = |name: &str| -> BTreeSet<String> {
            let values = direct.iter().map(|record| record.text(name));
            let known = values.filter(|value| !value.is_empty());
            known.map(Into::into).collect()
        };
        let own = || BTreeSet::from([id.to_owned()]);
        let mut link = Self {
            kind: "",
            operations: BTreeSet::new(),
            incidents: BTreeSet::new(),
            applications: BTreeSet::new(),
            sessions: BTreeSet::new(),
            events: BTreeSet::new(),
        };
        if named("session_id") {
            (link.kind, link.sessions) = ("run", own());
        } else if named("operation_id") {
            (link.kind, link.operations) = ("operation", own());
            // 连着故障前后的细节，和后来的恢复
            link.incidents = all("incident_id");
        } else if named("incident_id") {
            (link.kind, link.incidents) = ("incident", own());
            link.operations = all("operation_id");
        } else if named("application_id") {
            (link.kind, link.applications) = ("application", own());
            link.operations = all("operation_id");
        } else if named("event_id") {
            (link.kind, link.events) = ("record", own());
            link.operations = all("operation_id");
            link.incidents = all("incident_id");
        } else {
            // 档案、账号和节点的编号：提到它的都算
            (link.kind, link.events) = ("object", all("event_id"));
        }
        Some(link)
    }

    fn fields(&self) -> [(&'static str, &BTreeSet<String>); 5] {
        [
            ("operation_id", &self.operations),
            ("incident_id", &self.incidents),
            ("application_id", &self.applications),
            ("session_id", &self.sessions),
            ("event_id", &self.events),
        ]
    }

    pub fn ids(&self) -> impl Iterator<Item = &str> {
        let all = self.fields().into_iter().flat_map(|(_, ids)| ids);
        all.map(String::as_str)
    }

    pub fn has(&self, record: &Record) -> bool {
        let fields = self.fields();
        fields
            .iter()
            .any(|(name, ids)| ids.contains(record.text(name)))
    }
}
