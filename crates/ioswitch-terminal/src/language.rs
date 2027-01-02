//! 改 Windows 的语言，离开时复原，见 [`crate::keep`]。一共改五处，程序各读各的：
//!
//! - 首选语言列表：把出口的语言排到最前，原来的都留着。
//! - 显示语言：程序菜单用的。只用电脑上装了的。
//! - 区域格式的名字：Node.js 这类程序按它判断语言。
//! - 日期、时间、数字和货币的写法：Windows 每一项单独存，只换名字它们不会跟着变。用户自己设过的不动。
//! - 国家或地区：微软商店这类应用读。
//!
//! 输入法存在另外的地方，不碰。不能改用 `Set-WinUserLanguageList`，它会按列表重排输入法。
//!
//! 中途用户自己改过的，不再动它。

use std::{collections::BTreeMap, ffi::OsString, io, path::PathBuf};

use serde::{Deserialize, Serialize};
use windows_sys::{
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS},
        Globalization::{
            EnumUILanguagesW, GEO_ID, GetGeoInfoEx, GetLocaleInfoEx, GetUserPreferredUILanguages,
            IsValidLocaleName, LOCALE_ICALENDARTYPE, LOCALE_ICURRDIGITS, LOCALE_ICURRENCY,
            LOCALE_IDATE, LOCALE_IDIALINGCODE, LOCALE_IDIGITS, LOCALE_IDIGITSUBSTITUTION,
            LOCALE_IFIRSTDAYOFWEEK, LOCALE_IFIRSTWEEKOFYEAR, LOCALE_ILZERO, LOCALE_IMEASURE,
            LOCALE_INEGCURR, LOCALE_INEGNUMBER, LOCALE_ITIME, LOCALE_ITIMEMARKPOSN, LOCALE_ITLZERO,
            LOCALE_NOUSEROVERRIDE, LOCALE_SABBREVLANGNAME, LOCALE_SAM, LOCALE_SCURRENCY,
            LOCALE_SDATE, LOCALE_SDECIMAL, LOCALE_SGROUPING, LOCALE_SLIST, LOCALE_SLONGDATE,
            LOCALE_SMONDECIMALSEP, LOCALE_SMONGROUPING, LOCALE_SMONTHOUSANDSEP,
            LOCALE_SNATIVEDIGITS, LOCALE_SNEGATIVESIGN, LOCALE_SPM, LOCALE_SPOSITIVESIGN,
            LOCALE_SSHORTDATE, LOCALE_SSHORTTIME, LOCALE_STHOUSAND, LOCALE_STIME,
            LOCALE_STIMEFORMAT, LOCALE_SYEARMONTH, LocaleNameToLCID, MUI_LANGUAGE_NAME,
        },
        System::Registry::{
            HKEY_CURRENT_USER, REG_MULTI_SZ, REG_SZ, RRF_RT_REG_MULTI_SZ, RRF_RT_REG_SZ,
            RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
        },
    },
    core::BOOL,
};

use crate::keep::{self, Kind, Store, announce, wide};

/// 桌面端程序的内部入口：`__language watch|restore <文件>`
pub const COMMAND: &str = "__language";

const PREFERRED: (&str, &str) = (r"Control Panel\International\User Profile", "Languages");
const DISPLAY: (&str, &str) = (r"Control Panel\Desktop", "PreferredUILanguages");
const INTERNATIONAL: &str = r"Control Panel\International";
const FORMAT: (&str, &str) = (INTERNATIONAL, "LocaleName");
const NATION: (&str, &str) = (r"Control Panel\International\Geo", "Nation");
const COUNTRY: (&str, &str) = (r"Control Panel\International\Geo", "Name");
/// 区域格式的编号，老程序读它
const LCID: &str = "Locale";

/// 各种写法在注册表里的名字，和向 Windows 问默认值用的编号。
/// 纸张大小（`iPaperSize`）不在里面：它跟着打印机走，不跟着出口
const FORMATS: &[(&str, u32)] = &[
    ("NumShape", LOCALE_IDIGITSUBSTITUTION),
    ("iCalendarType", LOCALE_ICALENDARTYPE),
    ("iCountry", LOCALE_IDIALINGCODE),
    ("iCurrDigits", LOCALE_ICURRDIGITS),
    ("iCurrency", LOCALE_ICURRENCY),
    ("iDate", LOCALE_IDATE),
    ("iDigits", LOCALE_IDIGITS),
    ("iFirstDayOfWeek", LOCALE_IFIRSTDAYOFWEEK),
    ("iFirstWeekOfYear", LOCALE_IFIRSTWEEKOFYEAR),
    ("iLZero", LOCALE_ILZERO),
    ("iMeasure", LOCALE_IMEASURE),
    ("iNegCurr", LOCALE_INEGCURR),
    ("iNegNumber", LOCALE_INEGNUMBER),
    ("iTLZero", LOCALE_ITLZERO),
    ("iTime", LOCALE_ITIME),
    ("iTimePrefix", LOCALE_ITIMEMARKPOSN),
    ("s1159", LOCALE_SAM),
    ("s2359", LOCALE_SPM),
    ("sCurrency", LOCALE_SCURRENCY),
    ("sDate", LOCALE_SDATE),
    ("sDecimal", LOCALE_SDECIMAL),
    ("sGrouping", LOCALE_SGROUPING),
    ("sLanguage", LOCALE_SABBREVLANGNAME),
    ("sList", LOCALE_SLIST),
    ("sLongDate", LOCALE_SLONGDATE),
    ("sMonDecimalSep", LOCALE_SMONDECIMALSEP),
    ("sMonGrouping", LOCALE_SMONGROUPING),
    ("sMonThousandSep", LOCALE_SMONTHOUSANDSEP),
    ("sNativeDigits", LOCALE_SNATIVEDIGITS),
    ("sNegativeSign", LOCALE_SNEGATIVESIGN),
    ("sPositiveSign", LOCALE_SPOSITIVESIGN),
    ("sShortDate", LOCALE_SSHORTDATE),
    ("sShortTime", LOCALE_SSHORTTIME),
    ("sThousand", LOCALE_STHOUSAND),
    ("sTime", LOCALE_STIME),
    ("sTimeFormat", LOCALE_STIMEFORMAT),
    ("sYearMonth", LOCALE_SYEARMONTH),
];

/// Windows 的国家或地区。两个值说的是同一个地方，一起改一起复原
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Region {
    /// 编号，例如美国是 `244`
    pub nation: Option<String>,
    /// 代码，例如 `US`
    pub name: Option<String>,
}

/// Windows 的语言设置。没有设过的为空，复原时删掉。
/// 早先存下的文件里没有写法和地区，读出来是空的，复原时不动它们
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Setting {
    /// 首选语言，例如 `zh-Hans-CN`、`en-US`
    pub preferred: Option<Vec<String>>,
    /// 显示语言
    pub display: Option<Vec<String>>,
    /// 区域格式的名字
    pub format: Option<String>,
    /// 日期、时间、数字和货币的写法，按注册表里的名字。没有的不添加
    pub formats: BTreeMap<String, String>,
    pub region: Region,
}

/// 读写语言。测试换成假的，不动电脑的设置
pub trait Locale: Send + Sync {
    fn get(&self) -> io::Result<Setting>;
    fn set(&self, setting: &Setting) -> io::Result<()>;
    /// 装了哪些显示语言
    fn installed(&self) -> Vec<String>;
    /// 正在用的显示语言，没有设过列表时拿它当原来的
    fn current(&self) -> Vec<String>;
}

pub struct System;

impl Locale for System {
    fn get(&self) -> io::Result<Setting> {
        let text = |place| Ok::<_, io::Error>(read(place, false)?.map(|text| until_zero(&text)));
        let mut formats = BTreeMap::new();
        for name in names() {
            if let Some(value) = text((INTERNATIONAL, name))? {
                formats.insert(name.to_owned(), value);
            }
        }
        Ok(Setting {
            preferred: read(PREFERRED, true)?.map(|text| split(&text)),
            display: read(DISPLAY, true)?.map(|text| split(&text)),
            format: text(FORMAT)?.filter(|name| !name.is_empty()),
            formats,
            region: Region {
                nation: text(NATION)?,
                name: text(COUNTRY)?,
            },
        })
    }

    fn set(&self, setting: &Setting) -> io::Result<()> {
        let now = self.get()?;
        if now.preferred != setting.preferred {
            write(
                PREFERRED,
                REG_MULTI_SZ,
                setting.preferred.as_deref().map(join),
            )?;
        }
        if now.display != setting.display {
            write(DISPLAY, REG_MULTI_SZ, setting.display.as_deref().map(join))?;
        }
        if now.format != setting.format {
            write(FORMAT, REG_SZ, setting.format.as_ref().map(wide))?;
        }
        for (name, value) in &setting.formats {
            if now.formats.get(name) != Some(value) {
                write((INTERNATIONAL, name), REG_SZ, Some(wide(value)))?;
            }
        }
        if now.region != setting.region {
            write(NATION, REG_SZ, setting.region.nation.as_ref().map(wide))?;
            write(COUNTRY, REG_SZ, setting.region.name.as_ref().map(wide))?;
        }
        announce();
        Ok(())
    }

    fn installed(&self) -> Vec<String> {
        unsafe extern "system" fn add(name: *const u16, found: isize) -> BOOL {
            // SAFETY: Windows 给的名字以 0 结尾；`found` 是下面传进来的，枚举期间一直有效
            unsafe {
                let len = (0..).take_while(|at| *name.add(*at) != 0).count();
                let name = String::from_utf16_lossy(std::slice::from_raw_parts(name, len));
                (*(found as *mut Vec<String>)).push(name);
            }
            1
        }
        let mut found: Vec<String> = vec![];
        // SAFETY: `found` 在枚举期间有效，枚举结束才返回
        unsafe { EnumUILanguagesW(Some(add), MUI_LANGUAGE_NAME, &raw mut found as isize) };
        found
    }

    fn current(&self) -> Vec<String> {
        let (mut count, mut len) = (0, 0);
        let empty = std::ptr::null_mut();
        // SAFETY: 第一次只问长度，第二次的缓冲区就是这么长
        unsafe {
            if GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, empty, &mut len) == 0 {
                return vec![];
            }
            let mut text = vec![0u16; len as usize];
            let names = text.as_mut_ptr();
            match GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, names, &mut len) {
                0 => vec![],
                _ => split(&text),
            }
        }
    }
}

fn names() -> impl Iterator<Item = &'static str> {
    FORMATS.iter().map(|(name, _)| *name).chain([LCID])
}

/// 第一个 0 之前的。空的也是一种写法，例如正号
fn until_zero(text: &[u16]) -> String {
    String::from_utf16_lossy(text.split(|c| *c == 0).next().unwrap_or_default())
}

/// Windows 给 `locale` 定的默认写法，不含用户自己设过的
fn default_format(locale: &str, name: &str) -> Option<String> {
    let locale = wide(locale);
    if name == LCID {
        // SAFETY: 字符串以 0 结尾
        let id = unsafe { LocaleNameToLCID(locale.as_ptr(), 0) };
        return (id != 0).then(|| format!("{id:08X}"));
    }
    let (_, kind) = FORMATS.iter().find(|(own, _)| *own == name)?;
    let mut text = [0u16; 256];
    // SAFETY: 名字以 0 结尾，长度就是缓冲区的长度
    let len = unsafe {
        GetLocaleInfoEx(
            locale.as_ptr(),
            kind | LOCALE_NOUSEROVERRIDE,
            text.as_mut_ptr(),
            text.len() as i32,
        )
    };
    (len > 0).then(|| until_zero(&text))
}

/// 语言里写的国家或地区，例如 `en-US` 是美国。Windows 不认识的为空
fn region(language: &str) -> Option<Region> {
    let (_, name) = language.rsplit_once('-')?;
    let code = wide(name);
    let mut text = [0u16; 16];
    // SAFETY: 名字以 0 结尾，长度就是缓冲区的长度
    let len = unsafe { GetGeoInfoEx(code.as_ptr(), GEO_ID, text.as_mut_ptr(), text.len() as i32) };
    (len > 0).then(|| Region {
        nation: Some(until_zero(&text)),
        name: Some(name.into()),
    })
}

/// 把 `from` 默认的写法换成 `to` 的。和 `from` 默认的不一样，就是用户自己设的，不动
fn formats(own: &BTreeMap<String, String>, from: &str, to: &str) -> BTreeMap<String, String> {
    let change = |(name, value): (&String, &String)| {
        let plain = default_format(from, name).is_some_and(|plain| plain == *value);
        let wanted = plain.then(|| default_format(to, name)).flatten();
        (name.clone(), wanted.unwrap_or_else(|| value.clone()))
    };
    own.iter().map(change).collect()
}

/// 每一项以 0 结尾
fn split(text: &[u16]) -> Vec<String> {
    text.split(|c| *c == 0)
        .filter(|part| !part.is_empty())
        .map(String::from_utf16_lossy)
        .collect()
}

/// 每一项以 0 结尾，最后再加一个 0
fn join(list: &[String]) -> Vec<u16> {
    list.iter().flat_map(wide).chain(Some(0)).collect()
}

fn read((path, name): (&str, &str), many: bool) -> io::Result<Option<Vec<u16>>> {
    let (path, name) = (wide(path), wide(name));
    let kind = if many {
        RRF_RT_REG_MULTI_SZ
    } else {
        RRF_RT_REG_SZ
    };
    let mut text = vec![0u16; 4096];
    let mut size = size_of_val(text.as_slice()) as u32;
    // SAFETY: 字符串以 0 结尾，缓冲区的长度按字节算
    let code = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            path.as_ptr(),
            name.as_ptr(),
            kind,
            std::ptr::null_mut(),
            text.as_mut_ptr().cast(),
            &mut size,
        )
    };
    match code {
        ERROR_SUCCESS => {
            text.truncate(size as usize / 2);
            Ok(Some(text))
        }
        ERROR_FILE_NOT_FOUND => Ok(None),
        code => Err(io::Error::from_raw_os_error(code as i32)),
    }
}

/// 给 `None` 就删掉
fn write((path, name): (&str, &str), kind: u32, value: Option<Vec<u16>>) -> io::Result<()> {
    let (path, name) = (wide(path), wide(name));
    // SAFETY: 字符串以 0 结尾，长度按字节算
    let code = unsafe {
        match value {
            Some(value) => RegSetKeyValueW(
                HKEY_CURRENT_USER,
                path.as_ptr(),
                name.as_ptr(),
                kind,
                value.as_ptr().cast(),
                size_of_val(value.as_slice()) as u32,
            ),
            None => RegDeleteKeyValueW(HKEY_CURRENT_USER, path.as_ptr(), name.as_ptr()),
        }
    };
    match code {
        ERROR_SUCCESS | ERROR_FILE_NOT_FOUND => Ok(()),
        code => Err(io::Error::from_raw_os_error(code as i32)),
    }
}

/// `zh-CN` 和 `zh-Hans-CN` 是同一个：主语言和地区都一样。
/// 日语这类只有一个地区的，Windows 写成 `ja`，没写地区就只看主语言
fn same(a: &str, b: &str) -> bool {
    let parts = |tag: &str| {
        let tag = tag.to_ascii_lowercase();
        let (base, rest) = tag.split_once('-').unwrap_or((&tag, ""));
        let region = rest.rsplit('-').next().unwrap_or_default();
        (base.to_owned(), region.to_owned())
    };
    let ((a, here), (b, there)) = (parts(a), parts(b));
    a == b && (here == there || here.is_empty() || there.is_empty())
}

/// 首选语言列表里的写法，中文和塞尔维亚语要写明是哪种文字
fn listed(language: &str) -> String {
    match language {
        "zh-CN" => "zh-Hans-CN",
        "zh-HK" => "zh-Hant-HK",
        "zh-MO" => "zh-Hant-MO",
        "zh-TW" => "zh-Hant-TW",
        other => named(other),
    }
    .into()
}

/// 区域格式的写法
fn named(language: &str) -> &str {
    match language {
        "sr-RS" => "sr-Cyrl-RS",
        other => other,
    }
}

/// 把 `language` 排到最前，别的顺序不变
fn front(list: &[String], language: &str) -> Vec<String> {
    let own = list.iter().find(|item| same(item, language));
    let first = own.cloned().unwrap_or_else(|| language.into());
    let rest = list.iter().filter(|item| !same(item, language)).cloned();
    std::iter::once(first).chain(rest).collect()
}

/// 装了的显示语言里用哪个。没有英国英语时用美国的也行；简体和繁体不互相代替
fn pick<'a>(installed: &'a [String], language: &str) -> Option<&'a String> {
    let base = |tag: &str| tag.split('-').next().unwrap_or_default().to_lowercase();
    let exact = installed.iter().find(|item| same(item, language));
    exact.or_else(|| {
        let near = |item: &&String| base(language) != "zh" && base(item) == base(language);
        installed.iter().find(near)
    })
}

#[derive(Serialize, Deserialize)]
struct Record {
    original: Setting,
    /// IOSwitch 改成的。正在换的时候新旧两个都在，中途断了也认得出是自己改的
    applied: Vec<Setting>,
}

impl Record {
    /// 去掉 IOSwitch 改的部分。每一处分开看，用户自己改过的留着
    fn undo(&self, now: &Setting) -> Setting {
        let (format, formats) = match self.applied.iter().any(|own| own.format == now.format) {
            true => (&self.original.format, self.undo_formats(now)),
            // 用户换了区域格式，Windows 已经把各种写法一起换了，碰巧和出口一样的也是他的
            false => (&now.format, now.formats.clone()),
        };
        let region = match self.applied.iter().any(|own| own.region == now.region) {
            true => &self.original.region,
            false => &now.region,
        };
        Setting {
            preferred: self.undo_list(now, |setting| &setting.preferred),
            display: self.undo_list(now, |setting| &setting.display),
            format: format.clone(),
            formats,
            region: region.clone(),
        }
    }

    fn undo_formats(&self, now: &Setting) -> BTreeMap<String, String> {
        let undo = |(name, value): (&String, &String)| {
            let ours = (self.applied.iter()).any(|own| own.formats.get(name) == Some(value));
            let original = self.original.formats.get(name).filter(|_| ours);
            (name.clone(), original.unwrap_or(value).clone())
        };
        now.formats.iter().map(undo).collect()
    }

    fn undo_list(
        &self,
        now: &Setting,
        list: fn(&Setting) -> &Option<Vec<String>>,
    ) -> Option<Vec<String>> {
        let (original, now) = (list(&self.original), list(now));
        if self.applied.iter().any(|own| list(own) == now) {
            return original.clone();
        }
        let first = |list: &Option<Vec<String>>| list.as_ref()?.first().cloned();
        let head = first(now);
        let ours = head.is_some()
            && head != first(original)
            && self.applied.iter().any(|own| first(list(own)) == head);
        let (Some(head), Some(mut rest)) = (head.filter(|_| ours), now.clone()) else {
            return now.clone();
        };
        // 用户又加了别的语言，只把排到最前的那个放回原来的位置
        rest.remove(0);
        let place = original.iter().flatten().position(|item| *item == head);
        if let Some(place) = place {
            rest.insert(place.min(rest.len()), head);
        }
        (!rest.is_empty()).then_some(rest).or(original.clone())
    }
}

/// 一台电脑的语言，和存着原来设置的文件
pub struct Keeper {
    store: Store,
    locale: Box<dyn Locale>,
}

impl Keeper {
    /// `program` 是桌面端程序，用来在自己没了以后复原。测试不设
    pub fn new(file: PathBuf, locale: Box<dyn Locale>, program: Option<PathBuf>) -> Self {
        let kind = Kind {
            command: COMMAND,
            run_once: "IOSwitch 语言",
        };
        Self {
            store: Store::new(kind, file, program),
            locale,
        }
    }

    fn follow(&self, home: &Setting, language: &str) -> Setting {
        // 没有设过列表时，Windows 按正在用的显示语言来
        let current = self.locale.current();
        let change = |list: &Option<Vec<String>>, language: &str| {
            let base = list.as_ref().unwrap_or(&current);
            match base.first().is_some_and(|first| same(first, language)) {
                true => list.clone(),
                false => Some(front(base, language)),
            }
        };
        let installed = self.locale.installed();
        let format = named(language);
        // SAFETY: 字符串以 0 结尾
        let known = unsafe { IsValidLocaleName(wide(format).as_ptr()) } != 0;
        let keep = !known || (home.format.as_ref()).is_some_and(|own| same(own, format));
        Setting {
            preferred: change(&home.preferred, &listed(language)),
            display: match pick(&installed, language) {
                Some(own) => change(&home.display, own),
                None => home.display.clone(),
            },
            format: match keep {
                true => home.format.clone(),
                false => Some(format.into()),
            },
            formats: match &home.format {
                Some(own) if !keep => formats(&home.formats, own, format),
                _ => home.formats.clone(),
            },
            region: match region(language) {
                Some(found) if found.name != home.region.name => found,
                _ => home.region.clone(),
            },
        }
    }

    /// 换成 `language`，例如 `en-US`
    pub fn apply(&self, language: &str) -> io::Result<()> {
        let _lock = self.store.lock()?;
        let now = self.locale.get()?;
        let record: Option<Record> = self.store.load();
        let home = (record.as_ref()).map_or_else(|| now.clone(), |record| record.undo(&now));
        let wanted = self.follow(&home, language);
        if wanted == home {
            if now != home {
                self.locale.set(&home)?;
            }
            return self.store.forget();
        }
        let mut applied = record.map_or_else(Vec::new, |record| record.applied);
        applied.push(wanted.clone());
        let mut record = Record {
            original: home,
            applied,
        };
        self.store.save(&record)?;
        self.store.guard();
        if now != wanted
            && let Err(error) = self.locale.set(&wanted)
        {
            // 可能只改成了一部分。退不回去的留着文件，下次再试
            if self.locale.set(&record.original).is_ok() {
                let _ = self.store.forget();
            }
            return Err(error);
        }
        record.applied = vec![wanted];
        self.store.save(&record)
    }

    /// 有没有还没复原的
    pub fn pending(&self) -> bool {
        self.store.load::<Record>().is_some()
    }

    /// 排在最前的首选语言，写日志用
    pub fn first(&self) -> Option<String> {
        self.locale.get().ok()?.preferred?.into_iter().next()
    }

    /// 换回原来的。没改过时什么也不做；失败时留着文件，下次再试
    pub fn restore(&self) -> io::Result<()> {
        let _lock = self.store.lock()?;
        if let Some(record) = self.store.load::<Record>() {
            let now = self.locale.get()?;
            let home = record.undo(&now);
            if now != home {
                self.locale.set(&home)?;
            }
        }
        self.store.forget()
    }
}

/// 桌面端程序启动时先看是不是内部入口。是的话做完返回真，不打开窗口
pub fn invoked(args: &[OsString]) -> bool {
    keep::invoked(args, COMMAND, |file| {
        let program = std::env::current_exe().ok();
        Keeper::new(file.into(), Box::new(System), program).restore()
    })
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        process::Command,
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, Ordering},
        },
        thread,
    };

    use super::*;

    fn tags(list: &[&str]) -> Vec<String> {
        list.iter().map(|tag| (*tag).into()).collect()
    }

    fn setting(preferred: &[&str], display: &[&str], format: &str) -> Setting {
        Setting {
            preferred: Some(tags(preferred)),
            display: Some(tags(display)),
            format: Some(format.into()),
            ..Setting::default()
        }
        .localized(format)
    }

    impl Setting {
        /// 各种写法和国家或地区都用 `locale` 默认的
        fn localized(mut self, locale: &str) -> Self {
            self.formats = names()
                .map(|name| (name.into(), default_format(locale, name).unwrap()))
                .collect();
            self.region = region(locale).unwrap();
            self
        }
    }

    /// 中文 Windows，装了美国英语的显示语言
    fn home() -> Setting {
        setting(&["zh-Hans-CN", "en-US"], &["zh-CN"], "zh-CN")
    }

    #[derive(Clone)]
    struct Fake(Arc<Mutex<Setting>>, Arc<AtomicBool>);

    impl Fake {
        fn new(home: Setting) -> Self {
            Self(Arc::new(Mutex::new(home)), Arc::default())
        }

        fn now(&self) -> Setting {
            self.0.lock().unwrap().clone()
        }

        fn keeper(&self, dir: &Dir) -> Keeper {
            Keeper::new(dir.file(), Box::new(self.clone()), None)
        }
    }

    impl Locale for Fake {
        fn get(&self) -> io::Result<Setting> {
            Ok(self.now())
        }

        /// 失败时已经改了一部分
        fn set(&self, setting: &Setting) -> io::Result<()> {
            let mut now = self.0.lock().unwrap();
            now.preferred.clone_from(&setting.preferred);
            if self.1.load(Ordering::Relaxed) {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            *now = setting.clone();
            Ok(())
        }

        fn installed(&self) -> Vec<String> {
            tags(&["zh-CN", "en-US"])
        }

        fn current(&self) -> Vec<String> {
            tags(&["zh-CN"])
        }
    }

    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Self {
            let name = format!("ioswitch-language-{name}-{}", std::process::id());
            let dir = std::env::temp_dir().join(name);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn file(&self) -> PathBuf {
            self.0.join("language.json")
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn the_exit_language_goes_first_and_the_rest_stay() {
        let dir = Dir::new("first");
        let fake = Fake::new(home());
        let keeper = fake.keeper(&dir);
        keeper.apply("en-US").unwrap();
        let english = setting(&["en-US", "zh-Hans-CN"], &["en-US", "zh-CN"], "en-US");
        assert_eq!(fake.now(), english);
        // 日语的显示语言没装，换回原来的；繁体不拿简体代替
        keeper.apply("ja-JP").unwrap();
        let list = ["ja-JP", "zh-Hans-CN", "en-US"];
        assert_eq!(fake.now(), setting(&list, &["zh-CN"], "ja-JP"));
        keeper.apply("zh-TW").unwrap();
        let list = ["zh-Hant-TW", "zh-Hans-CN", "en-US"];
        assert_eq!(fake.now(), setting(&list, &["zh-CN"], "zh-TW"));
        // 英国英语没装，用美国的
        keeper.apply("en-GB").unwrap();
        let list = ["en-GB", "zh-Hans-CN", "en-US"];
        assert_eq!(fake.now(), setting(&list, &["en-US", "zh-CN"], "en-GB"));
        keeper.restore().unwrap();
        assert_eq!(fake.now(), home());
        assert!(!dir.file().exists());
        keeper.restore().unwrap();
        assert_eq!(fake.now(), home());
    }

    #[test]
    fn the_same_language_is_left_alone() {
        let dir = Dir::new("same");
        let fake = Fake::new(home());
        let keeper = fake.keeper(&dir);
        keeper.apply("zh-CN").unwrap();
        assert_eq!(fake.now(), home());
        assert!(!dir.file().exists());
        // 从别处换到和原来一样的，就是复原
        keeper.apply("en-US").unwrap();
        keeper.apply("zh-CN").unwrap();
        assert_eq!(fake.now(), home());
        assert!(!keeper.pending());
    }

    /// Windows 把日语写成 `ja`，不能再加一个 `ja-JP`
    #[test]
    fn a_language_without_a_region_is_not_added_twice() {
        let dir = Dir::new("bare");
        let home = setting(&["zh-Hans-CN", "ja"], &["zh-CN"], "zh-CN");
        let fake = Fake::new(home.clone());
        let keeper = fake.keeper(&dir);
        keeper.apply("ja-JP").unwrap();
        let list = Some(tags(&["ja", "zh-Hans-CN"]));
        assert_eq!(fake.now().preferred, list);
        keeper.restore().unwrap();
        assert_eq!(fake.now(), home);
    }

    /// 没设过的，复原后还是没设过
    #[test]
    fn unset_values_are_removed_again() {
        let dir = Dir::new("unset");
        let fake = Fake::new(Setting::default());
        let keeper = fake.keeper(&dir);
        keeper.apply("en-US").unwrap();
        // 没有存过的写法，程序本来就用区域格式默认的，不用添加
        let english = Setting {
            formats: BTreeMap::new(),
            ..setting(&["en-US", "zh-CN"], &["en-US", "zh-CN"], "en-US")
        };
        assert_eq!(fake.now(), english);
        keeper.restore().unwrap();
        assert_eq!(fake.now(), Setting::default());
    }

    #[test]
    fn what_the_user_changed_is_kept() {
        let dir = Dir::new("user");
        let fake = Fake::new(home());
        let keeper = fake.keeper(&dir);
        keeper.apply("en-US").unwrap();
        // 加了一种语言，格式也换了
        {
            let mut now = fake.0.lock().unwrap();
            now.preferred = Some(tags(&["en-US", "zh-Hans-CN", "fr-FR"]));
            now.format = Some("fr-FR".into());
            *now = now.clone().localized("fr-FR");
        }
        keeper.restore().unwrap();
        let kept = setting(&["zh-Hans-CN", "en-US", "fr-FR"], &["zh-CN"], "fr-FR");
        assert_eq!(fake.now(), kept);
        // 自己选了首选语言，再换节点后复原到它
        keeper.apply("ja-JP").unwrap();
        fake.0.lock().unwrap().preferred = Some(tags(&["ko-KR", "zh-Hans-CN"]));
        keeper.apply("en-US").unwrap();
        keeper.restore().unwrap();
        let chosen = Some(tags(&["ko-KR", "zh-Hans-CN"]));
        assert_eq!(fake.now().preferred, chosen);
    }

    /// 日期、时间和货币换成出口的。用户自己设过的，不管是之前还是中途设的，都留着
    #[test]
    fn formats_and_region_follow_but_custom_ones_stay() {
        let dir = Dir::new("formats");
        let mut home = home();
        home.formats.insert("sLongDate".into(), "yyyy-MM-dd".into());
        let fake = Fake::new(home.clone());
        let keeper = fake.keeper(&dir);
        keeper.apply("ja-JP").unwrap();
        keeper.apply("en-US").unwrap();
        let now = fake.now();
        for (name, wanted) in [
            ("sShortDate", "M/d/yyyy"),
            ("sShortTime", "h:mm tt"),
            ("sCurrency", "$"),
            (LCID, "00000409"),
            ("sLongDate", "yyyy-MM-dd"),
        ] {
            assert_eq!(now.formats[name], wanted, "{name}");
        }
        assert_eq!(now.region.nation.as_deref(), Some("244"));
        assert_eq!(now.region.name.as_deref(), Some("US"));
        let change = |setting: &mut Setting| {
            let formats = &mut setting.formats;
            formats.insert("sShortTime".into(), "HH:mm".into());
            setting.region = region("fr-FR").unwrap();
        };
        change(&mut fake.0.lock().unwrap());
        keeper.restore().unwrap();
        change(&mut home);
        assert_eq!(fake.now(), home);
    }

    /// 早先的版本没来得及复原，它存的文件里没有写法和地区，不能把现在的清掉
    #[test]
    fn a_record_without_formats_leaves_them_alone() {
        let dir = Dir::new("older");
        let fake = Fake::new(Setting {
            format: Some("en-US".into()),
            ..home()
        });
        let record = r#"{"original":{"preferred":["zh-Hans-CN","en-US"],"display":["zh-CN"],"format":"zh-CN"},
            "applied":[{"preferred":["en-US","zh-Hans-CN"],"display":["en-US","zh-CN"],"format":"en-US"}]}"#;
        fs::write(dir.file(), record).unwrap();
        fake.keeper(&dir).restore().unwrap();
        assert_eq!(fake.now(), home());
    }

    #[test]
    fn a_failed_change_is_undone_or_kept_for_later() {
        let dir = Dir::new("failed");
        let fake = Fake::new(home());
        let keeper = fake.keeper(&dir);
        fake.1.store(true, Ordering::Relaxed);
        assert!(keeper.apply("en-US").is_err());
        assert!(keeper.pending(), "退不回去时丢了原来的设置");
        fake.1.store(false, Ordering::Relaxed);
        keeper.restore().unwrap();
        assert_eq!(fake.now(), home());
        keeper.apply("en-US").unwrap();
        fake.1.store(true, Ordering::Relaxed);
        assert!(keeper.restore().is_err());
        assert!(keeper.pending());
        fake.1.store(false, Ordering::Relaxed);
        keeper.restore().unwrap();
        assert_eq!(fake.now(), home());
    }

    /// 桌面端没来得及复原就没了，由守着的进程复原
    #[test]
    fn another_process_restores_after_a_crash() {
        let dir = Dir::new("crash");
        let fake = Fake::new(home());
        fake.keeper(&dir).apply("en-US").unwrap();
        let (reader, writer) = io::pipe().unwrap();
        let other = fake.keeper(&dir);
        let watcher = thread::spawn(move || keep::watch(reader, || other.restore()));
        assert_ne!(fake.now(), home());
        drop(writer);
        watcher.join().unwrap().unwrap();
        assert_eq!(fake.now(), home());
    }

    #[test]
    fn reading_the_real_language_needs_nothing() {
        System.get().unwrap();
        assert!(!System.current().is_empty());
        assert!(!System.installed().is_empty());
    }

    /// 新开的程序真的读到出口的语言、格式和地区，输入法不变
    #[test]
    #[ignore = "会改整台电脑的语言，只在 CI 上跑"]
    fn system_language_is_changed_and_restored() {
        let ask = |script: &str| {
            let shell = Command::new("powershell.exe")
                .args(["-NoProfile", "-Command", script])
                .output()
                .unwrap();
            let shown = String::from_utf8_lossy(&shell.stdout).trim().to_owned();
            assert!(shell.status.success() && !shown.is_empty(), "{shell:?}");
            shown
        };
        let keyboards = || ask(r"Get-ItemProperty 'HKCU:\Keyboard Layout\Preload' | Out-String");
        let dir = Dir::new("system");
        let (before, typed) = (System.get().unwrap(), keyboards());
        let keeper = Keeper::new(dir.file(), Box::new(System), None);
        for language in ["ja-JP", "zh-TW", "en-US"] {
            keeper.apply(language).unwrap();
            let preferred = ask("@([Windows.System.UserProfile.GlobalizationPreferences, \
                 Windows, ContentType = WindowsRuntime]::Languages | % { $_ }) -join ','");
            let format = ask("[Globalization.CultureInfo]::CurrentCulture.Name");
            // 货币写成编号，控制台不一定显示得出来
            let shown = ask("$c = [Globalization.CultureInfo]::CurrentCulture; \
                 @($c.DateTimeFormat.ShortDatePattern, $c.DateTimeFormat.ShortTimePattern, \
                 (([int[]][char[]]$c.NumberFormat.CurrencySymbol) -join ' '), \
                 (Get-WinHomeLocation).GeoId) -join '|'");
            let usual = |name| default_format(language, name).unwrap();
            let currency: Vec<_> = (usual("sCurrency").encode_utf16())
                .map(|c| c.to_string())
                .collect();
            let wanted = [
                usual("sShortDate"),
                usual("sShortTime"),
                currency.join(" "),
                region(language).unwrap().nation.unwrap(),
            ];
            assert_eq!(shown, wanted.join("|"), "{language}");
            let first = preferred.split(',').next().unwrap();
            assert!(
                same(first, language) && format == language && keyboards() == typed,
                "{language}：首选语言 {preferred}，区域格式 {format}，输入法 {}",
                keyboards()
            );
        }
        keeper.restore().unwrap();
        assert_eq!(System.get().unwrap(), before);
        assert_eq!(keyboards(), typed);
        assert!(!dir.file().exists());
    }
}
