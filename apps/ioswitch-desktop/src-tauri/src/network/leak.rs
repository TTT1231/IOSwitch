//! 泄露：从 IOSwitch 打开的程序没经过档案，直接连上了外网。只查和记，不在这里处置。
//!
//! 证据是 Windows 的连接表：带断网标记的程序和外网地址之间有已经连上的连接。断网保护有效时不可能有。
//! 表要隔一阵看一次，一闪而过的会漏掉；UDP 在表里看不到对方是谁，判断不了。

use std::{
    collections::{HashMap, HashSet},
    ffi::c_void,
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket},
    path::PathBuf,
    ptr,
};

use ioswitch_log::{Event, Level, Log, Safety, Value};
use ioswitch_terminal::{
    fence::{self, Problem},
    lan,
    process::Process,
};
use windows_sys::Win32::{
    Foundation::ERROR_INSUFFICIENT_BUFFER,
    NetworkManagement::IpHelper::{
        GetExtendedTcpTable, MIB_TCP_STATE_ESTAB, MIB_TCP6ROW_OWNER_PID, MIB_TCPROW_OWNER_PID,
        TCP_TABLE_OWNER_PID_CONNECTIONS,
    },
    Networking::WinSock::{AF_INET, AF_INET6},
};

use super::{journal, refused::Targets};

/// 最多记住这么多条已经说过的连接
const SEEN: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Connection {
    pid: u32,
    local_port: u16,
    peer: SocketAddr,
}

/// 直接连着外网的受管程序
#[derive(Debug)]
struct Direct {
    connection: Connection,
    program: Option<PathBuf>,
}

fn tcp_table(family: u16) -> io::Result<Vec<u32>> {
    let (mut size, mut buffer) = (0u32, Vec::<u32>::new());
    loop {
        let data: *mut c_void = match buffer.is_empty() {
            true => ptr::null_mut(),
            false => buffer.as_mut_ptr().cast(),
        };
        // SAFETY: data 为空时只查询所需大小，否则 size 与缓冲区字节数一致
        let code = unsafe {
            let class = TCP_TABLE_OWNER_PID_CONNECTIONS;
            GetExtendedTcpTable(data, &mut size, 0, family.into(), class, 0)
        };
        match code {
            0 if !buffer.is_empty() => return Ok(buffer),
            0 | ERROR_INSUFFICIENT_BUFFER => {
                // 表可能在两次调用之间变大，多留一些空间
                size = size.div_ceil(4) * 4 + 1024;
                buffer = vec![0; size as usize / 4];
            }
            code => return Err(io::Error::from_raw_os_error(code as i32)),
        }
    }
}

/// 现在已经连上的 TCP 连接。还在连的不算，被拦下的连不上
fn established() -> io::Result<HashSet<Connection>> {
    let mut found = HashSet::new();
    let mut add = |state: u32, pid, local: u32, ip: IpAddr, remote: u32| {
        if state == MIB_TCP_STATE_ESTAB as u32 {
            found.insert(Connection {
                pid,
                local_port: u16::from_be(local as u16),
                peer: SocketAddr::new(ip.to_canonical(), u16::from_be(remote as u16)),
            });
        }
    };
    let v4 = tcp_table(AF_INET)?;
    // SAFETY: IPv4 和 IPv6 的 OWNER_PID 行只含 u32 和字节数组，表头占一个 u32
    let (_, rows, _) = unsafe { v4[1..].align_to::<MIB_TCPROW_OWNER_PID>() };
    for row in rows.iter().take(v4[0] as usize) {
        let ip = Ipv4Addr::from(row.dwRemoteAddr.to_ne_bytes()).into();
        add(
            row.dwState,
            row.dwOwningPid,
            row.dwLocalPort,
            ip,
            row.dwRemotePort,
        );
    }
    let v6 = tcp_table(AF_INET6)?;
    // SAFETY: 同上
    let (_, rows, _) = unsafe { v6[1..].align_to::<MIB_TCP6ROW_OWNER_PID>() };
    for row in rows.iter().take(v6[0] as usize) {
        let ip = Ipv6Addr::from(row.ucRemoteAddr).into();
        add(
            row.dwState,
            row.dwOwningPid,
            row.dwLocalPort,
            ip,
            row.dwRemotePort,
        );
    }
    Ok(found)
}

/// 外网地址。局域网里信任的设备可以直接连，所以局域网的都不算；文档专用的地址是自检用的
fn outside(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            !(ip.is_loopback()
                || ip.is_unspecified()
                || ip.is_multicast()
                || ip.is_broadcast()
                || ip.is_documentation()
                || lan::is_lan(ip))
        }
        IpAddr::V6(ip) => {
            !(ip.is_loopback()
                || ip.is_unspecified()
                || ip.is_multicast()
                || ip.is_unique_local()
                || ip.is_unicast_link_local()
                || ip.segments()[..2] == [0x2001, 0xdb8])
        }
    }
}

/// 这台电脑自己的地址。自己连自己，断网保护是放行的
fn own(ip: IpAddr) -> bool {
    UdpSocket::bind((ip, 0)).is_ok()
}

/// 直接连着外网的受管程序，`outside` 说哪些地址算外网
fn direct(outside: impl Fn(IpAddr) -> bool) -> io::Result<Vec<Direct>> {
    let mut suspects = established()?;
    suspects.retain(|it| outside(it.peer.ip()));
    let mut programs: HashMap<u32, Option<Option<PathBuf>>> = HashMap::new();
    suspects.retain(|it| {
        let program = programs.entry(it.pid).or_insert_with(|| {
            let process = Process::open_query(it.pid).ok()?;
            let marked = fence::marked(&process).unwrap_or(false);
            marked.then(|| process.image().ok())
        });
        program.is_some()
    });
    if suspects.is_empty() {
        return Ok(vec![]);
    }
    // 查是谁的时候，原来的程序可能已经退出、进程号给了别人。连接还在、还是它的才算
    let still = established()?;
    suspects.retain(|it| still.contains(it));
    let found = suspects.into_iter().map(|connection| Direct {
        connection,
        program: programs.remove(&connection.pid).flatten().flatten(),
    });
    Ok(found.collect())
}

/// 给进程号和事件，补上它属于哪个应用
pub(super) type About<'a> = &'a dyn Fn(u32, Event) -> Event;

/// 记过的泄露
pub(super) struct Leaks {
    seen: HashSet<Connection>,
    targets: Targets,
}

impl Leaks {
    pub fn new() -> Self {
        Self {
            seen: HashSet::new(),
            targets: Targets::new(),
        }
    }

    /// 看一次，有就写下来。返回现在有没有。`about` 补上这个进程属于哪个应用
    pub fn look(&mut self, log: &Log, about: About<'_>) -> bool {
        // 读不了连接表时什么也说明不了
        let found = direct(|ip| outside(ip) && !own(ip)).unwrap_or_default();
        self.tell(log, &found, about);
        !found.is_empty()
    }

    fn tell(&mut self, log: &Log, found: &[Direct], about: About<'_>) {
        if self.seen.len() > SEEN {
            self.seen.clear();
        }
        for direct in found {
            if !self.seen.insert(direct.connection) {
                continue;
            }
            let first = self.seen.len() == 1;
            let event = about(direct.connection.pid, self.event(direct));
            match first {
                true => {
                    log.incident(event);
                }
                false => log.repeat(event),
            }
        }
    }

    /// 断网保护失效，受管的程序还开着，马上要全部关掉。再看最后一次：没抓到连接的算疑似
    /// `affected` 是开着的应用
    pub fn lost(&mut self, log: &Log, problem: &Problem, affected: Value, about: About<'_>) {
        let cause = match problem {
            Problem::Missing => "rules_missing",
            Problem::Open => "direct_connection_possible",
            // 查不了规则，不等于没拦住
            Problem::Failed(_) | Problem::Unfinished => return,
        };
        if self.look(log, about) {
            return;
        }
        let suspected = journal::security(
            Level::Error,
            "leak",
            "suspected_leak",
            "Managed apps were open while the network fence was not effective, \
             but no direct connection was observed",
        );
        log.record(
            suspected
                .safety(Safety::SuspectedLeak)
                .code(cause)
                .detail("affected", affected),
        );
    }

    /// 不在哪个应用里的说不准是哪个档案的：换档案后，`ioswitch -c` 的子 Shell 还开着
    fn event(&mut self, direct: &Direct) -> Event {
        let Connection { pid, peer, .. } = direct.connection;
        let program = direct.program.as_deref().map(Value::program);
        let event = journal::security(
            Level::Critical,
            "leak",
            "confirmed_leak",
            "A managed program was connected to the internet without going through the profile",
        )
        .safety(Safety::ConfirmedLeak)
        .detail("evidence", "tcp_table")
        .detail("protocol", "tcp")
        .detail("program", program.unwrap_or(Value::UNKNOWN))
        .detail("pid", pid);
        if !self.targets.room(&peer.ip().to_string()) {
            return event.detail("target_omitted", true);
        }
        event
            .detail("target", Value::ip(peer.ip()))
            .detail("port", peer.port())
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, net::TcpListener, process::Command, time::Duration};

    use ioswitch_log::Options;
    use ioswitch_terminal::process::spawn_detached;

    use super::*;

    #[test]
    fn only_internet_addresses_count() {
        for (ip, expected) in [
            ("1.1.1.1", true),
            ("2606:4700::1111", true),
            ("127.0.0.1", false),
            ("::1", false),
            ("192.168.77.5", false),
            ("100.100.1.1", false),
            ("fe80::1", false),
            ("fd00::1", false),
            ("224.0.0.251", false),
            ("ff02::fb", false),
            // 自检用的
            ("192.0.2.1", false),
            ("2001:db8::1", false),
        ] {
            assert_eq!(outside(ip.parse().unwrap()), expected, "{ip}");
        }
        assert!(own("127.0.0.1".parse().unwrap()));
        assert!(!own("1.1.1.1".parse().unwrap()));
    }

    /// 真的开一个带标记的程序连着不放，把本机当成外网：找得到它，找不到没有标记的，还在连的不算
    #[test]
    fn a_marked_program_with_a_live_connection_is_found() {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port();
        let curl =
            PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join(r"System32\curl.exe");
        let url = format!("http://127.0.0.1:{port}/");
        let args = ["--noproxy", "*", "--silent", "--max-time", "60", &url];
        let env: Vec<_> = std::env::vars_os().collect();
        let mut marked = spawn_detached(&curl, &args.map(Into::into), &env).unwrap();
        marked.resume().unwrap();
        let mut plain = Command::new(&curl).args(args).spawn().unwrap();
        // 接下来但不回答，两个都等着
        let held = [server.accept().unwrap(), server.accept().unwrap()];
        let found = direct(|ip| ip.is_loopback()).unwrap();
        let found: Vec<_> = found
            .iter()
            .filter(|it| it.connection.peer.port() == port)
            .collect();
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].connection.pid, marked.process.id());
        let name = found[0].program.as_ref().unwrap().file_name().unwrap();
        assert!(name.eq_ignore_ascii_case("curl.exe"));

        let dir = std::env::temp_dir().join(format!("ioswitch-leak-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let log = Log::start(Options::new(&dir));
        let mut leaks = Leaks::new();
        let all = direct(|ip| ip.is_loopback()).unwrap();
        let all: Vec<_> = all
            .into_iter()
            .filter(|it| it.connection.peer.port() == port)
            .collect();
        // 一直连着的只说一次
        let about = |_, event| event;
        leaks.tell(&log, &all, &about);
        leaks.tell(&log, &all, &about);
        drop(held);
        marked.process.kill(1);
        let _ = plain.kill();
        let _ = plain.wait();
        // 没有连着外网的了，只能算疑似；查不了规则的什么也不算
        leaks.lost(&log, &Problem::Missing, Value::list([]), &about);
        leaks.lost(&log, &Problem::Unfinished, Value::list([]), &about);
        assert!(log.close(Duration::from_secs(10)));
        let files = fs::read_dir(dir.join("security")).unwrap();
        let text: String = files
            .map(|file| fs::read_to_string(file.unwrap().path()).unwrap())
            .collect();
        let lines: Vec<serde_json::Value> = text
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let states: Vec<_> = lines.iter().map(|line| &line["security_status"]).collect();
        assert_eq!(states, ["confirmed_leak", "suspected_leak"], "{text}");
        let details = &lines[0]["details"];
        assert_eq!(details["target"], "127.0.0.1");
        assert_eq!(details["port"], port);
        assert_eq!(details["pid"], marked.process.id());
        assert!(lines[0]["incident_id"].is_string());
        fs::remove_dir_all(&dir).unwrap();
    }
}
