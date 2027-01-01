//! 查应用装没装、装的是哪个版本，还有安装。
//!
//! 直接调系统接口，不要改回隐藏运行的 PowerShell 脚本：安全软件会当成恶意程序拦下，版本也就查不到了。

use std::{
    ffi::{OsStr, OsString},
    fs::{self, File},
    io,
    os::windows::{ffi::OsStrExt as _, process::CommandExt as _},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    ptr,
    sync::mpsc,
    thread,
    time::Duration,
};

use ioswitch_terminal::process::{self, Entry, Process, Refused, same_file};
use regex::Regex;
use windows::{
    Foundation::Uri,
    Management::Deployment::{DeploymentOptions, PackageManager},
    core::{HRESULT, HSTRING},
};
use windows_sys::Win32::{
    Foundation::{
        ERROR_ACCESS_DENIED, ERROR_ELEVATION_REQUIRED,
        ERROR_PACKAGED_SERVICE_REQUIRES_ADMIN_PRIVILEGES, ERROR_PACKAGES_IN_USE,
    },
    Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW},
    System::Threading::CREATE_NO_WINDOW,
};

use crate::{browser, downloads::version};

type Result<T> = std::result::Result<T, String>;

const FAMILIES: [&str; 2] = ["OpenAI.Codex_2p2nqsd0c76g0", "Claude_pzs8sxrjxfjjc"];
const TOOLS: [&str; 3] = ["codex", "claude", "agy"];
const CODEX: &str = "codex-x86_64-pc-windows-msvc";
/// 装了，但读不出版本
const UNKNOWN: &str = "已安装";
pub const WAITING: &str = "等待管理员确认";
pub const INSTALLING: &str = "安装中";

/// 以管理员身份运行自己时的第一个参数，后面是用户的 SID、`close` 或 `install`、安装包
const COMMAND: &str = "__install";
/// 确认时用了另一个 Windows 账号，装了也是装给那个账号
const OTHER_USER: u32 = 1;
const BAD_ARGS: u32 = 2;
const ELEVATED_LIMIT: Duration = Duration::from_secs(15 * 60);

fn exe_name(index: usize) -> &'static str {
    ["ChatGPT", "claude", "Antigravity", CODEX, "claude", "agy"][index]
}

/// 找应用要看的几个位置
pub struct Places {
    pub home: PathBuf,
    pub local: PathBuf,
    pub path: OsString,
    /// 请管理员确认后运行的程序，就是 IOSwitch 自己
    pub program: PathBuf,
}

impl Places {
    pub fn current() -> Result<Self> {
        let dir = |name| std::env::var_os(name).map(PathBuf::from);
        Ok(Self {
            home: dir("USERPROFILE").ok_or("找不到用户目录")?,
            local: dir("LOCALAPPDATA").ok_or("找不到用户目录")?,
            path: std::env::var_os("PATH").unwrap_or_default(),
            program: std::env::current_exe().map_err(|error| error.to_string())?,
        })
    }

    fn tools(&self) -> PathBuf {
        self.home.join(r".ioswitch\tools")
    }

    /// 六个应用装的版本，没装的是空的
    pub fn list(&self) -> Result<Vec<String>> {
        (0..6).map(|index| self.installed(index)).collect()
    }

    fn installed(&self, index: usize) -> Result<String> {
        match index {
            0 | 1 => {
                let found = package_version(FAMILIES[index])
                    .map_err(|error| format!("读取已安装版本失败：{}", error.message()))?;
                let legacy = self.local.join(r"AnthropicClaude\claude.exe");
                Ok(found
                    .or_else(|| (index == 1).then(|| file_version(&legacy))?)
                    .unwrap_or_default())
            }
            2 => {
                let exe = self.local.join(r"Programs\antigravity\Antigravity.exe");
                Ok(file_version(&exe).unwrap_or_default())
            }
            _ => Ok(self.tool(index)),
        }
    }

    fn tool(&self, index: usize) -> String {
        let name = TOOLS[index - 3];
        let own = self.tools().join(name);
        let exe = own.join(format!("{}.exe", exe_name(index)));
        if exe.is_file() {
            return tool_version(&exe).unwrap_or_else(|| {
                let text = fs::read_to_string(own.join("version")).unwrap_or_default();
                text.lines().next().unwrap_or_default().trim().to_owned()
            });
        }
        let file = format!("{name}.exe");
        let mut dirs: Vec<_> = std::env::split_paths(&self.path).collect();
        dirs.push(self.home.join(r".local\bin"));
        if name == "agy" {
            dirs.push(self.local.join(r"agy\bin"));
        }
        // 桌面应用自带的和受管终端的入口不算
        let skip =
            pattern(r"\\(WindowsApps|AnthropicClaude|OpenAI\\Codex|cli\\(codex|claude|agy))\\");
        let mut unknown = false;
        for exe in dirs.iter().map(|dir| dir.join(&file)) {
            if skip.is_match(&exe.to_string_lossy()) || !exe.is_file() {
                continue;
            }
            if let Some(version) = tool_version(&exe) {
                return version;
            }
            unknown = true;
        }
        let npm = match name {
            "codex" => Some("@openai/codex"),
            "claude" => Some("@anthropic-ai/claude-code"),
            _ => None,
        };
        let npm = npm.and_then(|package| {
            std::env::split_paths(&self.path).find_map(|dir| {
                let file = dir.join("node_modules").join(package).join("package.json");
                let json: serde_json::Value = serde_json::from_slice(&fs::read(file).ok()?).ok()?;
                Some(json["version"].as_str()?.to_owned())
            })
        });
        npm.unwrap_or_else(|| if unknown { UNKNOWN } else { "" }.to_owned())
    }

    /// 更新前要关掉的进程
    fn running(&self, index: usize, entries: &[Entry]) -> Vec<Process> {
        let image = pattern(
            [
                r"\\WindowsApps\\OpenAI\.Codex_[^\\]+_2p2nqsd0c76g0\\app\\ChatGPT\.exe$",
                r"\\WindowsApps\\Claude_[^\\]+_pzs8sxrjxfjjc\\app\\claude\.exe$|\\AnthropicClaude\\(app-[^\\]+\\)?claude\.exe$",
                r"\\Antigravity\\Antigravity\.exe$",
                r"\\(codex|codex-x86_64-pc-windows-msvc)\.exe$",
                r"\\claude\.exe$",
                r"\\agy\.exe$",
            ][index],
        );
        let mut names = vec![format!("{}.exe", exe_name(index))];
        if index == 3 {
            names.push("codex.exe".into());
        }
        let session = process::current_session();
        entries
            .iter()
            .filter(|entry| {
                names
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(&entry.name))
                    && process::session_of(entry.pid).is_ok_and(|id| id == session)
            })
            // 以管理员身份运行的没有权限结束，也要算上，不然会以为已经关了
            .filter_map(|entry| {
                Process::open(entry.pid)
                    .or_else(|_| Process::open_query(entry.pid))
                    .ok()
            })
            .filter(|process| {
                process.alive()
                    && process.image().is_ok_and(|path| {
                        image.is_match(&path.to_string_lossy())
                            && (index < 3 || self.owns(index, &path))
                    })
            })
            .collect()
    }

    /// 是装的命令，不是别的程序自带的
    fn owns(&self, index: usize, exe: &Path) -> bool {
        const BUNDLED: &str = r"\\(WindowsApps|AnthropicClaude|OpenAI\\Codex|\.vscode[^\\]*\\extensions|cli\\(codex|claude|agy))\\";
        const MANAGERS: &str = r"\\(node_modules\\(@openai\\codex|@anthropic-ai\\claude-code)|WinGet\\Packages\\(OpenAI\.Codex|Anthropic\.ClaudeCode|Google\.AntigravityCLI))";
        let text = exe.to_string_lossy();
        if pattern(BUNDLED).is_match(&text) {
            return false;
        }
        if pattern(MANAGERS).is_match(&text) {
            return true;
        }
        let Some(dir) = exe.parent() else {
            return false;
        };
        [
            self.tools().join(TOOLS[index - 3]),
            self.home.join(r".local\bin"),
            self.local.join(r"agy\bin"),
        ]
        .into_iter()
        .chain(std::env::split_paths(&self.path))
        .any(|known| same_file(&known, dir))
    }

    /// 安装或更新。返回 `false` 是程序还开着，要先问用户，`close` 是用户同意关掉
    pub fn install(
        &self,
        index: usize,
        source: &Path,
        target: &str,
        close: bool,
        entries: impl Fn() -> io::Result<Vec<Entry>>,
        status: impl Fn(&str),
    ) -> Result<bool> {
        let wanted = version(target).ok_or("无效版本")?;
        if version(&self.installed(index)?).is_some_and(|now| now >= wanted) {
            return Err("当前版本已更新，请重新检查".into());
        }
        let running = || {
            entries()
                .map(|entries| self.running(index, &entries))
                .map_err(|error| format!("读取运行中的程序失败：{error}"))
        };
        let open = running()?;
        if !open.is_empty() {
            if !close {
                return Ok(false);
            }
            stop(&open, index < 3);
            if !running()?.is_empty() {
                return Err("程序还在运行，请关闭后重试".into());
            }
        }
        match index {
            0 | 1 => {
                if !self.add_package(source, close, &status)? {
                    return Ok(false);
                }
            }
            2 => run_setup(source, &status)?,
            _ => self.unpack(index, source, target)?,
        }
        if version(&self.installed(index)?).is_none_or(|now| now < wanted) {
            return Err("没有检测到新版本，请重新检查".into());
        }
        Ok(true)
    }

    /// ChatGPT 和 Claude 的安装包里带系统服务，Windows 只让管理员装。普通身份时请用户确认
    fn add_package(&self, source: &Path, close: bool, status: &impl Fn(&str)) -> Result<bool> {
        let Err((mut code, mut text)) = deploy(source, close) else {
            return Ok(true);
        };
        if needs_admin(code, &text) && !process::current_elevated() {
            let sid = process::user_sid().map_err(|error| error.to_string())?;
            let word = if close { "close" } else { "install" };
            // 路径里不会有引号，也不以反斜杠结尾
            let source = source.to_str().ok_or("安装包的路径无效")?;
            let args = format!("{COMMAND} {sid} {word} \"{source}\"");
            code = elevate(&self.program, &args, status)?;
            text = match code {
                0 => return Ok(true),
                OTHER_USER => return Err("请用当前 Windows 账号的管理员身份确认".into()),
                _ => HRESULT(code as i32).message().trim().to_owned(),
            };
        }
        // 窗口关了，Windows 可能还有用着这个包的后台任务
        if code == hresult(ERROR_PACKAGES_IN_USE) && !close {
            return Ok(false);
        }
        Err(format!("安装失败（0x{code:08X}）：{text}"))
    }

    /// 换掉 `.ioswitch\tools` 里的命令。先在旁边放好再换，中途失败时原来的还在
    fn unpack(&self, index: usize, source: &Path, target: &str) -> Result<()> {
        let (tools, name) = (self.tools(), TOOLS[index - 3]);
        let exe = format!("{}.exe", exe_name(index));
        let [dest, stage, old] = ["", ".new", ".old"].map(|end| tools.join(format!("{name}{end}")));
        let failed = |error: io::Error| format!("安装失败：{error}");
        fs::create_dir_all(&tools).map_err(failed)?;
        if dest.exists() {
            if !dest.join("version").is_file() {
                return Err("安装目录被占用".into());
            }
            let mut owned = vec![exe.as_str(), "version"];
            if name == "codex" {
                owned.extend([
                    "bin",
                    "codex-path",
                    "codex-resources",
                    "codex-code-mode-host.exe",
                    "codex-package.json",
                    "codex-command-runner.exe",
                    "codex-windows-sandbox-setup.exe",
                ]);
            }
            for entry in fs::read_dir(&dest).map_err(failed)? {
                let found = entry.map_err(failed)?.file_name();
                if !owned.iter().any(|name| found.eq_ignore_ascii_case(name)) {
                    return Err(format!("安装目录内有其他文件，请先移出 {}", dest.display()));
                }
            }
        }
        if stage.exists() || old.exists() {
            return Err(format!("请检查未完成的安装目录 {}", tools.display()));
        }
        fs::create_dir(&stage).map_err(failed)?;
        let done = (|| {
            if name == "codex" {
                // 根目录和 codex-resources 下有同名文件，沙箱还要按原来的目录找它们
                zip::ZipArchive::new(File::open(source).map_err(failed)?)
                    .and_then(|mut archive| archive.extract(&stage))
                    .map_err(|error| format!("解压安装包失败：{error}"))?;
            } else {
                fs::copy(source, stage.join(&exe)).map_err(failed)?;
            }
            if !stage.join(&exe).is_file() {
                return Err("安装包中没有找到程序".into());
            }
            fs::write(stage.join("version"), target).map_err(failed)?;
            if dest.exists() {
                fs::rename(&dest, &old).map_err(failed)?;
            }
            if let Err(error) = fs::rename(&stage, &dest) {
                if old.exists() {
                    fs::rename(&old, &dest).map_err(failed)?;
                }
                return Err(failed(error));
            }
            if old.exists() {
                fs::remove_dir_all(&old).map_err(failed)?;
            }
            Ok(())
        })();
        if stage.exists() {
            let _ = fs::remove_dir_all(&stage);
        }
        done
    }
}

/// 路径不分大小写
fn pattern(text: &str) -> Regex {
    Regex::new(&format!("(?i){text}")).expect("路径规则写错了")
}

fn stop(open: &[Process], windowed: bool) {
    if windowed {
        browser::window::close(&open.iter().map(Process::id).collect::<Vec<_>>());
        for process in open {
            let _ = process.wait(Some(Duration::from_secs(3)));
        }
    }
    for process in open.iter().filter(|process| process.alive()) {
        process.kill(1);
        let _ = process.wait(Some(Duration::from_secs(5)));
    }
}

/// 从文字里取出版本号
fn number(text: &str) -> Option<String> {
    let found = Regex::new(r"[0-9]+(\.[0-9]+){1,3}").expect("版本规则写错了");
    Some(found.find(text)?.as_str().to_owned())
}

/// 程序文件属性里的产品版本
fn file_version(exe: &Path) -> Option<String> {
    let wide = |text: &OsStr| text.encode_wide().chain([0]).collect::<Vec<u16>>();
    let name = wide(exe.as_os_str());
    // SAFETY: 缓冲区按查询到的大小分配
    let data = unsafe {
        let size = GetFileVersionInfoSizeW(name.as_ptr(), ptr::null_mut());
        let mut data = vec![0u32; (size as usize).div_ceil(size_of::<u32>())];
        if size == 0 || GetFileVersionInfoW(name.as_ptr(), 0, size, data.as_mut_ptr().cast()) == 0 {
            return None;
        }
        data
    };
    // 返回指向 data 的指针和长度。文字的长度按字算，其他按字节算
    let query = |block: &str| {
        let block = wide(OsStr::new(block));
        let (mut value, mut length) = (ptr::null_mut(), 0);
        // SAFETY: data 是完整的版本信息，输出指针有效
        let found = unsafe {
            VerQueryValueW(
                data.as_ptr().cast(),
                block.as_ptr(),
                &mut value,
                &mut length,
            )
        };
        (found != 0 && length > 0).then_some((value.cast::<u16>(), length as usize))
    };
    let mut languages = vec![];
    if let Some((value, length)) = query(r"\VarFileInfo\Translation")
        && length >= 4
    {
        // SAFETY: 至少有一组语言和代码页，各占两个字节
        let (language, page) = unsafe { (value.read_unaligned(), value.add(1).read_unaligned()) };
        languages.push(format!("{language:04x}{page:04x}"));
    }
    languages.extend(["040904b0", "040904e4", "04090000"].map(String::from));
    let text = languages.iter().find_map(|language| {
        let (value, length) = query(&format!(r"\StringFileInfo\{language}\ProductVersion"))?;
        // SAFETY: 指针在 data 里，长度由系统给出，文字按两个字节对齐
        let text = unsafe { std::slice::from_raw_parts(value, length) };
        Some(String::from_utf16_lossy(text))
    })?;
    // 没填版本的程序是 0.0.0.0
    number(&text).filter(|found| found.contains(|c: char| ('1'..='9').contains(&c)))
}

/// 命令的版本。文件属性里没写的，运行一次 `--version` 来看
fn tool_version(exe: &Path) -> Option<String> {
    if let Some(version) = file_version(exe) {
        return Some(version);
    }
    let child = Command::new(exe)
        .arg("--version")
        .env("AGY_CLI_DISABLE_AUTO_UPDATE", "1")
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    let process = Process::open(child.id());
    let (done, output) = mpsc::channel();
    thread::spawn(move || done.send(child.wait_with_output()));
    let Ok(output) = output.recv_timeout(Duration::from_secs(5)) else {
        if let Ok(process) = process {
            process.kill(1);
        }
        return None;
    };
    let output = output.ok().filter(|output| output.status.success())?;
    number(&String::from_utf8_lossy(&output.stdout))
        .or_else(|| number(&String::from_utf8_lossy(&output.stderr)))
}

/// 当前用户装的商店包的版本
fn package_version(family: &str) -> windows::core::Result<Option<String>> {
    // 用户留空就是当前用户，不用管理员
    let found = PackageManager::new()?
        .FindPackagesByUserSecurityIdPackageFamilyName(&HSTRING::new(), &HSTRING::from(family))?;
    let Some(package) = found.into_iter().next() else {
        return Ok(None);
    };
    let version = package.Id()?.Version()?;
    Ok(Some(format!(
        "{}.{}.{}.{}",
        version.Major, version.Minor, version.Build, version.Revision
    )))
}

/// Windows 错误码对应的 HRESULT
const fn hresult(code: u32) -> u32 {
    0x8007_0000 | code
}

/// 要管理员才能装。外层的错误码可能是别的，真正的原因写在说明里
fn needs_admin(code: u32, text: &str) -> bool {
    const SERVICE: u32 = hresult(ERROR_PACKAGED_SERVICE_REQUIRES_ADMIN_PRIVILEGES);
    code == SERVICE
        || code == hresult(ERROR_ACCESS_DENIED)
        || text.to_uppercase().contains(&format!("{SERVICE:X}"))
}

fn package_uri(path: &Path) -> String {
    let path = path
        .to_string_lossy()
        .replace('\\', "/")
        // 百分号要先换，不然会把后面换出来的又换一遍
        .replace('%', "%25")
        .replace('#', "%23")
        .replace(' ', "%20");
    format!("file:///{path}")
}

/// 装商店包。失败时返回 HRESULT 和说明
fn deploy(source: &Path, close: bool) -> std::result::Result<(), (u32, String)> {
    let failed = |code: HRESULT, text: String| (code.0 as u32, text.trim().to_owned());
    let error = |error: windows::core::Error| failed(error.code(), error.message());
    let options = if close {
        DeploymentOptions::ForceTargetApplicationShutdown
    } else {
        DeploymentOptions::None
    };
    let uri = Uri::CreateUri(&HSTRING::from(package_uri(source))).map_err(error)?;
    let task = PackageManager::new()
        .and_then(|manager| manager.AddPackageAsync(&uri, None, options))
        .map_err(error)?;
    let result = task.join();
    // 没装上时有时照样能拿到结果，要看任务自己的错误码
    let code = task.ErrorCode().map_err(error)?;
    if code.is_err() {
        let text = result.and_then(|result| result.ErrorText());
        let text = text.map(|text| text.to_string()).unwrap_or_default();
        return Err(failed(
            code,
            if text.is_empty() {
                code.message()
            } else {
                text
            },
        ));
    }
    let result = result.map_err(error)?;
    let code = result.ExtendedErrorCode().map_err(error)?;
    if code.is_err() {
        return Err(failed(code, code.message()));
    }
    Ok(())
}

fn elevate(program: &Path, args: &str, status: &impl Fn(&str)) -> Result<u32> {
    status(WAITING);
    process::run_elevated_within(program, args, ELEVATED_LIMIT, || status(INSTALLING)).map_err(
        |error| match error {
            Refused::Cancelled => "没有管理员确认，没有安装".into(),
            Refused::Failed(error) => format!("没有装上：{error}"),
        },
    )
}

/// Antigravity 装在用户目录里，它的安装程序自己要管理员时才请用户确认
fn run_setup(source: &Path, status: &impl Fn(&str)) -> Result<()> {
    let code = match Command::new(source).arg("/S").status() {
        Ok(done) => done.code().unwrap_or(-1),
        Err(error) if error.raw_os_error() == Some(ERROR_ELEVATION_REQUIRED as i32) => {
            elevate(source, "/S", status)? as i32
        }
        Err(error) => return Err(format!("安装失败：{error}")),
    };
    match code {
        0 => Ok(()),
        code => Err(format!("安装失败，退出码 {code}")),
    }
}

/// 是不是用户确认后以管理员身份运行、只管装商店包的那个。返回退出码，0 是装好了，其他多半是 HRESULT
pub fn invoked(args: &[OsString]) -> Option<u32> {
    if args.first()? != COMMAND {
        return None;
    }
    let [_, sid, word, source] = args else {
        return Some(BAD_ARGS);
    };
    let close = match word.to_str() {
        Some("close") => true,
        Some("install") => false,
        _ => return Some(BAD_ARGS),
    };
    if !process::user_sid().is_ok_and(|own| sid == own.as_str()) {
        return Some(OTHER_USER);
    }
    Some(deploy(Path::new(source), close).map_or_else(|(code, _)| code, |()| 0))
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use super::*;

    /// 只用临时目录，碰不到电脑上装的应用
    fn places(name: &str) -> Places {
        let root = std::env::temp_dir().join(format!("ioswitch-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        Places {
            local: root.join("local"),
            path: OsString::new(),
            program: PathBuf::new(),
            home: root,
        }
    }

    fn system(path: &str) -> PathBuf {
        PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join(path)
    }

    #[test]
    fn cli_update_waits_for_exit_and_replaces_old_files() {
        let places = places("install-update");
        let dir = places.tools().join("agy");
        fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("agy.exe");
        fs::copy(system(r"System32\cmd.exe"), &exe).unwrap();
        fs::write(dir.join("version"), "1.0").unwrap();
        let source = places.home.join("test-package");
        fs::write(&source, b"replacement").unwrap();
        let mut child = Command::new(&exe)
            .args(["/d", "/q"])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        let run = |close| {
            // 只看测试自己启动的进程，不会关掉用户正在用的
            let own = || {
                let mut all = process::snapshot()?;
                all.retain(|entry| entry.pid == pid);
                Ok(all)
            };
            places.install(5, &source, "999.1", close, own, |_| {})
        };
        assert_eq!(run(false), Ok(false));
        assert!(child.try_wait().unwrap().is_none());
        assert_eq!(run(true), Ok(true));
        assert!(child.try_wait().unwrap().is_some());
        assert_eq!(fs::read(exe).unwrap(), b"replacement");
        assert!(!dir.with_extension("old").exists());
        assert!(!dir.with_extension("new").exists());
        assert!(run(true).unwrap_err().contains("已更新"));
        fs::remove_dir_all(&places.home).unwrap();
    }

    #[test]
    fn codex_keeps_the_folders_in_its_package() {
        let places = places("install-codex");
        let source = places.home.join("installer.zip");
        let mut zip = zip::ZipWriter::new(File::create(&source).unwrap());
        let nested = format!("codex-resources/{CODEX}.exe");
        for name in [&format!("{CODEX}.exe"), &nested] {
            zip.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(name.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
        let run = |version| places.install(3, &source, version, true, || Ok(vec![]), |_| {});
        assert_eq!(run("1.0.0"), Ok(true));
        assert_eq!(run("1.0.1"), Ok(true));
        let dir = places.tools().join("codex");
        assert_eq!(fs::read_to_string(dir.join(&nested)).unwrap(), nested);
        assert_eq!(places.tool(3), "1.0.1");

        fs::write(dir.join("notes.txt"), "用户的").unwrap();
        assert!(run("1.0.2").unwrap_err().contains("其他文件"));
        assert_eq!(places.tool(3), "1.0.1");
        fs::remove_dir_all(&places.home).unwrap();
    }

    #[test]
    fn cli_version_falls_back_to_stdout_when_pe_version_missing() {
        let places = places("install-version");
        let dir = places.local.join(r"agy\bin");
        fs::create_dir_all(&dir).unwrap();
        let code = places.home.join("version.cs");
        fs::write(
            &code,
            "class P { static void Main() { System.Console.WriteLine(\"agy 1.6.5\"); } }",
        )
        .unwrap();
        // 编译出来的程序，文件属性里的版本是 0.0.0.0
        let compiled = Command::new(system(r"Microsoft.NET\Framework64\v4.0.30319\csc.exe"))
            .creation_flags(CREATE_NO_WINDOW)
            .arg("/nologo")
            .arg(format!("/out:{}", dir.join("agy.exe").display()))
            .arg(&code)
            .output()
            .unwrap();
        assert!(
            compiled.status.success(),
            "{}",
            String::from_utf8_lossy(&compiled.stdout)
        );
        assert_eq!(places.tool(5), "1.6.5");
        assert_eq!(places.tool(4), "");
        fs::remove_dir_all(&places.home).unwrap();
    }

    #[test]
    fn reads_versions_without_scripts() {
        let version = file_version(&system(r"System32\cmd.exe")).unwrap();
        assert!(version.starts_with("10.0."), "{version}");
        let own = file_version(&std::env::current_exe().unwrap());
        assert_eq!(own.as_deref(), Some(env!("CARGO_PKG_VERSION")));
        assert_eq!(package_version("IOSwitch.Missing_8wekyb3d8bbwe"), Ok(None));
    }

    /// 放一个坏的安装包，Windows 打得开这个文件才会说它坏了，说明路径交对了
    #[test]
    fn windows_finds_packages_in_any_folder() {
        let places = places("install-path");
        let dir = places.home.join("张三 100% #1");
        fs::create_dir_all(&dir).unwrap();
        let broken = dir.join("installer.msix");
        let (_, missing) = deploy(&broken, false).unwrap_err();
        assert!(!missing.contains("8007000D"), "{missing}");
        fs::write(&broken, b"not a package").unwrap();
        let (code, text) = deploy(&broken, false).unwrap_err();
        assert!(text.contains("8007000D"), "{code:08X} {text}");
        assert!(!needs_admin(code, &text), "{code:08X} {text}");
        fs::remove_dir_all(&places.home).unwrap();
    }

    /// 说明是 CI 上以普通身份安装时 Windows 给的原文
    #[test]
    fn admin_requirement_may_be_only_in_the_text() {
        let text = "error 0x80073D28: Cannot register the OpenAI.Codex package. Administrator privileges required to install packaged service";
        assert!(needs_admin(0x8007_3D19, text));
        assert!(needs_admin(0x8007_3D28, ""));
        assert!(!needs_admin(0x8007_3D02, "error 0x80073D02"));
    }

    #[test]
    fn elevated_copy_only_installs_for_the_same_user() {
        let run = |args: &[&str]| invoked(&args.iter().map(OsString::from).collect::<Vec<_>>());
        assert_eq!(run(&[]), None);
        assert_eq!(run(&["--other"]), None);
        assert_eq!(run(&[COMMAND]), Some(BAD_ARGS));
        let sid = process::user_sid().unwrap();
        assert_eq!(run(&[COMMAND, &sid, "remove", "a"]), Some(BAD_ARGS));
        assert_eq!(
            run(&[COMMAND, "S-1-5-18", "install", "a"]),
            Some(OTHER_USER)
        );
    }
}
