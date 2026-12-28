//! 受管终端里的 `code`。装了 VS Code 的电脑上才跑，数据和设置都放在临时目录里，
//! 不碰用户开着的和平时用的。

use ioswitch_desktop_lib::network::Shell;
use ioswitch_terminal::{fence, process::Process};

use super::terminal_cli::{cmd, desktop, shell_app, type_into};
use super::*;

/// 只在测试里用的插件：打开三种自带的终端，把提示符写进文件
const PROBE: &str = r#"
const vscode = require("vscode");
exports.activate = async () => {
    const dir = process.env.IOSWITCH_TEST_PROMPTS.replaceAll("\\", "/");
    const lines = {
        "PowerShell": `prompt | Set-Content -Encoding utf8 '${dir}/pwsh.txt'; "$([int](Test-Path variable:__VSCodeState))" | Set-Content '${dir}/integration.txt'; powershell -ExecutionPolicy Bypass -File '${dir}/look.ps1'`,
        "Windows PowerShell": `prompt | Set-Content -Encoding utf8 '${dir}/powershell.txt'`,
        "Command Prompt": `echo %PROMPT%> "${dir}/cmd.txt"`,
        "Git Bash": `echo "$PS1" > '${dir}/bash.txt'`,
    };
    for (const [profileName, line] of Object.entries(lines)) {
        const opened = new Promise(done => {
            const watch = vscode.window.onDidOpenTerminal(terminal => { watch.dispose(); done(terminal); });
        });
        await vscode.commands.executeCommand("workbench.action.terminal.newWithProfile", { profileName });
        (await opened).sendText(line);
    }
    const fs = require("fs");
    setInterval(() => {
        if (!fs.existsSync(`${dir}/quit.txt`)) return;
        fs.unlinkSync(`${dir}/quit.txt`);
        vscode.commands.executeCommand("workbench.action.quit");
    }, 200);
};
"#;

const LOGS: [&str; 4] = ["exthost.log", "ptyhost.log", "terminal.log", "renderer.log"];

/// 没成时看 VS Code 自己记了什么
pub(super) fn logs(dir: &Path, names: &[&str]) -> String {
    let mut all = String::new();
    let mut dirs = vec![dir.join("logs")];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if path.is_dir() {
                dirs.push(path);
            } else if names.contains(&name.as_str()) {
                let text = fs::read_to_string(&path).unwrap_or_default();
                all.push_str(&format!("\n## {name}\n{text}"));
            }
        }
    }
    all
}

/// 真的 VS Code：外面开着也另开一个，带断网保护的标记，联网都经档案；
/// 再敲一次交给刚才开的，停止档案时一起关掉
#[test]
#[ignore = "要装 VS Code"]
fn vscode_real_opens_apart_from_the_users_own() {
    let mut world = World::new();
    let (home, roaming) = (world.dir.join("home"), world.dir.join("roaming"));
    let usual = roaming.join(r"Code\User");
    fs::create_dir_all(&usual).unwrap();
    // 复制来的设置写着别的代理也不能用它
    fs::write(
        usual.join("settings.json"),
        "{ // 我的设置\n  \"http.proxy\": \"http://127.0.0.1:1\",\n  \"security.workspace.trust.enabled\": false\n}",
    )
    .unwrap();
    // SAFETY: nextest 每个用例一个进程，设置时还没有别的线程读环境
    unsafe {
        std::env::set_var("USERPROFILE", &home);
        std::env::set_var("APPDATA", &roaming);
        std::env::set_var("IOSWITCH_TEST_PROMPTS", &world.dir);
    }
    let probe = home.join(r".vscode\extensions\ioswitch.probe-0.0.1");
    fs::create_dir_all(&probe).unwrap();
    fs::write(probe.join("main.js"), PROBE).unwrap();
    let package = serde_json::json!({
        "name": "probe", "publisher": "ioswitch", "version": "0.0.1", "main": "main.js",
        "engines": { "vscode": "^1.80.0" }, "activationEvents": ["onStartupFinished"],
    });
    fs::write(probe.join("package.json"), package.to_string()).unwrap();
    let (desktop, _, _) = desktop(&mut world);
    let network = desktop.core.network();
    let app = shell_app("cmd", cmd(), &world.dir);
    let pid = network
        .launch_terminal(&app, Shell::Cmd, None, Some("US01"))
        .unwrap();
    let data = home.join(r".ioswitch\vscode");
    let opened = || {
        let text = fs::read_to_string(data.join("code.lock")).ok()?;
        Process::open_query(text.trim().parse().ok()?).ok()
    };

    // 插件在内置终端里运行它：看它有没有标记、用哪个代理，再绕过代理直连一次
    let shown = world.dir.join("terminal.txt");
    let script = world.dir.join("look.ps1");
    fs::write(
        &script,
        format!(
            "$c = New-Object Net.Sockets.TcpClient; $r = 'open'; \
             try {{ if (-not $c.ConnectAsync('192.0.2.1', 443).Wait(1500)) {{ $r = 'timeout' }} }} \
             catch {{ $r = $_.Exception.GetBaseException().SocketErrorCode }}\r\n\
             curl.exe -sk -m 10 https://integrated.test/ | Out-Null\r\n\
             \"pid=$PID program=$env:TERM_PROGRAM proxy=$env:https_proxy node=$env:IOSWITCH_NODE direct=$r code=$((Get-Command code).Source) end\" | \
             Set-Content -Encoding utf8 '{}'\r\nStart-Sleep 20\r\n",
            shown.display()
        ),
    )
    .unwrap();
    type_into(pid, "mkdir one two & code one");
    assert!(wait_long(|| opened().is_some()), "没有打开");
    let first = opened().unwrap();
    assert!(fence::marked(&first).unwrap(), "没有断网保护的标记");
    let settings = fs::read_to_string(data.join(r"User\settings.json")).unwrap();
    assert!(settings.contains("// 我的设置"), "{settings}");
    assert!(settings.contains("\"US01 ${dirty}"), "{settings}");
    assert!(!settings.contains("127.0.0.1:1\""), "{settings}");
    assert!(
        wait_long(|| world.saw("socks", "vscode") || world.saw("socks", "visualstudio.com")),
        "没有经档案联网"
    );

    let read = || fs::read_to_string(&shown).unwrap_or_default();
    assert!(
        wait_long(|| read().contains(" end")),
        "内置终端没有运行：{}",
        logs(&data, &LOGS)
    );
    let inside = read();
    eprintln!("内置终端：{inside}");
    let shell = inside.split("pid=").nth(1).unwrap();
    let shell: u32 = shell.split(' ').next().unwrap().parse().unwrap();
    let shell = Process::open_query(shell).unwrap();
    assert!(fence::marked(&shell).unwrap(), "内置终端没有标记");
    assert!(inside.contains("program=vscode"), "{inside}");
    assert!(inside.contains("direct=AccessDenied"), "{inside}");
    let port = network.state().endpoint.unwrap().proxy_port;
    let proxy = format!("proxy=http://127.0.0.1:{port} ");
    assert!(inside.contains(&proxy), "{inside}");
    assert!(inside.contains("node=US01"), "{inside}");
    assert!(
        world.saw("socks", "integrated.test"),
        "内置终端的请求没有经档案"
    );

    let prompt = |name: &str| {
        let file = world.dir.join(format!("{name}.txt"));
        wait_long(|| fs::read(&file).is_ok_and(|shown| !shown.is_empty()));
        let shown = fs::read_to_string(&file).unwrap_or_else(|_| panic!("没有打开 {name}"));
        shown.trim_start_matches('\u{feff}').to_owned()
    };
    for name in ["pwsh", "powershell", "cmd", "bash"] {
        let shown = prompt(name);
        eprintln!("{name}：{shown:?}");
        assert_eq!(shown.matches("US01 ").count(), 1, "{name}：{shown:?}");
    }
    assert_eq!(
        prompt("integration").trim(),
        "1",
        "VS Code 自己的脚本没有运行"
    );

    // 工作区存着打开过哪些文件夹，两个都在说明窗口开出来了
    let folders = || {
        let all = fs::read_dir(data.join(r"User\workspaceStorage"));
        let all = all.into_iter().flatten().flatten();
        all.filter_map(|dir| fs::read_to_string(dir.path().join("workspace.json")).ok())
            .collect::<String>()
    };
    assert!(wait_long(|| folders().contains("/one")), "{}", folders());
    type_into(pid, "code two");
    assert!(wait_long(|| folders().contains("/two")), "{}", folders());
    assert_eq!(opened().unwrap().id(), first.id(), "又开了一个");
    assert!(first.alive());

    // 正常退出再打开：上次的终端带着旧的代理和编号，不能恢复
    fs::write(world.dir.join("quit.txt"), "").unwrap();
    assert!(wait_long(|| !first.alive()), "没有退出");
    fs::remove_file(world.dir.join("cmd.txt")).unwrap();
    type_into(pid, "code one");
    prompt("cmd");
    let shown = logs(&data, &LOGS);
    assert!(
        !shown.contains("Revived process"),
        "恢复了上次的终端：{shown}"
    );
    let second = opened().unwrap();
    assert_ne!(second.id(), first.id());

    network.stop().unwrap();
    assert!(wait_long(|| !second.alive()), "停止档案后还开着");
}
