//! `cli/ssh/curl.exe`：真实的 ioswitch.exe 副本启动 Windows 自带的 curl，只访问本机。
#![cfg(windows)]

use std::{
    io::{Read, Write},
    net::TcpListener,
    os::windows::process::CommandExt,
    process::Command,
};

use clean_env as _;
use ioswitch_terminal::protocol;

const NO_WINDOW: u32 = 0x0800_0000;

/// 每个请求都不查吊销，输出和退出码原样传回来。用户自己的 curl 配置照常读
#[test]
fn the_real_curl_runs_without_revocation_checks() {
    let root = std::env::temp_dir().join(format!("ioswitch curl 测试 {}", protocol::ticket()));
    let dir = root.join(r"cli\ssh");
    let made = Command::new(env!("CARGO_BIN_EXE_ioswitch"))
        .arg("__shims")
        .arg(&dir)
        .status()
        .unwrap();
    assert!(made.success());

    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", server.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut socket in server.incoming().flatten() {
            let _ = socket.read(&mut [0; 4096]);
            let reply = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
            let _ = socket.write_all(reply.as_bytes());
        }
    });
    let system = std::path::Path::new(&std::env::var_os("SystemRoot").unwrap()).join("System32");
    let run = |args: &[&str]| {
        Command::new(dir.join("curl.exe"))
            .args(args)
            .env(
                "PATH",
                std::env::join_paths([dir.as_path(), &system]).unwrap(),
            )
            .env("no_proxy", "127.0.0.1")
            .current_dir(&root)
            .creation_flags(NO_WINDOW)
            .output()
            .unwrap()
    };

    // curl 把实际用的选项写成代码
    let output = run(&["-sS", "--libcurl", "used.c", &url, "--next", "-sS", &url]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(output.stdout, b"okok");
    let used = std::fs::read_to_string(root.join("used.c")).unwrap();
    let count = |text: &str| used.matches(text).count();
    assert_eq!(count("CURLOPT_URL"), 2, "{used}");
    assert_eq!(count("CURLOPT_SSL_OPTIONS"), 2, "{used}");
    assert_eq!(count("CURLSSLOPT_NO_REVOKE"), 2, "{used}");

    // 不支持的协议，curl 自己的退出码是 1
    let output = run(&["-sS", "none://127.0.0.1"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let _ = std::fs::remove_dir_all(root);
}
