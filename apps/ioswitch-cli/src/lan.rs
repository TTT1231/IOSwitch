//! 局域网 SSH 的转发口。终端里的程序不能直接连外面，局域网又不能走档案，
//! 所以由窗口助手或 `ioswitch -c` 自己替 `cli/ssh` 连。它们不受限制，
//! 但只连局域网地址，不能借它绕过档案。

use std::{
    io::{self, Read, Write},
    net::{Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs},
    thread,
    time::Duration,
};

use ioswitch_terminal::ssh::is_local;

const CONNECT: Duration = Duration::from_secs(15);
const HEAD: Duration = Duration::from_secs(10);

/// 开始转发，返回 `主机:端口`。本程序退出时结束
pub fn serve() -> io::Result<String> {
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let address = listener.local_addr()?.to_string();
    thread::Builder::new()
        .name("ioswitch-lan".into())
        .spawn(move || {
            for client in listener.incoming().flatten() {
                thread::spawn(move || relay(client));
            }
        })?;
    Ok(address)
}

fn relay(mut client: TcpStream) -> Option<()> {
    client.set_read_timeout(Some(HEAD)).ok()?;
    let mut head = vec![];
    while !head.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        if head.len() > 1024 || client.read(&mut byte).ok()? == 0 {
            return None;
        }
        head.push(byte[0]);
    }
    client.set_read_timeout(None).ok()?;
    let head = String::from_utf8_lossy(&head);
    let target = head.strip_prefix("CONNECT ")?.split(' ').next()?;
    let Some(mut server) = connect(target) else {
        let _ = client.write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n");
        return None;
    };
    for stream in [&client, &server] {
        let _ = stream.set_nodelay(true);
    }
    client
        .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
        .ok()?;
    let (mut from, mut to) = (client.try_clone().ok()?, server.try_clone().ok()?);
    thread::spawn(move || {
        let _ = io::copy(&mut from, &mut to);
        let _ = to.shutdown(Shutdown::Write);
    });
    let _ = io::copy(&mut server, &mut client);
    let _ = client.shutdown(Shutdown::Both);
    Some(())
}

fn connect(target: &str) -> Option<TcpStream> {
    let found: Vec<SocketAddr> = target.to_socket_addrs().ok()?.collect();
    found
        .iter()
        .filter(|address| is_local(address.ip()))
        .find_map(|address| TcpStream::connect_timeout(address, CONNECT).ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(target: &str) -> (String, TcpStream) {
        let mut stream = TcpStream::connect(serve().unwrap()).unwrap();
        write!(stream, "CONNECT {target} HTTP/1.1\r\n\r\n").unwrap();
        let mut head = [0; 12];
        stream.read_exact(&mut head).unwrap();
        (String::from_utf8_lossy(&head[9..]).into(), stream)
    }

    #[test]
    fn relays_both_ways_until_one_side_closes() {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let target = server.local_addr().unwrap().to_string();
        thread::spawn(move || {
            let (mut stream, _) = server.accept().unwrap();
            let mut text = String::new();
            stream.read_to_string(&mut text).unwrap();
            stream.write_all(text.to_uppercase().as_bytes()).unwrap();
        });
        let (code, mut stream) = ask(&target);
        assert_eq!(code, "200");
        stream.write_all(b"hello").unwrap();
        stream.shutdown(Shutdown::Write).unwrap();
        let mut text = String::new();
        stream.read_to_string(&mut text).unwrap();
        assert!(text.ends_with("HELLO"), "{text}");
    }

    /// 外网地址不替它连，否则就绕过了档案
    #[test]
    fn refuses_addresses_outside_the_lan() {
        assert_eq!(ask("192.0.2.1:22").0, "502");
        assert_eq!(ask("[2001:db8::1]:22").0, "502");
    }
}
