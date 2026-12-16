//! 不打开界面，直接用真实线路激活档案并在其中运行命令，供真实环境验收使用。
//!
//! 用法：`cargo run --example profile -- <Clash 配置> <工作目录>`，然后从标准输入逐行读取：
//! - `use <节点名>` 激活绑定该节点的档案
//! - `run <脚本>` 在当前档案的 PowerShell 7 中运行脚本并等待结束
//! - `stop` 停止当前档案

use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

use ioswitch_desktop_lib::network::{App, Manager, Profile, Settings, clash};

fn main() {
    let args: Vec<PathBuf> = std::env::args_os().skip(1).map(Into::into).collect();
    let [file, work] = &args[..] else {
        panic!("用法：profile <Clash 配置> <工作目录>")
    };
    let core = std::env::var_os("IOSWITCH_MIHOMO").expect("未设置 IOSWITCH_MIHOMO");
    let dir = clash::data_dir().unwrap_or_else(|| file.parent().unwrap().into());
    let config = clash::ClashConfig::load(file, dir).unwrap_or_else(|e| panic!("{e}"));
    let mut settings = Settings::new(core.into(), work.join("run"), work.join("core.log"));
    settings.known_proxies = ioswitch_desktop_lib::network::known_proxy_ports(&config.ports());
    let manager = Manager::new(settings);
    let mut exits = HashMap::new();

    for line in io::stdin().lines() {
        let line = line.unwrap();
        let (command, value) = line.trim().split_once(' ').unwrap_or((line.trim(), ""));
        let result = match command {
            "use" => config.chain(value).and_then(|chain| {
                let exit_ip = exits.get(value).copied();
                manager.activate(
                    &Profile {
                        id: "profile".into(),
                        name: value.into(),
                        chain,
                        exit_ip,
                        lan: vec![],
                    },
                    &[],
                )?;
                let exit = manager.state().exit_ip.unwrap();
                exits.insert(value.to_string(), exit);
                fs::write(work.join("exit.txt"), exit.to_string()).unwrap();
                Ok(())
            }),
            "run" => run(&manager, work, value),
            "stop" => manager.stop().map(|()| manager.forget("profile")),
            "" => continue,
            _ => panic!("未知命令 {command}"),
        };
        match result {
            Ok(()) => println!("[{command}] 完成"),
            Err(e) => {
                println!("[{command}] 失败  {e}");
                std::process::exit(1);
            }
        }
    }
}

fn run(
    manager: &Manager,
    work: &Path,
    script: &str,
) -> Result<(), ioswitch_desktop_lib::network::Error> {
    let output = work.join("output.txt");
    let done = work.join("done.txt");
    let _ = fs::remove_file(&done);
    let quote = |path: &Path| format!("'{}'", path.display().to_string().replace('\'', "''"));
    let command = format!(
        "[Console]::OutputEncoding = [Text.Encoding]::UTF8; & {} *>&1 | Out-File -Encoding utf8 {}; 'done' | Set-Content {}",
        quote(Path::new(script)),
        quote(&output),
        quote(&done),
    );
    manager.launch(&App {
        name: "PowerShell".into(),
        program: "pwsh".into(),
        args: ["-NoProfile", "-Command", &command]
            .map(String::from)
            .to_vec(),
        cwd: None,
        console: false,
    })?;
    while !done.exists() {
        if let Some(error) = manager.state().error {
            println!("{error}");
            break;
        }
        thread::sleep(Duration::from_millis(200));
    }
    println!(
        "{}",
        fs::read_to_string(&output)
            .unwrap_or_default()
            .trim_start_matches('\u{feff}')
            .trim_end()
    );
    Ok(())
}
