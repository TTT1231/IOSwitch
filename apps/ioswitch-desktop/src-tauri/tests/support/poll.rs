//! 在受管浏览器里不停请求一个网址的本机页面，每次的结果交回本机。自动化测试和真实验收共用。

use std::{
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    sync::{Arc, Mutex},
    thread,
};

/// 一次请求的结果：成功时是网页读到的正文，失败为空
type Results = Arc<Mutex<Vec<Option<String>>>>;

pub struct Poll {
    pub url: String,
    results: Results,
}

impl Poll {
    /// `mode` 是 fetch 的模式。网站不允许跨站读取时用 `no-cors`，只知道成功没有，正文是空的
    pub fn start(target: &str, mode: &str) -> Self {
        let page = format!(
            "<script>(async () => {{
                for (;;) {{
                    const result = await fetch('{target}', {{
                        mode: '{mode}', cache: 'no-store', signal: AbortSignal.timeout(10000),
                    }}).then(it => it.text()).then(it => 'ok/' + it.trim(), () => 'failed/');
                    await fetch('/' + result).catch(() => {{}});
                    await new Promise(done => setTimeout(done, 200));
                }}
            }})()</script>"
        );
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let results = Results::default();
        let shared = results.clone();
        thread::spawn(move || {
            for mut stream in listener.incoming().map_while(Result::ok) {
                let (shared, page) = (shared.clone(), page.clone());
                // 浏览器会预先建立用不上的连接，不能让它挡住后面的
                thread::spawn(move || {
                    let mut line = String::new();
                    let _ = BufReader::new(&stream).read_line(&mut line);
                    let path = line.split(' ').nth(1).unwrap_or_default();
                    if let Some(text) = path.strip_prefix("/ok/") {
                        shared.lock().unwrap().push(Some(text.into()));
                    } else if path == "/failed/" {
                        shared.lock().unwrap().push(None);
                    }
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\
                         Connection: close\r\n\r\n{page}",
                        page.len()
                    );
                });
            }
        });
        Self { url, results }
    }

    pub fn results(&self) -> Vec<Option<String>> {
        self.results.lock().unwrap().clone()
    }
}
