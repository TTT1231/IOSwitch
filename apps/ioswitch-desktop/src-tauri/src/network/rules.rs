//! 三个平台支持的地区，以及打开网页版和受管终端前节点要符合的条件。条件由用户定，查不到的一律算不符合。
//! 只读激活后那次检查的结果，不另外发请求。

use super::ipcheck::{IpCheck, Status, country_code};
use crate::accounts::Platform;

/// Claude 名单在官网上的生效日期
pub const REGIONS_EFFECTIVE: &str = "2026-11-12";
/// 照 Anthropic 支持地区（https://www.anthropic.com/legal/supported-regions）抄写，
/// 2026-12-25 核对，官网更新后手动改。乌克兰官网只支持部分地区，用户定的：三家都不算支持。
const CLAUDE: &[&str] = &[
    "AL", "DZ", "AD", "AO", "AG", "AR", "AM", "AU", "AT", "AZ", "BS", "BH", "BD", "BB", "BE", "BZ",
    "BJ", "BT", "BO", "BA", "BW", "BR", "BN", "BG", "BF", "BI", "CV", "KH", "CM", "CA", "CF", "TD",
    "CL", "CO", "KM", "CG", "CD", "CR", "CI", "HR", "CY", "CZ", "DK", "DJ", "DM", "DO", "EC", "EG",
    "SV", "GQ", "ER", "EE", "SZ", "ET", "FJ", "FI", "FR", "GA", "GM", "GE", "DE", "GH", "GR", "GD",
    "GT", "GN", "GW", "GY", "HT", "HN", "HU", "IS", "IN", "ID", "IQ", "IE", "IL", "IT", "JM", "JP",
    "JO", "KZ", "KE", "KI", "KW", "KG", "LA", "LV", "LB", "LS", "LR", "LY", "LI", "LT", "LU", "MG",
    "MW", "MY", "MV", "ML", "MT", "MH", "MR", "MU", "MX", "FM", "MD", "MC", "MN", "ME", "MA", "MZ",
    "NA", "NR", "NP", "NL", "NZ", "NI", "NE", "NG", "MK", "NO", "OM", "PK", "PW", "PS", "PA", "PG",
    "PY", "PE", "PH", "PL", "PT", "QA", "RO", "RW", "KN", "LC", "VC", "WS", "SM", "ST", "SA", "SN",
    "RS", "SC", "SL", "SG", "SK", "SI", "SO", "SB", "ZA", "KR", "SS", "ES", "LK", "SD", "SR", "SE",
    "CH", "TW", "TJ", "TZ", "TH", "TL", "TG", "TO", "TT", "TN", "TR", "TM", "TV", "UG", "AE", "GB",
    "US", "UY", "UZ", "VU", "VA", "VN", "ZM", "ZW",
];

/// 照 OpenAI 支持地区（https://help.openai.com/en/articles/7947663）抄写，2026-12-25 核对，
/// 官网更新后手动改。没单独列出的属地按所属国家算。
const GPT: &[&str] = &[
    "AL", "DZ", "AF", "AX", "AD", "AO", "AG", "AR", "AM", "AW", "AU", "AT", "AZ", "BS", "BH", "BD",
    "BB", "BE", "BZ", "BM", "BJ", "BT", "BO", "BA", "BW", "BR", "BN", "BG", "BF", "BI", "CV", "KH",
    "CM", "CA", "KY", "CF", "TD", "CL", "CO", "KM", "CG", "CD", "CR", "CI", "HR", "CY", "CZ", "DK",
    "DJ", "DM", "DO", "EC", "EG", "SV", "GQ", "ER", "EE", "SZ", "ET", "FO", "FJ", "FI", "FR", "GF",
    "PF", "TF", "GA", "GM", "GE", "DE", "GH", "GR", "GD", "GL", "GT", "GP", "GN", "GW", "GY", "HT",
    "VA", "HN", "HU", "IS", "IN", "ID", "IQ", "IE", "IL", "IT", "JM", "JP", "JO", "KZ", "KE", "KI",
    "KW", "KG", "LA", "LV", "LB", "LS", "LR", "LY", "LI", "LT", "LU", "MG", "MW", "MY", "MV", "ML",
    "MT", "MH", "MQ", "MR", "MU", "YT", "MX", "FM", "MD", "MC", "MN", "ME", "MA", "MZ", "MM", "NA",
    "NR", "NP", "NL", "NC", "NZ", "NI", "NE", "NG", "MK", "NO", "OM", "PK", "PW", "PS", "PA", "PG",
    "PY", "PE", "PH", "PL", "PT", "QA", "RE", "RO", "RW", "BL", "SH", "KN", "LC", "MF", "PM", "VC",
    "WS", "SM", "ST", "SA", "SN", "RS", "SC", "SL", "SG", "SK", "SI", "SB", "SO", "ZA", "KR", "SS",
    "ES", "LK", "SR", "SE", "CH", "SD", "SJ", "TW", "TJ", "TZ", "TH", "TL", "TG", "TO", "TT", "TN",
    "TR", "TM", "TV", "UG", "AE", "GB", "US", "UY", "UZ", "VU", "VN", "WF", "YE", "ZM", "ZW",
];

/// 照 Gemini 网页版支持地区（https://support.google.com/gemini/answer/13575153）抄写，
/// 2026-12-25 核对，官网更新后手动改。中国大陆只对 Workspace 开放，不算支持。
const GEMINI: &[&str] = &[
    "AX", "AL", "DZ", "AS", "AD", "AO", "AI", "AQ", "AG", "AR", "AM", "AW", "AU", "AT", "AZ", "BH",
    "BD", "BB", "BE", "BZ", "BJ", "BM", "BT", "BO", "BA", "BW", "BR", "IO", "VG", "BN", "BG", "BF",
    "BI", "CV", "KH", "CM", "CA", "BQ", "KY", "CF", "TD", "CL", "CX", "CC", "CO", "KM", "CK", "CR",
    "CI", "HR", "CW", "CZ", "CD", "DK", "DJ", "DM", "DO", "EC", "EG", "SV", "GQ", "ER", "EE", "SZ",
    "ET", "FK", "FO", "FJ", "FI", "FR", "GF", "PF", "TF", "GA", "GE", "DE", "GH", "GI", "GR", "GL",
    "GD", "GP", "GU", "GT", "GG", "GN", "GW", "GY", "HT", "HM", "HN", "HK", "HU", "IS", "IN", "ID",
    "IQ", "IE", "IM", "IL", "IT", "JM", "JP", "JE", "JO", "KZ", "KE", "KI", "XK", "KW", "KG", "LA",
    "LV", "LB", "LS", "LR", "LY", "LI", "LT", "LU", "MO", "MG", "MW", "MY", "MV", "ML", "MT", "MH",
    "MQ", "MR", "MU", "YT", "MX", "FM", "MD", "MC", "MN", "ME", "MS", "MA", "MZ", "MM", "NA", "NR",
    "NP", "NL", "NC", "NZ", "NI", "NE", "NG", "NU", "NF", "MK", "MP", "NO", "OM", "PK", "PW", "PS",
    "PA", "PG", "PY", "PE", "PH", "PN", "PL", "PT", "PR", "QA", "CY", "CG", "RE", "RO", "RW", "BL",
    "SH", "KN", "LC", "MF", "PM", "VC", "WS", "SM", "ST", "SA", "SN", "RS", "SC", "SL", "SG", "SX",
    "SK", "SI", "SB", "SO", "ZA", "GS", "KR", "SS", "ES", "LK", "SD", "SR", "SJ", "SE", "CH", "TW",
    "TJ", "TZ", "TH", "BS", "GM", "TL", "TG", "TK", "TO", "TT", "TN", "TR", "TM", "TC", "TV", "VI",
    "UG", "AE", "GB", "US", "UM", "UY", "UZ", "VU", "VA", "VE", "VN", "WF", "EH", "YE", "ZM", "ZW",
];

/// Claude 和 GPT 没单独列出的属地，按所属国家算。Gemini 的名单已经逐个列出，不用它。
const TERRITORIES: &[(&str, &str)] = &[
    ("PR", "US"),
    ("GU", "US"),
    ("VI", "US"),
    ("AS", "US"),
    ("MP", "US"),
    ("UM", "US"),
    ("GI", "GB"),
    ("BM", "GB"),
    ("KY", "GB"),
    ("VG", "GB"),
    ("AI", "GB"),
    ("MS", "GB"),
    ("TC", "GB"),
    ("FK", "GB"),
    ("SH", "GB"),
    ("IO", "GB"),
    ("GS", "GB"),
    ("PN", "GB"),
    ("GG", "GB"),
    ("JE", "GB"),
    ("IM", "GB"),
    ("GF", "FR"),
    ("GP", "FR"),
    ("MQ", "FR"),
    ("RE", "FR"),
    ("YT", "FR"),
    ("PM", "FR"),
    ("BL", "FR"),
    ("MF", "FR"),
    ("WF", "FR"),
    ("PF", "FR"),
    ("NC", "FR"),
    ("TF", "FR"),
    ("AW", "NL"),
    ("CW", "NL"),
    ("SX", "NL"),
    ("BQ", "NL"),
    ("GL", "DK"),
    ("FO", "DK"),
    ("SJ", "NO"),
    ("BV", "NO"),
    ("AX", "FI"),
    ("CX", "AU"),
    ("CC", "AU"),
    ("NF", "AU"),
    ("HM", "AU"),
    ("CK", "NZ"),
    ("NU", "NZ"),
    ("TK", "NZ"),
];

/// IPPure 系数到这个数就不能用于 Claude，刚好等于也不行
pub(super) const SCORE_LIMIT: u8 = 70;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// 还有要看的内容没查完
    Checking,
    Passed,
    /// 不符合的原因，直接给用户看
    Refused(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Region {
    /// 支持，值为所属国家。
    Supported(String),
    Unsupported(String),
    /// 不是有效的国家或地区代码。
    Unknown,
}

/// 在不在 Claude 支持的地区
pub fn region(code: &str) -> Region {
    let Some(code) = country_code(code) else {
        return Region::Unknown;
    };
    let home = TERRITORIES
        .iter()
        .find(|(t, _)| *t == code)
        .map_or(code.as_str(), |(_, home)| home);
    if CLAUDE.contains(&home) {
        Region::Supported(home.into())
    } else {
        Region::Unsupported(code)
    }
}

/// 这个地区能不能用。分不出时为空
fn supported(platform: Platform, code: &str) -> Option<bool> {
    // 有的 ASN 只登记到欧洲或亚太，不是具体的国家或地区
    if ["EU", "AP"].contains(&code) {
        return None;
    }
    match platform {
        Platform::Claude => match region(code) {
            Region::Supported(_) => Some(true),
            Region::Unsupported(_) => Some(false),
            Region::Unknown => None,
        },
        Platform::Gpt => {
            let home = TERRITORIES.iter().find(|(found, _)| *found == code);
            Some(GPT.contains(&code) || home.is_some_and(|(_, home)| GPT.contains(home)))
        }
        Platform::Gemini => Some(GEMINI.contains(&code)),
    }
}

/// 逐项看的结果。具体是哪一项在检查结果里都有，提示里不写
#[derive(Default)]
struct Findings {
    /// ipapi.is 的密钥没填或无效
    key: Option<&'static str>,
    /// 出口所在的地区用不了
    outside: bool,
    /// 别的条件不符合
    risky: bool,
    pending: bool,
    missing: bool,
    /// 是哪几项不符合或没查到，写日志用
    why: Vec<&'static str>,
}

impl Findings {
    fn outside(&mut self, why: &'static str) {
        self.outside = true;
        self.why.push(why);
    }

    fn risky(&mut self, why: &'static str) {
        self.risky = true;
        self.why.push(why);
    }

    fn missing(&mut self, why: &'static str) {
        self.missing = true;
        self.why.push(why);
    }
}

/// 不符合或没查到的是哪几项。都符合时是空的
pub(super) fn reasons(platform: Platform, check: &IpCheck) -> Vec<&'static str> {
    let mut why = look(platform, check).why;
    why.dedup();
    why
}

/// 查到了不符合的。没查到的和密钥的问题不算，那不是节点的错
pub fn unfit(platform: Platform, check: &IpCheck) -> bool {
    let found = look(platform, check);
    found.outside || found.risky
}

fn look(platform: Platform, check: &IpCheck) -> Findings {
    let mut found = Findings::default();
    match check.items.first() {
        Some(exit) if !exit.regions.is_empty() => {
            for code in &exit.regions {
                match supported(platform, code) {
                    Some(true) => {}
                    Some(false) => found.outside("exit_region"),
                    None => found.missing("exit_region_unknown"),
                }
            }
        }
        Some(exit) if exit.status == Status::Checking => found.pending = true,
        _ => found.missing("exit_region_unknown"),
    }
    if platform == Platform::Claude {
        // Claude 看到的出口和 DNS，检查时就按 Claude 的支持地区判过
        for (index, dns) in [(1, false), (2, true)] {
            match check.items.get(index).map(|item| item.status) {
                Some(Status::Passed) => {}
                Some(Status::Checking) => found.pending = true,
                Some(Status::Failed) if dns => found.risky("dns_region"),
                Some(Status::Failed) => found.outside("claude_sees_region"),
                Some(Status::Unexecuted) | None if dns => found.missing("dns_unchecked"),
                Some(Status::Unexecuted) | None => found.missing("claude_sees_unchecked"),
            }
        }
        // IPPure 看到的可能是节点的另一个地址，例如 IPv6。那也是这个节点在用的，照样算，和界面显示的一致
        match (&check.quality, &check.quality_problem) {
            (Some(quality), _) if quality.score >= SCORE_LIMIT => found.risky("ippure_score"),
            (Some(_), _) => {}
            (None, Some(_)) => found.missing("ippure_unchecked"),
            (None, None) => found.pending = true,
        }
    }
    if platform != Platform::Gpt {
        let asn = &check.registration.asn_country;
        match (&asn.value, &asn.problem) {
            (Some(code), _) => match supported(platform, code) {
                Some(true) => {}
                Some(false) => found.risky("asn_region"),
                None => found.missing("asn_region_unknown"),
            },
            (None, Some(_)) => found.missing("asn_region_unknown"),
            (None, None) => found.pending = true,
        }
        if let Some(marks) = &check.security {
            // 用户定的：Gemini 不看 VPN 和代理
            let strict = platform == Platform::Claude;
            let marks = [
                ("ipapi_tor", marks.tor),
                ("ipapi_crawler", marks.crawler),
                ("ipapi_abuser", marks.abuser),
                ("ipapi_vpn", strict && marks.vpn),
                ("ipapi_proxy", strict && marks.proxy),
            ];
            for (why, _) in marks.into_iter().filter(|(_, on)| *on) {
                found.risky(why);
            }
        } else if check.security_key.is_some() {
            found.key = check.security_key;
            found.why.push("ipapi_key");
        } else if check.security_problem.is_some() {
            found.missing("ipapi_unchecked");
        } else {
            found.pending = true;
        }
    }

    found
}

/// 按平台的条件看这次检查。已经有一项不符合时不等其余的
pub fn judge(platform: Platform, check: &IpCheck) -> Verdict {
    let found = look(platform, check);
    let message = if found.outside {
        format!("{} 地区不支持，请更换节点", platform.name())
    } else if found.risky {
        "节点有很大风险，请换一个".into()
    } else if found.key == Some("invalid") {
        "ipapi 密钥无效".into()
    } else if found.key.is_some() {
        "请先在设置里填 ipapi 密钥".into()
    } else if found.pending {
        return Verdict::Checking;
    } else if found.missing {
        "节点查询失败，请重新检查或更换".into()
    } else {
        return Verdict::Passed;
    };
    Verdict::Refused(message)
}

#[cfg(test)]
mod tests {
    use super::super::ipcheck::{Field, Plan, Quality, Security};
    use super::*;
    use Platform::{Claude, Gemini, Gpt};

    const RISKY: &str = "节点有很大风险";
    const UNCLEAR: &str = "节点查询失败";

    /// 每一项都查到、都符合的结果
    fn good() -> IpCheck {
        let exit = "203.0.113.7".parse().unwrap();
        let mut check = IpCheck::checking(&Plan::default(), exit);
        for item in &mut check.items {
            item.status = Status::Passed;
            item.regions = vec!["JP".into()];
        }
        check.quality = Some(Quality {
            ip: exit.into(),
            score: 69,
            residential: false,
            broadcast: false,
        });
        check.security_key = None;
        check.security = Some(Security {
            vpn: false,
            vpn_service: None,
            proxy: false,
            tor: false,
            crawler: false,
            abuser: false,
            abuse_hits: None,
            abuse_sources: None,
            company_abuse: None,
        });
        check.registration.asn_country = Field {
            value: Some("JP".into()),
            problem: None,
        };
        check
    }

    fn after(change: impl FnOnce(&mut IpCheck)) -> [Verdict; 3] {
        let mut check = good();
        change(&mut check);
        [Gpt, Claude, Gemini].map(|platform| {
            let verdict = judge(platform, &check);
            // 没查到、密钥没填，不能说节点不适合
            let node = matches!(&verdict, Verdict::Refused(why)
                if why.contains("地区不支持") || why.contains(RISKY));
            assert_eq!(unfit(platform, &check), node, "{verdict:?}");
            // 没通过的都说得出是哪一项，通过的一项也没有
            let named = !reasons(platform, &check).is_empty();
            match verdict {
                Verdict::Passed => assert!(!named),
                Verdict::Refused(_) => assert!(named, "{verdict:?}"),
                Verdict::Checking => {}
            }
            verdict
        })
    }

    /// GPT、Claude、Gemini 依次有没有被拒绝，提示要是这一句
    fn refused(change: impl FnOnce(&mut IpCheck), reason: &str) -> [bool; 3] {
        after(change).map(|verdict| match verdict {
            Verdict::Refused(message) => {
                assert!(message.contains(reason), "{message}");
                true
            }
            Verdict::Passed => false,
            Verdict::Checking => panic!("{reason} 不该还在等"),
        })
    }

    #[test]
    fn claude_regions_follow_the_published_list() {
        assert_eq!(CLAUDE.len(), 184, "官网 185 项，去掉乌克兰");
        let mut unique = CLAUDE.to_vec();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), CLAUDE.len());
        assert_eq!(region("TW"), Region::Supported("TW".into()));
        assert_eq!(region("jp"), Region::Supported("JP".into()));
        assert_eq!(
            region("PR"),
            Region::Supported("US".into()),
            "属地按所属国家算"
        );
        assert_eq!(region("GL"), Region::Supported("DK".into()));
        assert_eq!(region("HK"), Region::Unsupported("HK".into()));
        assert_eq!(region("CN"), Region::Unsupported("CN".into()));
        assert_eq!(region("UA"), Region::Unsupported("UA".into()));
        for bad in ["XX", "", "T", "TWN", "1A"] {
            assert_eq!(region(bad), Region::Unknown, "{bad}");
        }
        assert!(
            TERRITORIES
                .iter()
                .all(|(t, home)| !CLAUDE.contains(t) && CLAUDE.contains(home))
        );
    }

    #[test]
    fn lists_have_no_duplicates() {
        for (list, count) in [(CLAUDE, 184), (GPT, 207), (GEMINI, 240)] {
            let mut unique = list.to_vec();
            unique.sort_unstable();
            unique.dedup();
            assert_eq!((unique.len(), list.len()), (count, count));
        }
    }

    #[test]
    fn regions_differ_by_platform() {
        let of = |code| [Gpt, Claude, Gemini].map(|platform| supported(platform, code));
        assert_eq!(of("JP"), [Some(true); 3]);
        assert_eq!(of("PR"), [Some(true); 3]);
        assert_eq!(of("CN"), [Some(false); 3]);
        assert_eq!(of("RU"), [Some(false); 3]);
        assert_eq!(of("HK"), [Some(false), Some(false), Some(true)]);
        assert_eq!(of("MM"), [Some(true), Some(false), Some(true)]);
        assert_eq!(of("AF"), [Some(true), Some(false), Some(false)]);
        assert_eq!(of("UA"), [Some(false); 3]);
        assert_eq!(of("EU"), [None; 3]);
    }

    #[test]
    fn each_platform_looks_only_at_its_own_conditions() {
        assert_eq!(after(|_| {}), [const { Verdict::Passed }; 3]);
        let exit = |c: &mut IpCheck| c.items[0].regions = vec!["CN".into()];
        assert_eq!(refused(exit, "地区不支持"), [true; 3]);
        for (index, message) in [(1, "Claude 地区不支持"), (2, RISKY)] {
            let seen = |c: &mut IpCheck| {
                c.items[index].status = Status::Failed;
                c.items[index].regions = vec!["HK".into(), "JP".into()];
            };
            assert_eq!(refused(seen, message), [false, true, false]);
        }
        let score = |c: &mut IpCheck| c.quality.as_mut().unwrap().score = 70;
        assert_eq!(refused(score, RISKY), [false, true, false]);
        let asn = |code: &'static str| {
            move |c: &mut IpCheck| c.registration.asn_country.value = Some(code.into())
        };
        assert_eq!(refused(asn("CN"), RISKY), [false, true, true]);
        assert_eq!(refused(asn("HK"), RISKY), [false, true, false]);

        type Mark = fn(&mut Security) -> &mut bool;
        let marks: [(Mark, bool); 5] = [
            (|s| &mut s.vpn, false),
            (|s| &mut s.proxy, false),
            (|s| &mut s.tor, true),
            (|s| &mut s.crawler, true),
            (|s| &mut s.abuser, true),
        ];
        for (mark, gemini) in marks {
            let set = |c: &mut IpCheck| *mark(c.security.as_mut().unwrap()) = true;
            assert_eq!(refused(set, RISKY), [false, true, gemini]);
        }
    }

    /// 日志里写明是哪几项，不只是「有风险」
    #[test]
    fn every_unmet_condition_is_named() {
        let mut check = good();
        check.items[0].regions = vec!["CN".into(), "RU".into()];
        check.items[2].status = Status::Failed;
        check.quality.as_mut().unwrap().score = 90;
        check.security.as_mut().unwrap().vpn = true;
        let all = ["exit_region", "dns_region", "ippure_score", "ipapi_vpn"];
        assert_eq!(reasons(Claude, &check), all);
        assert_eq!(reasons(Gemini, &check), ["exit_region"]);
    }

    /// 查不到就不能打开，没有密钥也一样
    #[test]
    fn missing_results_are_refused() {
        let key = |state: &'static str| {
            move |c: &mut IpCheck| {
                c.security = None;
                c.security_key = Some(state);
            }
        };
        assert_eq!(
            refused(key("missing"), "请先在设置里填"),
            [false, true, true]
        );
        assert_eq!(
            refused(key("invalid"), "ipapi 密钥无效"),
            [false, true, true]
        );
        let flags = |c: &mut IpCheck| {
            c.security = None;
            c.security_problem = Some("限流".into());
        };
        assert_eq!(refused(flags, UNCLEAR), [false, true, true]);
        let score = |c: &mut IpCheck| {
            c.quality = None;
            c.quality_problem = Some("限流".into());
        };
        assert_eq!(refused(score, UNCLEAR), [false, true, false]);
        let asn = |c: &mut IpCheck| {
            c.registration.asn_country = Field {
                value: None,
                problem: Some("限流".into()),
            };
        };
        assert_eq!(refused(asn, UNCLEAR), [false, true, true]);
        let exit = |c: &mut IpCheck| {
            c.items[0].status = Status::Unexecuted;
            c.items[0].regions.clear();
        };
        assert_eq!(refused(exit, UNCLEAR), [true; 3]);
        let dns = |c: &mut IpCheck| c.items[2].status = Status::Unexecuted;
        assert_eq!(refused(dns, UNCLEAR), [false, true, false]);
    }

    /// 只等自己要看的，已经不符合的不用等
    #[test]
    fn waits_only_for_what_matters() {
        let dns = |c: &mut IpCheck| c.items[2].status = Status::Checking;
        assert_eq!(
            after(dns),
            [Verdict::Passed, Verdict::Checking, Verdict::Passed]
        );
        let asn = |c: &mut IpCheck| c.registration.asn_country = Field::default();
        assert_eq!(
            after(asn),
            [Verdict::Passed, Verdict::Checking, Verdict::Checking]
        );
        let known = |c: &mut IpCheck| {
            dns(c);
            c.items[0].regions = vec!["CN".into()];
        };
        assert_eq!(refused(known, "地区不支持"), [true; 3]);
    }
}
