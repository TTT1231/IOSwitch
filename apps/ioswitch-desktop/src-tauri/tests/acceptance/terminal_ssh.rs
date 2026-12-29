//! 受管终端和普通连接里的 SSH：真实 Mihomo、真实终端、真实的 ssh 和 Git。
//! 参数的各种情况由 apps/ioswitch-cli/tests/ssh.rs 覆盖，这里看每种终端是不是都接上了

use std::process::{Command, Stdio};

use super::terminal_cli::{
    bash, bash_home, cmd, desktop, read_when_ready, shell_app, type_into, windows_powershell,
    without_proxies,
};
use super::*;
use ioswitch_desktop_lib::network::Shell;

const QUIET: &str =
    "-o BatchMode=yes -o StrictHostKeyChecking=no -o UserKnownHostsFile=none -o ConnectTimeout=5";

/// 直接敲的 ssh、Git 的 `git@` 地址，以及 Agent 常用的 `bash -c`。
/// 用户的启动配置把别的 ssh 排到最前也不受影响
#[test]
fn terminal_cli_ssh_uses_the_profile_in_every_shell() {
    let mut world = World::new();
    let (desktop, _, _) = desktop(&mut world);
    let bash = bash();
    let git_ssh = bash.parent().unwrap().with_file_name(r"usr\bin");
    assert!(git_ssh.join("ssh.exe").is_file(), "需要 Git 自带的 ssh");
    let unix = |path: &Path| path.display().to_string().replace('\\', "/");
    let home = bash_home(
        &world,
        &format!(
            "ssh {QUIET} startup.bash.test\nPATH=\"$(cygpath -u '{}'):$PATH\"\necho DONE > '{}'\n",
            unix(&git_ssh),
            unix(&world.dir.join("bash-start.txt"))
        ),
    );
    // SAFETY: nextest 每个用例一个进程，终端还没有打开
    unsafe { std::env::set_var("GIT_TERMINAL_PROMPT", "0") };
    fs::write(
        home.join(".gitconfig"),
        format!("[core]\n\tsshCommand = ssh {QUIET}\n"),
    )
    .unwrap();
    let lines = |who: &str| {
        [
            format!("ssh {QUIET} typed.{who}.test"),
            format!("git ls-remote git@git.{who}.test:a/b.git"),
        ]
    };

    let network = desktop.core.network();
    let shells = [
        ("cmd", cmd(), Shell::Cmd),
        ("ps", windows_powershell(), Shell::PowerShell),
        ("bash", bash.clone(), Shell::Bash),
    ]
    .map(|(who, program, shell)| {
        let app = shell_app(who, program, &world.dir);
        let pid = network.launch_terminal(&app, shell, None, None).unwrap();
        (who, shell, pid)
    });
    // PowerShell 5.1 重定向写的是 UTF-16
    let wait = |name: String| {
        let done = world.dir.join(name);
        read_when_ready(&done, |_| fs::metadata(&done).is_ok_and(|x| x.len() > 0));
    };
    wait("bash-start.txt".into());

    let mut plain = without_proxies(Command::new(cmd()).current_dir(&world.dir))
        .arg("/c")
        .arg(&desktop.cli)
        .arg("-c")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    {
        use std::io::Write as _;
        let mut input = plain.stdin.take().unwrap();
        for line in lines("plain") {
            // 标准输入里还有后面的命令，不让 ssh 读走
            write!(input, "{line} < nul\r\n").unwrap();
        }
        write!(input, "exit\r\n").unwrap();
    }
    // ssh 和 git 运行时会读走键盘输入，等上一条跑完再敲下一条
    for step in 0..3 {
        for (who, shell, pid) in shells {
            let agent = format!("ssh {QUIET} agent.{who}.test");
            let [typed, git] = lines(who);
            let agent = match shell {
                Shell::PowerShell => format!("& '{}' -c '{agent}'", bash.display()),
                Shell::Bash => format!("'{}' -c '{agent}'", unix(&bash)),
                Shell::Cmd => format!("\"{}\" -c \"{agent}\"", bash.display()),
            };
            let next = if shell == Shell::Cmd { "&" } else { ";" };
            let line = [typed, git, agent][step].clone();
            type_into(pid, &format!("{line} {next} echo DONE > {who}-{step}.txt"));
        }
        for (who, ..) in shells {
            wait(format!("{who}-{step}.txt"));
        }
    }
    plain.wait().unwrap();

    for who in ["cmd", "ps", "bash"] {
        for way in ["typed", "git", "agent"] {
            assert!(
                world.saw("socks", &format!("{way}.{who}.test:22")),
                "{who} 里的 {way} 没有经过档案：{}",
                world.control("")["socks"]
            );
        }
    }
    assert!(
        world.saw("socks", "startup.bash.test:22"),
        "Git Bash 启动配置里的 ssh 没有经过档案"
    );
    for way in ["typed", "git"] {
        assert!(
            world.saw("socks", &format!("{way}.plain.test:22")),
            "普通连接里的 {way} 没有经过档案"
        );
    }
}

/// Git 走 SSH 结束后，提示符出来时控制台已经恢复。没恢复时 PowerShell 会把回车当成 m。
/// 用 CMD 看：它不改模式，看到的就是 Git 留下的
#[test]
fn terminal_cli_git_over_ssh_restores_the_console() {
    let mut world = World::new();
    let (desktop, _, _) = desktop(&mut world);
    let home = bash_home(&world, "");
    fs::write(
        home.join(".gitconfig"),
        format!("[core]\n\tsshCommand = ssh {QUIET}\n"),
    )
    .unwrap();
    let app = shell_app("cmd", cmd(), &world.dir);
    let network = desktop.core.network();
    let pid = network
        .launch_terminal(&app, Shell::Cmd, None, None)
        .unwrap();
    for round in 0..3 {
        let name = format!("git-{round}.txt");
        type_into(
            pid,
            &format!("git ls-remote git@round{round}.test:a/b.git & echo DONE > {name}"),
        );
        let left = super::console::left_in_bash_mode(pid, &world.dir.join(name));
        assert!(!left, "第 {round} 次之后控制台没有恢复");
        assert!(world.saw("socks", &format!("round{round}.test:22")));
    }
}

/// 连局域网里的设备：等用户在主窗口里允许，允许后接着连，不用重新敲。终端和 `ioswitch -c` 里都一样
#[test]
fn terminal_cli_ssh_waits_for_the_users_word_on_the_lan() {
    let ip = lan_ip();
    let device = TcpListener::bind((ip, 0)).unwrap();
    device.set_nonblocking(true).unwrap();
    let port = device.local_addr().unwrap().port();
    let mut world = World::new();
    let (desktop, _, _) = desktop(&mut world);
    let core = &desktop.core;
    let ssh = format!("ssh {QUIET} -p {port} x@{ip}");
    let (asked, reached) = (|| core.snapshot().lan, || device.accept().is_ok());

    let managed = world.dir.join("managed.txt");
    let app = shell_app("cmd", cmd(), &world.dir);
    let pid = core
        .network()
        .launch_terminal(&app, Shell::Cmd, None, None)
        .unwrap();
    type_into(pid, &format!("{ssh} 2> {}", managed.display()));
    assert!(wait_long(|| asked().is_some()), "没有问");
    core.dismiss_lan(asked().unwrap().seq);
    let shown = read_when_ready(&managed, |shown| shown.contains("IOSwitch"));
    assert!(shown.contains("没有信任"), "{shown}");
    assert!(!reached(), "没允许就连上了");

    // 说过不要的一段时间内不问，在设置里添加
    core.trust_device(&ip.to_string()).unwrap();
    type_into(pid, &ssh);
    assert!(wait_long(reached), "信任了还连不上");
    core.untrust_device(ioswitch_terminal::lan::Net::one(ip).unwrap())
        .unwrap();
    while reached() {}

    let other: Ipv4Addr = "10.255.255.7".parse().unwrap();
    let mut plain = without_proxies(Command::new(cmd()).current_dir(&world.dir))
        .arg("/c")
        .arg(&desktop.cli)
        .arg("-c")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = plain.stdin.take().unwrap();
    write!(input, "ssh {QUIET} x@{other} < nul\r\nexit\r\n").unwrap();
    drop(input);
    assert!(wait_long(|| asked().is_some()), "ioswitch -c 里没有问");
    core.dismiss_lan(asked().unwrap().seq);
    let output = plain.wait_with_output().unwrap();
    let shown = String::from_utf8_lossy(&output.stderr);
    assert!(shown.contains(&format!("没有信任 {other}")), "{shown}");
}
