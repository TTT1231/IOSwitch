//! 终端里的 `code` 开一个单独的 VS Code。VS Code 按数据目录只开一个：用原来的目录，
//! 新窗口会交给用户从桌面打开的那个，它没有断网保护的标记，走的是本机网络。
//! 所以 `cli/code` 排在 PATH 前面，换一个数据目录再启动用户原来的。

use std::{
    ffi::{OsStr, OsString},
    fs, io,
    ops::Range,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    account::{Account, Tool},
    env::{CLAUDE_HOME, CLAUDE_LOGINS, is_proxy_name, proxy_url},
    ssh::other_dirs,
};

pub const NAME: &str = "code";
/// 节点的标识，留在终端里给 `cli/code` 写进窗口标题
pub const NODE: &str = "IOSWITCH_NODE";
/// 在这个 VS Code 里面
pub const INSIDE: &str = "IOSWITCH_VSCODE";
/// 不写节点名时的标识
pub const PLAIN: &str = "IOSwitch";
const EXE: &str = "Code.exe";
const DATA_DIR: &str = "--user-data-dir";
/// 不开窗口、也不认数据目录的子命令
const OTHERS: [&str; 3] = ["tunnel", "serve-web", "agent"];
/// 只查东西、装插件，不开窗口的
const QUIET: [&str; 11] = [
    "-h",
    "--help",
    "-v",
    "--version",
    "-s",
    "--status",
    "--list-extensions",
    "--install-extension",
    "--uninstall-extension",
    "--update-extensions",
    "--locate-shell-integration-path",
];
/// VS Code 在 Windows 上默认的窗口标题
const TITLE: &str = "${dirty}${activeEditorShort}${separator}${rootName}${separator}${profileName}${separator}${appName}";
/// Git Bash 每次显示提示符前运行：前面没有节点标识就加上，用户的配置后来改了提示符也一样。
/// 标识加在最后一行，也就是输入命令的那行
const BASH_PROMPT: &str = r#"case "$PS1" in *"$IOSWITCH_NODE "*) ;; *'\n'*) PS1="${PS1%'\n'*}\n$IOSWITCH_NODE ${PS1##*'\n'}" ;; *) PS1="$IOSWITCH_NODE $PS1" ;; esac"#;
/// 自带的两种 PowerShell 终端和它们的程序。别的是用户自己配的，不动。
/// VS Code 只会自己找 PowerShell 7，系统自带的那个要写位置，写成 `source` 会从菜单里消失
const POWERSHELLS: [(&str, &str, &str); 2] = [
    ("PowerShell", "source", "PowerShell"),
    (
        "Windows PowerShell",
        "path",
        r"${env:windir}\System32\WindowsPowerShell\v1.0\powershell.exe",
    ),
];
/// 上次写进设置的内容
const RECORD: &str = "ioswitch.json";

/// `cli/code`，和 ioswitch.exe 放在一起
pub fn dir(cli: &Path) -> PathBuf {
    cli.with_file_name(NAME)
}

/// 数据放哪。和账号的数据在一起，卸载时勾了删除数据就一起删
pub fn data(home: &OsStr) -> PathBuf {
    Path::new(home).join(r".ioswitch\vscode")
}

/// 用户自己的 `code.cmd`。PATH 里先找到的是别的编辑器装的 `code` 时不管，那是用户选的
pub fn find(path: &OsStr, local: &OsStr, skip: &Path) -> Option<PathBuf> {
    let script = |root: &Path| root.join(r"bin\code.cmd");
    for dir in other_dirs(path, skip) {
        // 安装目录本身也可能在 PATH 里，这时直接敲 code 启动的是 Code.exe
        if dir.join(EXE).is_file() {
            return Some(script(&dir)).filter(|file| file.is_file());
        }
        if dir.join("code.cmd").is_file() {
            let own = dir.parent().is_some_and(|root| root.join(EXE).is_file());
            return own.then(|| dir.join("code.cmd"));
        }
    }
    let usual = script(&Path::new(local).join(r"Programs\Microsoft VS Code"));
    (usual.is_absolute() && usual.is_file()).then_some(usual)
}

/// 用户自己指定了数据目录，或者不开窗口的，原样启动
pub fn untouched(args: &[OsString]) -> bool {
    let first = args.first().and_then(|arg| arg.to_str());
    first.is_some_and(|first| OTHERS.contains(&first))
        || args
            .iter()
            .any(|arg| arg.to_string_lossy().starts_with(DATA_DIR))
}

/// 不会开窗口的，开着的是哪个账号都不影响
pub fn quiet(args: &[OsString]) -> bool {
    args.iter().any(|arg| {
        let text = arg.to_string_lossy();
        QUIET.contains(&text.split('=').next().unwrap_or_default())
    })
}

/// 插件目录不用指定，它不跟着数据目录走，和外面的共用
pub fn args(data: &Path, port: u16) -> [OsString; 2] {
    let mut dir = OsString::from(format!("{DATA_DIR}="));
    dir.push(data);
    [dir, format!("--proxy-server={}", proxy_url(port)).into()]
}

/// 打开它时用的线路和账号。里面的插件和终端一直用这几个账号，全部关掉再打开才换
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub port: u16,
    pub node: String,
    #[serde(default)]
    pub accounts: Vec<(Tool, Account)>,
    /// 从 `ioswitch -c` 里打开的。停止档案、IP 变了都不会关，里面不能用 Claude Code
    #[serde(default)]
    pub plain: bool,
}

impl Record {
    pub fn account(&self, tool: Tool) -> Option<&Account> {
        let mut all = self.accounts.iter();
        all.find(|(own, _)| *own == tool)
            .map(|(_, account)| account)
    }
}

fn record(data: &Path) -> Record {
    fs::read_to_string(data.join(RECORD))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// 用这个目录的 VS Code 开着时，它的线路和账号。它异常退出时文件会留着，进程号可能已经给了别的程序，
/// 要看是不是它
#[cfg(windows)]
pub fn opened(data: &Path) -> Option<Record> {
    use crate::process::Process;
    let text = fs::read_to_string(data.join("code.lock")).ok()?;
    let process = Process::open_query(text.trim().parse().ok()?).ok()?;
    let image = process.image().ok()?;
    let own = image
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case(EXE));
    (own && process.alive()).then(|| record(data))
}

/// 装没装用这个账号的插件。插件和外面的 VS Code 共用
pub fn plugged(tool: Tool, home: &OsStr) -> bool {
    let Some(plugin) = tool.plugin() else {
        return false;
    };
    let found = fs::read_dir(Path::new(home).join(r".vscode\extensions"));
    found.into_iter().flatten().flatten().any(|entry| {
        let name = entry.file_name().to_string_lossy().to_lowercase();
        // 后面是版本号
        name.strip_prefix(plugin)
            .is_some_and(|rest| rest.starts_with('-'))
    })
}

/// 内置终端从环境变量里认得节点标识：Cmd 和 Git Bash 的提示符。PowerShell 不认，写在设置里
pub fn prompts(node: &str, cmd: &str, bash: &str) -> [(&'static str, String); 3] {
    let cmd = if cmd.is_empty() { "$P$G" } else { cmd };
    let cmd = if cmd.starts_with(node) {
        cmd.into()
    } else {
        format!("{node} {cmd}")
    };
    let bash = match bash.trim() {
        "" => BASH_PROMPT.into(),
        bash => format!("{BASH_PROMPT}; {bash}"),
    };
    [
        (NODE, node.into()),
        ("PROMPT", cmd),
        ("PROMPT_COMMAND", bash),
    ]
}

/// VS Code 自己的 PowerShell 脚本，命令记录、跳转这些功能靠它。指定了参数它就不自动运行，要自己带上。
/// 位置带着版本号，从 `code.cmd` 里读
pub fn integration(program: &Path) -> Option<PathBuf> {
    let text = fs::read_to_string(program).ok()?;
    let from = text.find("%~dp0..\\")? + "%~dp0..\\".len();
    let app = text[from..].split('"').find_map(|part| {
        let part = part.rsplit("%~dp0..\\").next()?;
        part.strip_suffix(r"\out\cli.js")
    })?;
    let root = program.parent()?.parent()?;
    let script = root
        .join(app)
        .join(r"out\vs\workbench\contrib\terminal\common\scripts\shellIntegration.ps1");
    script.is_file().then_some(script)
}

/// 用户的启动脚本读完以后才运行，主题原样留着，只在前面加标识
fn powershell(integration: Option<&Path>) -> String {
    let mut script = format!(
        "if ($env:{NODE}) {{ $global:IoswitchPrompt = $function:prompt; function global:prompt {{ \"$env:{NODE} \" + (& $global:IoswitchPrompt) }} }}"
    );
    if let Some(path) = integration {
        let path = path.to_string_lossy().replace('\'', "''");
        script.push_str(&format!("; try {{ . '{path}' }} catch {{ }}"));
    }
    script
}

/// 用户给自带的终端指定过程序或参数的，照用户的
fn profiles(text: &str, integration: Option<&Path>) -> String {
    const KEY: &str = "terminal.integrated.profiles.windows";
    let mut all = match member(text, KEY) {
        Some(at) if text[at.clone()].starts_with('{') => text[at].to_owned(),
        _ => "{}".into(),
    };
    for (name, kind, program) in POWERSHELLS {
        if let Some(at) = member(&all, name) {
            let old = &all[at];
            let custom = ["path", "args"]
                .iter()
                .any(|key| member(old, key).is_some());
            if custom && !old.contains(NODE) {
                continue;
            }
        }
        let args = ["-NoExit", "-Command", &powershell(integration)];
        let profile = serde_json::json!({
            kind: program, "icon": "terminal-powershell", "args": args,
        });
        all = set(&all, name, &profile.to_string());
    }
    set(text, KEY, &all)
}

/// Claude 插件自己带着 Claude Code，不经过 PATH。让它从 `cli/claude` 启动，账号和代理才由我们定。
/// 设置里给插件写的登录、数据目录和代理去掉，复制来的可能是平时用的那份
fn plugins(text: &str, claude: &Path) -> String {
    const VARS: &str = "claudeCode.environmentVariables";
    let path = Value::from(&*claude.to_string_lossy()).to_string();
    let text = set(text, "claudeCode.claudeProcessWrapper", &path);
    let Some(at) = member(&text, VARS) else {
        return text;
    };
    let Ok(Value::Array(mut all)) = serde_json::from_str(&text[at]) else {
        return set(&text, VARS, "[]");
    };
    let count = all.len();
    all.retain(|item| {
        let name = item["name"].as_str().unwrap_or_default();
        let taken = CLAUDE_LOGINS.iter().chain([&CLAUDE_HOME]);
        !is_proxy_name(name) && !taken.into_iter().any(|own| name.eq_ignore_ascii_case(own))
    });
    match all.len() == count {
        true => text,
        false => set(&text, VARS, &Value::Array(all).to_string()),
    }
}

/// 改 JSON 设置里最外层的一个列表，没有这一项就加上，其他文字不动。写坏了的返回空
pub fn include(text: &str, key: &str, item: &str) -> Option<String> {
    if !text.trim().is_empty() && !serde_json::from_str::<Value>(text).ok()?.is_object() {
        return None;
    }
    let mut all: Vec<Value> = match member(text, key) {
        Some(at) => serde_json::from_str(&text[at]).ok()?,
        None => vec![],
    };
    if all.iter().any(|own| own == item) {
        return Some(text.into());
    }
    all.push(item.into());
    Some(set(text, key, &Value::Array(all).to_string()))
}

/// 同上，在最外层的 `env` 里设一个变量。`env` 写坏了的不动
pub fn set_variable(text: &str, name: &str, value: &str) -> Option<String> {
    const ENV: &str = "env";
    if !text.trim().is_empty() && !serde_json::from_str::<Value>(text).ok()?.is_object() {
        return None;
    }
    let mut all: serde_json::Map<String, Value> = match member(text, ENV) {
        Some(at) => serde_json::from_str(&text[at]).ok()?,
        None => Default::default(),
    };
    if all.get(name).is_some_and(|own| own == value) {
        return Some(text.into());
    }
    all.insert(name.into(), value.into());
    Some(set(text, ENV, &Value::Object(all).to_string()))
}

/// 启动前写好设置。第一次从用户平时用的 `usual` 复制一份，之后只改代理、窗口标题和终端的提示符
pub fn prepare(
    data: &Path,
    usual: &Path,
    next: &Record,
    integration: Option<&Path>,
    claude: &Path,
) -> io::Result<()> {
    let (node, port) = (&*next.node, next.port);
    let user = data.join("User");
    let settings = user.join("settings.json");
    if !data.join(RECORD).is_file() {
        fs::create_dir_all(user.join("snippets"))?;
        for name in ["settings.json", "keybindings.json"] {
            copy(&usual.join(name), &user.join(name))?;
        }
        if let Ok(files) = fs::read_dir(usual.join("snippets")) {
            for file in files.flatten().filter(|file| file.path().is_file()) {
                copy(&file.path(), &user.join("snippets").join(file.file_name()))?;
            }
        }
    }
    let old = match fs::read_to_string(&settings) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error),
    };
    let new = adjust(&old, &record(data).node, node, port);
    let new = profiles(&new, integration);
    let new = plugins(&new, claude);
    // 恢复的终端照上次的环境变量启动，换过线路就还是旧的代理和节点标识
    let new = set(
        &new,
        "terminal.integrated.persistentSessionReviveProcess",
        "\"never\"",
    );
    if new != old {
        fs::write(&settings, new)?;
    }
    fs::write(data.join(RECORD), serde_json::to_string(next)?)
}

fn copy(from: &Path, to: &Path) -> io::Result<()> {
    match fs::copy(from, to) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// 设置里的代理优先于启动参数，复制来的可能写着别的代理。标题前面加节点名，换了节点就换掉。
/// 登录了设置同步的，标题不同步到外面的 VS Code，代理本来就不同步
fn adjust(text: &str, old: &str, node: &str, port: u16) -> String {
    let quoted = |text: &str| Value::from(text).to_string();
    let text = set(text, "http.proxy", &quoted(&proxy_url(port)));
    let title = get(&text, "window.title");
    let title = title.as_deref().unwrap_or(TITLE);
    let title = title
        .strip_prefix(&format!("{old} "))
        .filter(|_| !old.is_empty())
        .unwrap_or(title);
    let text = set(&text, "window.title", &quoted(&format!("{node} {title}")));
    let ignored = "settingsSync.ignoredSettings";
    let title = quoted("window.title");
    match member(&text, ignored) {
        Some(at) if text[at.clone()].contains(&title) => text,
        Some(at) if text[at.clone()].starts_with('[') => {
            let empty = text[at.start + 1..at.end - 1].trim().is_empty();
            let comma = if empty { "" } else { ", " };
            let at = at.start + 1;
            format!("{}{title}{comma}{}", &text[..at], &text[at..])
        }
        _ => set(&text, ignored, &format!("[{title}]")),
    }
}

fn get(text: &str, key: &str) -> Option<String> {
    serde_json::from_str(&text[member(text, key)?]).ok()
}

/// 改一项设置。用户的设置带注释，不能整个解析再写回去，只换这一处的文字
fn set(text: &str, key: &str, value: &str) -> String {
    if let Some(at) = member(text, key) {
        return format!("{}{value}{}", &text[..at.start], &text[at.end..]);
    }
    let Some(open) = tokens(text).find(|token| text[token.clone()].starts_with('{')) else {
        return format!("{{\n    \"{key}\": {value}\n}}\n");
    };
    let empty = tokens(&text[open.end..])
        .next()
        .is_none_or(|next| text[open.end..][next].starts_with('}'));
    let comma = if empty { "\n" } else { "," };
    format!(
        "{}\n    \"{key}\": {value}{comma}{}",
        &text[..open.end],
        &text[open.end..]
    )
}

/// 最外层这一项的值在哪。写了几次时以最后一个为准，和 VS Code 一样
fn member(text: &str, key: &str) -> Option<Range<usize>> {
    let name = Value::from(key).to_string();
    let mut found = None;
    let mut depth = 0;
    let mut all = tokens(text).peekable();
    while let Some(token) = all.next() {
        match &text[token.clone()] {
            "{" | "[" => depth += 1,
            "}" | "]" => depth -= 1,
            word if depth == 1 && word == name => {
                if all.next_if(|next| &text[next.clone()] == ":").is_none() {
                    continue;
                }
                let Some(first) = all.next() else { break };
                let mut end = first.end;
                let mut inside = i32::from(["{", "["].contains(&&text[first.clone()]));
                while inside > 0 {
                    let Some(next) = all.next() else { return found };
                    match &text[next.clone()] {
                        "{" | "[" => inside += 1,
                        "}" | "]" => inside -= 1,
                        _ => {}
                    }
                    end = next.end;
                }
                found = Some(first.start..end);
            }
            _ => {}
        }
    }
    found
}

/// 带注释的 JSON 里的一个个词，跳过空白和注释
fn tokens(text: &str) -> impl Iterator<Item = Range<usize>> + '_ {
    let bytes = text.as_bytes();
    let mut at = if text.starts_with('\u{feff}') { 3 } else { 0 };
    std::iter::from_fn(move || {
        loop {
            let rest = &bytes[at..];
            let first = *rest.first()?;
            if first.is_ascii_whitespace() {
                at += 1;
            } else if rest.starts_with(b"//") {
                at += rest.iter().position(|b| *b == b'\n').unwrap_or(rest.len());
            } else if rest.starts_with(b"/*") {
                let end = rest[2..].windows(2).position(|pair| pair == b"*/");
                at += end.map_or(rest.len(), |end| end + 4);
            } else {
                let start = at;
                at += match first {
                    b'"' => {
                        let mut end = 1;
                        while end < rest.len() && rest[end] != b'"' {
                            end += if rest[end] == b'\\' { 2 } else { 1 };
                        }
                        (end + 1).min(rest.len())
                    }
                    b'{' | b'}' | b'[' | b']' | b':' | b',' => 1,
                    _ => rest
                        .iter()
                        .position(|b| b.is_ascii_whitespace() || b"{}[]:,\"/".contains(b))
                        .unwrap_or(rest.len())
                        .max(1),
                };
                return Some(start..at);
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Temp(PathBuf);

    impl Temp {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("ioswitch-vscode-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn file(&self, path: &str) -> PathBuf {
            let path = self.0.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, "").unwrap();
            path
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// 安装目录和里面的 bin 哪个在 PATH 里都行；别的编辑器装的 `code` 排在前面时不管
    #[test]
    fn one_variable_is_set_and_the_rest_stays() {
        let set = |text: &str| set_variable(text, "A", r"C:\x");
        let read = |text: &str| serde_json::from_str::<Value>(text).unwrap();
        for (text, wanted) in [
            ("", r#"{"env":{"A":"C:\\x"}}"#),
            (r#"{"b":1}"#, r#"{"b":1,"env":{"A":"C:\\x"}}"#),
            (
                r#"{"env":{"A":"旧","B":"2"}}"#,
                r#"{"env":{"A":"C:\\x","B":"2"}}"#,
            ),
        ] {
            let done = set(text).unwrap();
            assert_eq!(read(&done), read(wanted), "{text}");
            assert_eq!(set(&done).unwrap(), done);
        }
        assert_eq!(set("[]"), None);
        assert_eq!(set(r#"{"env":1}"#), None);
    }

    #[test]
    fn only_the_users_vscode_is_wrapped() {
        let temp = Temp::new("find");
        let [own, code, cursor, local] =
            ["own", "vs code", "cursor", "local"].map(|name| temp.0.join(name));
        temp.file(r"own\code.exe");
        temp.file(r"vs code\Code.exe");
        let script = temp.file(r"vs code\bin\code.cmd");
        temp.file(r"cursor\Cursor.exe");
        temp.file(r"cursor\bin\code.cmd");
        let search = |dirs: &[&Path]| {
            let path = std::env::join_paths(dirs).unwrap();
            find(&path, local.as_os_str(), &own)
        };
        let (bin, other) = (code.join("bin"), cursor.join("bin"));
        assert!(quiet(&["--install-extension=x".into()]) && !quiet(&[".".into()]));
        assert_eq!(search(&[&own, &bin]), Some(script.clone()));
        assert_eq!(search(&[&own, &code, &bin]), Some(script.clone()));
        assert_eq!(search(&[&own, &other, &bin]), None);
        assert_eq!(search(&[&own]), None);
        let usual = temp.file(r"local\Programs\Microsoft VS Code\bin\code.cmd");
        assert_eq!(search(&[&own]), Some(usual));
    }

    #[test]
    fn some_commands_are_left_alone() {
        let args = |items: &[&str]| items.iter().map(Into::into).collect::<Vec<OsString>>();
        for left in [
            &["tunnel", "--name", "x"][..],
            &[".", "--user-data-dir", "x"],
            &["--user-data-dir=x"],
        ] {
            assert!(untouched(&args(left)), "{left:?}");
        }
        for changed in [&["."][..], &[], &["-r", "tunnel"], &["--diff", "a", "b"]] {
            assert!(!untouched(&args(changed)), "{changed:?}");
        }
    }

    /// 注释、缩进和别的设置原样留着，只看最外层
    #[test]
    fn settings_keep_their_comments() {
        let text = "{\n  // \"http.proxy\": \"no\",\n  \"a\": {\"http.proxy\": \"inner\"},\n  /* } */ \"http.proxy\" : \"http://127.0.0.1:7897\", // 旧的\n  \"b\": [1, {\"c\": \"}\"}],\n}\n";
        let new = set(text, "http.proxy", "\"x\"");
        assert_eq!(new, text.replace("\"http://127.0.0.1:7897\"", "\"x\""));
        assert_eq!(text[member(text, "b").unwrap()], *"[1, {\"c\": \"}\"}]");
        assert_eq!(
            set("// 头\n{\"a\": 1}", "b", "2"),
            "// 头\n{\n    \"b\": 2,\"a\": 1}"
        );
        for empty in ["", "{}", "{ // 空\n}"] {
            assert_eq!(get(&set(empty, "b", "\"2\""), "b").as_deref(), Some("2"));
        }
        // 没写完的文件也不能出错
        for broken in [
            "{\"b\"",
            "{\"b\":",
            "{\"b\": [",
            "{\"b\": \"x",
            "/*",
            "\"\\",
        ] {
            let _ = set(broken, "b", "1");
        }
    }

    #[test]
    fn claude_plugin_runs_through_the_wrapper() {
        let own = r#"{"claudeCode.environmentVariables": [{"name": "A", "value": "1"}, {"name": "https_proxy", "value": "x"}, {"name": "CLAUDE_CONFIG_DIR", "value": "x"}], "b": 1 // 我的
}"#;
        let new = plugins(own, Path::new(r"C:\a b\claude.exe"));
        assert_eq!(
            get(&new, "claudeCode.claudeProcessWrapper").as_deref(),
            Some(r"C:\a b\claude.exe")
        );
        assert!(new.contains(r#"[{"name":"A","value":"1"}]"#), "{new}");
        assert!(new.contains("// 我的"));
        assert_eq!(plugins(&new, Path::new(r"C:\a b\claude.exe")), new);
    }

    #[test]
    fn lists_in_settings_are_extended_once() {
        let first = include("", "x", "a").unwrap();
        assert_eq!(include(&first, "x", "a").as_ref(), Some(&first));
        let both = include("{\"y\": 1, \"x\": [\"b\"]}", "x", "a").unwrap();
        assert_eq!(both, "{\"y\": 1, \"x\": [\"b\",\"a\"]}");
        for broken in ["{", "[]", "{\"x\": 1}"] {
            assert_eq!(include(broken, "x", "a"), None, "{broken}");
        }
    }

    #[test]
    fn title_follows_the_node() {
        let title = |text: &str| get(text, "window.title").unwrap();
        let first = adjust("", "", "US01", 7890);
        assert_eq!(title(&first), format!("US01 {TITLE}"));
        assert_eq!(
            get(&first, "http.proxy").as_deref(),
            Some("http://127.0.0.1:7890")
        );
        let ignored: Vec<String> =
            serde_json::from_str(&first[member(&first, "settingsSync.ignoredSettings").unwrap()])
                .unwrap();
        assert_eq!(ignored, ["window.title"]);
        assert_eq!(adjust(&first, "US01", "US01", 7890), first, "越加越多");
        let next = adjust(&first, "US01", "JP02", 7891);
        assert_eq!(title(&next), format!("JP02 {TITLE}"));
        // 用户自己的标题也只加前缀，已有的不同步名单接着用
        let own =
            r#"{"window.title": "我的 \"${rootName}\"", "settingsSync.ignoredSettings": ["a"]}"#;
        let own = adjust(own, "", "US01", 7890);
        assert_eq!(title(&own), "US01 我的 \"${rootName}\"");
        assert!(own.contains(r#"["window.title", "a"]"#), "{own}");
    }

    /// 两种自带的 PowerShell 都加，用户自己配过的不动；VS Code 更新后换成新的脚本位置
    #[test]
    fn terminals_show_the_node() {
        let key = "terminal.integrated.profiles.windows";
        let read = |text: &str| -> Value {
            serde_json::from_str(&text[member(text, key).unwrap()]).unwrap()
        };
        let first = profiles("{}", Some(Path::new(r"C:\it's\1.ps1")));
        for (name, kind, program) in POWERSHELLS {
            let profile = &read(&first)[name];
            assert_eq!(profile[kind], program);
            let script = profile["args"][2].as_str().unwrap();
            assert!(script.contains(r". 'C:\it''s\1.ps1'"), "{script}");
        }
        let next = profiles(&first, Some(Path::new(r"C:\2.ps1")));
        assert!(next.contains("2.ps1") && !next.contains("1.ps1"), "{next}");
        let own = format!(
            r#"{{"{key}": {{"PowerShell": {{"path": "x.exe"}}, "我的": {{"path": "y.exe"}}}}}}"#
        );
        let own = read(&profiles(&own, None));
        assert_eq!(own["PowerShell"], serde_json::json!({"path": "x.exe"}));
        assert_eq!(own["我的"], serde_json::json!({"path": "y.exe"}));
        assert!(own["Windows PowerShell"]["args"].is_array());

        let [_, cmd, bash] = prompts("US01", "", " a; b ");
        assert_eq!(cmd.1, "US01 $P$G");
        assert!(bash.1.ends_with("esac; a; b"), "{}", bash.1);
        assert_eq!(prompts("US01", "US01 $P$G", "")[1].1, "US01 $P$G");
    }

    #[test]
    fn integration_script_follows_the_version() {
        let temp = Temp::new("integration");
        let code = temp.file(r"bin\code.cmd");
        let script = temp.file(
            r"abc\resources\app\out\vs\workbench\contrib\terminal\common\scripts\shellIntegration.ps1",
        );
        fs::write(
            &code,
            "set X=1\r\n\"%~dp0..\\Code.exe\" \"%~dp0..\\abc\\resources\\app\\out\\cli.js\" %*\r\n",
        )
        .unwrap();
        assert_eq!(
            integration(&code).unwrap().canonicalize().unwrap(),
            script.canonicalize().unwrap()
        );
        fs::write(&code, "@echo").unwrap();
        assert_eq!(integration(&code), None);
    }

    /// 第一次复制用户平时的设置，之后用户在这里改的不再覆盖
    #[test]
    fn settings_are_copied_only_once() {
        let temp = Temp::new("copy");
        let (usual, data) = (temp.0.join("usual"), temp.0.join("data"));
        temp.file(r"usual\snippets\a.json");
        fs::write(usual.join("settings.json"), "{\"editor.fontSize\": 15}").unwrap();
        fs::write(usual.join("keybindings.json"), "[]").unwrap();
        let line = |node: &str, port| Record {
            port,
            node: node.into(),
            accounts: vec![(Tool::Codex, Account::default())],
            plain: false,
        };
        let claude = Path::new(r"C:\cli\claude\claude.exe");
        prepare(&data, &usual, &line("US01", 7890), None, claude).unwrap();
        let settings = data.join(r"User\settings.json");
        let read = || fs::read_to_string(&settings).unwrap();
        assert!(read().contains("\"editor.fontSize\": 15"));
        assert!(data.join(r"User\keybindings.json").is_file());
        assert!(data.join(r"User\snippets\a.json").is_file());
        assert_eq!(
            fs::read_to_string(usual.join("settings.json")).unwrap(),
            "{\"editor.fontSize\": 15}",
            "平时用的不能改"
        );
        let revive = get(
            &read(),
            "terminal.integrated.persistentSessionReviveProcess",
        );
        assert_eq!(revive.as_deref(), Some("never"));
        assert_eq!(record(&data), line("US01", 7890));

        fs::write(&settings, read().replace("15", "20")).unwrap();
        prepare(&data, &usual, &line("JP02", 7891), None, claude).unwrap();
        assert!(read().contains("\"editor.fontSize\": 20"));
        assert!(get(&read(), "window.title").unwrap().starts_with("JP02 $"));
        assert_eq!(record(&data).port, 7891);
        // 平时没用过 VS Code 的也能开
        let (new, none) = (temp.0.join("new"), temp.0.join("none"));
        prepare(&new, &none, &line("US01", 7890), None, claude).unwrap();
        assert!(!plugged(Tool::Codex, temp.0.as_os_str()));
        temp.file(r".vscode\extensions\openai.chatgpt-0.5.1-win32-x64\package.json");
        assert!(
            plugged(Tool::Codex, temp.0.as_os_str()) && !plugged(Tool::Agy, temp.0.as_os_str())
        );
    }
}
