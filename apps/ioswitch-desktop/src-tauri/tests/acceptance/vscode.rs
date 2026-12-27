//! 受管终端里的 `code`。装了 VS Code 的电脑上才跑，数据和设置都放在临时目录里，
//! 不碰用户开着的和平时用的。

use ioswitch_desktop_lib::network::Shell;
use ioswitch_terminal::{fence, process::Process};

use super::terminal_cli::{cmd, desktop, shell_app, type_into};
use super::*;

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
    }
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

    network.stop().unwrap();
    assert!(wait_long(|| !first.alive()), "停止档案后还开着");
}
