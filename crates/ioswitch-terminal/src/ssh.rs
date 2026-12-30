//! 让 IOSwitch 启动的 SSH 走档案代理。
//!
//! ssh 不读代理变量，只认自己的 ProxyCommand。`cli/ssh` 里放了同名的 ssh、scp、sftp，
//! 排在 PATH 最前，算好参数后再启动用户原来的程序。用户的 SSH 和 Git 配置都不改。
//! 这里只算参数，不启动进程；命令行的 `ssh` 模块负责执行。

use std::{
    ffi::{OsStr, OsString},
    net::{IpAddr, Ipv4Addr},
    path::{Path, PathBuf},
};

use crate::lan::is_lan;

/// `cli/ssh` 里替换的程序
pub const NAMES: [&str; 3] = ["ssh", "scp", "sftp"];
/// 非交互 Bash 启动时读的文件
pub const BASH_ENV: &str = "bash-env";
/// 第一个参数是它时，由 Git 启动，要接着用用户给 Git 指定的 ssh
pub const GIT: &str = "__git";
/// 只算参数，输出给 `cli/ssh` 里的脚本
pub const PLAN: &str = "__plan";
/// 当 ProxyCommand 用，经档案代理连到目标
pub const TUNNEL: &str = "__tunnel";

const GIT_SETTING: &str = "core.sshCommand";
/// 带值的 ssh 选项
const WITH_VALUE: &str = "BbcDEeFIiJLlmOoPpQRSWw";
/// 只把连接转给另一个代理的程序。ProxyCommand 用它们时换成档案代理，
/// 其他的（例如 `ssh -W`、cloudflared）有自己的用处，不动
const RELAYS: [&str; 6] = [
    "connect",
    "nc",
    "ncat",
    "netcat",
    "corkscrew",
    "proxytunnel",
];

/// `cli/ssh`，和 ioswitch.exe 放在一起
pub fn dir(cli: &Path) -> PathBuf {
    cli.with_file_name("ssh")
}

/// 是 `cli/ssh`
pub(crate) fn is_dir(dir: &Path) -> bool {
    dir.file_name().is_some_and(|name| name == "ssh")
        && dir.with_file_name("ioswitch.exe").is_file()
}

/// Git Bash 的 PATH 里用的写法：`C:\a` 写成 `/c/a`
pub fn msys_path(path: &Path) -> String {
    let path = path.to_string_lossy().replace('\\', "/");
    match path.split_once(":/") {
        Some((drive, rest)) if drive.len() == 1 => {
            format!("/{}/{rest}", drive.to_ascii_lowercase())
        }
        _ => path,
    }
}

/// 给 sh 用的单引号写法
pub fn sh_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// 写进 Git 配置的 `core.sshCommand`
pub fn git_command(dir: &Path) -> String {
    let ssh = dir.join("ssh").to_string_lossy().replace('\\', "/");
    format!("{} {GIT}", sh_quote(&ssh))
}

/// 在 [`crate::env::build`] 构造好的环境上接上 SSH。`dir` 是 `cli/ssh`，要接三处：
/// 直接敲的命令看 PATH；Git 总是先找自带的 ssh，看它的配置；
/// Git Bash 执行 `bash -c` 时把自带目录排到最前，靠 `BASH_ENV` 换回来
pub fn attach(env: &mut Vec<(OsString, OsString)>, dir: &Path) {
    let mut take = |name: &str| {
        let at = env
            .iter()
            .position(|(key, _)| key.to_string_lossy().eq_ignore_ascii_case(name))?;
        Some(env.remove(at))
    };
    let mut front = dir.as_os_str().to_owned();
    front.push(";");
    let (path_key, path) = take("PATH").unwrap_or_else(|| ("PATH".into(), OsString::new()));
    if !path
        .to_string_lossy()
        .starts_with(front.to_string_lossy().as_ref())
    {
        front.push(path);
    } else {
        front = path;
    }

    let bash = OsString::from(dir.join(BASH_ENV).to_string_lossy().replace('\\', "/"));
    let own = take("BASH_ENV").map(|(_, value)| value);

    let count = take("GIT_CONFIG_COUNT")
        .and_then(|(_, count)| count.to_string_lossy().trim().parse::<usize>().ok())
        .unwrap_or(0);
    let mut git: Vec<(OsString, OsString)> = (0..count)
        .filter_map(|index| {
            let key = take(&format!("GIT_CONFIG_KEY_{index}"));
            let value = take(&format!("GIT_CONFIG_VALUE_{index}"));
            Some((key?.1, value?.1))
        })
        .filter(|(key, _)| !key.to_string_lossy().eq_ignore_ascii_case(GIT_SETTING))
        .collect();
    git.push((GIT_SETTING.into(), git_command(dir).into()));

    env.push((path_key, front));
    // 用户自己的 BASH_ENV 由我们的文件接着读。再开一层时记着的是最早那个
    if let Some(own) = own.filter(|own| *own != bash) {
        env.push(("IOSWITCH_BASH_ENV".into(), own));
    }
    env.push(("BASH_ENV".into(), bash));
    env.push(("GIT_CONFIG_COUNT".into(), git.len().to_string().into()));
    for (index, (key, value)) in git.into_iter().enumerate() {
        env.push((format!("GIT_CONFIG_KEY_{index}").into(), key));
        env.push((format!("GIT_CONFIG_VALUE_{index}").into(), value));
    }
}

/// 程序名，去掉目录和 `.exe`，小写
fn stem(program: &str) -> String {
    let name = program.rsplit(['/', '\\']).next().unwrap_or_default();
    let name = name.to_ascii_lowercase();
    name.strip_suffix(".exe").unwrap_or(&name).to_string()
}

/// PATH 里除了 `skip` 和包装程序之外的目录
pub(crate) fn other_dirs(path: &OsStr, skip: &Path) -> impl Iterator<Item = PathBuf> {
    let skip = skip.canonicalize().ok();
    std::env::split_paths(path).filter(move |dir| {
        dir.is_absolute()
            && (skip.is_none() || dir.canonicalize().ok() != skip)
            && !crate::commands::is_own(dir)
    })
}

/// 用户原来会用的程序：PATH 里除了 `skip` 之外的第一个
pub fn find(name: &str, path: &OsStr, skip: &Path) -> Option<PathBuf> {
    other_dirs(path, skip)
        .map(|dir| dir.join(format!("{name}.exe")))
        .find(|program| program.is_file())
}

/// 用户给 Git 指定的 ssh：程序和参数。按 sh 的规则拆开，只展开主目录，
/// 用了别的 Shell 语法或者不是 ssh 时说明原因
pub fn git_program(command: &str, home: &str) -> Result<(String, Vec<String>), String> {
    let home = home.replace('\\', "/");
    let mut words = vec![];
    let mut word: Option<String> = None;
    let mut quote = None;
    let mut rest = command.trim();
    while let Some(c) = rest.chars().next() {
        let mut next = &rest[c.len_utf8()..];
        match (quote, c) {
            (Some(q), _) if c == q => quote = None,
            (Some('\''), _) => word.get_or_insert_default().push(c),
            (None, '\'' | '"') => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            (_, '\\') => {
                let escaped = next.chars().next().unwrap_or('\\');
                next = &next[escaped.len_utf8().min(next.len())..];
                if quote.is_some() && !matches!(escaped, '"' | '\\' | '$' | '`') {
                    word.get_or_insert_default().push('\\');
                }
                word.get_or_insert_default().push(escaped);
            }
            (_, '$') => {
                let after = ["{HOME}", "HOME"]
                    .iter()
                    .find_map(|name| next.strip_prefix(name))
                    .filter(|after| !after.starts_with(|c: char| c.is_alphanumeric() || c == '_'));
                next = after.ok_or_else(|| unsupported(command))?;
                word.get_or_insert_default().push_str(&home);
            }
            (_, '`') => return Err(unsupported(command)),
            (None, '~') if word.is_none() && next.starts_with('/') => word = Some(home.clone()),
            (None, '|' | '&' | ';' | '<' | '>' | '(' | ')') => return Err(unsupported(command)),
            (None, c) if c.is_whitespace() => words.extend(word.take()),
            _ => word.get_or_insert_default().push(c),
        }
        rest = next;
    }
    if quote.is_some() {
        return Err(unsupported(command));
    }
    words.extend(word);
    // sh 启动 Windows 程序时会把 /c/a 换成 C:/a，这里不经过 sh，自己换
    let mut words = words.into_iter().map(|word| match word.as_bytes() {
        [b'/', drive, b'/', ..] if drive.is_ascii_alphabetic() => {
            format!("{}:{}", drive.to_ascii_uppercase() as char, &word[2..])
        }
        _ => word,
    });
    match words.next() {
        Some(program) if stem(&program) == "ssh" => Ok((program, words.collect())),
        _ => Err(unsupported(command)),
    }
}

fn unsupported(command: &str) -> String {
    format!("Git 指定的 SSH 命令不能走档案代理，没有连接：{command}")
}

/// 环境里的 HTTP 代理地址，写成 `主机:端口`。SSH 和别的程序一样按代理变量联网，没设就不接管
pub fn proxy_address(value: &str) -> Result<Option<String>, String> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    let address = value.trim_end_matches('/');
    address
        .strip_prefix("http://")
        .filter(|address| {
            address
                .rsplit_once(':')
                .is_some_and(|(host, port)| !host.is_empty() && port.parse::<u16>().is_ok())
                && address
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || ".:-[]".contains(c))
        })
        .map(|address| Some(address.to_string()))
        .ok_or_else(|| "http_proxy 不是 SSH 能用的 HTTP 代理，没有连接".into())
}

/// 命令行里和代理有关的部分
#[derive(Debug, Default, PartialEq)]
struct Parsed {
    /// 去掉 `-J` 之后的参数。`-J` 和 ProxyCommand 同时出现时 ssh 会拒绝
    kept: Vec<OsString>,
    config: Option<String>,
    /// 命令里直接指定了 ProxyCommand，以它为准
    explicit: bool,
    /// 只查询信息，不联网
    offline: bool,
    /// `-G` 查生效配置
    config_eval: bool,
    /// `-V` 查版本
    version: bool,
}

/// Claude 桌面应用自带的进程内 SSH（ssh2）和连前 TCP 探测都会先执行 `ssh -G`。
/// 返回带拒绝 ProxyCommand 的配置：ssh2 走 `sock` 不建直连 TCP（含 127.0.0.1 端口映射），
/// 也不读用户私钥、不连 ssh-agent、不查 known_hosts。
/// 不输出 `user` 行：Claude 用临时配置传特殊用户名时会核对它，不匹配反而会退回裸主机直连。
pub const BLOCKED_CONFIG: &str = concat!(
    "identitiesonly yes\n",
    "identityagent none\n",
    "userknownhostsfile none\n",
    "globalknownhostsfile none\n",
    "stricthostkeychecking yes\n",
    "proxyjump none\n",
    "proxycommand printf 'IOSwitch：已拦下应用自带的 SSH，它会在那台机器上用真实 IP 登录账号\\n' >&2; exit 255\n",
);

/// 只看版本和配置，不联网
pub fn offline(args: &[OsString]) -> bool {
    parse(args).offline
}

/// 是查主机配置的 `ssh -G`。带 `-F NUL` / `-F /dev/null` 的只用于探测客户端能力，不算
pub fn config_eval(args: &[OsString]) -> bool {
    let parsed = parse(args);
    parsed.config_eval
        && !parsed.version
        && !parsed.config.as_deref().is_some_and(|path| {
            path.eq_ignore_ascii_case("nul") || path.eq_ignore_ascii_case("/dev/null")
        })
}

fn parse(args: &[OsString]) -> Parsed {
    let mut parsed = Parsed::default();
    let mut host = false;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        index += 1;
        let text = arg.to_string_lossy();
        if text == "--" || !text.starts_with('-') || text == "-" {
            parsed.kept.push(arg.clone());
            // 主机后面还可以有选项，再往后是远端命令
            if text != "--" && !host {
                host = true;
                continue;
            }
            parsed.kept.extend(args[index..].iter().cloned());
            break;
        }
        let mut flags = String::from("-");
        let mut value = None;
        for (at, flag) in text[1..].char_indices() {
            if !WITH_VALUE.contains(flag) {
                parsed.offline |= "GV".contains(flag);
                parsed.config_eval |= flag == 'G';
                parsed.version |= flag == 'V';
                flags.push(flag);
                continue;
            }
            let attached = &text[1 + at + flag.len_utf8()..];
            let separate = attached.is_empty();
            let content = if separate {
                index += 1;
                args.get(index - 1).cloned()
            } else {
                Some(attached.into())
            };
            let shown = content
                .as_ref()
                .map(|value| value.to_string_lossy().into_owned())
                .unwrap_or_default();
            match flag {
                'J' => break,
                'F' => parsed.config = Some(shown),
                'Q' => parsed.offline = true,
                'o' => {
                    let key = shown
                        .trim_start()
                        .split(|c: char| c == '=' || c.is_whitespace())
                        .next();
                    parsed.explicit |=
                        key.is_some_and(|key| key.eq_ignore_ascii_case("ProxyCommand"));
                }
                _ => {}
            }
            flags.push(flag);
            if separate {
                value = content;
            } else {
                flags.push_str(attached);
            }
            break;
        }
        if flags != "-" {
            parsed.kept.push(flags.into());
            parsed.kept.extend(value);
        }
    }
    parsed
}

/// `ssh -G` 输出里的一项，`none` 当作没有
fn setting<'a>(shown: &'a str, name: &str) -> Option<&'a str> {
    shown
        .lines()
        .find_map(|line| line.strip_prefix(name)?.strip_prefix(' '))
        .map(str::trim)
        .filter(|value| !value.is_empty() && *value != "none")
}

enum Place {
    /// 不经过档案，直接连
    Here,
    /// 局域网，要先信任。IPv6 的档案不支持，没有地址
    Lan(Option<Ipv4Addr>),
    Outside,
}

fn place(ip: IpAddr) -> Place {
    let ip = match ip {
        IpAddr::V6(ip) => ip.to_ipv4_mapped().map_or(IpAddr::V6(ip), Into::into),
        ip => ip,
    };
    match ip {
        ip if ip.is_loopback() => Place::Here,
        IpAddr::V4(ip) if is_lan(ip) => Place::Lan(Some(ip)),
        IpAddr::V6(ip) if ip.is_unique_local() || ip.is_unicast_link_local() => Place::Lan(None),
        _ => Place::Outside,
    }
}

/// 只在本机或局域网有意义的名字，要在本机解析。其他域名交给节点解析，不在本机查
fn is_local_name(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    !host.contains('.') || host.ends_with(".local") || host.ends_with(".home.arpa")
}

/// ProxyCommand 里的一个参数。ssh 会展开 `%`，Git 的 ssh 还会交给 sh 执行
fn command_word(word: &str) -> Result<String, String> {
    if word.contains(['"', '$', '`', '\n', '\r']) {
        return Err(format!("SSH 设置里有不支持的字符，没有连接：{word}"));
    }
    Ok(format!("\"{}\"", word.replace('%', "%%")))
}

/// 跳板机：`用户@主机:端口`，前面可能还有几跳，用逗号隔开。
/// 和 ssh 自己的做法一样，再启动一个 ssh 连到跳板机，由它转到目标
fn jump_command(ssh: &str, config: Option<&str>, jump: &str) -> Result<String, String> {
    let (before, last) = match jump.rsplit_once(',') {
        Some((before, last)) => (Some(before), last),
        None => (None, jump),
    };
    let (user, address) = match last.rsplit_once('@') {
        Some((user, address)) => (Some(user), address),
        None => (None, last),
    };
    let (host, port) = match address.strip_prefix('[').and_then(|x| x.split_once(']')) {
        Some((host, port)) => (host, port.strip_prefix(':')),
        None => match address.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (address, None),
        },
    };
    let mut command = command_word(ssh)?;
    let config = config.map(|config| config.replace('\\', "/"));
    for (flag, value) in [
        ("-F", config.as_deref()),
        ("-l", user),
        ("-p", port),
        ("-J", before),
    ] {
        if let Some(value) = value {
            command.push_str(&format!(" {flag} {}", command_word(value)?));
        }
    }
    command.push_str(&format!(" -W \"[%h]:%p\" {}", command_word(host)?));
    Ok(command)
}

/// 算参数要用的程序和代理
pub struct Tools<'a> {
    /// 连跳板机时启动的 ssh，也是 `cli/ssh` 里的
    pub ssh: &'a str,
    /// `cli/ssh/ssh.exe`，经档案代理转发
    pub tunnel: &'a str,
    /// 档案代理，`主机:端口`
    pub proxy: &'a str,
}

/// 给 ssh 的参数加上档案代理。`query` 用 `ssh -G` 查用户的配置，`lookup` 在本机解析名字，
/// `permit` 问用户信不信任局域网里的这台设备。局域网也经过档案的入口，由内核直接连：断网保护不让
/// ssh 自己连出去。加在最前面的 ProxyCommand 优先于配置文件里的 ProxyCommand 和 ProxyJump
pub fn plan(
    args: &[OsString],
    tools: &Tools,
    query: impl FnOnce() -> Option<String>,
    lookup: impl FnOnce(&str) -> Option<IpAddr>,
    permit: impl FnOnce(Ipv4Addr) -> Result<(), String>,
) -> Result<Vec<OsString>, String> {
    let parsed = parse(args);
    if parsed.offline || parsed.explicit {
        return Ok(args.to_vec());
    }
    let with = |command: String| {
        let mut args: Vec<OsString> = vec!["-o".into(), format!("ProxyCommand={command}").into()];
        args.extend(parsed.kept.iter().cloned());
        Ok(args)
    };
    let tunnel = |host: &str| {
        let program = command_word(tools.tunnel)?;
        Ok::<_, String>(format!("{program} {TUNNEL} {} {host} %p", tools.proxy))
    };
    // 查不到配置时也接上代理：参数有问题 ssh 会自己报错，不能因此直连
    let Some(shown) = query() else {
        return with(tunnel("%h")?);
    };
    if let Some(jump) = setting(&shown, "proxyjump") {
        return with(jump_command(tools.ssh, parsed.config.as_deref(), jump)?);
    }
    if let Some(command) = setting(&shown, "proxycommand") {
        let first = match command.strip_prefix('"') {
            Some(quoted) => quoted.split('"').next(),
            None => command.split_whitespace().next(),
        };
        if !first.is_some_and(|program| RELAYS.contains(&stem(program).as_str())) {
            return Ok(args.to_vec());
        }
    }
    let host = setting(&shown, "hostname").unwrap_or_default();
    let literal = host.trim_matches(['[', ']']).parse::<IpAddr>().ok();
    let named = literal.is_none() && is_local_name(host);
    // hosts 文件里的短名可能指向外网，按解析出的地址决定；解析不了让 ssh 自己报错
    let ip = match literal {
        None if named => match lookup(host) {
            Some(ip) => Some(ip),
            None => return Ok(args.to_vec()),
        },
        literal => literal,
    };
    match ip.map_or(Place::Outside, place) {
        Place::Here => Ok(args.to_vec()),
        Place::Lan(Some(ip)) => {
            permit(ip)?;
            with(tunnel(&ip.to_string())?)
        }
        Place::Lan(None) => Err("局域网里的设备只能用 IPv4 地址连".into()),
        Place::Outside => match ip.filter(|_| named) {
            Some(ip) => with(tunnel(&ip.to_string())?),
            None => with(tunnel("%h")?),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOOLS: Tools = Tools {
        ssh: "C:/a b/ssh/ssh",
        tunnel: "C:/a b/ssh/ssh.exe",
        proxy: "127.0.0.1:7890",
    };
    const TUNNELED: &str = r#"ProxyCommand="C:/a b/ssh/ssh.exe" __tunnel 127.0.0.1:7890 %h %p"#;

    fn os(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    fn planned(args: &[&str], shown: &str) -> Vec<String> {
        plan(
            &os(args),
            &TOOLS,
            || Some(shown.into()),
            |_| None,
            |ip| panic!("不该问 {ip}"),
        )
        .unwrap()
        .into_iter()
        .map(|arg| arg.into_string().unwrap())
        .collect()
    }

    #[test]
    fn public_hosts_go_through_the_profile() {
        for host in ["github.com", "203.0.113.7", "2001:db8::1", "100.128.0.1"] {
            assert_eq!(
                planned(&["-T", "x"], &format!("host x\nhostname {host}\nport 22\n")),
                ["-o", TUNNELED, "-T", "x"],
                "{host}"
            );
        }
    }

    #[test]
    fn local_hosts_stay_direct() {
        // 最后一个解析不了，让 ssh 自己报错
        for host in ["127.0.0.1", "::1", "nas.local"] {
            let shown = format!("hostname {host}\nproxycommand connect -S 127.0.0.1:1 %h %p\n");
            assert_eq!(planned(&["x"], &shown), ["x"], "{host}");
        }
    }

    /// 局域网的先问信不信任，不信任就不连
    #[test]
    fn lan_hosts_need_the_users_word() {
        let run = |host: &str, answer: Result<(), String>| {
            let mut asked = None;
            let shown = format!("hostname {host}\nproxycommand connect -S 127.0.0.1:1 %h %p\n");
            let done = plan(
                &os(&["x"]),
                &TOOLS,
                || Some(shown),
                |_| None,
                |ip| {
                    asked = Some(ip.to_string());
                    answer
                },
            );
            (asked, done)
        };
        for host in ["192.168.1.9", "10.0.0.1", "100.64.0.1", "169.254.1.1"] {
            let (asked, done) = run(host, Ok(()));
            assert_eq!(asked.as_deref(), Some(host));
            assert_eq!(done.unwrap()[1], *TUNNELED.replace("%h", host));
        }
        assert_eq!(run("192.168.1.9", Err("不行".into())).1, Err("不行".into()));
        let (asked, done) = run("fd00::1", Ok(()));
        assert!(asked.is_none() && done.unwrap_err().contains("IPv4"));
    }

    /// 短名在本机解析：指向外网的照样走档案，直接用解析出的地址
    #[test]
    fn short_names_follow_their_address() {
        let run = |ip: &str| {
            let ip: IpAddr = ip.parse().unwrap();
            plan(
                &os(&["vps"]),
                &TOOLS,
                || Some("hostname vps\n".into()),
                |host| (host == "vps").then_some(ip),
                |_| Ok(()),
            )
            .unwrap()
        };
        assert_eq!(run("127.0.0.1"), os(&["vps"]));
        assert_eq!(
            run("192.168.1.9")[1],
            *TUNNELED.replace("%h", "192.168.1.9")
        );
        assert_eq!(
            run("203.0.113.7")[1],
            *TUNNELED.replace("%h", "203.0.113.7")
        );
    }

    #[test]
    fn other_proxies_are_replaced_but_real_commands_stay() {
        for command in [
            "connect -S 127.0.0.1:1080 %h %p",
            r#""C:\Program Files\Git\mingw64\bin\connect.exe" -H 127.0.0.1:7890 %h %p"#,
            "/usr/bin/nc -X 5 -x 127.0.0.1:1080 %h %p",
        ] {
            let shown = format!("hostname github.com\nproxycommand {command}\n");
            assert_eq!(planned(&["x"], &shown), ["-o", TUNNELED, "x"], "{command}");
        }
        for command in ["ssh -W %h:%p bastion", "cloudflared access ssh"] {
            let shown = format!("hostname a.test\nproxycommand {command}\n");
            assert_eq!(planned(&["x"], &shown), ["x"], "{command}");
        }
        let explicit = ["-oProxyCommand=nc %h %p", "x"];
        assert_eq!(planned(&explicit, "hostname a.test\n"), explicit);
    }

    #[test]
    fn jump_hosts_connect_through_the_profile() {
        assert_eq!(
            planned(
                &[
                    "-vJ",
                    "a,me@b:2222",
                    "-F",
                    r"C:\my conf",
                    "x",
                    "ls",
                    "-J",
                    "y"
                ],
                "hostname 10.0.0.5\nproxyjump a,me@b:2222\n"
            ),
            [
                "-o",
                r#"ProxyCommand="C:/a b/ssh/ssh" -F "C:/my conf" -l "me" -p "2222" -J "a" -W "[%h]:%p" "b""#,
                "-v",
                "-F",
                r"C:\my conf",
                "x",
                "ls",
                "-J",
                "y"
            ]
        );
        let shown = "hostname a.test\nproxyjump [203.0.113.8]\n";
        assert!(planned(&["x"], shown)[1].ends_with(r#"-W "[%h]:%p" "203.0.113.8""#));
        let bad = plan(
            &os(&["x"]),
            &TOOLS,
            || Some("proxyjump $(calc)@b\n".into()),
            |_| None,
            |_| Ok(()),
        );
        assert!(bad.is_err());
    }

    /// 查不到配置也不能直连；只查信息的命令原样执行
    #[test]
    fn unknown_config_still_uses_the_profile() {
        let run = |args: &[&str]| plan(&os(args), &TOOLS, || None, |_| None, |_| Ok(())).unwrap();
        assert_eq!(run(&["x"]), os(&["-o", TUNNELED, "x"]));
        assert_eq!(run(&["-V"]), os(&["-V"]));
        assert_eq!(run(&["-Q", "key"]), os(&["-Q", "key"]));
    }

    #[test]
    fn remote_commands_are_left_alone() {
        let args = ["-p22", "x", "-t", "sh", "-V", "-oProxyCommand=a"];
        assert_eq!(
            planned(&args, "hostname a.test\n")[2..],
            args.map(String::from)
        );
        let args = ["-x", "-oRequestTTY=no", "--", "x", "sftp-server", "-J"];
        assert_eq!(
            planned(&args, "hostname a.test\n")[2..],
            args.map(String::from)
        );
    }

    #[test]
    fn git_commands_are_split_like_sh() {
        let run = |command: &str| git_program(command, r"C:\Users\me");
        let words = |program: &str, args: &[&str]| {
            Ok((
                program.to_string(),
                args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>(),
            ))
        };
        assert_eq!(
            run("ssh -i ~/.ssh/work -o IdentitiesOnly=yes"),
            words(
                "ssh",
                &["-i", "C:/Users/me/.ssh/work", "-o", "IdentitiesOnly=yes"]
            )
        );
        assert_eq!(
            run(r#""C:/Program Files/OpenSSH/ssh.exe" -i "$HOME/a b" -i '/d/k'"#),
            words(
                "C:/Program Files/OpenSSH/ssh.exe",
                &["-i", "C:/Users/me/a b", "-i", "D:/k"]
            )
        );
        for bad in [
            "plink -batch",
            "ssh -i $KEY",
            "ssh -i $HOMEX",
            "ssh; ls",
            "ssh `x`",
            "ssh 'a",
            "",
        ] {
            assert!(run(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn only_plain_http_proxies_are_usable() {
        assert_eq!(proxy_address(" "), Ok(None));
        assert_eq!(
            proxy_address("http://127.0.0.1:7890/"),
            Ok(Some("127.0.0.1:7890".into()))
        );
        for bad in [
            "socks5://127.0.0.1:1",
            "http://a:b@h:1",
            "http://h",
            "http://h:1 x",
        ] {
            assert!(proxy_address(bad).is_err(), "{bad}");
        }
    }

    /// 再接一次也不会越加越多，用户原有的设置都还在
    #[test]
    fn attaching_twice_changes_nothing() {
        let base = [
            ("Path", r"C:\bin"),
            ("BASH_ENV", "/c/mine"),
            ("GIT_CONFIG_COUNT", "2"),
            ("GIT_CONFIG_KEY_0", "core.sshCommand"),
            ("GIT_CONFIG_VALUE_0", "old"),
            ("GIT_CONFIG_KEY_1", "http.proxy"),
            ("GIT_CONFIG_VALUE_1", "p"),
        ];
        let dir = Path::new(r"C:\a b\ssh");
        let mut env: Vec<(OsString, OsString)> = base
            .iter()
            .map(|(key, value)| (key.into(), value.into()))
            .collect();
        attach(&mut env, dir);
        let once = env.clone();
        attach(&mut env, dir);
        env.sort();
        let mut want: Vec<(OsString, OsString)> = [
            ("Path", r"C:\a b\ssh;C:\bin"),
            ("BASH_ENV", "C:/a b/ssh/bash-env"),
            ("IOSWITCH_BASH_ENV", "/c/mine"),
            ("GIT_CONFIG_COUNT", "2"),
            ("GIT_CONFIG_KEY_0", "http.proxy"),
            ("GIT_CONFIG_VALUE_0", "p"),
            ("GIT_CONFIG_KEY_1", "core.sshCommand"),
            ("GIT_CONFIG_VALUE_1", "'C:/a b/ssh/ssh' __git"),
        ]
        .iter()
        .map(|(key, value)| (key.into(), value.into()))
        .collect();
        want.sort();
        assert_eq!(env, want);
        assert_eq!(once.len(), env.len());
    }

    #[test]
    fn paths_and_quotes_for_git_bash() {
        assert_eq!(msys_path(Path::new(r"C:\a b\ssh")), "/c/a b/ssh");
        assert_eq!(
            git_command(Path::new(r"C:\it's\ssh")),
            r"'C:/it'\''s/ssh/ssh' __git"
        );
    }

    #[test]
    fn config_eval_distinguishes_host_lookups_from_capability_probes() {
        for args in [
            &["-G", "--", "127.0.0.1"][..],
            &[
                "-vvv",
                "-N",
                "-G",
                "-p",
                "2222",
                "-l",
                "alice",
                "--",
                "localhost",
            ],
            &["-NG", "vm-local"],
            &["-F", r"C:\temp\login.cfg", "-G", "--", "127.0.0.1"],
        ] {
            assert!(config_eval(&os(args)), "应当识别为主机配置查询：{args:?}");
        }
        for args in [
            &[
                "-F",
                "NUL",
                "-o",
                "RemoteCommand=none",
                "-G",
                "--",
                "localhost",
            ][..],
            &["-F", "nul", "-G", "localhost"],
            &[
                "-G",
                "-F",
                "/dev/null",
                "-o",
                "RemoteCommand=x",
                "trialhost",
            ],
            &["-V"],
            &["-VG", "127.0.0.1"],
            &["-Q", "key"],
            &["-i", "G", "127.0.0.1"],
            &["127.0.0.1", "grep", "-G", "x"],
            &["-p", "2222", "127.0.0.1"],
        ] {
            assert!(!config_eval(&os(args)), "不该算成主机配置查询：{args:?}");
        }
        // Claude 用临时配置文件传用户名时会核对 user 行，输出里不能带它；ProxyCommand 也不能含 % 展开符
        assert!(setting(BLOCKED_CONFIG, "proxycommand").is_some());
        assert!(setting(BLOCKED_CONFIG, "proxyjump").is_none());
        assert_eq!(setting(BLOCKED_CONFIG, "identitiesonly"), Some("yes"));
        assert_eq!(setting(BLOCKED_CONFIG, "user"), None);
        assert!(!BLOCKED_CONFIG.contains('%'));
    }
}
