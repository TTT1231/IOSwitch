//! 问桌面端用哪个账号。`codex` 和 `agy` 每次敲都问，不能记着上次的，也不能退回用户原来的数据。

use std::{
    thread,
    time::{Duration, Instant},
};

use ioswitch_terminal::{
    account::{Account, STARTED, TERMINAL, Tool, add_started, unpin},
    env,
    pipe::Wait,
    protocol::{Code, Failure, Reply, Request},
};

use crate::{
    client::{self, Unavailable},
    ssh::variable,
};

const WAIT: Duration = Duration::from_secs(15);
/// 桌面端同时只接这么多，一下启动很多个时要排队
const BUSY: Duration = Duration::from_secs(20);

fn text(name: &str) -> Option<String> {
    Some(variable(name)).filter(|text| !text.is_empty())
}

fn send(request: &Request) -> Result<Reply, Unavailable> {
    let end = Instant::now() + BUSY;
    loop {
        let reply = client::open().and_then(|desktop| desktop.ask(request, Wait::up_to(WAIT)));
        match reply {
            Ok(Reply::Failed(Failure {
                code: Code::Busy, ..
            })) if Instant::now() < end => thread::sleep(Duration::from_millis(50)),
            reply => return reply,
        }
    }
}

fn unavailable(error: &Unavailable, connection: bool) -> String {
    match error {
        // 重新打开以后，原来的代理地址也不能用了
        Unavailable::NotRunning if connection => {
            "IOSwitch 没有运行。打开它，再输入 exit，重新执行 ioswitch -c".into()
        }
        error => error.message(),
    }
}

/// 敲了这个命令。换了账号的说一句现在用的是谁
pub fn ask(tool: Tool) -> Result<Account, String> {
    let pinned = text(tool.pin()).and_then(|text| unpin(&text));
    let connection = text(env::CONNECTION);
    let connected = connection.is_some();
    let request = Request::Account {
        tool,
        pinned: pinned.as_ref().map(|account| account.id.clone()),
        terminal: text(TERMINAL),
        connection,
    };
    match send(&request) {
        Ok(Reply::Account { account, changed }) => {
            if changed {
                eprintln!("IOSwitch：现在用的是 {}", account.name);
            }
            Ok(account)
        }
        Ok(Reply::Failed(failure)) => Err(failure.message),
        Ok(_) => Err(client::INVALID_REPLY.into()),
        // Codex 的沙箱里连不上桌面端。账号启动时已经定了，照着用
        Err(Unavailable::Elevation) if pinned.as_ref().is_some_and(|own| own.dir.is_dir()) => {
            Ok(pinned.unwrap_or_default())
        }
        Err(error) => Err(unavailable(&error, connected)),
    }
}

/// 现在的默认账号，没有的编号是空的
pub fn defaults() -> Result<Vec<(Tool, Account)>, String> {
    let connection = text(env::CONNECTION);
    let connected = connection.is_some();
    match send(&Request::Accounts { connection }) {
        Ok(Reply::Accounts { accounts }) => Ok(accounts),
        Ok(Reply::Failed(failure)) => Err(failure.message),
        Ok(_) => Err(client::INVALID_REPLY.into()),
        Err(error) => Err(unavailable(&error, connected)),
    }
}

/// 用这个账号启动 `tool`
pub fn begin(tool: Tool, account: &Account) {
    apply(tool, account);
    let started = add_started(&variable(STARTED), tool);
    // SAFETY: 这时还没有别的线程
    unsafe { std::env::set_var(STARTED, started) };
}

/// 之后启动的程序都用这个账号
pub fn apply(tool: Tool, account: &Account) {
    for (name, value) in tool.vars(account) {
        // SAFETY: 这时还没有别的线程
        unsafe {
            match value {
                Some(value) => std::env::set_var(name, value),
                None => std::env::remove_var(name),
            }
        }
    }
}
