//! 出口地区对应的网页语言和时区。

/// 地区代码、首选语言、时区。有好几个时区、按国家定不下来的时区留空
const REGIONS: &[(&str, &str, &str)] = &[
    ("AE", "ar-AE", "Asia/Dubai"),
    ("AR", "es-AR", "America/Argentina/Buenos_Aires"),
    ("AT", "de-AT", "Europe/Vienna"),
    ("AU", "en-AU", ""),
    ("BE", "nl-BE", "Europe/Brussels"),
    ("BG", "bg-BG", "Europe/Sofia"),
    ("BR", "pt-BR", ""),
    ("CA", "en-CA", ""),
    ("CH", "de-CH", "Europe/Zurich"),
    ("CL", "es-CL", ""),
    ("CN", "zh-CN", "Asia/Shanghai"),
    ("CO", "es-CO", "America/Bogota"),
    ("CZ", "cs-CZ", "Europe/Prague"),
    ("DE", "de-DE", "Europe/Berlin"),
    ("DK", "da-DK", "Europe/Copenhagen"),
    ("EE", "et-EE", "Europe/Tallinn"),
    ("EG", "ar-EG", "Africa/Cairo"),
    ("ES", "es-ES", ""),
    ("FI", "fi-FI", "Europe/Helsinki"),
    ("FR", "fr-FR", "Europe/Paris"),
    ("GB", "en-GB", "Europe/London"),
    ("GR", "el-GR", "Europe/Athens"),
    ("HK", "zh-HK", "Asia/Hong_Kong"),
    ("HR", "hr-HR", "Europe/Zagreb"),
    ("HU", "hu-HU", "Europe/Budapest"),
    ("ID", "id-ID", ""),
    ("IE", "en-IE", "Europe/Dublin"),
    ("IL", "he-IL", "Asia/Jerusalem"),
    ("IN", "en-IN", "Asia/Kolkata"),
    ("IT", "it-IT", "Europe/Rome"),
    ("JP", "ja-JP", "Asia/Tokyo"),
    ("KR", "ko-KR", "Asia/Seoul"),
    ("LT", "lt-LT", "Europe/Vilnius"),
    ("LU", "fr-LU", "Europe/Luxembourg"),
    ("LV", "lv-LV", "Europe/Riga"),
    ("MO", "zh-MO", "Asia/Macau"),
    ("MX", "es-MX", ""),
    ("MY", "ms-MY", "Asia/Kuala_Lumpur"),
    ("NG", "en-NG", "Africa/Lagos"),
    ("NL", "nl-NL", "Europe/Amsterdam"),
    ("NO", "nb-NO", "Europe/Oslo"),
    ("NZ", "en-NZ", ""),
    ("PE", "es-PE", "America/Lima"),
    ("PH", "en-PH", "Asia/Manila"),
    ("PK", "en-PK", "Asia/Karachi"),
    ("PL", "pl-PL", "Europe/Warsaw"),
    ("PT", "pt-PT", ""),
    ("RO", "ro-RO", "Europe/Bucharest"),
    ("RS", "sr-RS", "Europe/Belgrade"),
    ("RU", "ru-RU", ""),
    ("SA", "ar-SA", "Asia/Riyadh"),
    ("SE", "sv-SE", "Europe/Stockholm"),
    ("SG", "en-SG", "Asia/Singapore"),
    ("SI", "sl-SI", "Europe/Ljubljana"),
    ("SK", "sk-SK", "Europe/Bratislava"),
    ("TH", "th-TH", "Asia/Bangkok"),
    ("TR", "tr-TR", "Europe/Istanbul"),
    ("TW", "zh-TW", "Asia/Taipei"),
    ("UA", "uk-UA", "Europe/Kyiv"),
    ("US", "en-US", ""),
    ("VN", "vi-VN", "Asia/Ho_Chi_Minh"),
    ("ZA", "en-ZA", "Africa/Johannesburg"),
];

fn find(country: &str) -> Option<&'static (&'static str, &'static str, &'static str)> {
    REGIONS.iter().find(|region| region.0 == country)
}

/// 网站读到的首选语言，例如 zh-TW
pub fn language(country: &str) -> Option<&'static str> {
    find(country).map(|region| region.1)
}

/// 浏览器记国家和地区的方式：两个字母的编码拼成一个数，TW 是 0x5457。从语言里取，例如 zh-TW
pub fn country_id(language: &str) -> Option<u16> {
    match language.split_once('-')?.1.as_bytes() {
        &[first, second] => Some(u16::from_be_bytes([first, second])),
        _ => None,
    }
}

/// 只有一个时区的国家和地区才有
pub fn timezone(country: &str) -> Option<&'static str> {
    find(country)
        .map(|region| region.2)
        .filter(|zone| !zone.is_empty())
}

/// 浏览器里保存的语言列表：首选语言、它的主语言，最后是英语，和浏览器自己的默认写法一样
pub fn list(language: &str) -> String {
    let base = language.split('-').next().unwrap_or(language);
    let mut list = vec![language];
    for next in [base, "en-US", "en"] {
        if !list.contains(&next) {
            list.push(next);
        }
    }
    list.join(",")
}

/// 长得像 `Asia/Tokyo` 的时区名。检测网站给的内容不直接信
pub fn valid_timezone(name: &str) -> bool {
    name.len() <= 64
        && name.contains('/')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_' | b'-' | b'+'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regions_are_sorted_and_unique() {
        assert!(REGIONS.windows(2).all(|pair| pair[0].0 < pair[1].0));
        assert!(
            REGIONS
                .iter()
                .all(|r| r.2.is_empty() || valid_timezone(r.2))
        );
        // 浏览器的地区从语言里取，两边要是同一个
        for (country, language, _) in REGIONS {
            let id = country.bytes().fold(0, |id, b| id << 8 | u16::from(b));
            assert_eq!(country_id(language), Some(id), "{language}");
        }
        assert_eq!(country_id("zh-TW"), Some(21591));
    }

    #[test]
    fn language_and_timezone_follow_the_region() {
        assert_eq!(language("TW"), Some("zh-TW"));
        assert_eq!(timezone("TW"), Some("Asia/Taipei"));
        // 美国有好几个时区，不猜
        assert_eq!(
            (language("US"), timezone("US")),
            (Some("en-US"), None::<&str>)
        );
        assert_eq!(language("ZZ"), None);
        assert_eq!(list("ja-JP"), "ja-JP,ja,en-US,en");
        assert_eq!(list("en-US"), "en-US,en");
        assert_eq!(list("en-GB"), "en-GB,en,en-US");
        assert!(!valid_timezone("<script>/"));
    }
}
