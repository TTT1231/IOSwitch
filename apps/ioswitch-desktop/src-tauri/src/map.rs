//! 检查结果里的 Google 地图。地图由界面直接加载，走本机网络会把真实 IP 和出口的登记地址
//! 一起交给 Google，所以主窗口的网络都交给这里的转发口：只放行地图用到的域名，
//! 再转给当前档案的入口；档案没运行时一律拒绝，不会直连。

use std::{
    io::{self, Read as _, Write as _},
    net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream},
    sync::Arc,
    thread,
    time::Duration,
};

use tauri::{WebviewWindowBuilder, webview::NewWindowResponse};

use crate::app::Core;

/// 地图、图块、字体和照片用到的域名，包括它们的子域名
const HOSTS: &[&str] = &[
    "google.com",
    "googleapis.com",
    "gstatic.com",
    "googleusercontent.com",
    "ggpht.com",
];

/// 主窗口要关掉的功能。前三项是 wry 的默认值：自己给了启动参数，它就不再加默认值和代理，都要写全。
/// 后面几项不认代理、会直接联网：微软的登录库 OneAuth，和对系统 DNS 的加密探测
const OFF: [&str; 8] = [
    "msWebOOUI",
    "msPdfOOUI",
    "msSmartScreenProtection",
    "msImplicitSignin",
    "msOneAuthWAM",
    "msForceOneAuthWAM",
    "DnsOverHttpsUpgrade",
    "AsyncDns",
];

/// `CONNECT` 请求头的上限
const HEAD_LIMIT: usize = 8 * 1024;
const TIMEOUT: Duration = Duration::from_secs(10);

/// 建立主窗口，返回它的浏览器参数。配置里写了 `create: false`，因为转发口和打开新窗口的处理只能在建立时给
pub fn open_window(app: &tauri::App, core: &Arc<Core>) -> tauri::Result<String> {
    let core = core.clone();
    let port = serve(move || Some(core.network().state().endpoint?.proxy_port))?;
    let args = browser_args(port);
    for config in &app.config().app.windows {
        WebviewWindowBuilder::from_config(app.handle(), config)?
            .additional_browser_args(&args)
            .initialization_script_for_all_frames(include_str!("map.js"))
            // 地图上的“在 Google 地图中打开”。新窗口沿用主窗口的网络，也经档案线路
            .on_new_window(|url, _| {
                if is_map(&url) {
                    NewWindowResponse::Allow
                } else {
                    NewWindowResponse::Deny
                }
            })
            .build()?;
    }
    Ok(args)
}

fn browser_args(port: u16) -> String {
    format!(
        "--proxy-server=http://127.0.0.1:{port} --disable-quic --autoplay-policy=no-user-gesture-required --disable-features={}",
        OFF.join(",")
    )
}

fn is_map(url: &tauri::Url) -> bool {
    url.scheme() == "https"
        && match url.host_str() {
            Some("maps.google.com") => true,
            Some("www.google.com") => url.path().starts_with("/maps"),
            _ => false,
        }
}

/// 开始转发，返回监听的端口。`entry` 给出当前档案的入口，没有运行时为空
fn serve(entry: impl Fn() -> Option<u16> + Send + Sync + 'static) -> io::Result<u16> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let port = listener.local_addr()?.port();
    let entry = Arc::new(entry);
    thread::spawn(move || {
        for client in listener.incoming().flatten() {
            let entry = entry.clone();
            thread::spawn(move || {
                let _ = forward(client, &*entry);
            });
        }
    });
    Ok(port)
}

fn forward(mut client: TcpStream, entry: &dyn Fn() -> Option<u16>) -> io::Result<()> {
    client.set_read_timeout(Some(TIMEOUT))?;
    let head = read_head(&mut client)?;
    let Some(host) = target(&head).filter(|host| allowed(host)) else {
        return refuse(&mut client, "403 Forbidden");
    };
    let upstream = entry().and_then(|port| {
        let at = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        TcpStream::connect_timeout(&at, TIMEOUT).ok()
    });
    let Some(mut upstream) = upstream else {
        return refuse(&mut client, "502 Bad Gateway");
    };
    write!(
        upstream,
        "CONNECT {host}:443 HTTP/1.1\r\nHost: {host}:443\r\n\r\n"
    )?;
    client.set_read_timeout(None)?;
    // 入口的回答原样交回去，之后两边互相转。不能复制句柄：机器忙时，刚连上的连接复制出来的那份
    // 会一直以为没有连上，关不掉发送方向，入口等不到结束
    let (client, upstream) = (&client, &upstream);
    thread::scope(|scope| {
        scope.spawn(|| {
            let _ = io::copy(&mut &*client, &mut &*upstream);
            let _ = upstream.shutdown(Shutdown::Write);
        });
        let _ = io::copy(&mut &*upstream, &mut &*client);
        // 入口关了就两边都断开，另一个方向的读取随之结束
        let _ = client.shutdown(Shutdown::Both);
        let _ = upstream.shutdown(Shutdown::Both);
    });
    Ok(())
}

/// 读到空行为止。浏览器等到回答后才发后面的内容，逐字节读不会多读
fn read_head(client: &mut TcpStream) -> io::Result<String> {
    let mut head = vec![];
    let mut byte = [0];
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() == HEAD_LIMIT {
            return Err(io::ErrorKind::InvalidData.into());
        }
        client.read_exact(&mut byte)?;
        head.push(byte[0]);
    }
    String::from_utf8(head).map_err(|_| io::ErrorKind::InvalidData.into())
}

/// 只认到 443 端口的 `CONNECT`，返回域名
fn target(head: &str) -> Option<String> {
    let mut words = head.lines().next()?.split(' ');
    if words.next()? != "CONNECT" {
        return None;
    }
    let host = words.next()?.strip_suffix(":443")?;
    Some(host.to_ascii_lowercase())
}

fn allowed(host: &str) -> bool {
    HOSTS.iter().any(|name| {
        host.strip_suffix(name)
            .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
    })
}

fn refuse(client: &mut TcpStream, status: &str) -> io::Result<()> {
    write!(
        client,
        "HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// 连上转发口发一个请求头，返回收到的全部内容
    fn ask(port: u16, head: &str, more: &str) -> String {
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        stream.set_read_timeout(Some(TIMEOUT)).unwrap();
        write!(stream, "{head}\r\nHost: x\r\n\r\n").unwrap();
        let mut reply = read_head(&mut stream).unwrap();
        if !more.is_empty() {
            stream.write_all(more.as_bytes()).unwrap();
            stream.shutdown(Shutdown::Write).unwrap();
            stream.read_to_string(&mut reply).unwrap();
        }
        reply
    }

    /// 假的档案入口：记下请求头，答应连接，再把收到的内容原样发回
    fn entry() -> (u16, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let heads = Arc::new(Mutex::new(vec![]));
        let seen = heads.clone();
        thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let seen = seen.clone();
                thread::spawn(move || -> io::Result<()> {
                    let head = read_head(&mut stream)?;
                    seen.lock().unwrap().push(head);
                    stream.write_all(b"HTTP/1.1 200 OK\r\n\r\n")?;
                    io::copy(&mut stream.try_clone()?, &mut stream)?;
                    Ok(())
                });
            }
        });
        (port, heads)
    }

    #[test]
    fn map_traffic_goes_through_the_profile_entry() {
        let (upstream, heads) = entry();
        // 别的程序误连上来、一直不说话，不能挡住后面的请求
        let _idle = TcpStream::connect((Ipv4Addr::LOCALHOST, upstream)).unwrap();
        let port = serve(move || Some(upstream)).unwrap();
        let reply = ask(port, "CONNECT maps.googleapis.com:443 HTTP/1.1", "tiles");
        assert_eq!(reply, "HTTP/1.1 200 OK\r\n\r\ntiles");
        let heads = heads.lock().unwrap();
        assert!(heads[0].starts_with("CONNECT maps.googleapis.com:443 "));
    }

    #[test]
    fn other_sites_are_refused_without_reaching_the_entry() {
        let (upstream, heads) = entry();
        let port = serve(move || Some(upstream)).unwrap();
        for head in [
            "CONNECT example.com:443 HTTP/1.1",
            "CONNECT evilgoogle.com:443 HTTP/1.1",
            "CONNECT www.google.com.example.com:443 HTTP/1.1",
            "CONNECT www.google.com:80 HTTP/1.1",
            "GET http://www.google.com/ HTTP/1.1",
        ] {
            assert!(ask(port, head, "").starts_with("HTTP/1.1 403 "), "{head}");
        }
        assert!(heads.lock().unwrap().is_empty());
    }

    #[test]
    fn nothing_is_loaded_while_no_profile_is_running() {
        let port = serve(|| None).unwrap();
        let reply = ask(port, "CONNECT www.google.com:443 HTTP/1.1", "");
        assert!(reply.starts_with("HTTP/1.1 502 "), "{reply}");
    }

    /// 同一个参数只认最后一次；代理不能漏，漏了地图就走本机网络
    #[test]
    fn main_window_always_uses_the_relay() {
        let args = browser_args(7890);
        assert!(args.starts_with("--proxy-server=http://127.0.0.1:7890 "));
        assert_eq!(args.matches("--disable-features=").count(), 1);
    }

    #[test]
    fn only_google_maps_opens_a_new_window() {
        let map = |url: &str| is_map(&url.parse().unwrap());
        assert!(map("https://www.google.com/maps/place/x"));
        assert!(map("https://maps.google.com/maps?q=x"));
        assert!(!map("https://www.google.com/search?q=x"));
        assert!(!map("http://www.google.com/maps"));
        assert!(!map("https://example.com/maps"));
    }
}
