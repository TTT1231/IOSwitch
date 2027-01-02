use std::{
    fs::{self, File},
    io::{Cursor, ErrorKind, Read, Write},
    os::windows::fs::OpenOptionsExt,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};

use serde::Deserialize;
use sha2::{Digest, Sha256};
use tauri::{Emitter, State};

use crate::{
    app::Core,
    installs::{INSTALLING, Places},
    sqlite::Reader,
};

type Result<T> = std::result::Result<T, String>;

struct Package {
    id: &'static str,
    host: &'static str,
    extension: &'static str,
}

const PACKAGES: [Package; 6] = [
    Package {
        id: "OpenAI.ChatGPT",
        host: "https://persistent.oaistatic.com/codex-app-prod/",
        extension: "msix",
    },
    Package {
        id: "Anthropic.Claude",
        host: "https://downloads.claude.ai/releases/",
        extension: "msix",
    },
    Package {
        id: "Google.Antigravity",
        host: "https://storage.googleapis.com/antigravity-public/antigravity-hub/",
        extension: "exe",
    },
    Package {
        id: "OpenAI.Codex",
        host: "https://github.com/openai/codex/releases/download/",
        extension: "zip",
    },
    Package {
        id: "Anthropic.ClaudeCode",
        host: "https://downloads.claude.ai/claude-code-releases/",
        extension: "exe",
    },
    Package {
        id: "Google.AntigravityCLI",
        host: "https://storage.googleapis.com/antigravity-public/antigravity-cli/",
        extension: "exe",
    },
];

pub fn version(s: &str) -> Option<[u32; 4]> {
    let mut parts = [0; 4];
    if !s.contains('.') {
        return None;
    }
    for (i, v) in s.split('.').enumerate() {
        *parts.get_mut(i)? = v.parse().ok()?;
    }
    Some(parts)
}

fn proxy_port(core: &Core) -> Result<u16> {
    core.network()
        .run()
        .map(|run| run.proxy_port)
        .ok_or_else(|| "请先激活档案".into())
}

fn agent(proxy: Option<u16>, timeout: u64, status_as_error: bool) -> Result<ureq::Agent> {
    let mut builder = ureq::Agent::config_builder()
        .user_agent("IOSwitch")
        .timeout_global(Some(Duration::from_secs(timeout)))
        .http_status_as_error(status_as_error);
    builder = match proxy {
        Some(port) => {
            let proxy =
                ureq::Proxy::new(&format!("http://127.0.0.1:{port}")).map_err(|e| e.to_string())?;
            builder.proxy(Some(proxy))
        }
        None => builder.proxy(None),
    };
    Ok(builder.build().new_agent())
}

fn retryable_error(error: &ureq::Error) -> bool {
    match error {
        ureq::Error::Timeout(_) => true,
        ureq::Error::Io(io) => matches!(
            io.kind(),
            ErrorKind::ConnectionReset
                | ErrorKind::ConnectionAborted
                | ErrorKind::UnexpectedEof
                | ErrorKind::BrokenPipe
                | ErrorKind::TimedOut
                | ErrorKind::Interrupted
        ),
        _ => false,
    }
}

fn fetch(
    url: &str,
    proxy: Option<u16>,
    timeout: u64,
    base_delay: Duration,
    prefix: &str,
) -> Result<Vec<u8>> {
    const MAX_ATTEMPTS: u32 = 4;
    const LIMIT: u64 = 64 << 20;
    let agent = agent(proxy, timeout, false)?;
    let mut last = String::new();
    for attempt in 0..MAX_ATTEMPTS {
        match agent.get(url).call() {
            Ok(mut response) => {
                let status = response.status().as_u16();
                if status == 200 {
                    match response.body_mut().with_config().limit(LIMIT).read_to_vec() {
                        Ok(data) => return Ok(data),
                        Err(error) => {
                            last = error.to_string();
                            if !retryable_error(&error) || attempt + 1 == MAX_ATTEMPTS {
                                return Err(format!("{prefix}：{last}"));
                            }
                            thread::sleep(base_delay * (1 << attempt));
                            continue;
                        }
                    }
                }
                last = format!("http status: {status}");
                let retryable = status == 429 || (500..600).contains(&status);
                if !retryable || attempt + 1 == MAX_ATTEMPTS {
                    return Err(format!("{prefix}：{last}"));
                }
                let retry_after = response
                    .headers()
                    .get("retry-after")
                    .and_then(|v| v.to_str().ok()?.trim().parse::<u64>().ok())
                    .map(|secs| Duration::from_secs(secs.min(15)));
                let delay = retry_after.unwrap_or_else(|| base_delay * (1 << attempt));
                thread::sleep(delay);
            }
            Err(error) => {
                last = error.to_string();
                if !retryable_error(&error) || attempt + 1 == MAX_ATTEMPTS {
                    return Err(format!("{prefix}：{last}"));
                }
                thread::sleep(base_delay * (1 << attempt));
            }
        }
    }
    Err(format!("{prefix}：{last}"))
}

fn manifest_dir(p: &Package) -> String {
    format!("{}/{}", p.id[..1].to_lowercase(), p.id.replace('.', "/"))
}

/// winget 自己用的索引，一份里有全部应用的最新版本。
/// 不要用 GitHub 的接口查：它每个 IP 每小时只给 60 次，机场节点的 IP 很多人共用，常常一次都查不了（403）
const INDEX: &str = "https://cdn.winget.microsoft.com/cache/source2.msix";

/// 从索引里取六个应用的最新版本，没有的是空的
fn index_versions(package: Vec<u8>) -> Result<Vec<String>> {
    static COUNT: AtomicUsize = AtomicUsize::new(0);
    let broken = |_| "版本列表无效".to_string();
    let file = std::env::temp_dir().join(format!(
        "ioswitch-index-{}-{}.db",
        std::process::id(),
        COUNT.fetch_add(1, Ordering::Relaxed)
    ));
    let read = || -> Result<Vec<String>> {
        let mut archive =
            zip::ZipArchive::new(Cursor::new(package)).map_err(|_| "版本列表无效".to_string())?;
        let mut index = archive
            .by_name("Public/index.db")
            .map_err(|_| "版本列表无效".to_string())?;
        let mut db = File::create(&file).map_err(|e| format!("保存版本列表失败：{e}"))?;
        std::io::copy(&mut index, &mut db).map_err(|e| format!("保存版本列表失败：{e}"))?;
        drop(db);
        let mut versions = vec![String::new(); PACKAGES.len()];
        let reader = Reader::open(&file).map_err(broken)?;
        for (i, p) in PACKAGES.iter().enumerate() {
            let sql = format!(
                "SELECT 0, latest_version FROM packages WHERE id = '{}'",
                p.id
            );
            reader
                .rows(&sql, 0, |_, text| {
                    let text = String::from_utf8_lossy(text).into_owned();
                    if version(&text).is_some() {
                        versions[i] = text;
                    }
                })
                .map_err(broken)?;
        }
        Ok(versions)
    };
    let versions = read();
    let _ = fs::remove_file(&file);
    versions
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Manifest {
    package_identifier: String,
    package_version: String,
    installers: Vec<Installer>,
}
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Installer {
    architecture: String,
    installer_url: String,
    installer_sha256: String,
}

fn installer(p: &Package, v: &str, proxy: Option<u16>) -> Result<Installer> {
    if version(v).is_none() {
        return Err("无效版本".into());
    }
    let url = format!(
        "https://raw.githubusercontent.com/microsoft/winget-pkgs/master/manifests/{}/{v}/{}.installer.yaml",
        manifest_dir(p),
        p.id
    );
    let data = fetch(&url, proxy, 30, Duration::from_secs(2), "获取安装信息失败")?;
    select(p, v, &data)
}
fn select(p: &Package, v: &str, data: &[u8]) -> Result<Installer> {
    let m: Manifest = serde_yaml_ng::from_slice(data).map_err(|_| "安装信息无效")?;
    if m.package_identifier != p.id || m.package_version != v {
        return Err("安装信息不匹配".into());
    }
    m.installers
        .into_iter()
        .find(|i| {
            i.architecture == "x64"
                && i.installer_url.starts_with(p.host)
                && i.installer_url.ends_with(p.extension)
                && i.installer_sha256.len() == 64
                && i.installer_sha256.bytes().all(|c| c.is_ascii_hexdigit())
        })
        .ok_or("未找到适用的官方安装包".into())
}

static BUSY: [Mutex<()>; 6] = [const { Mutex::new(()) }; 6];
static CANCEL: [AtomicBool; 6] = [const { AtomicBool::new(false) }; 6];

async fn worker<T: Send + 'static>(job: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tauri::async_runtime::spawn_blocking(job)
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn installed_apps() -> Result<Vec<String>> {
    worker(|| Places::current()?.list()).await
}

#[tauri::command]
pub async fn latest_apps(core: State<'_, Arc<Core>>) -> Result<Vec<String>> {
    let port = proxy_port(&core)?;
    worker(move || {
        let data = fetch(
            INDEX,
            Some(port),
            60,
            Duration::from_secs(2),
            "检查更新失败",
        )?;
        index_versions(data)
    })
    .await
}

#[tauri::command]
pub fn cancel_download(index: usize) {
    if let Some(flag) = CANCEL.get(index) {
        flag.store(true, Ordering::Release)
    }
}

fn transfer(
    mut reader: impl Read,
    mut file: impl Write,
    hash: &str,
    mut progress: impl FnMut(u64) -> Result<()>,
) -> Result<()> {
    let mut buf = vec![0; 128 * 1024];
    let mut digest = Sha256::new();
    let mut total = 0;
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| format!("下载中断：{e}"))?;
        if n == 0 {
            break;
        }
        total += n as u64;
        progress(total)?;
        file.write_all(&buf[..n])
            .map_err(|e| format!("保存安装包失败：{e}"))?;
        digest.update(&buf[..n]);
    }
    if !digest
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>()
        .eq_ignore_ascii_case(hash)
    {
        return Err("安装包校验失败，请重新下载".into());
    }
    file.flush().map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn install_app(
    app: tauri::AppHandle,
    core: State<'_, Arc<Core>>,
    index: usize,
    ver: String,
    confirmed: bool,
) -> Result<String> {
    let port = proxy_port(&core)?;
    worker(move || {
        let places = Places::current()?;
        install(&places, index, &ver, confirmed, Some(port), |status| {
            let _ = app.emit_to("main", "app-download", (index, status));
        })
    })
    .await
}

fn install(
    places: &Places,
    index: usize,
    ver: &str,
    confirmed: bool,
    proxy: Option<u16>,
    progress: impl Fn(String),
) -> Result<String> {
    let p = PACKAGES.get(index).ok_or("未知应用")?;
    let _lock = BUSY[index].try_lock().map_err(|_| "正在安装")?;
    let flag = &CANCEL[index];
    flag.store(false, Ordering::Release);
    let dir = places.home.join(".ioswitch/download").join(p.id);
    let info = installer(p, ver, proxy)?;
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = dir.join(format!("installer.{}", p.extension));
    let canceled = || {
        if flag.load(Ordering::Acquire) {
            Err("已取消".to_string())
        } else {
            Ok(())
        }
    };
    canceled()?;
    // 一直持有只允许共享读取的文件句柄，避免校验之后到安装之前文件被替换。
    let open = || File::options().read(true).share_mode(1).open(&path);
    let valid = |f: &File| transfer(f, std::io::sink(), &info.installer_sha256, |_| canceled());
    let cached = open().ok().filter(|file| valid(file).is_ok());
    canceled()?;
    let checked = if let Some(file) = cached {
        file
    } else {
        let mut response = agent(proxy, 1800, true)?
            .get(&info.installer_url)
            .call()
            .map_err(|e| {
                let _ = fs::remove_dir(&dir);
                format!("下载失败：{e}")
            })?;
        let size = response
            .headers()
            .get("content-length")
            .and_then(|s| s.to_str().ok()?.parse::<u64>().ok())
            .unwrap_or(0);
        let mut last = 0;
        let reader = response.body_mut().as_reader();
        if path.exists() {
            fs::remove_file(&path).map_err(|e| e.to_string())?
        }
        let file = File::create_new(&path).map_err(|e| e.to_string())?;
        let done = transfer(reader, file, &info.installer_sha256, |total| {
            canceled()?;
            let value = if size == 0 {
                total / 1048576
            } else {
                100 * total / size
            };
            if value != last {
                last = value;
                progress(if size == 0 {
                    format!("{value} MB")
                } else {
                    format!("{value}%")
                });
            }
            Ok(())
        });
        if let Err(e) = done {
            let _ = fs::remove_file(&path);
            let _ = fs::remove_dir(&dir);
            return Err(e);
        }
        let file = open().map_err(|e| e.to_string())?;
        valid(&file)?;
        file
    };
    canceled()?;
    progress(INSTALLING.into());
    let done = places.install(
        index,
        &path,
        ver,
        confirmed,
        ioswitch_terminal::process::snapshot,
        |status| progress(status.into()),
    )?;
    drop(checked);
    if !done {
        return Ok("running".into());
    }
    fs::remove_file(&path).map_err(|_| "安装完成，但安装包清理失败")?;
    let _ = fs::remove_dir(dir);
    Ok("ok".into())
}
#[cfg(test)]
mod tests {
    use std::{cell::RefCell, path::Path, process::Command, time::Instant};

    use ioswitch_terminal::{
        account::Tool,
        process::{current_elevated, run_elevated_within},
    };

    use super::*;
    use crate::installs::WAITING;

    /// 装旧版要知道有哪些版本，索引里只有最新的。从 GitHub 的网页里读，它的接口按出口 IP 限次数
    fn releases(p: &Package, proxy: Option<u16>) -> Result<Vec<String>> {
        let url = format!(
            "https://github.com/microsoft/winget-pkgs/tree/master/manifests/{}",
            manifest_dir(p)
        );
        let page = fetch(&url, proxy, 30, Duration::from_secs(2), "检查更新失败")?;
        let name = regex::Regex::new(r#""name":"([0-9]+(?:\.[0-9]+)+)""#).unwrap();
        let mut versions: Vec<_> = name
            .captures_iter(&String::from_utf8_lossy(&page))
            .filter_map(|found| Some((version(&found[1])?, found[1].to_owned())))
            .collect();
        versions.sort_unstable_by(|a, b| b.cmp(a));
        versions.dedup_by_key(|e| e.0);
        Ok(versions.into_iter().map(|e| e.1).collect())
    }

    /// 正在运行的档案的代理端口。和正式版一样经它下载，不走本机网络
    fn running_profile() -> Option<u16> {
        let data = std::env::var_os("LOCALAPPDATA")?;
        let mut dirs = vec![Path::new(&data).join(r"com.ioswitch.desktop\mihomo")];
        while let Some(dir) = dirs.pop() {
            for path in fs::read_dir(dir).ok()?.flatten().map(|entry| entry.path()) {
                if path.is_dir() {
                    dirs.push(path);
                } else if path.ends_with("mihomo-controller.json") {
                    let saved: serde_json::Value =
                        serde_json::from_slice(&fs::read(path).ok()?).ok()?;
                    let port = u16::try_from(saved["proxy_port"].as_u64()?).ok()?;
                    if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
                        return Some(port);
                    }
                }
            }
        }
        None
    }

    /// 卸掉装过的，才能从旧版装起
    fn uninstall(places: &Places, index: usize) -> Result<()> {
        let installed = || Places::list(places).map(|all| !all[index].is_empty());
        if !installed()? {
            return Ok(());
        }
        match index {
            0 | 1 => {
                let name = ["OpenAI.Codex", "Claude"][index];
                let system = std::env::var_os("SystemRoot").ok_or("找不到 Windows 目录")?;
                let powershell =
                    Path::new(&system).join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
                let args = format!(
                    "-NoProfile -Command \"Get-AppxPackage -Name {name} | Remove-AppxPackage\""
                );
                run_elevated_within(&powershell, &args, Duration::from_secs(300), || {})
                    .map_err(|e| format!("卸载失败：{e:?}"))?;
            }
            2 => {
                let dir = places.local.join(r"Programs\antigravity");
                let setup = fs::read_dir(&dir)
                    .map_err(|e| e.to_string())?
                    .flatten()
                    .map(|entry| entry.path())
                    .find(|path| {
                        let name = path.file_name().unwrap_or_default().to_string_lossy();
                        name.starts_with("Uninstall") && name.ends_with(".exe")
                    })
                    .ok_or("没有找到卸载程序")?;
                Command::new(setup)
                    .arg("/S")
                    .status()
                    .map_err(|e| e.to_string())?;
            }
            _ => {
                let name = ["codex", "claude", "agy"][index - 3];
                let dir = places.home.join(".ioswitch/tools").join(name);
                if dir.exists() {
                    fs::remove_dir_all(dir).map_err(|e| e.to_string())?;
                }
            }
        }
        // 卸载程序会先退出，再在后台接着删
        let end = Instant::now() + Duration::from_secs(60);
        while installed()? {
            if Instant::now() > end {
                return Err("没有卸载干净，可能还用别的方式装过".into());
            }
            thread::sleep(Duration::from_secs(1));
        }
        Ok(())
    }

    /// 装一个版本，再核对装好了、没有留下多余的文件。返回有没有请管理员确认
    fn install_one(places: &Places, index: usize, ver: &str, proxy: u16) -> Result<bool> {
        let p = &PACKAGES[index];
        let steps = RefCell::new(vec![]);
        let run = |confirmed| {
            install(places, index, ver, confirmed, Some(proxy), |step| {
                steps.borrow_mut().push(step)
            })
        };
        if run(false)? == "running" && run(true)? != "ok" {
            return Err("关闭失败".into());
        }
        let asked = steps.borrow().iter().any(|step| step == WAITING);
        if places.home.join(".ioswitch/download").join(p.id).exists() {
            return Err("下载未清理".into());
        }
        if index < 3 {
            return Ok(asked);
        }
        let command = [Tool::Codex, Tool::Claude, Tool::Agy][index - 3];
        let dir = places.home.join(".ioswitch/tools");
        if ["old", "new"].iter().any(|end| {
            let left = format!("{}.{end}", command.name());
            dir.join(left).exists()
        }) {
            return Err("旧版本未清理".into());
        }
        let output = Command::new(command.installed().ok_or("受管终端未找到命令")?)
            .arg("--version")
            .output()
            .map_err(|e| e.to_string())?;
        let text = String::from_utf8_lossy(&output.stdout);
        if !output.status.success() || !text.contains(ver) {
            return Err(format!(
                "版本不符 {text} {}",
                String::from_utf8_lossy(&output.stderr)
            ));
        }
        Ok(asked)
    }

    /// 六个应用都真的卸载、装旧版、更新到新版。会删掉电脑上装的，只由 pnpm verify --effect 运行
    #[test]
    #[ignore = "会卸载再重装电脑上的应用，用 pnpm verify --effect 跑"]
    fn real_install_updates() {
        assert_eq!(
            std::env::var("IOSWITCH_TEST_INSTALLS").as_deref(),
            Ok("1"),
            "会卸载电脑上的应用，用 pnpm verify --effect 跑"
        );
        let proxy = running_profile().expect("请先打开 IOSwitch，激活一个档案");
        let mut places = Places::current().unwrap();
        let test = std::env::current_exe().unwrap();
        // 测试程序放在 target/debug 下面几层，不同版本的 Cargo 不一样
        places.program = test
            .ancestors()
            .map(|dir| dir.join("ioswitch-desktop.exe"))
            .find(|exe| exe.is_file())
            .expect("没有构建 ioswitch-desktop.exe");
        let mut failed = vec![];
        for (index, p) in PACKAGES.iter().enumerate() {
            let run = || -> Result<()> {
                let versions = releases(p, Some(proxy))?;
                uninstall(&places, index)?;
                let old = versions.get(1).ok_or("没有旧版")?;
                println!("{} {old}", p.id);
                // 带系统服务的，普通身份第一次装要请管理员确认。服务装过以后，更新时 Windows 不一定要
                let asked = install_one(&places, index, old, proxy)?;
                if asked != (index < 2 && !current_elevated()) {
                    return Err(format!("第一次安装时管理员确认不对：{asked}"));
                }
                println!("{} {}", p.id, versions[0]);
                install_one(&places, index, &versions[0], proxy)?;
                Ok(())
            };
            match run() {
                Ok(()) => println!("{} PASS", p.id),
                Err(e) => {
                    println!("{} FAILED: {e}", p.id);
                    failed.push(p.id);
                }
            }
        }
        assert!(failed.is_empty(), "{failed:?}");
    }

    #[test]
    fn latest_versions_come_from_the_winget_index() {
        let root = std::env::temp_dir().join(format!("ioswitch-index-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir(&root).unwrap();
        let db = root.join("index.db");
        crate::sqlite::run(
            &db,
            "CREATE TABLE packages(rowid INTEGER PRIMARY KEY, id TEXT NOT NULL, latest_version TEXT NOT NULL);
             INSERT INTO packages(id, latest_version) VALUES
                ('Anthropic.ClaudeCode', '2.1.356'), ('OpenAI.CodexOther', '9.9.9'),
                ('OpenAI.ChatGPT', '26.1218.14179.0'), ('OpenAI.Codex', 'Unknown');",
        )
        .unwrap();
        let mut zip = zip::ZipWriter::new(Cursor::new(vec![]));
        zip.start_file("Public/index.db", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(&fs::read(&db).unwrap()).unwrap();
        let package = zip.finish().unwrap().into_inner();
        let versions = index_versions(package).unwrap();
        assert_eq!(versions, ["26.1218.14179.0", "", "", "", "2.1.356", ""]);
        assert!(index_versions(b"not a package".to_vec()).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn versions_sort_numerically() {
        assert!(version("2.10.0") > version("2.9.99"));
        assert_eq!(version("2.10.0"), version("2.10.0.0"));
        for invalid in ["latest", "2.4-beta", "../2.3", "1.2.3.4.5"] {
            assert!(version(invalid).is_none());
        }
    }

    #[test]
    fn only_official_x64_packages() {
        for p in &PACKAGES {
            let yaml = format!(
                "PackageIdentifier: {}\nPackageVersion: 1.2.3\nInstallers:\n- Architecture: x64\n  InstallerUrl: {}test.{}\n  InstallerSha256: {}",
                p.id,
                p.host,
                p.extension,
                "a".repeat(64)
            );
            let valid = |s: &str| select(p, "1.2.3", s.as_bytes()).is_ok();
            assert!(valid(&yaml));
            assert!(!valid(&yaml.replace(p.host, "https://example.com/")));
            assert!(!valid(&yaml.replace("x64", "arm64")));
            assert!(!valid(&yaml.replace("1.2.3", "1.2.4")));
        }
    }

    #[test]
    fn verify_before_installing() {
        let data = b"abc".as_slice();
        let hash = "BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD";
        let mut file = vec![];
        transfer(data, &mut file, hash, |_| Ok(())).unwrap();
        assert_eq!(file, data);
        assert!(transfer(&data[..2], std::io::sink(), hash, |_| Ok(())).is_err());
        assert!(transfer(data, std::io::sink(), hash, |_| Err("取消".into())).is_err());
    }

    #[test]
    fn fetch_retries_transient_429_and_5xx() {
        use std::io::BufRead;
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let replies = [
                "HTTP/1.1 429 Too Many Requests\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
            ];
            for reply in replies {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = std::io::BufReader::new(&stream);
                let mut line = String::new();
                while reader.read_line(&mut line).unwrap() > 0 {
                    if line == "\r\n" || line == "\n" {
                        break;
                    }
                    line.clear();
                }
                stream.write_all(reply.as_bytes()).unwrap();
            }
        });
        let data = fetch(
            &format!("http://{addr}/manifest.yaml"),
            None,
            5,
            Duration::from_millis(10),
            "获取安装信息失败",
        )
        .unwrap();
        assert_eq!(data, b"ok");
        server.join().unwrap();
    }

    #[test]
    fn fetch_retries_connection_reset() {
        use std::io::BufRead;
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            // 第一次直接关闭连接模拟意外断开，第二次正常返回
            let (stream, _) = listener.accept().unwrap();
            drop(stream);
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = std::io::BufReader::new(&stream);
            let mut line = String::new();
            while reader.read_line(&mut line).unwrap() > 0 {
                if line == "\r\n" || line == "\n" {
                    break;
                }
                line.clear();
            }
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .unwrap();
        });
        let data = fetch(
            &format!("http://{addr}/manifest.yaml"),
            None,
            5,
            Duration::from_millis(10),
            "获取安装信息失败",
        )
        .unwrap();
        assert_eq!(data, b"ok");
        server.join().unwrap();
    }

    #[test]
    fn fetch_uses_profile_proxy_without_direct_fallback() {
        use std::io::BufRead;
        use std::net::TcpListener;

        let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
        let proxy_port = proxy.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let (mut stream, _) = proxy.accept().unwrap();
            let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
            let mut request_line = String::new();
            reader.read_line(&mut request_line).unwrap();
            let mut line = String::new();
            while reader.read_line(&mut line).unwrap() > 0 {
                if line == "\r\n" || line == "\n" {
                    break;
                }
                line.clear();
            }
            if request_line.starts_with("CONNECT example.invalid:80 ") {
                stream
                    .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                    .unwrap();
                request_line.clear();
                reader.read_line(&mut request_line).unwrap();
                line.clear();
                while reader.read_line(&mut line).unwrap() > 0 {
                    if line == "\r\n" || line == "\n" {
                        break;
                    }
                    line.clear();
                }
                assert!(
                    request_line.starts_with("GET /manifest.yaml "),
                    "代理隧道内请求不对：{request_line}"
                );
            } else {
                assert!(
                    request_line.starts_with("GET http://example.invalid/manifest.yaml "),
                    "请求没有经代理发出：{request_line}"
                );
            }
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nproxy",
                )
                .unwrap();
        });
        let data = fetch(
            "http://example.invalid/manifest.yaml",
            Some(proxy_port),
            5,
            Duration::from_millis(10),
            "获取安装信息失败",
        )
        .unwrap();
        assert_eq!(data, b"proxy");
        server.join().unwrap();

        // 代理已关闭，目标本地端口仍在线，也不能退回直连
        let direct = TcpListener::bind("127.0.0.1:0").unwrap();
        let direct_addr = direct.local_addr().unwrap();
        let result = fetch(
            &format!("http://{direct_addr}/manifest.yaml"),
            Some(proxy_port),
            2,
            Duration::from_millis(10),
            "获取安装信息失败",
        );
        assert!(result.is_err());
    }
}
