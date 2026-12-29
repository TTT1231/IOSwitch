//! 沙箱里的程序也受断网保护：带标记的拦住，不带标记的照常联网。
//! 要先装好断网保护。对照要真的直连外网，只在用完就销毁的机器上跑。
#![cfg(windows)]

use std::{
    ffi::{OsStr, OsString},
    fs, io,
    net::TcpListener,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    ptr,
    time::Duration,
};

use clean_env as _;
use ioswitch_terminal::process::{Process, spawn_detached};
use windows_sys::Win32::{
    Foundation::HANDLE,
    Security::{
        CreateWellKnownSid, DeriveCapabilitySidsFromName,
        Isolation::{CreateAppContainerProfile, DeriveAppContainerSidFromAppContainerName},
        PSID, SECURITY_CAPABILITIES, SID_AND_ATTRIBUTES, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE,
        TOKEN_QUERY, WinCapabilityInternetClientSid,
    },
    System::Threading::{
        CREATE_NO_WINDOW, CreateProcessAsUserW, EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess,
        InitializeProcThreadAttributeList, OpenProcessToken,
        PROC_THREAD_ATTRIBUTE_ALL_APPLICATION_PACKAGES_POLICY,
        PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, PROCESS_INFORMATION, STARTUPINFOEXW,
        UpdateProcThreadAttribute, WaitForSingleObject,
    },
};

/// 真的外网地址：文档专用的那些，Windows 自己就不让容器连，保护失效了也测不出来
const OUTSIDE: &str = "http://1.1.1.1/";
/// curl 连不上时的退出码
const REFUSED: u32 = 7;
const LIMIT: Duration = Duration::from_secs(60);

fn system(name: &str) -> PathBuf {
    Path::new(&std::env::var_os("SystemRoot").unwrap())
        .join("System32")
        .join(name)
}

fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}

fn environment() -> Vec<(OsString, OsString)> {
    std::env::vars_os().collect()
}

/// 带标记时，令牌取自一个真的由 IOSwitch 打开的程序
fn token(marked: bool) -> OwnedHandle {
    let open = |process: HANDLE| {
        let mut token = ptr::null_mut();
        let access = TOKEN_QUERY | TOKEN_DUPLICATE | TOKEN_ASSIGN_PRIMARY;
        // SAFETY: 进程句柄有效，拿到的令牌只交给 OwnedHandle 一次
        unsafe {
            assert_ne!(OpenProcessToken(process, access, &mut token), 0);
            OwnedHandle::from_raw_handle(token)
        }
    };
    if !marked {
        return open(Process::current().raw());
    }
    let child = spawn_detached(&system("cmd.exe"), &[], &environment()).unwrap();
    let token = open(child.process.raw());
    child.process.kill(0);
    token
}

/// 在有联网权限的应用容器里运行 curl，返回退出码。`strict` 是更严的那种容器（LPAC）
fn curl_in_container(marked: bool, strict: bool) -> u32 {
    let token = token(marked);
    let name = wide("ioswitch.sandbox.test");
    let mut line = wide(format!(
        "\"{}\" -s -m 10 -o NUL {OUTSIDE}",
        system("curl.exe").display()
    ));
    // SAFETY: 传进去的指针都指向活到函数结束的变量，属性表的空间够放两项
    unsafe {
        let mut package: PSID = ptr::null_mut();
        let made = CreateAppContainerProfile(
            name.as_ptr(),
            name.as_ptr(),
            name.as_ptr(),
            ptr::null(),
            0,
            &mut package,
        );
        if made != 0 {
            // 上一次已经建好了
            let found = DeriveAppContainerSidFromAppContainerName(name.as_ptr(), &mut package);
            assert_eq!(found, 0, "建不了应用容器：{made:#x}");
        }
        let mut internet = [0u64; 9];
        let mut size = size_of_val(&internet) as u32;
        let sid: PSID = internet.as_mut_ptr().cast();
        assert_ne!(
            CreateWellKnownSid(
                WinCapabilityInternetClientSid,
                ptr::null_mut(),
                sid,
                &mut size
            ),
            0
        );
        let mut allowed = vec![sid];
        if strict {
            // 没有这两项权限，Winsock 自己就启动不了
            for name in ["registryRead", "lpacCom"] {
                let (mut groups, mut own) = (ptr::null_mut(), ptr::null_mut());
                let (mut group_count, mut own_count) = (0, 0);
                let found = DeriveCapabilitySidsFromName(
                    wide(name).as_ptr(),
                    &mut groups,
                    &mut group_count,
                    &mut own,
                    &mut own_count,
                );
                assert!(found != 0 && own_count > 0);
                allowed.push(*own);
            }
        }
        let mut allowed: Vec<_> = allowed
            .into_iter()
            .map(|sid| SID_AND_ATTRIBUTES {
                Sid: sid,
                Attributes: 4, // SE_GROUP_ENABLED
            })
            .collect();
        let container = SECURITY_CAPABILITIES {
            AppContainerSid: package,
            Capabilities: allowed.as_mut_ptr(),
            CapabilityCount: allowed.len() as u32,
            Reserved: 0,
        };
        let opt_out = 1u32;
        let mut room = [0usize; 64];
        let mut bytes = size_of_val(&room);
        let list = room.as_mut_ptr().cast();
        assert_ne!(InitializeProcThreadAttributeList(list, 2, 0, &mut bytes), 0);
        let set = |attribute: u32, value: *const core::ffi::c_void, size| {
            let (before, returned) = (ptr::null_mut(), ptr::null());
            let attribute = attribute as usize;
            let done = UpdateProcThreadAttribute(list, 0, attribute, value, size, before, returned);
            assert_ne!(done, 0);
        };
        set(
            PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES,
            (&raw const container).cast(),
            size_of_val(&container),
        );
        if strict {
            set(
                PROC_THREAD_ATTRIBUTE_ALL_APPLICATION_PACKAGES_POLICY,
                (&raw const opt_out).cast(),
                size_of_val(&opt_out),
            );
        }
        let mut startup = STARTUPINFOEXW::default();
        startup.StartupInfo.cb = size_of_val(&startup) as u32;
        startup.lpAttributeList = list;
        let mut info = PROCESS_INFORMATION::default();
        let started = CreateProcessAsUserW(
            token.as_raw_handle(),
            ptr::null(),
            line.as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            0,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_NO_WINDOW,
            ptr::null(),
            ptr::null(),
            &startup.StartupInfo,
            &mut info,
        );
        assert_ne!(started, 0, "{}", io::Error::last_os_error());
        let (process, _thread) = (
            OwnedHandle::from_raw_handle(info.hProcess),
            OwnedHandle::from_raw_handle(info.hThread),
        );
        WaitForSingleObject(process.as_raw_handle(), LIMIT.as_millis() as u32);
        let mut code = 0;
        GetExitCodeProcess(process.as_raw_handle(), &mut code);
        code
    }
}

/// Antigravity 和商店应用用的就是应用容器
#[test]
#[ignore = "会直连外网做对照，只在用完就销毁的机器上跑"]
fn sandbox_container_cannot_go_direct() {
    for strict in [false, true] {
        assert_eq!(curl_in_container(false, strict), 0, "误拦了，{strict}");
        assert_eq!(curl_in_container(true, strict), REFUSED, "没拦住，{strict}");
    }
}

/// 真的 Codex，`IOSWITCH_CODEX` 是它的 codex.exe。Windows 11 上 ChatGPT 会让它优先用 MXC 沙箱，
/// 不管配置里写的 unelevated
#[test]
#[ignore = "要真的 Codex 和支持 MXC 的 Windows 11，会直连外网做对照"]
fn sandbox_codex_cannot_go_direct() {
    let codex = PathBuf::from(std::env::var_os("IOSWITCH_CODEX").expect("没有设 IOSWITCH_CODEX"));
    let dir = std::env::temp_dir().join(format!("ioswitch-sandbox-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("config.toml"),
        "[windows]\nsandbox = \"unelevated\"\n",
    )
    .unwrap();
    let local = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = local.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in local.incoming() {
            use io::{Read, Write};
            let mut stream = stream.unwrap();
            let _ = stream.read(&mut [0; 1024]);
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
        }
    });
    let mut env = environment();
    env.push(("CODEX_HOME".into(), dir.clone().into()));
    let out = dir.join("out.txt");
    let script = dir.join("run.cmd");
    let run = |marked: bool, mxc: bool, command: &str| {
        let text = format!(
            "@cd /d \"{}\"\r\n@\"{}\" -c features.prefer_mxc={mxc} -c sandbox_mode=workspace-write \
             -c sandbox_workspace_write.network_access=true sandbox -- {command} > \"{}\" 2>&1\r\n\
             @exit /b %errorlevel%\r\n",
            dir.display(),
            codex.display(),
            out.display()
        );
        fs::write(&script, text).unwrap();
        let args = ["/d".into(), "/c".into(), script.clone().into_os_string()];
        let code = match marked {
            true => {
                let mut child = spawn_detached(&system("cmd.exe"), &args, &env).unwrap();
                child.resume().unwrap();
                child.process.wait(Some(LIMIT)).unwrap()
            }
            false => std::process::Command::new(system("cmd.exe"))
                .args(&args)
                .envs(env.iter().cloned())
                .status()
                .unwrap()
                .code()
                .map(|code| code as u32),
        };
        let shown = String::from_utf8_lossy(&fs::read(&out).unwrap_or_default()).into_owned();
        (code.expect("没有跑完"), shown)
    };
    let curl = |url: &str| format!("curl.exe -sS -m 10 -o NUL {url}");
    for mxc in [true, false] {
        // MXC 里的程序是低完整性，另一种不是。没用上 MXC 就测不出来
        let (code, groups) = run(true, mxc, "whoami.exe /groups");
        assert_eq!(code, 0, "执行不了命令：{groups}");
        assert_eq!(groups.contains("S-1-16-4096"), mxc, "{groups}");

        let (code, shown) = run(false, mxc, &curl(OUTSIDE));
        assert_eq!(code, 0, "误拦了，MXC {mxc}：{shown}");
        let (code, shown) = run(true, mxc, &curl(OUTSIDE));
        assert_eq!(code, REFUSED, "没拦住，MXC {mxc}：{shown}");
        let (code, shown) = run(true, mxc, &curl(&format!("http://127.0.0.1:{port}/")));
        assert_eq!(code, 0, "连不上本机，MXC {mxc}：{shown}");
    }
    let _ = fs::remove_dir_all(dir);
}
