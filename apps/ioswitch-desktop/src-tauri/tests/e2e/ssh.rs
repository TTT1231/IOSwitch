//! 在真实的受管终端里敲 ssh 和 git，连 GitHub 的 22 端口。
//! 不带钥匙，不登录：GitHub 回复没有权限，说明已经连上、核对过主机密钥。
//! 主机密钥固定成 GitHub 公布的，中途被换掉时会失败。

#[path = "../support/console.rs"]
mod console;

use super::*;
use ioswitch_desktop_lib::{
    app::git_bash,
    network::{App, Shell as Kind, observe::is_profile_proxy},
};
use std::{fs, time::Instant};

const GITHUB: &str =
    "github.com ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl\n";
/// 每种终端里直接敲 ssh 的次数，另外还有一次 `git@` 地址
const TIMES: usize = 3;

/// 敲命令要换到终端的控制台，换过之后本进程的输出就断了，所以交给子进程 [`typist`]
pub const TYPE: &str = "--type";

fn type_into(pid: u32, line: &str) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    let typed = env::current_exe().and_then(|exe| {
        Command::new(exe)
            .args([TYPE, &pid.to_string(), line])
            .creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW)
            .output()
    });
    match typed {
        Ok(output) if output.status.success() => Ok(()),
        _ => Err("没能往受管终端里敲命令".into()),
    }
}

pub fn typist(args: &[String]) -> Option<()> {
    let [pid, line] = args else { return None };
    console::type_into(pid.parse().ok()?, line);
    Some(())
}

/// 用例名、结论和原因
type Outcome = (String, Verdict, String);

pub fn record(report: &mut Report, outcomes: Vec<Outcome>) {
    for (name, verdict, reason) in outcomes {
        report.step(&name, verdict, &reason);
    }
}

pub fn check(core: &Core, work: &Path, phase: &str) -> Vec<Outcome> {
    let system = PathBuf::from(env::var_os("SystemRoot").unwrap_or_default()).join("System32");
    [
        ("Cmd", Some(system.join("cmd.exe")), Kind::Cmd),
        (
            "Windows PowerShell",
            Some(system.join(r"WindowsPowerShell\v1.0\powershell.exe")),
            Kind::PowerShell,
        ),
        ("Git Bash", git_bash(), Kind::Bash),
    ]
    .into_iter()
    .map(|(name, program, kind)| {
        let (verdict, reason) = match program {
            Some(program) => run(core, work, phase, name, program, kind)
                .unwrap_or_else(|reason| (Failed, reason)),
            None => (Unexecuted, "没有安装".into()),
        };
        (format!("{phase}/受管终端里的 SSH/{name}"), verdict, reason)
    })
    .collect()
}

fn run(
    core: &Core,
    work: &Path,
    phase: &str,
    name: &str,
    program: PathBuf,
    kind: Kind,
) -> Result<(Verdict, String), String> {
    let dir = work.join(format!("ssh-{phase}-{name}"));
    let failed = |error: std::io::Error| error.to_string();
    fs::create_dir(&dir).map_err(failed)?;
    let unix = |file: &str| dir.join(file).to_string_lossy().replace('\\', "/");
    fs::write(dir.join("known_hosts"), GITHUB).map_err(failed)?;
    fs::write(
        dir.join("ssh_config"),
        format!(
            "BatchMode yes\nPubkeyAuthentication no\nStrictHostKeyChecking yes\n\
             HostKeyAlgorithms ssh-ed25519\nUserKnownHostsFile \"{}\"\nConnectTimeout 20\n",
            unix("known_hosts")
        ),
    )
    .map_err(failed)?;
    // Git 照常经 cli/ssh 启动，只是不用用户自己的 Git 设置和钥匙
    fs::write(
        dir.join("gitconfig"),
        format!("[core]\n\tsshCommand = ssh -F '{}'\n", unix("ssh_config")),
    )
    .map_err(failed)?;

    let network = core.network();
    let log = &network.settings().log_file;
    let offset = fs::metadata(log).map_err(failed)?.len() as usize;
    let app = App {
        name: name.into(),
        program,
        args: vec![],
        cwd: Some(dir.clone()),
        console: true,
    };
    let pid = network
        .launch_terminal(&app, kind, None, None)
        .map_err(|error| error.to_string())?;

    let save = |command: String, file: &str| match kind {
        Kind::PowerShell => {
            format!("{command} 2>&1 | % {{ \"$_\" }} | Out-File -Encoding utf8 {file}")
        }
        _ => format!("{command} > {file} 2>&1"),
    };
    let mut files = vec![];
    for index in 0..TIMES {
        let file = format!("ssh{index}.txt");
        type_into(
            pid,
            &save("ssh -T -F ssh_config git@github.com".into(), &file),
        )?;
        files.push(file);
    }
    type_into(
        pid,
        &match kind {
            Kind::PowerShell => format!("$env:GIT_CONFIG_GLOBAL = '{}'", unix("gitconfig")),
            Kind::Cmd => format!("set \"GIT_CONFIG_GLOBAL={}\"", unix("gitconfig")),
            Kind::Bash => format!("export GIT_CONFIG_GLOBAL='{}'", unix("gitconfig")),
        },
    )?;
    let git = "git ls-remote git@github.com:octocat/Hello-World.git";
    type_into(pid, &save(git.into(), "git.txt"))?;
    files.push("git.txt".into());
    type_into(pid, "echo DONE > done.txt")?;
    let until = Instant::now() + Duration::from_secs(120);
    while fs::metadata(dir.join("done.txt")).map_or(0, |file| file.len()) == 0 {
        if Instant::now() > until {
            return Err("命令没有在 120 秒内执行完".into());
        }
        thread::sleep(Duration::from_millis(200));
    }

    let mut blocked = 0;
    let mut wrong = vec![];
    for file in &files {
        let shown = fs::read(dir.join(file)).map_err(failed)?;
        let shown = String::from_utf8_lossy(&shown);
        if shown.contains("节点可能不放行") {
            blocked += 1;
        } else if !shown.contains("Permission denied (publickey)") {
            wrong.push(format!(
                "{file}：{}",
                shown.trim().replace(['\r', '\n'], " ")
            ));
        }
    }
    // 每条连接都要在内核日志里，而且都走档案的线路
    let log = fs::read(log).map_err(failed)?;
    let log = String::from_utf8_lossy(log.get(offset..).unwrap_or_default());
    let routes: Vec<&str> = log
        .lines()
        .filter(|line| line.contains(" --> github.com:22 "))
        .map(|line| {
            line.trim_end_matches('"')
                .rsplit_once(" using ")
                .map_or("", |(_, route)| route)
        })
        .collect();
    if let Some(route) = routes.iter().find(|route| !is_profile_proxy(route)) {
        return Err(format!("有连接没有走档案线路：{route}"));
    }
    if !wrong.is_empty() {
        return Err(wrong.join("；"));
    }
    let total = files.len();
    if blocked == total {
        return Ok((Unexecuted, "节点不放行 22 端口，没有直连".into()));
    }
    if blocked > 0 {
        return Err(format!("{total} 次里有 {blocked} 次经线路连不上"));
    }
    if routes.len() < total {
        return Err(format!(
            "敲了 {total} 次，内核日志里只有 {} 条",
            routes.len()
        ));
    }
    Ok((
        Passed,
        format!("ssh {TIMES} 次、git@ 1 次都连上了 GitHub，主机密钥正确，都走 profile-proxy"),
    ))
}
