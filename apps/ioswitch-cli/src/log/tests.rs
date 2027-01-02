//! 照用户会问的问题，看答不答得上来。日志和名字都是编的。

use std::{fs, path::PathBuf};

use super::*;

struct World(PathBuf);

impl World {
    fn new(lines: &[Json]) -> Self {
        let id = ioswitch_log::Id::random();
        let dir = std::env::temp_dir().join(format!("ioswitch-ask-{}", id.as_str()));
        for (number, line) in lines.iter().enumerate() {
            let mut line = line.clone();
            line["sequence"] = number.into();
            line["event_id"] = format!("w1-{number}").into();
            let category = line["category"].as_str().unwrap_or("runtime").to_owned();
            line["category"] = category.clone().into();
            let folder = dir.join("logs").join(&category);
            fs::create_dir_all(&folder).unwrap();
            let mut file = fs::File::options()
                .create(true)
                .append(true)
                .open(folder.join(format!("{category}-2027-01-02-001.jsonl")))
                .unwrap();
            writeln!(file, "{line}").unwrap();
        }
        fs::create_dir_all(&dir).unwrap();
        let saved = json!({
            "profiles": [{
                "id": "17-1", "name": "美国", "proxy": "17-2", "node": "US01",
                "accounts": [
                    {"id": "1a2b3c4d", "kind": "Claude", "name": "主账号"},
                    {"id": "5e6f7a8b", "kind": "GPT", "name": "me@example.test"},
                ],
            }],
            "proxies": [{"id": "17-2", "name": "机场"}],
        });
        fs::write(dir.join("profiles.json"), saved.to_string()).unwrap();
        Self(dir)
    }

    fn asked(&self, args: &[&str], running: bool) -> Result<String, String> {
        let args: Vec<_> = args.iter().map(OsString::from).collect();
        answer(&Query::parse(&args)?, &self.0.join("logs"), &|| running)
    }

    fn ask(&self, args: &[&str]) -> String {
        let whole = ["--since", "2027-01-02T00:00:00.000Z"];
        self.asked(&[args, &whole].concat(), true).unwrap()
    }

    fn json(&self, args: &[&str]) -> Json {
        serde_json::from_str(&self.ask(&[args, &["--json"]].concat())).unwrap()
    }
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

use serde_json::Value as Json;

/// 第 `second` 秒发生的
fn line(second: u32, level: &str, event: &str, more: Json) -> Json {
    let mut line = json!({
        "timestamp": format!("2027-01-02T05:{:02}:{:02}.000Z", second / 60, second % 60),
        "level": level,
        "event": event,
        "message": format!("About {event}"),
        "session_id": "run2",
    });
    for (name, value) in more.as_object().unwrap() {
        line[name] = value.clone();
    }
    line
}

fn claude() -> Json {
    json!({"kind": "desktop", "app": "Claude", "platform": "Claude", "account": "1a2b3c4d"})
}

fn shell() -> Json {
    json!({"kind": "terminal", "app": "PowerShell"})
}

fn with(mut details: Json, name: &str, value: Json) -> Json {
    details[name] = value;
    details
}

/// 出口变了，两个应用被关掉，后来重新激活
fn exit_changed() -> Vec<Json> {
    let node = ioswitch_log::Id::of(&["17-2", "US01"]);
    let at = json!({"proxy": "17-2", "node": node.as_str()});
    let listed = |app: Json, id: &str| with(app, "application_id", id.into());
    let affected = json!([listed(claude(), "app1"), listed(shell(), "app2")]);
    let changed = with(at.clone(), "expected_ip", "203.0.113.7".into());
    let changed = with(changed, "actual_ip", "198.51.100.7".into());
    let closed = |second, id: &str, app, result: &str| {
        let details = with(app, "reason", "exit_changed".into());
        let more = json!({
            "application_id": id, "operation_id": "op9", "trigger": "background",
            "profile_id": "17-1", "result": result, "details": details,
        });
        line(second, "info", "app_closed", more)
    };
    vec![
        line(
            0,
            "info",
            "app_started",
            json!({"details": {"version": "1.0.0"}}),
        ),
        line(
            5,
            "info",
            "app_opened",
            json!({
                "application_id": "app1", "operation_id": "op1", "profile_id": "17-1", "details": claude(),
            }),
        ),
        line(
            6,
            "info",
            "app_opened",
            json!({
                "application_id": "app2", "operation_id": "op2", "profile_id": "17-1", "details": shell(),
            }),
        ),
        line(
            60,
            "error",
            "exit_changed",
            json!({
                "category": "network", "operation_id": "op9", "trigger": "background",
                "profile_id": "17-1", "details": changed,
            }),
        ),
        closed(61, "app1", claude(), "success"),
        closed(61, "app2", shell(), "failed"),
        line(
            62,
            "critical",
            "profile_stopped_by_failure",
            json!({
                "category": "network", "operation_id": "op9", "trigger": "background",
                "incident_id": "inc1", "profile_id": "17-1", "error_code": "exit_changed",
                "result": "partial", "details": with(at, "affected", affected),
            }),
        ),
        line(
            62,
            "debug",
            "something_small",
            json!({
                "category": "diagnostic", "incident_id": "inc1",
            }),
        ),
        line(
            187,
            "info",
            "profile_activated",
            json!({
                "category": "network", "operation_id": "op10", "trigger": "window",
                "incident_id": "inc1", "profile_id": "17-1",
                "details": {"recovered": true, "down_ms": 125_000},
            }),
        ),
    ]
}

fn has(text: &str, parts: &[&str]) {
    for part in parts {
        assert!(text.contains(part), "没有「{part}」：\n{text}");
    }
}

/// 「刚才 Claude 为什么突然关了？」要答得出原因、影响了谁、关没关成、恢复没有
#[test]
fn why_did_my_app_close() {
    let world = World::new(&exit_changed());
    let text = world.ask(&["--app", "claude"]);
    has(
        &text,
        &[
            "问题 1 个",
            "critical profile_stopped_by_failure（exit_changed）",
            "profile=美国(17-1)",
            "proxy=机场(17-2)",
            "node=US01(",
            "Claude 桌面应用 Claude·主账号(1a2b3c4d) 已关闭",
            "PowerShell 终端 没关掉",
            "expected_ip=203.0.113.7",
            "actual_ip=198.51.100.7",
            "profile_activated，隔了 2 分 5 秒",
            "ioswitch log show op9",
        ],
    );
    assert!(!text.contains("affected="), "{text}");
    let problem = &world.json(&[])["problems"][0];
    assert_eq!(problem["recovery"]["state"], "recovered");
    assert_eq!(problem["affected"].as_array().unwrap().len(), 2);
    assert_eq!(problem["affected"][0]["state"], "closed");
    // 没受影响的不算
    has(&world.ask(&["--app", "chatgpt"]), &["问题\n  没有"]);
    has(&world.ask(&["--account", "5e6f7a8b"]), &["问题\n  没有"]);
}

/// 从一次操作接着查到它的每一步、后来的恢复，再到其中一个应用
#[test]
fn one_number_leads_to_the_whole_story() {
    let world = World::new(&exit_changed());
    let show = |args: &[&str]| world.asked(&[&["show"], args].concat(), true).unwrap();
    let text = show(&["op9"]);
    has(
        &text,
        &[
            "一次操作",
            "IOSwitch 在后台发现后自己做的",
            "exit_changed",
            "application=app2",
            "recovered=true",
            "另有 1 条故障前后的细节",
        ],
    );
    assert!(!text.contains("app_opened") && !text.contains("something_small"));
    has(&show(&["op9", "--all"]), &["something_small"]);
    let text = show(&["app1"]);
    has(
        &text,
        &["从打开到关掉", "app_opened", "reason=exit_changed"],
    );
    has(
        &show(&["inc1"]),
        &["一次故障", "exit_changed", "profile_activated"],
    );
    has(&show(&["run2"]), &["一次运行", "app_started"]);
    // 档案的编号也能查
    has(&show(&["17-2"]), &["提到它的记录", "exit_changed"]);
    let missing = world.asked(&["show", "nothing"], true).unwrap_err();
    assert!(missing.contains("没有编号 nothing"));
}

/// 打不开时说得出是哪几项不符合。后来打开了就是恢复了，同样的合在一起
#[test]
fn why_could_it_not_open() {
    let attempt = |second, operation: &str| {
        let refused = json!({"platform": "Claude", "unmet": ["dns_region"], "dns_regions": ["HK"]});
        let more = |event: &str, details: Json, code: Json| {
            let mut more = json!({
                "operation_id": operation, "trigger": "window", "profile_id": "17-1", "details": details,
            });
            if !code.is_null() {
                more["error_code"] = code;
                more["result"] = "failed".into();
            }
            line(second, "warn", event, more)
        };
        [
            more("node_refused", refused, Json::Null),
            more("app_open_failed", claude(), "node_risky".into()),
            more(
                "command",
                json!({"command": "open_desktop"}),
                "node_risky".into(),
            ),
        ]
    };
    let mut lines = [attempt(10, "op1"), attempt(70, "op2")].concat();
    let world = World::new(&lines);
    let text = world.ask(&[]);
    has(
        &text,
        &[
            "问题 1 个",
            "warn app_open_failed（node_risky）",
            "2，第一次在",
            "Claude·主账号(1a2b3c4d) 没打开",
            "unmet=[dns_region]",
            "dns_regions=[HK]",
            "还没有恢复的记录",
            "ioswitch log show op2",
        ],
    );
    lines.push(line(90, "info", "app_opened", json!({
        "application_id": "app3", "operation_id": "op3", "profile_id": "17-1", "details": claude(),
    })));
    let world = World::new(&lines);
    has(&world.ask(&[]), &["app_opened，隔了 20 秒", "现在还开着"]);
}

/// 上次崩溃了，当时开着的应用也说得出来
#[test]
fn what_was_open_when_it_crashed() {
    let old = |mut line: Json| {
        line["session_id"] = "run1".into();
        line
    };
    let world = World::new(&[
        old(line(0, "info", "app_started", json!({}))),
        old(line(
            5,
            "info",
            "app_opened",
            json!({"application_id": "app1", "details": claude()}),
        )),
        line(
            60,
            "critical",
            "previous_run_interrupted",
            json!({
                "category": "crash", "error_code": "panic", "details": {"previous_session_id": "run1"},
            }),
        ),
        line(60, "info", "app_started", json!({})),
    ]);
    let text = world.ask(&[]);
    has(
        &text,
        &[
            "没有正常退出：panic",
            "现在还开着",
            "Claude·主账号(1a2b3c4d) 随 IOSwitch 一起结束",
        ],
    );
    assert!(!text.contains("恢复"), "{text}");
    let last = world.asked(&["list", "--run", "previous"], true).unwrap();
    has(&last, &["app_opened"]);
    assert!(!last.contains("previous_run_interrupted"));
}

/// 拦下来的不是问题，只说多少次；日志没记全要说清楚
#[test]
fn blocked_requests_are_not_problems() {
    let blocked = json!({
        "category": "security", "security_status": "blocked", "observed_count": 7,
        "details": {"reason": "direct_connection", "program": "some tool.exe"},
    });
    let leak = json!({
        "category": "security", "security_status": "confirmed_leak", "operation_id": "op1",
        "details": {"program": "x.exe", "target": "203.0.113.9"},
    });
    let gap = json!({"observed_count": 3, "details": {"reason": "log_disk_space_low"}});
    let mut lines = vec![
        line(1, "info", "direct_connection_blocked", blocked),
        line(2, "warn", "log_coverage_gap", gap),
    ];
    let world = World::new(&lines);
    let text = world.ask(&[]);
    has(
        &text,
        &[
            "问题\n  没有",
            "没有泄露的记录",
            "拦下 7 次：direct_connection 7",
            "日志不全的地方",
            "log_disk_space_low",
        ],
    );
    has(&world.ask(&["list"]), &["program=\"some tool.exe\""]);
    lines.push(line(3, "critical", "confirmed_leak", leak));
    let text = World::new(&lines).ask(&[]);
    has(&text, &["确认泄露", "target=203.0.113.9", "问题 1 个"]);
    assert!(!text.contains("没有泄露的记录"));
}

#[test]
fn lists_can_be_narrowed_and_limited() {
    let world = World::new(&exit_changed());
    let count = |args: &[&str]| {
        let found = world.json(&[&["list"], args].concat());
        found["records"].as_array().unwrap().len()
    };
    assert_eq!(count(&[]), 8);
    assert_eq!(count(&["--all"]), 9);
    assert_eq!(count(&["--category", "diagnostic"]), 1);
    assert_eq!(count(&["--level", "error"]), 2);
    assert_eq!(count(&["--event", "app_closed", "--app", "powershell"]), 1);
    // 名单里提到的也算
    assert_eq!(count(&["--account", "主账号"]), 3);
    assert_eq!(count(&["--node", "US01"]), 2);
    assert_eq!(count(&["--until", "2027-01-02T05:00:10.000Z"]), 3);
    let text = world.ask(&["list", "--limit", "2"]);
    has(&text, &["更早的 6 条没有列出", "profile_activated"]);
    let unknown = world.asked(&["list", "--profile", "日本"], true);
    has(&unknown.unwrap_err(), &["没有叫「日本」的档案", "美国"]);
}

/// 输出会交给 Agent，邮箱不带出去
#[test]
fn emails_used_as_names_stay_out() {
    let details =
        json!({"kind": "browser", "app": "Edge", "platform": "GPT", "account": "5e6f7a8b"});
    let more = json!({"application_id": "app1", "details": details});
    let world = World::new(&[line(1, "info", "app_opened", more)]);
    for args in [&["list"][..], &["list", "--json"], &[], &["--json"]] {
        let text = world.ask(args);
        has(&text, &["5e6f7a8b"]);
        assert!(!text.contains("example.test"), "{text}");
    }
}

#[test]
fn says_why_there_is_nothing_to_read() {
    let world = World::new(&[]);
    let message = world.asked(&[], false).unwrap_err();
    has(&message, &["还没有日志"]);
    let denied = unreadable(&io::ErrorKind::PermissionDenied.into());
    has(&denied, &["沙箱"]);
}
