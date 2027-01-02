//! 三种 Shell 的启动脚本。受管终端和普通连接共用：
//!
//! 1. 先挡住 Ctrl+C，再按 Shell 原生的顺序读用户的启动脚本，只读一次，不改用户文件。
//! 2. 第一次复核：检查程序报告脚本执行后的代理设置，等待方提醒冲突。
//! 3. 在当前 Shell 修正代理、回到目标目录、给提示符加标识。
//! 4. 第二次复核：等待方核对代理设置并做最终确认，放行后才进入交互提示符。
//!    复核失败或被中断时 Shell 直接退出，不留下可输入的提示符。
//!
//! 路径、节点标识这些数据经环境变量（[`crate::env::INTERNAL`]）传给脚本，
//! 脚本里只有固定的指令和端口号，不拼接外部输入。

use std::path::Path;

use crate::{
    account, commands,
    env::{
        self, CLAUDE_HOME, CLAUDE_LOGINS, CLEARED, CODEX_HOME, CODEX_LOGINS, CODEX_SQLITE, INTERNAL,
    },
    protocol::Shell,
    ssh, vscode,
};

/// PowerShell 原生加载用户配置的顺序
pub const POWERSHELL_PROFILES: [&str; 4] = [
    "$PROFILE.AllUsersAllHosts",
    "$PROFILE.AllUsersCurrentHost",
    "$PROFILE.CurrentUserAllHosts",
    "$PROFILE.CurrentUserCurrentHost",
];

/// 普通子 Shell 的提示符前缀
pub const PLAIN_BADGE: &str = "(IOSwitch)";

fn quoted_list(items: &[&str]) -> String {
    items
        .iter()
        .map(|item| format!("'{item}'"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// `IOSWITCH_TZ` 是它时，启动脚本清掉 `TZ`
const NO_TZ: &str = "-";

/// PowerShell 的引导脚本。`profiles` 是要依次加载的配置路径表达式，正式启动用
/// [`POWERSHELL_PROFILES`]
pub fn powershell_script(port: u16, profiles: &[&str]) -> String {
    let mut fix = format!(
        "    foreach ($__ioswitchName in @({})) {{ Remove-Item -LiteralPath \"Env:\\$__ioswitchName\" -ErrorAction Ignore }}\n",
        quoted_list(&CLEARED)
    );
    for (key, value) in env::targets(port) {
        fix.push_str(&format!("    $env:{key} = '{value}'\n"));
    }
    // Windows PowerShell 5.1 的 irm、iwr 和 .NET 类不读代理变量，默认直连，要在进程里设。
    // 读用户配置前后各设一次：配置里也会联网，还可能改掉它
    let web = format!(
        "if ($PSVersionTable.PSEdition -ne 'Core') {{ [Net.WebRequest]::DefaultWebProxy = [Net.WebProxy]::new('{}', $false, [string[]]@('^https?://(localhost|127\\.0\\.0\\.1)([:/]|$)')) }}\n",
        env::proxy_url(port)
    );
    fix.push_str("    ");
    fix.push_str(&web);
    // 用户配置可能又把别的 ssh 排到前面
    fix.push_str(&format!(
        "    if ($env:IOSWITCH_TZ -eq '{NO_TZ}') {{ Remove-Item Env:\\TZ -ErrorAction Ignore }} elseif ($env:IOSWITCH_TZ) {{ $env:TZ = $env:IOSWITCH_TZ }}\n"
    ));
    fix.push_str("    if ($env:IOSWITCH_LANG) { $env:LANG = $env:IOSWITCH_LANG }\n");
    fix.push_str(&format!(
        "    if ($env:IOSWITCH_CODEX) {{ $env:{CODEX_HOME} = $env:IOSWITCH_CODEX; foreach ($__ioswitchName in @('{CODEX_SQLITE}', {})) {{ Remove-Item -LiteralPath \"Env:\\$__ioswitchName\" -ErrorAction Ignore }} }}\n",
        quoted_list(&CODEX_LOGINS)
    ));
    fix.push_str(&format!(
        "    if ($env:IOSWITCH_CLAUDE) {{ $env:{CLAUDE_HOME} = $env:IOSWITCH_CLAUDE; foreach ($__ioswitchName in @({})) {{ Remove-Item -LiteralPath \"Env:\\$__ioswitchName\" -ErrorAction Ignore }} }}\n",
        quoted_list(&CLAUDE_LOGINS)
    ));
    fix.push_str("    if ($env:IOSWITCH_SSH -and -not $env:PATH.StartsWith(\"$env:IOSWITCH_SSH;\")) { $env:PATH = \"$env:IOSWITCH_SSH;$env:PATH\" }\n");
    format!(
        r#"{web}Write-Host "$(if ($PSVersionTable.PSEdition -eq 'Core') {{ 'PowerShell' }} else {{ 'Windows PowerShell' }}) $($PSVersionTable.PSVersion)"
$global:__ioswitchCtrlC = $null
try {{ $global:__ioswitchCtrlC = [Console]::TreatControlCAsInput; [Console]::TreatControlCAsInput = $true }} catch {{ }}
foreach ($__ioswitchProfile in @({profiles})) {{
    if ($__ioswitchProfile -and (Test-Path -LiteralPath $__ioswitchProfile -PathType Leaf)) {{
        try {{ . $__ioswitchProfile }} catch {{ [Console]::Error.WriteLine("$($__ioswitchProfile): $_") }}
    }}
}}
Remove-Variable __ioswitchProfile -ErrorAction Ignore
$global:__ioswitchOk = $false
try {{
    & $env:IOSWITCH_CHECK __check profile
    if ($LASTEXITCODE -ne 0) {{ throw 'ioswitch' }}
{fix}    if ($env:IOSWITCH_CWD) {{ Set-Location -LiteralPath $env:IOSWITCH_CWD }}
    if ($env:IOSWITCH_BADGE) {{
        $global:IoswitchBadge = $env:IOSWITCH_BADGE
        $global:IoswitchPrompt = $function:prompt
        function global:prompt {{ "$global:IoswitchBadge " + (& $global:IoswitchPrompt) }}
    }}
    & $env:IOSWITCH_CHECK __check final
    if ($LASTEXITCODE -ne 0) {{ throw 'ioswitch' }}
    $global:__ioswitchOk = $true
}} catch {{
}} finally {{
    foreach ($__ioswitchName in @({internal})) {{ Remove-Item -LiteralPath "Env:\$__ioswitchName" -ErrorAction Ignore }}
    try {{ if ($null -ne $global:__ioswitchCtrlC) {{ [Console]::TreatControlCAsInput = $global:__ioswitchCtrlC }} }} catch {{ }}
    if (-not $global:__ioswitchOk) {{ [Environment]::Exit(1) }}
    Remove-Variable __ioswitchCtrlC, __ioswitchOk, __ioswitchName -Scope Global -ErrorAction Ignore
}}
"#,
        profiles = profiles.join(", "),
        internal = quoted_list(&INTERNAL),
    )
}

pub fn powershell_args(port: u16) -> Vec<String> {
    vec![
        "-NoLogo".into(),
        "-NoProfile".into(),
        "-NoExit".into(),
        "-EncodedCommand".into(),
        encode_command(&powershell_script(port, &POWERSHELL_PROFILES)),
    ]
}

/// Cmd 的 `/k` 命令，原样接在命令行后面，不能再加引号。全是 ASCII 指令，
/// 路径和标识经环境变量展开。Cmd 先执行 AutoRun，再解析这一行。
/// 开头先换成短标题，检查程序前面不加 `call`：标题到 255 个字左右，Cmd 会在提示符前报
/// `Not enough memory resources...`。窗口助手的命令行就是原来的标题，本来就长，
/// `call` 还会把要运行的命令接在标题后面，不改回去。
/// 没有标识时不改提示符：值为空的变量 Cmd 当作没定义，`%IOSWITCH_BADGE%` 会原样显示
pub fn cmd_line(port: u16, badge: bool) -> String {
    let mut parts = vec![
        "title Cmd".to_string(),
        r#""%IOSWITCH_CHECK%" __check profile || exit 1"#.into(),
    ];
    parts.extend(CLEARED.iter().map(|name| format!("set \"{name}=\"")));
    parts.extend(
        env::targets(port)
            .into_iter()
            .map(|(key, value)| format!("set \"{key}={value}\"")),
    );
    parts.push(r#"(if defined IOSWITCH_TZ set "TZ=%IOSWITCH_TZ%")"#.into());
    parts.push(format!(r#"(if "%IOSWITCH_TZ%"=="{NO_TZ}" set "TZ=")"#));
    parts.push(r#"(if defined IOSWITCH_LANG set "LANG=%IOSWITCH_LANG%")"#.into());
    let clear = |names: &[&str]| -> String {
        let all = names.iter().map(|name| format!(r#" & set "{name}=""#));
        all.collect()
    };
    parts.push(format!(
        r#"(if defined IOSWITCH_CODEX set "{CODEX_HOME}=%IOSWITCH_CODEX%" & set "{CODEX_SQLITE}="{})"#,
        clear(&CODEX_LOGINS)
    ));
    parts.push(format!(
        r#"(if defined IOSWITCH_CLAUDE set "{CLAUDE_HOME}=%IOSWITCH_CLAUDE%"{})"#,
        clear(&CLAUDE_LOGINS)
    ));
    parts.push(r#"(if defined IOSWITCH_CWD cd /d "%IOSWITCH_CWD%")"#.into());
    if badge {
        // 用带引号的 set：prompt 命令会把 & 前的空格也算进提示符
        parts.push(r#"set "PROMPT=%IOSWITCH_BADGE% %PROMPT%""#.into());
    }
    parts.push(r#""%IOSWITCH_CHECK%" __check final || exit 1"#.into());
    parts.extend(INTERNAL.iter().map(|name| format!("set \"{name}=\"")));
    format!("/k {}", parts.join(" & "))
}

/// Git Bash 的启动文件。
/// 按 Bash 登录顺序读用户配置：`/etc/profile`，再读第一个可读的登录文件，都没有才读 `.bashrc`。
/// Git 可能在读 `/etc/profile` 时才生成 `.bash_profile`。
/// `/etc/profile` 把自带的 ssh 排到 PATH 最前，读完就换回来，用户配置里的 ssh 也走档案。
/// 默认的 PS1 用 `\n` 分成几行，标识加在最后一行，也就是输入命令的那行
pub fn bash_rc(port: u16) -> String {
    let exports = env::targets(port)
        .into_iter()
        .map(|(key, value)| format!("{key}='{value}'"))
        .collect::<Vec<_>>()
        .join(" ");
    format!(
        r#"echo "GNU bash ${{BASH_VERSION%%(*}}"
__ioswitch_int="$(trap -p INT)"
trap '' INT
__ioswitch_path() {{ case $PATH in "$IOSWITCH_SSH":*) ;; *) PATH="$IOSWITCH_SSH:$PATH" ;; esac; }}
[ -f /etc/profile ] && . /etc/profile
__ioswitch_path
if [ -r ~/.bash_profile ]; then . ~/.bash_profile
elif [ -r ~/.bash_login ]; then . ~/.bash_login
elif [ -r ~/.profile ]; then . ~/.profile
elif [ -r ~/.bashrc ]; then . ~/.bashrc
fi
"$IOSWITCH_CHECK" __check profile || exit 1
unset {names}
export {exports}
[ -n "$IOSWITCH_TZ" ] && export TZ="$IOSWITCH_TZ"
[ "$IOSWITCH_TZ" = "{NO_TZ}" ] && unset TZ
[ -n "$IOSWITCH_LANG" ] && export LANG="$IOSWITCH_LANG"
[ -n "$IOSWITCH_CODEX" ] && export {CODEX_HOME}="$IOSWITCH_CODEX" && unset {CODEX_SQLITE} {codex_logins}
[ -n "$IOSWITCH_CLAUDE" ] && export {CLAUDE_HOME}="$IOSWITCH_CLAUDE" && unset {logins}
__ioswitch_path
unset -f __ioswitch_path
[ -n "$IOSWITCH_CWD" ] && cd "$IOSWITCH_CWD"
if [ -n "$IOSWITCH_BADGE" ]; then
__ioswitch_nl='\n'
case "$PS1" in
*"$__ioswitch_nl"*) PS1="${{PS1%"$__ioswitch_nl"*}}$__ioswitch_nl$IOSWITCH_BADGE ${{PS1##*"$__ioswitch_nl"}}" ;;
*) PS1="$IOSWITCH_BADGE $PS1" ;;
esac
unset __ioswitch_nl
fi
"$IOSWITCH_CHECK" __check final || exit 1
[ -n "$IOSWITCH_RC" ] && rm -f "$IOSWITCH_RC"
unset {internal}
if [ "$(trap -p INT)" = "trap -- '' SIGINT" ]; then
    trap - INT
    [ -n "$__ioswitch_int" ] && eval "$__ioswitch_int"
fi
unset __ioswitch_int
"#,
        logins = CLAUDE_LOGINS.join(" "),
        codex_logins = CODEX_LOGINS.join(" "),
        names = env::all_names().join(" "),
        internal = INTERNAL.join(" "),
    )
}

pub fn bash_args(rc: &Path) -> Vec<String> {
    vec!["--rcfile".into(), unix_path(rc), "-i".into()]
}

/// 启动脚本要用的内部变量。`check` 是检查程序，`report` 是本次启动的管道，
/// `badge` 加在提示符前面
pub fn extra(
    shell: Shell,
    check: &Path,
    report: &str,
    ticket: &str,
    badge: &str,
    cwd: Option<&Path>,
    rc: Option<&Path>,
) -> Vec<(String, String)> {
    let path = |path: &Path| match shell {
        Shell::Bash => unix_path(path),
        _ => path.to_string_lossy().into_owned(),
    };
    let ssh = ssh::dir(check);
    let mut extra = vec![
        ("IOSWITCH_CHECK".to_string(), path(check)),
        (
            "IOSWITCH_SSH".into(),
            match shell {
                Shell::Bash => ssh::msys_path(&ssh),
                _ => path(&ssh),
            },
        ),
        ("IOSWITCH_REPORT".into(), report.into()),
        ("IOSWITCH_TICKET".into(), ticket.into()),
        ("IOSWITCH_BADGE".into(), badge.into()),
    ];
    if let Some(cwd) = cwd {
        extra.push(("IOSWITCH_CWD".into(), path(cwd)));
    }
    if let Some(rc) = rc {
        extra.push(("IOSWITCH_RC".into(), path(rc)));
    }
    extra
}

/// 交互式 Shell 带上启动脚本后的命令行和要设的变量
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Launch {
    pub args: Vec<String>,
    pub raw: Option<String>,
    pub extra: Vec<(String, String)>,
    /// Git Bash 的启动文件：路径和内容。用完由脚本自己删，失败时由等待方删
    pub rc: Option<(std::path::PathBuf, String)>,
}

/// `LANG` 的写法，`en-US` 是 `en_US.UTF-8`
pub fn lang(language: &str) -> String {
    format!("{}.UTF-8", language.replace('-', "_"))
}

/// 本次启动的上下文
pub struct Context<'a> {
    pub port: u16,
    /// 检查程序，也就是 ioswitch.exe
    pub check: &'a Path,
    pub report: &'a str,
    pub ticket: &'a str,
    pub badge: &'a str,
    pub cwd: Option<&'a Path>,
    /// `TZ` 设成什么，例如 `Asia/Tokyo`，空的是清掉。没有时不改用户的
    pub zone: Option<&'a str>,
    /// 节点所在国家的语言，例如 `en-US`。不知道时不改用户的 `LANG`
    pub language: Option<&'a str>,
    /// 默认 CLI 账号的 Codex 数据目录
    pub codex: Option<&'a Path>,
    /// 默认 CLI 账号的 Claude Code 数据目录
    pub claude: Option<&'a Path>,
    /// 见 [`crate::commands`]
    pub later: Option<&'a Path>,
    /// 放 Git Bash 启动文件的目录
    pub temp: &'a Path,
}

pub fn launch(shell: Shell, context: &Context) -> Launch {
    let rc = (shell == Shell::Bash).then(|| {
        (
            context.temp.join(format!("ioswitch-{}.sh", context.ticket)),
            bash_rc(context.port),
        )
    });
    let mut extra = extra(
        shell,
        context.check,
        context.report,
        context.ticket,
        context.badge,
        context.cwd,
        rc.as_ref().map(|(path, _)| path.as_path()),
    );
    if let Some(zone) = context.zone {
        // 用户的启动脚本可能又改了 TZ，由启动脚本再设一次
        extra.push(("TZ".into(), zone.into()));
        let script = if zone.is_empty() { NO_TZ } else { zone };
        extra.push(("IOSWITCH_TZ".into(), script.into()));
    }
    if let Some(language) = context.language {
        let language = lang(language);
        extra.push(("LANG".into(), language.clone()));
        extra.push(("IOSWITCH_LANG".into(), language));
    }
    if let Some(codex) = context.codex {
        // 同上。codex 是 Windows 程序，Git Bash 里也用 Windows 的写法
        let codex = codex.to_string_lossy().into_owned();
        extra.push((CODEX_HOME.into(), codex.clone()));
        extra.push(("IOSWITCH_CODEX".into(), codex));
    }
    if let Some(claude) = context.claude {
        let claude = claude.to_string_lossy().into_owned();
        extra.push((CLAUDE_HOME.into(), claude.clone()));
        extra.push(("IOSWITCH_CLAUDE".into(), claude));
    }
    if !context.badge.is_empty() {
        // 提示符用的那个会删掉，这个一直留着
        extra.push((vscode::NODE.into(), context.badge.into()));
    }
    // 也是随机的，正好用来区分终端
    extra.push((account::TERMINAL.into(), context.ticket.into()));
    if let Some(later) = context.later {
        extra.push((commands::LATER.into(), later.to_string_lossy().into_owned()));
    }
    let (args, raw) = match shell {
        Shell::PowerShell => (powershell_args(context.port), None),
        Shell::Cmd => (
            vec![],
            Some(cmd_line(context.port, !context.badge.is_empty())),
        ),
        Shell::Bash => (
            bash_args(
                &rc.as_ref()
                    .map(|(path, _)| path.clone())
                    .unwrap_or_default(),
            ),
            None,
        ),
    };
    Launch {
        args,
        raw,
        extra,
        rc,
    }
}

/// 在构造好的环境上加启动脚本的变量。Cmd 没有设过提示符时补上默认值，
/// 启动脚本在它前面加标识
pub fn finish_env(
    shell: Shell,
    env: &mut Vec<(std::ffi::OsString, std::ffi::OsString)>,
    extra: &[(String, String)],
) {
    if shell == Shell::Cmd
        && !env
            .iter()
            .any(|(key, _)| key.to_string_lossy().eq_ignore_ascii_case("PROMPT"))
    {
        env.push(("PROMPT".into(), "$P$G".into()));
    }
    env::overlay(env, extra);
    // 用户配置又改了 PATH 时，启动脚本把 cli/ssh 和它后面的几个一起放回最前面
    let others: Vec<_> = env
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case("PATH"))
        .into_iter()
        .flat_map(|(_, path)| std::env::split_paths(path).skip(1))
        .take_while(|dir| commands::NAMES.iter().any(|name| dir.ends_with(name)))
        .collect();
    let front = env.iter_mut().find(|(key, _)| key == "IOSWITCH_SSH");
    let Some((_, front)) = front else {
        return;
    };
    for dir in others {
        match shell {
            Shell::Bash => front.push(format!(":{}", ssh::msys_path(&dir))),
            _ => {
                front.push(";");
                front.push(dir);
            }
        }
    }
}

/// Git Bash 认得 `C:/Users` 这种写法
pub fn unix_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// PowerShell 的 -EncodedCommand：UTF-16LE 再 Base64。
/// 不用明文是因为 wt.exe 会把分号当成自己的命令分隔符
pub fn encode_command(script: &str) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, byte)| n | u32::from(*byte) << (16 - 8 * i));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(TABLE[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// 带了 `-Command`、`/c`、`-c` 这类参数的 Shell 只执行一条命令，不进入交互，不加启动脚本
pub fn scripted(shell: Shell, args: &[String]) -> bool {
    let flags: &[&str] = match shell {
        Shell::PowerShell => &["-command", "-c", "-encodedcommand", "-file", "-f"],
        Shell::Cmd => &["/c", "/k"],
        Shell::Bash => &["-c"],
    };
    args.iter()
        .any(|arg| flags.contains(&arg.to_lowercase().as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_is_utf16_base64() {
        assert_eq!(encode_command("ab"), "YQBiAA==");
        assert_eq!(encode_command("a"), "YQA=");
        assert_eq!(encode_command("终"), "yH4=");
    }

    #[test]
    fn scripts_only_embed_the_port() {
        let cmd = cmd_line(7890, true);
        assert!(cmd.is_ascii());
        // `/k` 后面第一个字符是引号时，Cmd 会把它去掉
        assert!(cmd.starts_with("/k title Cmd & "));
        assert!(cmd.contains(r#"set "http_proxy=http://127.0.0.1:7890""#));
        let ps = powershell_script(7890, &POWERSHELL_PROFILES);
        assert!(ps.contains("$env:https_proxy = 'http://127.0.0.1:7890'"));
        assert!(ps.contains("$PROFILE.CurrentUserCurrentHost"));
        assert_eq!(ps.matches("::DefaultWebProxy = ").count(), 2);
        assert!(ps.contains(r"(localhost|127\.0\.0\.1)"));
        let bash = bash_rc(7890);
        assert!(bash.contains("export http_proxy='http://127.0.0.1:7890'"));
        assert!(bash.contains(" ALL_PROXY "));
        for script in [cmd, ps, bash] {
            assert!(script.contains("IOSWITCH_TZ") && script.contains("IOSWITCH_LANG"));
            assert!(script.contains("IOSWITCH_CODEX") && script.contains("IOSWITCH_CLAUDE"));
            assert!(script.contains("ANTHROPIC_API_KEY") && script.contains("CODEX_ACCESS_TOKEN"));
        }
    }

    #[test]
    fn extra_uses_unix_paths_for_bash() {
        let extra = extra(
            Shell::Bash,
            Path::new(r"C:\a b\ioswitch.exe"),
            r"\\.\pipe\x",
            "t",
            "US01",
            Some(Path::new(r"D:\工作")),
            None,
        );
        assert!(extra.contains(&("IOSWITCH_CHECK".into(), "C:/a b/ioswitch.exe".into())));
        assert!(extra.contains(&("IOSWITCH_CWD".into(), "D:/工作".into())));
        assert!(extra.contains(&("IOSWITCH_SSH".into(), "/c/a b/ssh".into())));
        assert!(extra.contains(&("IOSWITCH_REPORT".into(), r"\\.\pipe\x".into())));
    }

    #[test]
    fn scripted_shells_are_detected() {
        let args = |items: &[&str]| items.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert!(scripted(
            Shell::PowerShell,
            &args(&["-NoProfile", "-Command", "x"])
        ));
        assert!(!scripted(Shell::PowerShell, &args(&["-NoLogo", "-NoExit"])));
        assert!(scripted(Shell::Cmd, &args(&["/C", "dir"])));
        assert!(scripted(Shell::Bash, &args(&["-c", "ls"])));
    }

    #[test]
    fn startup_scripts_keep_claude_in_front_too() {
        let env = |path: &str, shell| {
            let mut env = vec![("Path".into(), path.into())];
            finish_env(shell, &mut env, &[("IOSWITCH_SSH".into(), "S".into())]);
            env.pop().unwrap().1
        };
        let path = r"C:\cli\ssh;C:\cli\claude;C:\bin";
        assert_eq!(env(path, Shell::PowerShell), r"S;C:\cli\claude");
        assert_eq!(env(path, Shell::Bash), "S:/c/cli/claude");
        assert_eq!(env(r"C:\cli\ssh;C:\bin", Shell::Bash), "S");
        let all = r"C:\cli\ssh;C:\cli\claude;C:\cli\codex;C:\cli\agy;C:\cli\code;C:\bin";
        assert_eq!(
            env(all, Shell::Cmd),
            r"S;C:\cli\claude;C:\cli\codex;C:\cli\agy;C:\cli\code"
        );
        assert_eq!(
            env(r"C:\cli\ssh;C:\cli\codex;C:\bin", Shell::Bash),
            "S:/c/cli/codex"
        );
    }

    /// 没有节点标识时提示符原样保留，不露出变量名，也不多出空格
    #[test]
    fn no_badge_leaves_the_prompt_alone() {
        assert!(cmd_line(7890, true).contains("%IOSWITCH_BADGE%"));
        assert!(!cmd_line(7890, false).contains("IOSWITCH_BADGE%"));
        assert!(!cmd_line(7890, false).contains("PROMPT="));
        assert!(powershell_script(7890, &POWERSHELL_PROFILES).contains("if ($env:IOSWITCH_BADGE)"));
        assert!(bash_rc(7890).contains(r#"if [ -n "$IOSWITCH_BADGE" ]"#));
    }
}
