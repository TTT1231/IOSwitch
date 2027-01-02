//! `cli/ssh` 里的 ssh、scp、sftp：就是 ioswitch.exe 的副本，按自己的文件名认出要当哪个程序。
//! 算好参数后启动用户原来的程序，输入输出和退出码都原样传过去。参数怎么算见
//! `ioswitch_terminal::ssh`。

use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, Read, Write},
    net::{IpAddr, Ipv4Addr, Shutdown, TcpStream, ToSocketAddrs},
    os::windows::{
        io::{AsHandle, OwnedHandle},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, ExitCode, Stdio},
    thread,
    time::Duration,
};

use ioswitch_terminal::{
    agy, claude, codex, commands, env, lan,
    pipe::Wait,
    powershell,
    process::{Job, Process},
    protocol::{Reply, Request},
    remote,
    ssh::{self, BASH_ENV, GIT, NAMES, PLAN, TUNNEL, Tools},
    vscode,
};
use windows_sys::Win32::System::{Console::GetConsoleCP, Threading::CREATE_NO_WINDOW};

use crate::{client, ctrl, curl};

/// 转发时一次最多读多少字节
const BUFFER: usize = 64 * 1024;
/// 用户决定信不信任一台设备最多等多久，桌面端先到时间
const DECIDE: Duration = Duration::from_secs(150);
const SCRIPT: &str = include_str!("../shims/ssh.sh");
const BASH_SCRIPT: &str = include_str!("../shims/bash-env.sh");
/// 给 Windows PowerShell 5.1 用的模块，dll 由 `build.rs` 编译
const MODULE: [(&str, &[u8]); 2] = [
    (
        "dll",
        include_bytes!(concat!(env!("OUT_DIR"), "/IOSwitch.dll")),
    ),
    ("psd1", include_bytes!("../shims/IOSwitch.psd1")),
];

/// 本程序是 `cli/ssh` 里的哪一个
pub fn invoked() -> Option<&'static str> {
    let exe = std::env::current_exe().ok()?;
    let stem = exe.file_stem()?.to_str()?;
    NAMES
        .into_iter()
        .find(|name| stem.eq_ignore_ascii_case(name))
}

/// 构建时生成 `cli/ssh`：每个程序一份 exe 给 Windows 程序用，一份脚本给 Git Bash 用。
/// curl 和旁边的 `cli/claude`、`cli/codex`、`cli/agy`、`cli/code` 只要 exe，`cli/powershell` 是一个模块
pub fn install(dir: &Path) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let own = std::env::current_exe()?;
    for name in NAMES {
        std::fs::copy(&own, dir.join(name).with_extension("exe"))?;
        std::fs::write(dir.join(name), SCRIPT)?;
    }
    std::fs::copy(&own, dir.join(curl::NAME).with_extension("exe"))?;
    for (dir, name) in [
        (claude::dir(dir), claude::NAME),
        (codex::dir(dir), codex::NAME),
        (agy::dir(dir), agy::NAME),
        (vscode::dir(dir), vscode::NAME),
    ] {
        std::fs::create_dir_all(&dir)?;
        std::fs::copy(&own, dir.join(name).with_extension("exe"))?;
    }
    let module = powershell::dir(dir).join(powershell::MODULE);
    std::fs::create_dir_all(&module)?;
    for (kind, data) in MODULE {
        std::fs::write(module.join(powershell::MODULE).with_extension(kind), data)?;
    }
    std::fs::write(dir.join(BASH_ENV), BASH_SCRIPT)
}

/// 在构造好的环境上接上 `cli/ssh` 和旁边的几个。启动脚本靠 PATH 里的顺序认出它们
pub fn attach(env: &mut Vec<(OsString, OsString)>, dir: &Path, later: Option<&Path>) {
    commands::attach(env, dir, later, &commands::NAMES);
}

/// 新环境要用的 `cli/ssh`。缺了就不打开终端，否则 SSH 连不上
pub fn shims() -> Result<PathBuf, String> {
    let dir = ssh::dir(&std::env::current_exe().map_err(|error| error.to_string())?);
    if dir.join("ssh.exe").is_file() && dir.join(BASH_ENV).is_file() {
        Ok(dir)
    } else {
        Err("缺少 SSH 组件，请重新安装 IOSwitch".into())
    }
}

pub fn run(name: &str, args: &[OsString]) -> ExitCode {
    let first = args.first().and_then(|arg| arg.to_str());
    if first == Some(GIT) {
        // 脚本只为启动本程序设的，不传给用户的 ssh 和它的 ProxyCommand
        for name in ["MSYS_NO_PATHCONV", "MSYS2_ARG_CONV_EXCL"] {
            // SAFETY: 刚启动，还没有别的线程
            unsafe { std::env::remove_var(name) };
        }
    }
    let result = match first {
        _ if claude_config(name, args) => {
            print!("{}", ssh::BLOCKED_CONFIG);
            let _ = io::stdout().flush();
            // 留一点时间让桌面端读到参数并弹窗，免得退出太快漏掉提示
            thread::sleep(Duration::from_millis(50));
            Ok(0)
        }
        _ if first != Some(TUNNEL) && by_app(args) => {
            Err("已拦下应用自带的 SSH，它会在那台机器上用真实 IP 登录账号".into())
        }
        Some(TUNNEL) => tunnel(&args[1..]).map(|()| 0),
        Some(PLAN) => prepare(name, &args[1..]).map(|(program, args)| {
            let words: Vec<String> = std::iter::once(unix(&program))
                .chain(args.iter().map(|arg| arg.to_string_lossy().into_owned()))
                .map(|word| ssh::sh_quote(&word))
                .collect();
            println!("{}", words.join(" "));
            0
        }),
        _ => prepare(name, args).and_then(|(program, args)| start(&program, &args)),
    };
    match result {
        Ok(0) => ExitCode::SUCCESS,
        // ExitCode 只有一个字节，被中断时的退出码更大
        Ok(code) => std::process::exit(code),
        Err(message) => {
            eprintln!("IOSwitch：{message}");
            ExitCode::from(255)
        }
    }
}

/// Claude 桌面应用自带的进程内 SSH 和连前探测都会先跑 `ssh -G`。
/// 返回带拒绝 ProxyCommand 的合成配置，阻止它不经 `ssh.exe` 直连本机端口映射
fn claude_config(name: &str, args: &[OsString]) -> bool {
    name == "ssh"
        && ssh::config_eval(args)
        && remote::started_by(&Process::current(), remote::is_claude)
}

/// 桌面应用自带的 SSH 功能启动的。只看配置的不算
fn by_app(args: &[OsString]) -> bool {
    !ssh::offline(args) && remote::started_by(&Process::current(), remote::is_app)
}

/// 问用户信不信任局域网里的这台设备。问不到桌面端时接着连，例如在 Codex 的沙箱里：没信任的内核会拒绝
fn permit(ip: Ipv4Addr) -> Result<(), String> {
    let connection = Some(variable(env::CONNECTION)).filter(|text| !text.is_empty());
    let request = Request::Lan { ip, connection };
    let reply = client::open().and_then(|desktop| desktop.ask(&request, Wait::up_to(DECIDE)));
    match reply {
        Ok(Reply::Failed(failure)) => Err(failure.message),
        _ => Ok(()),
    }
}

fn unix(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

pub fn variable(name: &str) -> String {
    std::env::var(name).unwrap_or_default()
}

/// 要启动的程序和参数
fn prepare(name: &str, args: &[OsString]) -> Result<(PathBuf, Vec<OsString>), String> {
    let own = std::env::current_exe().map_err(|error| error.to_string())?;
    let dir = own.parent().unwrap_or(Path::new("."));
    let find = || {
        ssh::find(name, &std::env::var_os("PATH").unwrap_or_default(), dir)
            .ok_or_else(|| format!("没有找到 {name}，请先安装 OpenSSH 或 Git"))
    };
    let from_git = args.first().is_some_and(|arg| arg == GIT);
    let (program, mut args) = if from_git {
        let (chosen, mut all) = git_choice()?;
        all.extend(args[1..].iter().cloned());
        let program = match chosen {
            Some(program) => program,
            None => find()?,
        };
        (program, all)
    } else {
        (find()?, args.to_vec())
    };
    let Some(proxy) = ssh::proxy_address(&variable("http_proxy"))? else {
        return Ok((program, args));
    };
    // Git 自带的 ssh 用脚本启动另一个 ssh，Windows 自带的只能启动 exe
    let git_bash = program.with_file_name("msys-2.0.dll").is_file();
    let tunnel = unix(&dir.join("ssh.exe"));
    let next = if git_bash {
        unix(&dir.join("ssh"))
    } else {
        tunnel.clone()
    };
    if name != "ssh" {
        // scp 和 sftp 自己不联网，都是启动 ssh
        args.splice(0..0, ["-S".into(), next.into()]);
        return Ok((program, args));
    }
    let tools = Tools {
        ssh: &next,
        tunnel: &tunnel,
        proxy: &proxy,
    };
    let args = ssh::plan(&args, &tools, || shown(&program, &args), lookup, permit)?;
    Ok((program, args))
}

/// 用户给 Git 指定的 ssh。Git 启动我们之前已经清掉从环境变量传的配置，
/// 查到的就是用户配置文件里的
fn git_choice() -> Result<(Option<PathBuf>, Vec<OsString>), String> {
    let command = Command::new("git")
        .args(["config", "--get", "core.sshCommand"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .map_err(|error| format!("查不到 Git 的 SSH 设置：{error}"))?;
    let command = match command.is_empty() {
        false => command,
        // GIT_SSH 是一个程序的位置，不是命令
        true => match variable("GIT_SSH") {
            program if program.is_empty() => return Ok((None, vec![])),
            program => ssh::sh_quote(&program),
        },
    };
    let (program, args) = ssh::git_program(&command, &variable("USERPROFILE"))?;
    let program = PathBuf::from(program);
    let chosen = program.is_absolute().then_some(program);
    Ok((chosen, args.into_iter().map(OsString::from).collect()))
}

/// 这次连接实际生效的 SSH 配置
fn shown(program: &Path, args: &[OsString]) -> Option<String> {
    let output = Command::new(program)
        .arg("-G")
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

fn lookup(host: &str) -> Option<IpAddr> {
    let found: Vec<IpAddr> = (host, 0)
        .to_socket_addrs()
        .ok()?
        .map(|address| address.ip())
        .collect();
    // 档案不支持 IPv6，两种都有时用 IPv4
    found
        .iter()
        .find(|ip| ip.is_ipv4())
        .or(found.first())
        .copied()
}

/// 启动用户原来的程序并等它退出，返回退出码
pub fn start(program: &Path, args: &[OsString]) -> Result<i32, String> {
    let failed = |error: io::Error| format!("打不开 {}：{error}", program.display());
    let mut command = Command::new(program);
    command.args(args);
    // 编辑器等不带控制台的程序启动时，不另外弹出窗口
    // SAFETY: 没有参数，没有控制台时返回 0
    if unsafe { GetConsoleCP() } == 0 {
        command.creation_flags(CREATE_NO_WINDOW);
    }
    // Ctrl+C 由真正的程序处理，这里等它退出
    let guard = ctrl::guard();
    guard.release();
    let mut child = command.spawn().map_err(failed)?;
    // 本程序被强制结束时，真正的程序也跟着结束
    let job = Job::new().ok();
    if let (Some(job), Ok(process)) = (&job, Process::open_for_job(child.id())) {
        let _ = job.assign(&process);
    }
    let status = child.wait().map_err(failed)?;
    if let Some(job) = &job {
        let _ = job.release();
    }
    Ok(status.code().unwrap_or(255))
}

/// 标准输入输出直接当文件用：`Stdout` 按行缓冲，会拖慢传输
fn raw(handle: impl AsHandle) -> Result<File, String> {
    handle
        .as_handle()
        .try_clone_to_owned()
        .map(|handle: OwnedHandle| File::from(handle))
        .map_err(|error| error.to_string())
}

/// `__tunnel <代理> <主机> <端口>`：经档案代理连到目标，标准输入输出就是这条连接
fn tunnel(args: &[OsString]) -> Result<(), String> {
    let args: Option<Vec<&str>> = args.iter().map(|arg| OsStr::to_str(arg)).collect();
    let Some([proxy, host, port]) = args.as_deref() else {
        return Err("参数不对".into());
    };
    let host = host.trim_matches(['[', ']']);
    let target = match host.contains(':') {
        true => format!("[{host}]:{port}"),
        false => format!("{host}:{port}"),
    };
    if target.contains(|c: char| c.is_control() || c.is_whitespace()) {
        return Err("主机名不对".into());
    }
    let unreachable = |_| "连不上档案代理，SSH 没有连接".to_string();
    let refused = || format!("档案代理没有接受到 {target} 的连接");
    let mut server = TcpStream::connect(proxy).map_err(unreachable)?;
    let _ = server.set_nodelay(true);
    write!(
        server,
        "CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n"
    )
    .map_err(unreachable)?;
    let mut head = vec![];
    while !head.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        if head.len() > 16 * 1024 || server.read(&mut byte).map_err(unreachable)? == 0 {
            return Err(refused());
        }
        head.push(byte[0]);
    }
    let accepted = String::from_utf8_lossy(&head)
        .split_whitespace()
        .nth(1)
        .is_some_and(|code| code == "200");
    if !accepted {
        return Err(refused());
    }

    let mut input = raw(io::stdin())?;
    let mut output = raw(io::stdout())?;
    let mut sending = server.try_clone().map_err(|error| error.to_string())?;
    thread::spawn(move || {
        let mut buffer = vec![0; BUFFER];
        while let Ok(size @ 1..) = input.read(&mut buffer) {
            // 对方先断开了。不能在这里退出，要留给下面说明原因
            if sending.write_all(&buffer[..size]).is_err() {
                return;
            }
        }
        // ssh 已经退出，不用再等服务器
        let _ = sending.shutdown(Shutdown::Both);
        std::process::exit(0);
    });
    let mut buffer = vec![0; BUFFER];
    let mut received = false;
    // 被重置的连接读出来是错误，也算断开
    while let Ok(size @ 1..) = server.read(&mut buffer) {
        received = true;
        if output.write_all(&buffer[..size]).is_err() {
            break;
        }
    }
    if !received && host.parse().is_ok_and(lan::is_lan) {
        return Err(format!(
            "连不上 {target}。局域网里的设备要先在 IOSwitch 里信任"
        ));
    }
    if !received {
        return Err(format!("经档案线路连不上 {target}，节点可能不放行这个端口"));
    }
    Ok(())
}
