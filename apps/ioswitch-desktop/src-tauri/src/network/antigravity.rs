//! 让 Antigravity 自带的后台程序或 `agy` 查账号和额度。它们自己管登录，IOSwitch 只拿到结果。
//!
//! 和正式打开时一样带断网标记、走档案线路，打开前的检查也一样。查完就让它退出。

use std::{
    ffi::OsString,
    fs, io,
    net::{Ipv4Addr, TcpListener},
    os::windows::ffi::OsStrExt as _,
    path::{Path, PathBuf},
    ptr, thread,
    time::{Duration, Instant},
};

use ioswitch_terminal::{agy, env, process::spawn_piped, ssh};
use serde_json::Value;
use windows_sys::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VS_FIXEDFILEINFO, VerQueryValueW,
};

use super::{Error, Shared, not_active, profile_env, random_secret};
use crate::{
    accounts::Platform,
    gemini::{self, Lent, Login},
};

const LIMIT: Duration = Duration::from_secs(30);
/// 让它自己退出，不然会留下一个记录端口的文件
const QUIT: Duration = Duration::from_secs(3);
const SERVICE: &str = r"resources\bin\language_server.exe";
/// 它用的数据和配置，在账号的 `.gemini` 里单独放。用 Antigravity 自己的那份，
/// 会把用户配的 MCP 程序也启动起来，还会动到正在用的对话。登录在外面一层，不受影响
const DATA: &str = "ioswitch";

pub struct Answer {
    pub email: String,
    /// Google 给的套餐代号，例如 `g1-pro-tier`
    pub plan: Option<String>,
    /// `RetrieveUserQuotaSummary` 的结果，没查到时为空
    pub limits: Option<Value>,
}

fn failed(message: &str) -> Error {
    Error::Command(message.into())
}

/// 它把自己的版本报给 Google，和正式打开时一样取 Antigravity 的
fn version(program: &Path) -> Option<String> {
    let name: Vec<u16> = program.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: 缓冲区按查询到的大小分配。拿到的指针在缓冲区里，用完之前它一直在
    unsafe {
        let size = GetFileVersionInfoSizeW(name.as_ptr(), ptr::null_mut());
        let mut data = vec![0u32; (size as usize).div_ceil(size_of::<u32>())];
        if size == 0 || GetFileVersionInfoW(name.as_ptr(), 0, size, data.as_mut_ptr().cast()) == 0 {
            return None;
        }
        let (mut info, mut length) = (ptr::null_mut(), 0);
        let root = [u16::from(b'\\'), 0];
        if VerQueryValueW(data.as_ptr().cast(), root.as_ptr(), &mut info, &mut length) == 0
            || (length as usize) < size_of::<VS_FIXEDFILEINFO>()
        {
            return None;
        }
        let info = info.cast::<VS_FIXEDFILEINFO>().read_unaligned();
        let (high, low) = (info.dwFileVersionMS, info.dwFileVersionLS);
        Some(format!("{}.{}.{}", high >> 16, high & 0xffff, low >> 16))
    }
}

/// 照着 Antigravity 启动它时的参数，只换数据和配置的位置
fn args(version: Option<String>, port: u16, secret: &str) -> Vec<OsString> {
    let mut args: Vec<String> = [
        "--standalone",
        "--override_ide_name=antigravity",
        "--subclient_type=hub",
        "--override_user_agent_name=antigravity",
        "--https_server_port=0",
        "--api_server_url=https://generativelanguage.googleapis.com",
        "--cloud_code_endpoint=https://daily-cloudcode-pa.googleapis.com",
        "--exit_on_stdin_close",
    ]
    .map(String::from)
    .into();
    args.extend(version.map(|version| format!("--override_ide_version={version}")));
    args.push(format!("--http_server_port={port}"));
    args.push(format!("--csrf_token={secret}"));
    args.push(format!("--app_data_dir={DATA}"));
    args.push(format!("--config_dir={DATA}/config"));
    args.into_iter().map(OsString::from).collect()
}

/// 要启动的后台程序，和怎么找到它
struct Service {
    program: PathBuf,
    args: Vec<OsString>,
    vars: Vec<(String, String)>,
    at: At,
}

enum At {
    /// 端口和口令由我们定
    Fixed(u16, String),
    /// `agy` 自己定，写在文件里。登录用不了时它直接退出
    Written(Lent),
}

impl At {
    fn get(&self) -> Option<(u16, String)> {
        match self {
            Self::Fixed(port, secret) => Some((*port, secret.clone())),
            Self::Written(lent) => {
                let info: Value = serde_json::from_slice(&fs::read(lent.service()).ok()?).ok()?;
                let port = u16::try_from(info["port"].as_u64()?).ok()?;
                Some((port, info["csrfToken"].as_str()?.into()))
            }
        }
    }
}

fn broken(_: io::Error) -> Error {
    failed("没能查额度，请稍后再试")
}

impl Shared {
    /// Antigravity 自带的
    fn antigravity(&self, account: &Path) -> Result<Service, Error> {
        let missing = || failed("没有找到 Antigravity，请先安装");
        let (program, mut own, version) = match self.settings.antigravity_service.clone() {
            Some((program, args)) => (program, args, None),
            None => {
                let app = self.settings.antigravity.find(Platform::Gemini);
                let app = app.ok_or_else(missing)?;
                let service = app.with_file_name("").join(SERVICE);
                if !service.is_file() {
                    return Err(missing());
                }
                (service, vec![], version(&app))
            }
        };
        // 端口用完就放，被别的程序抢先占了只是这次查不到
        let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .and_then(|socket| socket.local_addr())
            .map_err(broken)?
            .port();
        let secret = random_secret();
        own.extend(args(version, port, &secret));
        Ok(Service {
            program,
            args: own,
            vars: gemini::desktop_vars(account),
            at: At::Fixed(port, secret),
        })
    }

    fn agy(&self, account: &Path) -> Result<Service, Error> {
        let find = || {
            let var = |name: &str| std::env::var_os(name).unwrap_or_default();
            let cli = self.settings.cli.as_deref().unwrap_or(Path::new(""));
            let skip = agy::dir(&ssh::dir(cli));
            Some((
                agy::find(&var("PATH"), &var("LOCALAPPDATA"), &skip)?,
                vec![],
            ))
        };
        let (program, mut args) = self
            .settings
            .agy
            .clone()
            .or_else(find)
            .ok_or_else(|| failed("没有找到 agy，请先安装 Antigravity CLI"))?;
        let lent = Lent::new(account).map_err(broken)?;
        args.push(agy::data(lent.dir()));
        args.extend(["server", "run"].map(OsString::from));
        // 查一下就退出，不要这时候更新
        let vars = [agy::FILES, "AGY_CLI_DISABLE_AUTO_UPDATE"];
        Ok(Service {
            program,
            args,
            vars: vars.map(|name| (name.into(), "true".into())).into(),
            at: At::Written(lent),
        })
    }

    /// `account` 是账号自己的目录
    pub(super) fn ask_gemini(&self, account: &Path, login: Login) -> Result<Answer, Error> {
        let service = match login {
            Login::Antigravity => self.antigravity(account)?,
            Login::Agy => self.agy(account)?,
        };
        self.check_fence()?;
        self.confirm_exit()?;
        let running = || self.endpoint();
        self.check_node(Platform::Gemini, &|| running().is_some())?;
        let at = running().ok_or_else(not_active)?;
        let mut all = profile_env(at, &self.settings);
        env::overlay(&mut all, &service.vars);

        let (child, input, mut output) =
            spawn_piped(&service.program, &service.args, &all).map_err(broken)?;
        let aside = self.run_aside(at, || Ok(child))?.map_err(broken)?;
        thread::spawn(move || io::copy(&mut output, &mut io::sink()));

        let end = Instant::now() + LIMIT;
        let ask = |method: &str| -> Option<Value> {
            let (port, secret) = service.at.get()?;
            let left = end.saturating_duration_since(Instant::now());
            let agent = ureq::Agent::config_builder()
                .proxy(None)
                .timeout_global(Some(left.max(Duration::from_millis(1))))
                .build()
                .new_agent();
            let mut reply = agent
                .post(format!(
                    "http://127.0.0.1:{port}/exa.language_server_pb.LanguageServerService/{method}"
                ))
                .header("content-type", "application/json")
                .header("x-codeium-csrf-token", &secret)
                .send("{}")
                .ok()?;
            serde_json::from_slice(&reply.body_mut().read_to_vec().ok()?).ok()
        };
        let answer = self.while_running(at, || {
            let signed_in = loop {
                if let Some(reply) = ask("HasAuthToken") {
                    break reply["hasToken"] == true;
                }
                let alive = aside.process.alive();
                if !alive && login == Login::Agy {
                    break false;
                }
                if !alive || Instant::now() >= end {
                    return Err(failed(match login {
                        Login::Antigravity => "Antigravity 没有回应，请稍后再试",
                        Login::Agy => "agy 没有回应，请稍后再试",
                    }));
                }
                thread::sleep(Duration::from_millis(100));
            };
            if signed_in {
                let text = |value: &Value| {
                    let text = value.as_str().filter(|text| !text.is_empty());
                    text.map(String::from)
                };
                let status = ask("GetUserStatus").unwrap_or_default();
                let status = &status["userStatus"];
                text(&status["email"])
                    .map(|email| Answer {
                        email,
                        plan: text(&status["userTier"]["id"]),
                        limits: ask("RetrieveUserQuotaSummary"),
                    })
                    .ok_or_else(|| failed("没有查到账号，请稍后再试"))
            } else {
                Err(failed(crate::quota::SIGN_IN))
            }
        });
        drop(input);
        if login == Login::Antigravity {
            let _ = aside.process.wait(Some(QUIT));
        }
        // 先结束它，再收回借给它的登录
        drop(aside);
        answer
    }
}
