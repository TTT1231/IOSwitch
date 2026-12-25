//! 打开前的节点条件：用真实节点和用户的 ipapi.is 密钥查一次，再真的去打开三个平台的网页版和受管终端，
//! 该开的要打开，该拦的要拦下。每个节点只问 ipapi.is 一次，不登录任何账号。
use super::*;
use ioswitch_desktop_lib::{
    accounts::Platform::{self, Claude, Gemini, Gpt},
    browser::Browser,
    network::{
        ipcheck::IpCheck,
        rules::{Verdict as Rule, judge},
    },
};
use std::time::Instant;

const PLATFORMS: [(Platform, &str); 3] = [(Gpt, "GPT"), (Claude, "Claude"), (Gemini, "Gemini")];

/// 桌面端里填的密钥。只交给本次验收自己的后端，不写进报告
pub fn key(data: &Path) -> Check<String> {
    std::fs::read(data.join("profiles.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .and_then(|saved| saved["ipapi_key"].as_str().map(str::to_owned))
        .ok_or((Unexecuted, "先在 IOSwitch 的设置里填 ipapi 密钥"))
}

fn checked(core: &Core) -> Option<IpCheck> {
    core.network().state().ip_check
}

/// 等三个平台要看的内容都查完
fn settle(core: &Core) -> Check<IpCheck> {
    let end = Instant::now() + Duration::from_secs(120);
    while Instant::now() < end {
        if let Some(check) = checked(core)
            && check.status != ioswitch_desktop_lib::network::ipcheck::Status::Checking
            && PLATFORMS
                .iter()
                .all(|(platform, _)| judge(*platform, &check) != Rule::Checking)
            && (check.security.is_some()
                || check.security_problem.is_some()
                || check.security_key.is_some())
        {
            return Ok(check);
        }
        thread::sleep(Duration::from_millis(500));
    }
    Err((Unexecuted, "节点检查没有查完"))
}

/// 这个节点查到了什么。不写 IP
fn describe(check: &IpCheck) -> String {
    let regions = |index: usize| check.items[index].regions.join("、");
    let marks = check.security.as_ref().map_or("没查到".into(), |found| {
        let on: Vec<_> = [
            (found.vpn, "VPN"),
            (found.proxy, "代理"),
            (found.tor, "Tor"),
            (found.crawler, "爬虫"),
            (found.abuser, "滥用"),
        ]
        .into_iter()
        .filter_map(|(on, name)| on.then_some(name))
        .collect();
        if on.is_empty() {
            "无".into()
        } else {
            on.join("、")
        }
    });
    let score = check.quality.as_ref().map(|found| found.score.to_string());
    let asn = check.registration.asn_country.value.clone();
    let missing = || "没查到".to_string();
    format!(
        "出口 {}；Claude 看到 {}；DNS {}；ASN 注册地 {}；IPPure 系数 {}；风险标记 {marks}",
        regions(0),
        regions(1),
        regions(2),
        asn.unwrap_or_else(missing),
        score.unwrap_or_else(missing),
    )
}

/// 按查到的内容该不该打开，和真的去打开的结果要一样，提示也要一样
fn compare(report: &mut Report, case: &str, rule: &Rule, opened: Result<(), String>) {
    let (verdict, reason) = match (rule, opened) {
        (Rule::Passed, Ok(())) => (Passed, "符合条件，已打开".into()),
        (Rule::Refused(message), Err(error)) if error == *message => {
            (Passed, format!("已拦下：{error}"))
        }
        (Rule::Passed, Err(error)) => (Failed, format!("符合条件却没打开：{error}")),
        (Rule::Refused(message), Ok(())) => (Failed, format!("该拦下却打开了：{message}")),
        (Rule::Refused(message), Err(error)) => {
            (Failed, format!("应提示「{message}」，实际「{error}」"))
        }
        (Rule::Checking, _) => (Unexecuted, "节点检查没有查完".into()),
    };
    report.step(case, verdict, &reason);
}

fn open_all(core: &Arc<Core>, accounts: &[String], phase: &str, report: &mut Report) -> Check {
    let check = checked(core).ok_or((Failed, "没有节点检查结果"))?;
    for ((platform, name), id) in PLATFORMS.iter().zip(accounts) {
        let opened = core.open_web(id).map(|_| ());
        if opened.is_ok() {
            core.network().close_browser(id);
        }
        let case = format!("{phase}/{name} 网页版");
        compare(report, &case, &judge(*platform, &check), opened);
    }
    let opened = core.launch("cmd").map(|_| ());
    let case = format!("{phase}/受管终端");
    compare(report, &case, &judge(Claude, &check), opened);
    Ok(())
}

pub fn run(core: &Arc<Core>, input: &Input, proxy: &str, key: &str, report: &mut Report) -> Check {
    if Browser::Edge.find().is_none() {
        return Err((Unexecuted, "没有安装 Edge"));
    }
    let nodes = [
        ("主节点", Some(&input.node)),
        ("第二个节点", input.second.as_ref()),
    ];
    for (phase, node) in nodes {
        let Some(node) = node else { continue };
        let id = core
            .create_profile(phase, proxy, node)
            .map_err(|_| (Unexecuted, "未找到指定节点"))?;
        core.activate(&id)
            .map_err(|_| (Failed, "临时档案激活失败，请检查内核、节点、中转和出口"))?;
        let mut accounts = vec![];
        for (platform, _) in PLATFORMS {
            let account = core
                .add_account(&id, platform, "验收", Browser::Edge)
                .map_err(|_| (Failed, "无法新建账号"))?;
            accounts.push(account);
        }
        // 先不填密钥：Claude、Gemini 和受管终端都要拦下，GPT 不受影响。填好马上就能用
        if phase == "主节点" {
            let check = settle(core)?;
            let refused = |platform| matches!(judge(platform, &check), Rule::Refused(_));
            if !refused(Claude) || !refused(Gemini) {
                return Err((Failed, "没有密钥却算符合条件"));
            }
            open_all(core, &accounts, "没填密钥", report)?;
            core.set_ipapi_key(key)
                .map_err(|_| (Unexecuted, "ipapi 密钥格式不对"))?;
        }
        let check = settle(core)?;
        let found = if check.security.is_some() {
            Passed
        } else {
            Unexecuted
        };
        report.step(&format!("{phase}/查到"), found, &describe(&check));
        open_all(core, &accounts, phase, report)?;
    }
    Ok(())
}
