//! 访问内核管理接口。只连回环地址，不经过任何代理，也不跟随重定向。

use std::{
    io::{Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpStream},
    time::Duration,
};

use serde_json::Value;

use super::{Endpoint, Error, process};

pub struct Reply {
    pub code: u16,
    pub body: Value,
}

pub fn request(
    at: Endpoint,
    secret: Option<&str>,
    method: &str,
    path: &str,
) -> Result<Reply, Error> {
    request_within(at, secret, method, path, Duration::from_secs(3))
}

/// `wait` 是等待响应的上限。更新订阅要等下载结束，比普通查询久
pub fn request_within(
    at: Endpoint,
    secret: Option<&str>,
    method: &str,
    path: &str,
    wait: Duration,
) -> Result<Reply, Error> {
    let mut stream = open(at, secret, method, path, Some(wait))?;
    let mut reply = String::new();
    stream.read_to_string(&mut reply).map_err(silent)?;
    let code = reply.split(' ').nth(1).and_then(|code| code.parse().ok());
    let body = reply
        .split_once("\r\n\r\n")
        .map(|(_, body)| serde_json::from_str(body).unwrap_or_default());
    match (code, body) {
        (Some(code), Some(body)) => Ok(Reply { code, body }),
        _ => Err(Error::Core("管理接口返回了无效响应".into())),
    }
}

fn silent(error: std::io::Error) -> Error {
    Error::Core(format!("管理接口没有响应：{error}"))
}

/// 发出请求，响应由调用方读。`wait` 为空时一直等
pub(super) fn open(
    at: Endpoint,
    secret: Option<&str>,
    method: &str,
    path: &str,
    wait: Option<Duration>,
) -> Result<TcpStream, Error> {
    let timeout = Duration::from_secs(3);
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, at.controller_port));
    let mut stream = TcpStream::connect_timeout(&address, timeout).map_err(silent)?;
    stream.set_read_timeout(wait).map_err(silent)?;
    // 连接建立后、发送密钥前再次确认对端是本次启动的内核
    let listeners = process::listeners().map_err(silent)?;
    if !listeners
        .iter()
        .any(|x| x.port == at.controller_port && x.pid == at.core_pid)
    {
        return Err(Error::Core("控制端口不属于当前内核".into()));
    }
    let auth = secret
        .map(|secret| format!("Authorization: Bearer {secret}\r\n"))
        .unwrap_or_default();
    // HTTP/1.0 响应不分块，读到连接关闭即为完整正文
    let text = format!("{method} {path} HTTP/1.0\r\nHost: {address}\r\n{auth}\r\n");
    stream.write_all(text.as_bytes()).map_err(silent)?;
    Ok(stream)
}
