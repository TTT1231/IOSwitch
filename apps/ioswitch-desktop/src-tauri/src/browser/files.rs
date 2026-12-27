//! 受管浏览器数据目录里 IOSwitch 会改的几处：语言、账号名称，以及核对前后要还原的内容。
//! 只在这个目录没有浏览器运行时读写。

use std::{
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{
    Browser,
    icons::{self, Icon},
    locale,
};

/// 核对时先挪开的标签页记录
const ASIDE: &str = "Sessions.ioswitch";
const LANGUAGE: &str = "/intl/selected_languages";
const PLACEMENT: &str = "/browser/window_placement";
/// 浏览器第一次启动时按 Windows 的地区写下，之后一直用它
const COUNTRY: &str = "countryid_at_install";

/// 新账号收藏夹栏里的网址：几个查出口的网站，和 GitHub
const BOOKMARKS: [(&str, &str); 5] = [
    ("IP检测 | IPPure", "https://ippure.com/"),
    ("IP纯净度检测 | CleanIP", "https://cleanip.io/"),
    ("共享人数检测 | ping0.cc", "https://ping0.cc/"),
    ("ip.net.coffee", "https://ip.net.coffee/"),
    ("GitHub", "https://github.com/"),
];

macro_rules! icon {
    ($page:literal, $url:literal, $name:literal) => {
        Icon {
            page: $page,
            url: $url,
            images: [
                include_bytes!(concat!("icons/", $name, "-16.png")),
                include_bytes!(concat!("icons/", $name, "-32.png")),
            ],
        }
    };
}

/// 上面几个网站的图标
const ICONS: [Icon; 5] = [
    icon!(
        "https://ippure.com/",
        "https://ippure.com/favicon.ico",
        "ippure"
    ),
    icon!(
        "https://cleanip.io/",
        "https://cleanip.io/favicon.ico",
        "cleanip"
    ),
    icon!("https://ping0.cc/", "https://ping0.cc/favicon.ico", "ping0"),
    icon!(
        "https://ip.net.coffee/",
        "https://ip.net.coffee/favicon.ico",
        "ipnetcoffee"
    ),
    icon!(
        "https://github.com/",
        "https://github.com/favicon.ico",
        "github"
    ),
];

/// 语言的归属。现在的值和 `last` 不同，就是用户自己改过，不再覆盖
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Record {
    /// 现在的值是 IOSwitch 写的
    #[serde(default)]
    wrote: bool,
    /// 第一次写之前的值，关掉跟随时换回来
    #[serde(default)]
    original: Option<String>,
    #[serde(default)]
    last: Option<String>,
    /// 关掉了 Edge 的地区共享
    #[serde(default)]
    region: bool,
    /// Edge 的地区是 IOSwitch 写的
    #[serde(default)]
    country: bool,
    /// 自带扩展换过几次位置
    #[serde(default)]
    extension: u32,
    /// Edge 新标签页的推广关过一次了
    #[serde(default)]
    new_tab: bool,
    /// Edge 新标签页的热门新闻关过一次了
    #[serde(default)]
    hot_news: bool,
    /// 默认收藏的图标放过一次了
    #[serde(default)]
    icons: bool,
    /// 定位默认拒绝过一次了
    #[serde(default)]
    location: bool,
}

/// 网站语言和浏览器菜单怎么处理
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Language {
    /// 关了跟随，换回浏览器原来的
    Own,
    /// 跟随，但还不知道出口地区，保持现状
    Unknown,
    Follow(&'static str),
}

/// 一个账号在一个浏览器里的数据目录
pub struct UserData {
    browser: Browser,
    dir: PathBuf,
    record: PathBuf,
}

/// 核对前记下的内容，核对的浏览器退出后还原
pub struct Before {
    placement: Option<Value>,
    record: Record,
    /// 语言不是用户自己改的
    pub untouched: bool,
    /// 浏览器菜单用的语言，和网站读到的首选语言一样。网页能读出菜单语言，两边要对得上。
    /// 为空时跟随 Windows
    pub menu: Option<String>,
    /// 全新的目录
    pub fresh: bool,
}

impl UserData {
    /// `account` 是账号自己的目录，里面按浏览器分开
    pub fn new(account: &Path, browser: Browser) -> Self {
        Self {
            browser,
            dir: account.join(browser.folder()),
            record: account.join(format!("{}.json", browser.folder())),
        }
    }

    pub fn browser(&self) -> Browser {
        self.browser
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// 浏览器里的用户文件夹，用账号编号。都叫 Default 时，几个账号的 Edge 会抢同一个管道
    pub fn user(&self) -> &str {
        let account = self.dir.parent().and_then(Path::file_name);
        let account = account.and_then(OsStr::to_str);
        account.unwrap_or("Default")
    }

    fn profile(&self) -> PathBuf {
        self.dir.join(self.user())
    }

    fn record(&self) -> Record {
        fs::read_to_string(&self.record)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    /// 自带扩展放在账号自己的目录里
    pub fn extension(&self) -> PathBuf {
        self.dir
            .with_file_name(format!("webrtc-extension-{}", self.record().extension))
    }

    /// Edge 记着自带的扩展被停用了，不管是用户关的还是 Edge 自己停的
    pub fn extension_off(&self) -> bool {
        let dir = self.extension();
        ["Secure Preferences", "Preferences"].iter().any(|name| {
            let Ok(prefs) = read(&self.profile().join(name)) else {
                return false;
            };
            let all = prefs.pointer("/extensions/settings");
            all.and_then(Value::as_object).is_some_and(|all| {
                all.values().any(|one| {
                    let path = one["path"].as_str().map(Path::new);
                    let reasons = one["disable_reasons"].as_array();
                    path == Some(&dir) && reasons.is_some_and(|reasons| !reasons.is_empty())
                })
            })
        })
    }

    /// 用户可能在 Edge 里关掉了扩展，它会一直记着。Edge 按位置认扩展，下次换个位置就是新的
    pub fn renew_extension(&self) -> io::Result<()> {
        let _ = fs::remove_dir_all(self.extension());
        let mut record = self.record();
        record.extension += 1;
        write(&self.record, &serde_json::to_string(&record)?)
    }

    fn preferences(&self) -> io::Result<Value> {
        read(&self.profile().join("Preferences"))
    }

    /// 启动浏览器前写好整个目录共用的设置
    fn prepare_state(&self) -> io::Result<()> {
        let file = self.dir.join("Local State");
        let (mut state, _) = recover(&file)?;
        // 关掉浏览器自己的安全 DNS。网站域名都交给代理解析，用不上它；
        // 开着时 Edge 会绕过代理，直接向本机的 DNS 服务器查 dns.google
        object(&mut state, "dns_over_https").insert("mode".into(), "off".into());
        // 新目录第一次启动时，浏览器会用空密码登录一次 Windows，看账户有没有设密码。
        // 设了密码就记一次输错，短时间内开几个新账号会把 Windows 账户锁住。
        // 写成刚查过、有密码，它就不再试。已经查出没有密码的不动
        let password = object(&mut state, "password_manager");
        if password.get("os_password_blank") != Some(&Value::Bool(true)) {
            password.insert("os_password_blank".into(), false.into());
            // 浏览器把 64 位整数存成字符串
            password.insert(
                "os_password_last_changed".into(),
                browser_time(SystemTime::now()).to_string().into(),
            );
        }
        write(&file, &serde_json::to_string(&state)?)
    }

    /// 全新目录的默认设置：收藏夹栏始终显示，里面放几个查 IP 的网站和 GitHub。
    /// 只写这一次，之后用户怎么改都不再动
    fn set_defaults(&self, prefs: &mut Value) -> io::Result<()> {
        // Edge 和 Chrome 用同一项，Chrome 会自己换成新版的“一律显示”
        object(prefs, "bookmark_bar").insert("show_on_all_tabs".into(), true.into());
        if self.browser == Browser::Edge {
            // Edge 会在收藏夹栏最前面放一个“导入收藏夹”按钮，这一项相当于用户把它关掉
            object(prefs, "lightning").insert("import_button_dismissed".into(), true.into());
        }
        let file = self.profile().join("Bookmarks");
        if file.exists() {
            return Ok(());
        }
        let folder = |id: &str, children: Vec<Value>| json!({"type": "folder", "id": id, "name": "", "children": children});
        let sites = BOOKMARKS.iter().zip(4..).map(|((name, url), id)| {
            json!({"type": "url", "id": id.to_string(), "name": name, "url": url})
        });
        // 三个文件夹缺一个浏览器就不认。编号和校验值由浏览器自己补
        let bookmarks = json!({
            "version": 1,
            "roots": {
                "bookmark_bar": folder("1", sites.collect()),
                "other": folder("2", vec![]),
                "synced": folder("3", vec![]),
            },
        });
        write(&file, &serde_json::to_string(&bookmarks)?)
    }

    fn save(&self, value: &Value) -> io::Result<()> {
        write(
            &self.profile().join("Preferences"),
            &serde_json::to_string(value)?,
        )
    }

    /// 上次核对到一半被强制结束时，挪开的标签页记录还没放回来
    fn restore_tabs(&self) -> io::Result<()> {
        let (tabs, aside) = (self.profile().join("Sessions"), self.profile().join(ASIDE));
        retry(|| {
            if aside.exists() {
                if tabs.exists() {
                    fs::remove_dir_all(&tabs)?;
                }
                fs::rename(&aside, &tabs)?;
            }
            Ok(())
        })
    }

    /// 启动核对前：写语言和账号名称，关掉安全 DNS，记下窗口位置，挪开上次的标签页。
    /// 用户开了「继续浏览上次打开的网页」时，不挪开就会在核对通过前打开账号网站
    pub fn before_check(&self, label: &str, language: Language) -> io::Result<Before> {
        fs::create_dir_all(self.profile())?;
        self.restore_tabs()?;
        let file = self.profile().join("Preferences");
        // 设置坏过的不是新目录，里面有用户的登录和数据
        let fresh = !file.exists() && !file.with_extension(BROKEN).exists();
        let (mut prefs, reset) = recover(&file)?;
        let mut record = self.record();
        if reset {
            // 设置回到了默认，以前写过什么都不算数。扩展的位置和它无关
            record = Record {
                extension: record.extension,
                ..Record::default()
            };
        }
        let current = text(&prefs, LANGUAGE);
        let untouched = fresh || current == record.last;
        if untouched {
            match language {
                Language::Follow(language) => {
                    let list = locale::list(language);
                    if current.as_deref() != Some(&list) {
                        if !record.wrote {
                            record.original = current;
                        }
                        set_language(&mut prefs, Some(&list));
                        record.wrote = true;
                    }
                }
                Language::Own if record.wrote => {
                    set_language(&mut prefs, record.original.take().as_deref());
                    record.wrote = false;
                }
                Language::Own | Language::Unknown => {}
            }
        } else {
            record.wrote = false;
        }
        // 用户自己改过首选语言时，菜单跟着用户改的
        let menu = (language != Language::Own && (record.wrote || !untouched))
            .then(|| text(&prefs, LANGUAGE))
            .flatten()
            .and_then(|list| list.split(',').next().map(str::to_owned))
            .filter(|first| !first.is_empty());
        if fresh {
            self.set_defaults(&mut prefs)?;
        }
        if fresh || !record.icons {
            // 图标放不进去不影响打开，下次再试
            record.icons = icons::add(&self.profile().join("Favicons"), &ICONS).is_ok();
        }
        if fresh || !record.location {
            deny_location(&mut prefs);
            record.location = true;
        }
        if self.browser == Browser::Edge {
            if fresh || !record.new_tab {
                clean_new_tab(&mut prefs);
                record.new_tab = true;
            }
            if fresh || !record.hot_news {
                clean_hot_news(&mut prefs);
                record.hot_news = true;
            }
            object(&mut prefs, "profile").insert("name".into(), label.into());
            let edge = object(&mut prefs, "edge");
            // Edge 会把 Windows 的地区告诉网站，菜单是繁体时网站仍读到 zh-CN。2 是从不
            if menu.is_some() {
                edge.insert("os_region_locale".into(), json!({"share_pref": 2}));
                record.region = true;
            } else if record.region {
                edge.remove("os_region_locale");
                record.region = false;
            }
            // Edge 按地区选默认搜索。记成中国时用 cn.bing.com，搜出来的是简体网页。
            // 用户自己选的搜索引擎不受影响。不能替用户改成 Google：直接写设置有校验，Edge 不认；
            // 用扩展改只有第一次打开有效
            match language {
                Language::Follow(language) => {
                    if let Some(id) = locale::country_id(language) {
                        prefs[COUNTRY] = id.into();
                        record.country = true;
                    }
                }
                // 删掉后 Edge 会按 Windows 的地区重新写
                Language::Own if record.country => {
                    if let Some(prefs) = prefs.as_object_mut() {
                        prefs.remove(COUNTRY);
                    }
                    record.country = false;
                }
                Language::Own | Language::Unknown => {}
            }
        }
        self.save(&prefs)?;
        self.prepare_state()?;
        let tabs = self.profile().join("Sessions");
        if tabs.exists() {
            rename(&tabs, &self.profile().join(ASIDE))?;
        }
        Ok(Before {
            placement: prefs.pointer(PLACEMENT).cloned(),
            record,
            untouched,
            menu,
            fresh,
        })
    }

    /// 核对的浏览器退出后：放回标签页和窗口位置，记下语言现在的值
    pub fn after_check(&self, before: Before) -> io::Result<()> {
        self.restore_tabs()?;
        let mut prefs = self.preferences()?;
        if prefs.pointer(PLACEMENT) != before.placement.as_ref() {
            let browser = object(&mut prefs, "browser");
            match before.placement {
                Some(placement) => browser.insert("window_placement".into(), placement),
                None => browser.remove("window_placement"),
            };
            self.save(&prefs)?;
        }
        let mut record = before.record;
        if before.untouched {
            record.last = text(&prefs, LANGUAGE);
        }
        write(&self.record, &serde_json::to_string(&record)?)
    }

    /// Edge 里有没有登录微软账号。只看有没有，不读是谁
    pub fn signed_in(&self) -> bool {
        self.browser == Browser::Edge
            && self.preferences().is_ok_and(|prefs| {
                prefs["account_info"]
                    .as_array()
                    .is_some_and(|accounts| !accounts.is_empty())
            })
    }

    /// 清掉这个浏览器的目录，只用于刚建的新目录
    pub fn clear(&self) -> io::Result<()> {
        let _ = fs::remove_file(&self.record);
        fs::remove_dir_all(&self.dir)
    }
}

/// 损坏的设置文件改成这个后缀，和浏览器自己的做法一样
const BROKEN: &str = "bad";

/// 启动浏览器前读设置。断电等原因写坏了的，改名留着，从默认设置重新开始，返回真。
/// 只是暂时读不了的照样报错，不动文件
fn recover(file: &Path) -> io::Result<(Value, bool)> {
    match read(file) {
        Err(error) if error.kind() == io::ErrorKind::InvalidData => {
            fs::rename(file, file.with_extension(BROKEN))?;
            Ok((json!({}), true))
        }
        other => other.map(|value| (value, false)),
    }
}

/// 没有这个文件时为空对象。内容不对时报 `InvalidData`
fn read(file: &Path) -> io::Result<Value> {
    match fs::read_to_string(file) {
        Ok(text) => {
            // 空文件和截断的也算损坏，serde 默认会报成别的类型
            let broken = || io::Error::new(io::ErrorKind::InvalidData, "浏览器设置的格式不对");
            let value: Value = serde_json::from_str(&text).map_err(|_| broken())?;
            value.is_object().then_some(value).ok_or_else(broken)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(json!({})),
        Err(error) => Err(error),
    }
}

fn text(value: &Value, path: &str) -> Option<String> {
    value.pointer(path)?.as_str().map(str::to_owned)
}

fn object<'a>(value: &'a mut Value, key: &str) -> &'a mut serde_json::Map<String, Value> {
    let slot = &mut value[key];
    if !slot.is_object() {
        *slot = json!({});
    }
    slot.as_object_mut().expect("刚设成对象")
}

/// 浏览器记时间的方式：从 1601 年起的微秒数
fn browser_time(time: SystemTime) -> u64 {
    const TO_UNIX: Duration = Duration::from_secs(11_644_473_600);
    let since = time.duration_since(UNIX_EPOCH).unwrap_or_default() + TO_UNIX;
    since.as_micros() as u64
}

/// 关掉 Edge 新标签页里的推广和资讯，和用户在它的「页面设置」里关掉一样
fn clean_new_tab(prefs: &mut Value) {
    let page = object(prefs, "ntp");
    // 显示推广链接
    page.insert("hide_default_top_sites".into(), true.into());
    // 显示内容，连同小工具和信息流。布局是 3（自定义）时才按这一项来
    page.insert("news_feed_display".into(), "off".into());
    page.insert("layout_mode".into(), 3.into());
    // 网站导航
    choose(prefs, "recommended_sites", 0.into());
}

/// 关掉搜索框下面的热门新闻。快速链接在新选项卡中打开也在这里关，
/// 不写进用户的选择，打开信息流时它会跟着打开
fn clean_hot_news(prefs: &mut Value) {
    // 键名写的是 Copilot 建议，管的是「显示必应热点」
    choose(prefs, "ntp.show_copilot_suggestions_toggle", false.into());
    choose(prefs, "ntp.topsites_open_in_new_tab", false.into());
}

/// 网站要定位时直接拒绝，不弹窗问。点了允许，网站拿到的是电脑的真实位置
fn deny_location(prefs: &mut Value) {
    let values = &mut object(prefs, "profile")
        .entry("default_content_setting_values")
        .or_insert_with(|| json!({}));
    if !values.is_object() {
        **values = json!({});
    }
    // 1 是允许，2 是拒绝，3 是询问
    values["geolocation"] = 2.into();
}

/// 有些设置没有单独的键，Edge 只记在用户做过的选择里
fn choose(prefs: &mut Value, setting: &str, value: Value) {
    let page = object(prefs, "ntp");
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    let mut choices = match page.remove("record_user_choices") {
        Some(Value::Array(choices)) => choices,
        _ => vec![],
    };
    choices.retain(|choice| choice["setting"] != setting);
    choices.push(json!({
        "setting": setting,
        "source": "ntp",
        "timestamp": now.unwrap_or_default().as_millis() as u64,
        "value": value,
    }));
    page.insert("record_user_choices".into(), choices.into());
}

fn set_language(prefs: &mut Value, list: Option<&str>) {
    let intl = object(prefs, "intl");
    for key in ["selected_languages", "accept_languages"] {
        match list {
            Some(list) => intl.insert(key.into(), list.into()),
            None => intl.remove(key),
        };
    }
}

/// 先写临时文件再替换，中途断电不会留下半个文件
fn write(file: &Path, text: &str) -> io::Result<()> {
    let temp = file.with_extension("ioswitch.tmp");
    fs::write(&temp, text)?;
    rename(&temp, file)
}

/// 删除账号数据时先改成这个后缀，改名成功说明没有程序在用
const DELETING: &str = "deleting";
const RELEASE: Duration = Duration::from_secs(3);

/// 账号目录的名字就是账号编号，只认 IOSwitch 生成的格式，避免拼出别的路径
pub fn valid_id(id: &str) -> bool {
    id.len() == 8 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

/// 准备删除一个账号的全部浏览器数据。还有文件被占用时整体失败，什么都不删
pub fn retire(root: &Path, id: &str) -> io::Result<Option<PathBuf>> {
    if !valid_id(id) {
        return Err(io::Error::other("账号编号不对"));
    }
    let dir = root.join(id);
    match fs::symlink_metadata(&dir) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
        // 目录被换成了指向别处的链接，不跟过去删
        Ok(meta) if !meta.is_dir() => return Err(io::Error::other("账号目录不是普通文件夹")),
        Ok(_) => {}
    }
    let gone = dir.with_extension(DELETING);
    rename(&dir, &gone)?;
    Ok(Some(gone))
}

fn rename(from: &Path, to: &Path) -> io::Result<()> {
    retry(|| fs::rename(from, to))
}

/// 浏览器刚退出时，系统和杀毒软件可能还占着文件，稍等再试
fn retry(action: impl Fn() -> io::Result<()>) -> io::Result<()> {
    let end = Instant::now() + RELEASE;
    loop {
        match action() {
            Err(error) if other_drive(&error) || Instant::now() >= end => return Err(error),
            Err(_) => thread::sleep(Duration::from_millis(100)),
            done => return done,
        }
    }
}

/// 不能直接改名，因为两个位置不在同一个盘
fn other_drive(error: &io::Error) -> bool {
    const ERROR_NOT_SAME_DEVICE: i32 = 17;
    error.raw_os_error() == Some(ERROR_NOT_SAME_DEVICE)
}

/// 搬好但还没确认的账号数据
#[derive(Default)]
pub struct Moved {
    /// 同一个盘，直接改名过去的
    renamed: Vec<(PathBuf, PathBuf)>,
    /// 不同的盘，复制过去的，原来的还在
    copied: Vec<(PathBuf, PathBuf)>,
}

impl Moved {
    /// 退回原样
    pub fn undo(self) {
        for (from, to) in self.renamed {
            let _ = rename(&to, &from);
        }
        for (_, to) in self.copied {
            let _ = delete(&to);
        }
    }

    /// 新位置已经保存，删掉原来的
    pub fn finish(self) {
        for (from, _) in self.copied {
            // 先改名，没删完的留下来也不会当成账号数据
            let gone = from.with_extension(DELETING);
            let _ = delete(&rename(&from, &gone).map_or(from, |()| gone));
        }
    }
}

/// 把全部账号的数据搬到另一个位置。浏览器都要先关掉。中途失败时已经退回原样
pub fn relocate(from: &Path, to: &Path) -> io::Result<Moved> {
    relocate_with(from, to, rename)
}

fn relocate_with(
    from: &Path,
    to: &Path,
    rename: impl Fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<Moved> {
    let mut moved = Moved::default();
    let mut each = |source: PathBuf| {
        let id = source.file_name().unwrap_or_default().to_string_lossy();
        if !valid_id(&id) || !fs::symlink_metadata(&source)?.is_dir() {
            return Ok(());
        }
        let target = to.join(&*id);
        if target.exists() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        match rename(&source, &target) {
            Ok(()) => moved.renamed.push((source, target)),
            Err(error) if other_drive(&error) => {
                // 用要删除的后缀，复制到一半被强制结束时不会当成账号数据
                let partial = target.with_extension(DELETING);
                let copied = copy(&source, &partial).and_then(|()| fs::rename(&partial, &target));
                if let Err(error) = copied {
                    let _ = delete(&partial);
                    return Err(error);
                }
                moved.copied.push((source, target));
            }
            Err(error) => return Err(error),
        }
        Ok(())
    };
    let entries = match fs::read_dir(from) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(moved),
        entries => entries?,
    };
    let done = entries
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<io::Result<Vec<_>>>()
        .and_then(|sources| sources.into_iter().try_for_each(&mut each));
    match done {
        Ok(()) => Ok(moved),
        Err(error) => {
            moved.undo();
            Err(error)
        }
    }
}

/// 复制整个目录。链接不跟过去
fn copy(from: &Path, to: &Path) -> io::Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy(&entry.path(), &target)?;
        } else if kind.is_file() {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

/// 把 `retire` 改过名的目录放回去
pub fn unretire(gone: &Path) {
    let _ = fs::rename(gone, gone.with_extension(""));
}

/// 删掉整个账号目录。Windows 会在 Antigravity 的用户目录里建 `INetCache\Content.IE5` 这种链接，
/// 不让列出里面的内容，`remove_dir_all` 碰到就停下，登录数据会留在后面，所以要先单独去掉链接
pub fn delete(dir: &Path) -> io::Result<()> {
    fs::remove_dir_all(dir).or_else(|_| {
        unlink(dir)?;
        fs::remove_dir_all(dir)
    })
}

/// 去掉目录里的全部链接，不动它们指向的内容
fn unlink(dir: &Path) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let (path, kind) = {
            let entry = entry?;
            (entry.path(), entry.file_type()?)
        };
        if kind.is_symlink() {
            fs::remove_dir(&path).or_else(|_| fs::remove_file(&path))?;
        } else if kind.is_dir() {
            unlink(&path)?;
        }
    }
    Ok(())
}

/// 上次没删完的，打开软件时接着删
pub fn sweep(root: &Path) {
    for entry in fs::read_dir(root).into_iter().flatten().flatten() {
        let path = entry.path();
        let id = path.file_stem().unwrap_or_default().to_string_lossy();
        if path.extension().is_some_and(|ext| ext == DELETING) && valid_id(&id) {
            let _ = delete(&path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Temp(PathBuf);

    impl Temp {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("ioswitch-browser-{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn change(data: &UserData, edit: impl FnOnce(&mut Value)) {
        let mut prefs = data.preferences().unwrap();
        edit(&mut prefs);
        data.save(&prefs).unwrap();
    }

    fn language(data: &UserData) -> Option<String> {
        text(&data.preferences().unwrap(), LANGUAGE)
    }

    fn round(data: &UserData, language: Language) -> bool {
        let before = data.before_check("GPT · 主账号", language).unwrap();
        let untouched = before.untouched;
        data.after_check(before).unwrap();
        untouched
    }

    #[test]
    fn language_follows_until_the_user_changes_it() {
        let temp = Temp::new("language");
        let data = UserData::new(&temp.0, Browser::Edge);
        assert!(round(&data, Language::Follow("zh-TW")));
        assert_eq!(language(&data).as_deref(), Some("zh-TW,zh,en-US,en"));
        assert_eq!(
            text(&data.preferences().unwrap(), "/profile/name").as_deref(),
            Some("GPT · 主账号")
        );
        assert!(round(&data, Language::Follow("ja-JP")));
        assert_eq!(language(&data).as_deref(), Some("ja-JP,ja,en-US,en"));
        // 不知道地区时保持现状
        assert!(round(&data, Language::Unknown));
        assert_eq!(language(&data).as_deref(), Some("ja-JP,ja,en-US,en"));
        change(&data, |prefs| set_language(prefs, Some("fr")));
        assert!(!round(&data, Language::Follow("ko-KR")));
        assert!(!round(&data, Language::Own));
        assert_eq!(language(&data).as_deref(), Some("fr"));
    }

    #[test]
    fn browser_never_tries_the_windows_password() {
        let temp = Temp::new("password");
        let data = UserData::new(&temp.0, Browser::Chrome);
        let file = data.dir().join("Local State");
        let checked = || {
            round(&data, Language::Unknown);
            let state = read(&file).unwrap();
            assert_eq!(state["dns_over_https"]["mode"], "off");
            let password = &state["password_manager"];
            let time = password["os_password_last_changed"].as_str();
            (
                password["os_password_blank"].as_bool(),
                time.and_then(|time| time.parse::<u64>().ok()),
            )
        };
        let start = browser_time(SystemTime::now());
        let (blank, first) = checked();
        assert_eq!(blank, Some(false));
        assert!(first.unwrap() >= start);
        // 每次打开都更新，改过 Windows 密码也不会再试
        thread::sleep(Duration::from_millis(5));
        assert!(checked().1 > first);
        // 浏览器查出没有密码的，留给它自己判断；别的设置不动
        let own = json!({
            "password_manager": {"os_password_blank": true, "os_password_last_changed": "7"},
            "other": 1,
        });
        write(&file, &own.to_string()).unwrap();
        assert_eq!(checked(), (Some(true), Some(7)));
        assert_eq!(read(&file).unwrap()["other"], 1);
        assert_eq!(browser_time(UNIX_EPOCH), 11_644_473_600_000_000);
    }

    #[test]
    fn new_accounts_get_default_bookmarks_only_once() {
        for browser in Browser::ALL {
            let temp = Temp::new(&format!("bookmarks-{}", browser.folder()));
            let data = UserData::new(&temp.0, browser);
            let file = data.profile().join("Bookmarks");
            let shown = || {
                let prefs = data.preferences().unwrap();
                prefs["bookmark_bar"]["show_on_all_tabs"].as_bool()
            };
            round(&data, Language::Unknown);
            assert_eq!(shown(), Some(true));
            let prefs = data.preferences().unwrap();
            assert_eq!(
                prefs["lightning"]["import_button_dismissed"].as_bool(),
                (browser == Browser::Edge).then_some(true)
            );
            let saved = read(&file).unwrap();
            let urls: Vec<_> = saved["roots"]["bookmark_bar"]["children"]
                .as_array()
                .unwrap()
                .iter()
                .map(|item| item["url"].as_str().unwrap())
                .collect();
            assert_eq!(urls, BOOKMARKS.map(|(_, url)| url));
            assert_eq!(urls, ICONS.map(|icon| icon.page));
            assert!(data.record().icons);
            // 用户隐藏了收藏夹栏、删光了收藏，下次打开不再加回来
            change(&data, |prefs| {
                prefs["bookmark_bar"]["show_on_all_tabs"] = false.into();
            });
            fs::remove_file(&file).unwrap();
            round(&data, Language::Unknown);
            assert_eq!(shown(), Some(false));
            assert!(!file.exists());
        }
    }

    /// 以前就有的账号也拒绝一次，别的权限留着。用户自己再打开的不动
    #[test]
    fn location_is_denied_only_once() {
        for browser in Browser::ALL {
            let temp = Temp::new(&format!("location-{}", browser.folder()));
            let data = UserData::new(&temp.0, browser);
            fs::create_dir_all(data.profile()).unwrap();
            let old = json!({"profile": {"default_content_setting_values": {"notifications": 2}}});
            data.save(&old).unwrap();
            let values = || {
                let prefs = data.preferences().unwrap();
                prefs["profile"]["default_content_setting_values"].clone()
            };
            round(&data, Language::Unknown);
            assert_eq!(values(), json!({"notifications": 2, "geolocation": 2}));
            change(&data, |prefs| {
                prefs["profile"]["default_content_setting_values"]["geolocation"] = 3.into();
            });
            round(&data, Language::Unknown);
            assert_eq!(values()["geolocation"], 3);
        }
    }

    /// 以前就有的账号也关一次，别的选择留着。用户自己再打开的不动
    #[test]
    fn edge_new_tab_is_cleaned_only_once() {
        for browser in Browser::ALL {
            let temp = Temp::new(&format!("new-tab-{}", browser.folder()));
            let data = UserData::new(&temp.0, browser);
            fs::create_dir_all(data.profile()).unwrap();
            let old = json!({"ntp": {
                "news_feed_display": "always",
                "record_user_choices": [
                    {"setting": "recommended_sites", "value": 2},
                    {"setting": "other", "value": 1},
                ],
            }});
            data.save(&old).unwrap();
            round(&data, Language::Unknown);
            let page = data.preferences().unwrap()["ntp"].clone();
            if browser == Browser::Chrome {
                assert_eq!(page, old["ntp"]);
                continue;
            }
            assert_eq!(page["hide_default_top_sites"], true);
            assert_eq!(page["news_feed_display"], "off");
            assert_eq!(page["layout_mode"], 3);
            let choices = page["record_user_choices"].as_array().unwrap();
            let choices: Vec<_> = choices
                .iter()
                .map(|choice| (choice["setting"].as_str().unwrap(), &choice["value"]))
                .collect();
            assert_eq!(
                choices,
                [
                    ("other", &json!(1)),
                    ("recommended_sites", &json!(0)),
                    ("ntp.show_copilot_suggestions_toggle", &json!(false)),
                    ("ntp.topsites_open_in_new_tab", &json!(false)),
                ]
            );
            let mine = json!({
                "news_feed_display": "always",
                "record_user_choices": [
                    {"setting": "ntp.show_copilot_suggestions_toggle", "value": true},
                ],
            });
            change(&data, |prefs| prefs["ntp"] = mine.clone());
            round(&data, Language::Unknown);
            assert_eq!(data.preferences().unwrap()["ntp"], mine);
        }
    }

    /// 以前只关过推广的账号，热门新闻也关一次，不动用户重新打开的信息流
    #[test]
    fn edge_hot_news_is_cleaned_after_an_earlier_cleanup() {
        let temp = Temp::new("hot-news");
        let data = UserData::new(&temp.0, Browser::Edge);
        round(&data, Language::Unknown);
        let mut before = data.before_check("GPT", Language::Unknown).unwrap();
        before.record.hot_news = false;
        data.after_check(before).unwrap();
        change(&data, |prefs| {
            prefs["ntp"] = json!({"news_feed_display": "always"});
        });
        round(&data, Language::Unknown);
        let page = data.preferences().unwrap()["ntp"].clone();
        assert_eq!(page["news_feed_display"], "always");
        let choices = page["record_user_choices"].as_array().unwrap();
        assert_eq!(choices.len(), 2);
        assert!(choices.iter().all(|choice| choice["value"] == false));
    }

    #[test]
    fn menu_uses_the_same_language_as_websites() {
        let temp = Temp::new("menu");
        let data = UserData::new(&temp.0, Browser::Edge);
        let menu = |language| {
            let before = data.before_check("x", language).unwrap();
            let menu = before.menu.clone();
            data.after_check(before).unwrap();
            let shared = data
                .preferences()
                .unwrap()
                .pointer("/edge/os_region_locale/share_pref")
                .cloned();
            (menu, shared)
        };
        // 还不知道地区，跟随 Windows
        assert_eq!(menu(Language::Unknown), (None, None));
        let on = |language: &str| (Some(language.to_owned()), Some(json!(2)));
        assert_eq!(menu(Language::Follow("ja-JP")), on("ja-JP"));
        // 地区暂时查不到时，菜单和还留着的网站语言保持一致
        assert_eq!(menu(Language::Unknown), on("ja-JP"));
        change(&data, |prefs| set_language(prefs, Some("fr,en")));
        assert_eq!(menu(Language::Follow("ko-KR")), on("fr"));
        assert_eq!(menu(Language::Own), (None, None));
    }

    /// Edge 按地区选默认搜索，要跟着出口变；关掉跟随就还给浏览器。Chrome 不用改
    #[test]
    fn edge_region_follows_the_exit() {
        for browser in Browser::ALL {
            let temp = Temp::new(&format!("country-{}", browser.folder()));
            let data = UserData::new(&temp.0, browser);
            let country = |language| {
                round(&data, language);
                data.preferences().unwrap()[COUNTRY].as_u64()
            };
            let edge = |id| (browser == Browser::Edge).then_some(id);
            assert_eq!(country(Language::Unknown), None);
            assert_eq!(country(Language::Follow("zh-TW")), edge(0x5457));
            assert_eq!(country(Language::Unknown), edge(0x5457));
            // 用户改过首选语言，地区照样跟随
            change(&data, |prefs| set_language(prefs, Some("fr")));
            assert_eq!(country(Language::Follow("ja-JP")), edge(0x4a50));
            assert_eq!(country(Language::Own), None);
            // 浏览器自己写的不动
            change(&data, |prefs| prefs[COUNTRY] = 0x434e.into());
            assert_eq!(country(Language::Own), Some(0x434e));
        }
    }

    #[test]
    fn turning_off_following_brings_back_the_original_language() {
        let temp = Temp::new("original");
        let data = UserData::new(&temp.0, Browser::Chrome);
        // 第一次打开时没有跟随，浏览器写下了自己的默认值
        let before = data.before_check("x", Language::Own).unwrap();
        assert!(before.fresh);
        change(&data, |prefs| set_language(prefs, Some("zh-CN,zh")));
        data.after_check(before).unwrap();
        assert!(round(&data, Language::Follow("ja-JP")));
        assert!(round(&data, Language::Follow("ko-KR")));
        assert!(round(&data, Language::Own));
        assert_eq!(language(&data).as_deref(), Some("zh-CN,zh"));
    }

    #[test]
    fn check_leaves_tabs_and_window_position_alone() {
        let temp = Temp::new("tabs");
        let data = UserData::new(&temp.0, Browser::Chrome);
        round(&data, Language::Unknown);
        let place = json!({"left": 10, "right": 900});
        change(&data, |prefs| {
            prefs["browser"] = json!({"window_placement": place});
        });
        let tabs = data.profile().join("Sessions");
        fs::create_dir_all(&tabs).unwrap();
        fs::write(tabs.join("Tabs_1"), "old").unwrap();
        let before = data.before_check("x", Language::Unknown).unwrap();
        assert!(!tabs.exists());
        // 核对的浏览器留下自己的记录和窗口大小
        let spoil = || {
            fs::create_dir_all(&tabs).unwrap();
            fs::write(tabs.join("Tabs_2"), "check").unwrap();
            change(&data, |prefs| {
                prefs["browser"]["window_placement"]["right"] = 800.into();
            });
        };
        spoil();
        data.after_check(before).unwrap();
        let names = || {
            fs::read_dir(&tabs)
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect::<Vec<_>>()
        };
        assert_eq!(names(), ["Tabs_1"]);
        assert_eq!(data.preferences().unwrap().pointer(PLACEMENT), Some(&place));
        // 核对到一半被强制结束，下次打开前先放回来
        let _ = data.before_check("x", Language::Unknown).unwrap();
        fs::create_dir_all(&tabs).unwrap();
        fs::write(tabs.join("Tabs_3"), "check").unwrap();
        round(&data, Language::Unknown);
        assert_eq!(names(), ["Tabs_1"]);
    }

    /// 浏览器刚退出时文件可能还被占着，等放开了再把标签页放回去。一直不放开才报错，数据还在
    #[test]
    fn tabs_wait_for_files_still_in_use() {
        use std::os::windows::fs::OpenOptionsExt;
        let temp = Temp::new("busy");
        let data = UserData::new(&temp.0, Browser::Edge);
        round(&data, Language::Unknown);
        let tabs = data.profile().join("Sessions");
        fs::create_dir_all(&tabs).unwrap();
        fs::write(tabs.join("Tabs_1"), "old").unwrap();
        // 核对的浏览器留下的记录还被占着
        let check = || {
            let before = data.before_check("x", Language::Unknown).unwrap();
            fs::create_dir_all(&tabs).unwrap();
            let file = tabs.join("Tabs_2");
            fs::write(&file, "check").unwrap();
            let held = fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(file)
                .unwrap();
            (before, held)
        };
        let (before, held) = check();
        let release = thread::spawn(move || {
            thread::sleep(Duration::from_millis(500));
            drop(held);
        });
        data.after_check(before).unwrap();
        release.join().unwrap();
        assert!(tabs.join("Tabs_1").exists() && !tabs.join("Tabs_2").exists());

        let (before, held) = check();
        assert!(data.after_check(before).is_err());
        assert!(data.profile().join(ASIDE).join("Tabs_1").exists());
        drop(held);
        round(&data, Language::Unknown);
        assert!(tabs.join("Tabs_1").exists() && !tabs.join("Tabs_2").exists());
    }

    #[test]
    fn extension_moves_after_it_was_turned_off() {
        let temp = Temp::new("extension");
        let data = UserData::new(&temp.0, Browser::Edge);
        round(&data, Language::Follow("ja-JP"));
        let old = data.extension();
        fs::create_dir_all(&old).unwrap();
        data.renew_extension().unwrap();
        assert!(!old.exists() && data.extension() != old);
        // 语言的记录还在，不会当成用户改过
        assert!(round(&data, Language::Follow("ko-KR")));
        assert_ne!(data.extension(), old);
    }

    #[test]
    fn each_account_has_its_own_short_user_folder() {
        let user = |id: &str| {
            let data = UserData::new(&Path::new("browsers").join(id), Browser::Edge);
            data.user().to_owned()
        };
        assert_eq!(user("01234567"), "01234567");
        assert_eq!(user("fedcba98"), "fedcba98");
    }

    #[test]
    fn only_the_current_extension_counts_as_off() {
        let temp = Temp::new("extension-off");
        let data = UserData::new(&temp.0, Browser::Edge);
        round(&data, Language::Unknown);
        assert!(!data.extension_off());
        let save = |path: &Path, reasons: Value| {
            let one = json!({"path": path, "disable_reasons": reasons});
            let prefs = json!({"extensions": {"settings": {"id": one}}});
            write(
                &data.profile().join("Secure Preferences"),
                &prefs.to_string(),
            )
            .unwrap();
        };
        save(&data.extension(), json!([]));
        assert!(!data.extension_off());
        save(&temp.0.join("别的扩展"), json!([1]));
        assert!(!data.extension_off());
        save(&data.extension(), json!([1]));
        assert!(data.extension_off());
        // 换过位置，旧的记录还在也不算
        data.renew_extension().unwrap();
        assert!(!data.extension_off());
    }

    #[test]
    fn broken_settings_start_over_and_are_kept_aside() {
        let temp = Temp::new("broken");
        let data = UserData::new(&temp.0, Browser::Edge);
        let file = data.profile().join("Preferences");
        let state = data.dir().join("Local State");
        // 截断、清零、空文件和不是对象的都算损坏
        for text in ["{broken", "\0\0\0", "", "[]"] {
            round(&data, Language::Follow("ja-JP"));
            data.renew_extension().unwrap();
            let extension = data.extension();
            fs::write(&file, text).unwrap();
            fs::write(&state, text).unwrap();
            let before = data.before_check("x", Language::Follow("ko-KR")).unwrap();
            // 不当成新目录：里面有用户的登录，不能因为登录了微软账号就清掉
            assert!(!before.fresh, "{text:?}");
            assert!(before.untouched, "{text:?}");
            data.after_check(before).unwrap();
            assert_eq!(language(&data).as_deref(), Some("ko-KR,ko,en-US,en"));
            assert_eq!(data.extension(), extension);
            for file in [&file, &state] {
                assert_eq!(
                    fs::read_to_string(file.with_extension(BROKEN)).unwrap(),
                    text
                );
            }
            assert_eq!(read(&state).unwrap()["dns_over_https"]["mode"], "off");
        }
    }

    /// 被别的程序占着只是暂时读不了，不能当成损坏
    #[test]
    fn locked_settings_are_left_alone() {
        use std::os::windows::fs::OpenOptionsExt;
        let temp = Temp::new("locked");
        let data = UserData::new(&temp.0, Browser::Edge);
        round(&data, Language::Follow("ja-JP"));
        let file = data.profile().join("Preferences");
        let held = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&file)
            .unwrap();
        assert!(data.before_check("x", Language::Own).is_err());
        assert!(!file.with_extension(BROKEN).exists());
        drop(held);
        assert_eq!(language(&data).as_deref(), Some("ja-JP,ja,en-US,en"));
    }

    #[test]
    fn data_moves_to_another_place_or_stays_whole() {
        const IDS: [&str; 2] = ["01234567", "fedcba98"];
        let other = |_: &Path, _: &Path| Err(io::Error::from_raw_os_error(17));
        let same: fn(&Path, &Path) -> io::Result<()> = rename;
        for (name, across) in [("same", false), ("across", true)] {
            let temp = Temp::new(&format!("move-{name}"));
            let (from, to) = (temp.0.join("from"), temp.0.join("to"));
            let cookies = |root: &Path, id: &str| root.join(id).join("edge/用户/Cookies");
            for id in IDS {
                fs::create_dir_all(cookies(&from, id).parent().unwrap()).unwrap();
                fs::write(cookies(&from, id), id).unwrap();
            }
            fs::create_dir_all(from.join("别的文件夹")).unwrap();
            fs::create_dir_all(&to).unwrap();
            let run = || {
                if across {
                    relocate_with(&from, &to, other)
                } else {
                    relocate_with(&from, &to, same)
                }
            };
            let whole = |root: &Path| {
                IDS.iter()
                    .all(|id| fs::read_to_string(cookies(root, id)).is_ok_and(|text| text == *id))
            };
            // 第二个账号搬不过去，第一个也要退回来，新位置原有的内容不动
            fs::create_dir_all(to.join(IDS[1])).unwrap();
            fs::write(to.join(IDS[1]).join("keep"), "").unwrap();
            assert!(run().is_err());
            assert!(whole(&from) && !to.join(IDS[0]).exists());
            assert!(to.join(IDS[1]).join("keep").exists());
            fs::remove_dir_all(to.join(IDS[1])).unwrap();
            // 保存失败时退回
            run().unwrap().undo();
            assert!(whole(&from) && !to.join(IDS[0]).exists());
            run().unwrap().finish();
            assert!(whole(&to) && !IDS.iter().any(|id| from.join(id).exists()));
            assert!(from.join("别的文件夹").exists());
        }
        let temp = Temp::new("move-none");
        assert!(relocate(&temp.0.join("没有"), &temp.0).is_ok());
    }

    #[test]
    fn retire_is_all_or_nothing() {
        let temp = Temp::new("retire");
        let id = "01234567";
        assert!(retire(&temp.0, "..").is_err());
        assert_eq!(retire(&temp.0, id).unwrap(), None);
        fs::create_dir_all(temp.0.join(id).join("edge")).unwrap();
        let file = temp.0.join(id).join("edge").join("Cookies");
        fs::write(&file, "x").unwrap();
        let held = fs::File::open(&file).unwrap();
        // 有文件开着时 Windows 不让改目录名
        assert!(retire(&temp.0, id).is_err());
        assert!(file.exists());
        drop(held);
        let gone = retire(&temp.0, id).unwrap().unwrap();
        assert!(!temp.0.join(id).exists());
        unretire(&gone);
        assert!(file.exists());
        retire(&temp.0, id).unwrap();
        fs::create_dir_all(temp.0.join("other.deleting")).unwrap();
        sweep(&temp.0);
        assert!(!gone.exists() && temp.0.join("other.deleting").exists());
    }

    #[test]
    fn links_that_cannot_be_listed_do_not_stop_deletion() {
        let temp = Temp::new("unlisted");
        let (dir, outside) = (temp.0.join("01234567"), temp.0.join("outside"));
        for dir in [&dir.join(r"INetCache\IE"), &outside] {
            fs::create_dir_all(dir).unwrap();
            fs::write(dir.join("keep"), "x").unwrap();
        }
        let run = |program: &str, args: &[&std::ffi::OsStr]| {
            let done = std::process::Command::new(program)
                .args(args)
                .output()
                .unwrap();
            assert!(done.status.success(), "{program} {done:?}");
        };
        for (name, target) in [
            ("Content.IE5", &dir.join(r"INetCache\IE")),
            ("out", &outside),
        ] {
            let link = dir.join("INetCache").join(name);
            let (link, target) = (link.as_os_str(), target.as_os_str());
            run(
                "cmd",
                &[
                    "/d".as_ref(),
                    "/c".as_ref(),
                    "mklink".as_ref(),
                    "/J".as_ref(),
                    link,
                    target,
                ],
            );
            // 和 Windows 自己建的一样，谁都不能列出
            run(
                "icacls",
                &[
                    link,
                    "/deny".as_ref(),
                    "*S-1-1-0:(RD)".as_ref(),
                    "/L".as_ref(),
                ],
            );
        }
        assert!(fs::remove_dir_all(&dir).is_err(), "已经不用单独处理了");
        delete(&dir).unwrap();
        assert!(!dir.exists() && outside.join("keep").exists());
    }
}
