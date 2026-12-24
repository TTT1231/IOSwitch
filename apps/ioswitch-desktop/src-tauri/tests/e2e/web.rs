//! 网页版有没有不走代理的连接，出口和 WebRTC 防护对不对。
use super::{direct::Direct, *};
use ioswitch_desktop_lib::{
    accounts::Platform,
    browser::{Browser, check::Match},
};

/// 全新的 Edge 目录经真实线路打开网页版：出口检测、WebRTC 防护都在浏览器里实测，
/// 从核对到打开后 30 秒没有不走代理的连接。不登录任何账号
pub fn check(core: &Arc<Core>, profile: &str) -> (Verdict, String) {
    if Browser::Edge.find().is_none() {
        return (Unexecuted, "没有安装 Edge".into());
    }
    let direct = Direct::watch();
    let opened = core
        .add_account(profile, Platform::Gpt, "验收", Browser::Edge)
        .and_then(|id| core.open_web(&id).map(|_| id));
    let id = match opened {
        Ok(id) => id,
        Err(error) => return (Failed, error),
    };
    let found = core
        .network()
        .state()
        .web
        .into_iter()
        .find_map(|web| web.check);
    thread::sleep(Duration::from_secs(30));
    let seen = direct.finish();
    core.network().close_browser(&id);
    if !seen.proxied {
        return (Failed, "没有看到浏览器的连接".into());
    }
    if !seen.peers.is_empty() {
        let peers = seen.peers.into_iter().collect::<Vec<_>>().join("、");
        return (Failed, format!("浏览器没走代理，直接连了 {peers}"));
    }
    let shown = |item: &ioswitch_desktop_lib::browser::check::Item| {
        let word = |text: &Option<String>| text.clone().unwrap_or("无".into());
        format!("预期 {}，实际 {}", word(&item.expected), word(&item.actual))
    };
    match found {
        Some(check) if check.exit.result == Match::Same => (
            Passed,
            format!(
                "出口一致，没有直连；语言{}；时区{}",
                shown(&check.language),
                shown(&check.timezone)
            ),
        ),
        _ => (Failed, "没有拿到核对结果".into()),
    }
}
