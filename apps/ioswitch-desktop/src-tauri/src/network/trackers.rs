//! 网页版「防广告跟踪」拒绝的第三方域名，连同子域名。
//! 参考 https://github.com/ByZain/Envara 的 electron/privacy-policy.mjs（MIT）。

/// 故意不拦 connect.facebook.net 和 googletagmanager.com：Facebook 登录要用前一个，
/// 有的网站靠后一个加载正常功能。HubSpot 的 hs-scripts.com 也一样，表单和聊天窗口都由它加载。
/// 不要加进来
pub(super) const DOMAINS: [&str; 58] = [
    // 统计
    "google-analytics.com",
    "hm.baidu.com",
    "cnzz.com",
    "mc.yandex.ru",
    "mc.yandex.com",
    "scorecardresearch.com",
    "quantserve.com",
    "quantcount.com",
    "omtrdc.net",
    "2o7.net",
    "hs-analytics.net",
    // hubspot.com 本身有正常功能，只能按地区一个个写
    "track.hubspot.com",
    "track-na1.hubspot.com",
    "track-na2.hubspot.com",
    "track-na3.hubspot.com",
    "track-eu1.hubspot.com",
    "track-ap1.hubspot.com",
    "cdn.usefathom.com",
    "cdn-eu.usefathom.com",
    "collect.usefathom.com",
    // 收集行为再转发
    "api.segment.io",
    "api.segment.com",
    "cdn.segment.com",
    // 录制操作过程
    "clarity.ms",
    "hotjar.com",
    "hotjar.io",
    // 分析产品使用
    "api.mixpanel.com",
    "api-js.mixpanel.com",
    "cdn.mxpnl.com",
    "api.amplitude.com",
    "api2.amplitude.com",
    "cdn.amplitude.com",
    // 出错和性能上报
    "sessions.bugsnag.com",
    "notify.bugsnag.com",
    "browser-intake-datadoghq.com",
    "browser-intake-datadoghq.eu",
    "ingest.sentry.io",
    "ingest.us.sentry.io",
    "ingest.de.sentry.io",
    "nr-data.net",
    "js-agent.newrelic.com",
    // 广告
    "doubleclick.net",
    "bat.bing.com",
    "analytics.tiktok.com",
    "px.ads.linkedin.com",
    "demdex.net",
    "ads-twitter.com",
    "analytics.twitter.com",
    "googleadservices.com",
    "googlesyndication.com",
    "adservice.google.com",
    "criteo.com",
    "criteo.net",
    "taboola.com",
    "outbrain.com",
    "adnxs.com",
    "amazon-adsystem.com",
    "hsadspixel.net",
];

pub(super) fn matches(host: &str) -> bool {
    listed(host).is_some()
}

/// 名单里的哪一个
pub(super) fn listed(host: &str) -> Option<&'static str> {
    let host = host.to_ascii_lowercase();
    DOMAINS.into_iter().find(|domain| {
        host.strip_suffix(domain)
            .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
    })
}
