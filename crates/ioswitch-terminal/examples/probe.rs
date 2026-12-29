//! 临时测试程序，测完删掉。
//! probe marked <程序> <参数...>    带断网标记启动
//! probe contained|lpac <程序> <参数...>  放进应用容器启动，给联网权限
//! probe serve <端口>               在本机监听
//! probe try <名字> <地址...>       直连这些地址
use ioswitch_terminal::{fence, process::{self, Process}};
use std::{ffi::OsString, io::ErrorKind, mem::{size_of, zeroed}, net::{SocketAddr, TcpListener, TcpStream, UdpSocket}, path::Path, ptr, time::Duration};
use windows_sys::Win32::{
    Foundation::*, Security::{*, Isolation::*}, System::{Console::*, Threading::*},
};

fn wide(text: &str) -> Vec<u16> { text.encode_utf16().chain([0]).collect() }

fn say(error: std::io::Error) -> String {
    match (error.kind(), error.raw_os_error()) {
        (_, Some(10013)) => "BLOCKED".into(),
        (ErrorKind::TimedOut | ErrorKind::WouldBlock, _) => "NO-ANSWER".into(),
        (_, code) => format!("error-{code:?}"),
    }
}

fn contained() -> bool {
    let (mut token, mut flag, mut size) = (ptr::null_mut(), 0u32, 0);
    unsafe {
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token);
        GetTokenInformation(token, TokenIsAppContainer, (&raw mut flag).cast(), 4, &mut size);
    }
    flag != 0
}

fn attempt(note: &str, targets: &[String]) {
    let mut out = format!("RESULT {note} | marked={:?} container={}", fence::marked(&Process::current()).ok(), contained());
    for target in targets {
        let to: SocketAddr = target.parse().unwrap();
        let tcp = TcpStream::connect_timeout(&to, Duration::from_secs(3)).map_or_else(say, |_| "CONNECTED".into());
        out += &format!(" | tcp {to} {tcp}");
        if to.port() == 53 {
            let udp = UdpSocket::bind("0.0.0.0:0").unwrap();
            udp.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let query = b"\x00\x09\x01\x00\x00\x01\x00\x00\x00\x00\x00\x00\x07example\x03com\x00\x00\x01\x00\x01";
            let got = udp.send_to(query, to).and_then(|_| udp.recv_from(&mut [0; 999])).map_or_else(say, |_| "ANSWERED".into());
            out += &format!(" | udp {to} {got}");
        }
    }
    println!("{out}");
}

fn enclose(strict: bool, args: &[String]) -> i32 {
    unsafe {
        let name = wide("ioswitch.probe");
        let mut sid = ptr::null_mut();
        if CreateAppContainerProfile(name.as_ptr(), name.as_ptr(), name.as_ptr(), ptr::null(), 0, &mut sid) != 0 {
            DeriveAppContainerSidFromAppContainerName(name.as_ptr(), &mut sid);
        }
        let mut client = [0u64; 9];
        let mut size = 72;
        assert!(CreateWellKnownSid(WinCapabilityInternetClientSid, ptr::null_mut(), client.as_mut_ptr().cast(), &mut size) != 0);
        let mut all = vec![SID_AND_ATTRIBUTES { Sid: client.as_mut_ptr().cast(), Attributes: 4 }];
        if strict {
            for name in ["registryRead", "lpacCom"] {
                let (mut groups, mut own, mut a, mut b) = (ptr::null_mut(), ptr::null_mut(), 0, 0);
                assert!(DeriveCapabilitySidsFromName(wide(name).as_ptr(), &mut groups, &mut a, &mut own, &mut b) != 0);
                all.push(SID_AND_ATTRIBUTES { Sid: *own, Attributes: 4 });
            }
        }
        let caps = SECURITY_CAPABILITIES { AppContainerSid: sid, Capabilities: all.as_mut_ptr(), CapabilityCount: all.len() as u32, Reserved: 0 };
        let mut room = [0usize; 64];
        let mut bytes = size_of_val(&room);
        let list = room.as_mut_ptr().cast();
        assert!(InitializeProcThreadAttributeList(list, 2, 0, &mut bytes) != 0);
        assert!(UpdateProcThreadAttribute(list, 0, 0x20009, (&raw const caps).cast(), size_of::<SECURITY_CAPABILITIES>(), ptr::null_mut(), ptr::null()) != 0);
        let opt_out = 1u32;
        if strict {
            assert!(UpdateProcThreadAttribute(list, 0, 0x2000f, (&raw const opt_out).cast(), 4, ptr::null_mut(), ptr::null()) != 0);
        }
        let mut start: STARTUPINFOEXW = zeroed();
        start.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        start.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        start.StartupInfo.hStdOutput = GetStdHandle(STD_OUTPUT_HANDLE);
        start.StartupInfo.hStdError = GetStdHandle(STD_ERROR_HANDLE);
        SetHandleInformation(start.StartupInfo.hStdOutput, 1, 1);
        SetHandleInformation(start.StartupInfo.hStdError, 1, 1);
        start.lpAttributeList = list;
        let mut line = wide(&args.iter().map(|arg| format!("\"{arg}\"")).collect::<Vec<_>>().join(" "));
        let mut info: PROCESS_INFORMATION = zeroed();
        if CreateProcessW(ptr::null(), line.as_mut_ptr(), ptr::null(), ptr::null(), 1, EXTENDED_STARTUPINFO_PRESENT, ptr::null(), ptr::null(), &start.StartupInfo, &mut info) == 0 {
            println!("contained start failed {}", std::io::Error::last_os_error());
            return 97;
        }
        WaitForSingleObject(info.hProcess, 40_000);
        let mut code = 0;
        GetExitCodeProcess(info.hProcess, &mut code);
        code as i32
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args[0].as_str() {
        "marked" => {
            let rest: Vec<OsString> = args[2..].iter().map(Into::into).collect();
            let env: Vec<_> = std::env::vars_os().collect();
            let mut child = process::spawn_detached(Path::new(&args[1]), &rest, &env).unwrap();
            child.resume().unwrap();
            child.process.wait(Some(Duration::from_secs(60))).unwrap().unwrap_or(99) as i32
        }
        "contained" => enclose(false, &args[1..]),
        "lpac" => enclose(true, &args[1..]),
        "serve" => {
            let server = TcpListener::bind(format!("127.0.0.1:{}", args[1])).unwrap();
            for _ in server.incoming() {}
            0
        }
        _ => { attempt(&args[1], &args[2..]); 0 }
    };
    std::process::exit(code);
}
