use std::{
    fs::{self, File},
    io::{ErrorKind, Read, Write},
    os::windows::{fs::OpenOptionsExt, process::CommandExt},
    path::Path,
    process::Command,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use serde::Deserialize;
use sha2::{Digest, Sha256};
use tauri::{Emitter, Manager, State};

use crate::app::Core;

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

fn version(s: &str) -> Option<[u32; 4]> {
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
    let agent = agent(proxy, timeout, false)?;
    let mut last = String::new();
    for attempt in 0..MAX_ATTEMPTS {
        match agent.get(url).call() {
            Ok(mut response) => {
                let status = response.status().as_u16();
                if status == 200 {
                    match response.body_mut().read_to_vec() {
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

#[derive(Deserialize)]
struct Entry {
    name: String,
}

fn releases(p: &Package, proxy: Option<u16>) -> Result<Vec<String>> {
    let url = format!(
        "https://api.github.com/repos/microsoft/winget-pkgs/contents/manifests/{}",
        manifest_dir(p)
    );
    let data = fetch(&url, proxy, 20, Duration::from_secs(2), "检查更新失败")?;
    let entries: Vec<Entry> = serde_json::from_slice(&data).map_err(|_| "版本列表无效")?;
    let mut versions: Vec<_> = entries
        .into_iter()
        .filter_map(|e| Some((version(&e.name)?, e.name)))
        .collect();
    versions.sort_unstable_by(|a, b| b.cmp(a));
    versions.dedup_by_key(|e| e.0);
    Ok(versions.into_iter().map(|e| e.1).collect())
}

fn latest(p: &Package, proxy: Option<u16>) -> Result<String> {
    releases(p, proxy)?
        .into_iter()
        .next()
        .ok_or("没有找到可安装的版本".into())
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

fn script(action: &str, index: usize, package: &Path, ver: &str) -> Result<String> {
    let command = Path::new(&std::env::var_os("SystemRoot").ok_or("找不到 Windows 目录")?)
        .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let out = Command::new(command)
        .creation_flags(0x08000000)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            include_str!("downloads.ps1"),
        ])
        .env("IOSW_ACTION", action)
        .env("IOSW_INDEX", index.to_string())
        .env("IOSW_PACKAGE", package)
        .env("IOSW_VERSION", ver)
        .output()
        .map_err(|e| format!("无法启动 Windows PowerShell：{e}"))?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if out.status.success() {
        Ok(text)
    } else {
        Err(if text.is_empty() {
            "安装或读取版本失败，请检查 Windows PowerShell".into()
        } else {
            text
        })
    }
}

async fn worker<T: Send + 'static>(job: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tauri::async_runtime::spawn_blocking(job)
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn installed_apps() -> Result<Vec<String>> {
    worker(|| {
        let data = script("list", 0, Path::new(""), "")?;
        serde_json::from_str(&data).map_err(|_| "读取已安装版本失败".into())
    })
    .await
}

#[tauri::command]
pub async fn latest_app(core: State<'_, Arc<Core>>, index: usize) -> Result<String> {
    let port = proxy_port(&core)?;
    worker(move || latest(PACKAGES.get(index).ok_or("未知应用")?, Some(port))).await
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
        let home = app.path().home_dir().map_err(|e| e.to_string())?;
        install(&home, index, &ver, confirmed, Some(port), |status| {
            let _ = app.emit_to("main", "app-download", (index, status));
        })
    })
    .await
}

fn install(
    home: &Path,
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
    let dir = home.join(".ioswitch/download").join(p.id);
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
    progress("安装中".into());
    let result = script(
        if confirmed { "close" } else { "install" },
        index,
        &path,
        ver,
    )?;
    drop(checked);
    if result == "running" {
        return Ok(result);
    }
    if result != "ok" {
        return Err("无法确认安装结果".into());
    }
    fs::remove_file(&path).map_err(|_| "安装完成，但安装包清理失败")?;
    let _ = fs::remove_dir(dir);
    Ok(result)
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "仅在一次性 Windows CI 机器上安装六个应用"]
    fn real_install_updates() {
        assert_eq!(
            std::env::var("RUNNER_ENVIRONMENT").as_deref(),
            Ok("github-hosted")
        );
        let home = std::path::PathBuf::from(std::env::var_os("USERPROFILE").unwrap());
        let mut failed = vec![];
        for (index, p) in PACKAGES.iter().enumerate() {
            let run = || -> Result<()> {
                let versions = releases(p, None)?;
                for v in [versions.get(1).ok_or("没有旧版")?, &versions[0]] {
                    println!("{} {v}", p.id);
                    let result = install(&home, index, v, false, None, |_| {})?;
                    if result == "running" && install(&home, index, v, true, None, |_| {})? != "ok"
                    {
                        return Err("关闭失败".into());
                    }
                    if home.join(".ioswitch/download").join(p.id).exists() {
                        return Err("下载未清理".into());
                    }
                    if index >= 3 {
                        use ioswitch_terminal::account::Tool;
                        let command = [Tool::Codex, Tool::Claude, Tool::Agy][index - 3];
                        let tool = command.name();
                        let dir = home.join(".ioswitch/tools");
                        if dir.join(format!("{tool}.old")).exists()
                            || dir.join(format!("{tool}.new")).exists()
                        {
                            return Err("旧版本未清理".into());
                        }
                        let output = Command::new(command.installed().ok_or("受管终端未找到命令")?)
                            .arg("--version")
                            .output()
                            .map_err(|e| e.to_string())?;
                        let text = String::from_utf8_lossy(&output.stdout);
                        if !output.status.success() || !text.contains(v) {
                            return Err(format!(
                                "版本不符 {text} {}",
                                String::from_utf8_lossy(&output.stderr)
                            ));
                        }
                    }
                }
                Ok(())
            };
            if let Err(e) = run() {
                println!("{} FAILED: {e}", p.id);
                failed.push(p.id)
            } else {
                println!("{} PASS", p.id)
            }
        }
        assert!(failed.is_empty(), "{failed:?}");
    }

    #[test]
    fn cli_update_waits_for_exit_and_replaces_old_files() {
        use std::process::Stdio;
        let root =
            std::env::temp_dir().join(format!("ioswitch-download-test-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let dir = root.join(".ioswitch/tools/agy");
        fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("agy.exe");
        let cmd = std::env::var_os("SystemRoot").unwrap();
        let system = Path::new(&cmd).join("System32");
        fs::copy(system.join("cmd.exe"), &exe).unwrap();
        fs::write(dir.join("version"), "1.0").unwrap();
        let source = root.join("test-package");
        fs::write(&source, b"replacement").unwrap();
        let mut child = Command::new(&exe)
            .args(["/d", "/q"])
            .creation_flags(0x08000000)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        // 只允许测试自己启动的进程进入候选列表。
        let ps = include_str!("downloads.ps1").replace(
            "Get-Process -Name $processNames",
            &format!("Get-Process -Id {}", child.id()),
        );
        let run = |action: &str| {
            let out = Command::new(system.join(r"WindowsPowerShell\v1.0\powershell.exe"))
                .creation_flags(0x08000000)
                .args(["-NoProfile", "-NonInteractive", "-Command", &ps])
                .env("USERPROFILE", &root)
                .env("IOSW_ACTION", action)
                .env("IOSW_INDEX", "5")
                .env("IOSW_PACKAGE", &source)
                .env("IOSW_VERSION", "999.1")
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        assert_eq!(run("install"), "running");
        assert!(child.try_wait().unwrap().is_none());
        assert_eq!(run("close"), "ok");
        assert!(child.try_wait().unwrap().is_some());
        assert_eq!(fs::read(exe).unwrap(), b"replacement");
        assert!(!dir.with_extension("old").exists());
        assert!(!dir.with_extension("new").exists());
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

    #[test]
    fn cli_version_falls_back_to_stdout_when_pe_version_missing() {
        // -Command 传入带 UTF-8 BOM 的脚本会让首行 $ErrorActionPreference = 'Stop' 失效
        assert!(!include_str!("downloads.ps1").starts_with('\u{feff}'));
        let root =
            std::env::temp_dir().join(format!("ioswitch-cli-version-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let agy_dir = root.join(r"local\agy\bin");
        fs::create_dir_all(&agy_dir).unwrap();
        let exe = agy_dir.join("agy.exe");
        let cmd = std::env::var_os("SystemRoot").unwrap();
        let ps = Path::new(&cmd).join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
        // 编译一个不带 PE FileVersionInfo、但 --version 输出 1.6.5 的真 .exe
        let compile = Command::new(&ps)
            .creation_flags(0x08000000)
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "Add-Type -OutputType ConsoleApplication -OutputAssembly $env:IOSW_OUT -TypeDefinition 'public class P { public static void Main() { System.Console.WriteLine(\"1.6.5\"); } }'",
            ])
            .env("IOSW_OUT", &exe)
            .output()
            .unwrap();
        assert!(
            compile.status.success(),
            "编译测试 exe 失败：{}",
            String::from_utf8_lossy(&compile.stderr)
        );
        let out = Command::new(&ps)
            .creation_flags(0x08000000)
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                include_str!("downloads.ps1"),
            ])
            .env("USERPROFILE", &root)
            .env("LOCALAPPDATA", root.join("local"))
            .env("PATH", "")
            .env("IOSW_ACTION", "list")
            .env("IOSW_INDEX", "0")
            .env("IOSW_PACKAGE", "")
            .env("IOSW_VERSION", "")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "读取版本失败：{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let versions: Vec<String> = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(versions[5], "1.6.5");
        let _ = fs::remove_dir_all(&root);
    }
}
