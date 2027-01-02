//! 由测试进程在隔离的管道名上扮演桌面端，回复固定的内容

use std::{
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};

use ioswitch_terminal::{
    pipe::{self, Listener, Wait},
    protocol::{self, Reply, Request},
};

/// 扮演桌面端：按顺序回复每条请求，记下收到的请求
pub struct Desktop {
    pub name: String,
    seen: Arc<Mutex<Vec<Request>>>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Desktop {
    pub fn new(answer: impl Fn(&Request) -> Option<Reply> + Send + 'static) -> Self {
        let name = format!(
            "{}-test-cli-{}",
            pipe::default_name().unwrap(),
            protocol::ticket()
        );
        let listener = Listener::bind(&name).unwrap();
        let seen = Arc::new(Mutex::new(vec![]));
        let record = seen.clone();
        let answer = Arc::new(Mutex::new(answer));
        // 和真的桌面端一样，前一个没断开时也接新的
        let thread = thread::spawn(move || {
            while let Ok(pipe) = listener.accept(Wait::up_to(Duration::from_secs(60))) {
                let (record, answer) = (record.clone(), answer.clone());
                thread::spawn(move || {
                    while let Ok(request) =
                        pipe.receive::<Request>(Wait::up_to(Duration::from_secs(60)))
                    {
                        record.lock().unwrap().push(request.clone());
                        let reply = answer.lock().unwrap()(&request);
                        if let Some(reply) = reply
                            && pipe.send(&reply).is_err()
                        {
                            break;
                        }
                    }
                });
            }
        });
        Self {
            name,
            seen,
            thread: Some(thread),
        }
    }

    #[allow(dead_code)]
    pub fn seen(&self) -> Vec<Request> {
        self.seen.lock().unwrap().clone()
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        // 监听线程最多等 60 秒，测试结束不等它
        drop(self.thread.take());
    }
}
