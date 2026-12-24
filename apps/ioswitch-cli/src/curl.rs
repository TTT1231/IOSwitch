//! `cli/ssh/curl.exe`：也是 ioswitch.exe 的副本，让用户原来的 curl 不去查证书有没有被吊销。
//! Windows 的 curl 每次都查，查询不走代理，会被断网保护拦下，HTTPS 就连不上。
//! 没有环境变量能关掉它；用 `CURL_HOME` 指一份配置也不行，系统自带的 curl 读不了中文目录

use std::{
    ffi::{OsStr, OsString},
    path::Path,
    process::ExitCode,
};

use crate::ssh::start;

pub const NAME: &str = "curl";
/// 不用 `--ssl-revoke-best-effort`：它照样去查，失败的结果由 Windows 记住，
/// 一二十秒内终端外的 curl 访问同一个网站也会失败
const FLAG: &str = "--ssl-no-revoke";

pub fn invoked() -> bool {
    std::env::current_exe().is_ok_and(|exe| {
        exe.file_stem()
            .is_some_and(|name| name.eq_ignore_ascii_case(NAME))
    })
}

pub fn run(args: Vec<OsString>) -> ExitCode {
    let own = std::env::current_exe().unwrap_or_default();
    let found = ioswitch_terminal::ssh::find(
        NAME,
        &std::env::var_os("PATH").unwrap_or_default(),
        own.parent().unwrap_or(Path::new(".")),
    )
    .ok_or_else(|| "没有找到 curl".to_string());
    match found.and_then(|program| start(&program, &plan(args))) {
        Ok(0) => ExitCode::SUCCESS,
        Ok(code) => std::process::exit(code),
        Err(message) => {
            eprintln!("IOSwitch：{message}");
            ExitCode::from(2)
        }
    }
}

/// `-q` 只有写在第一个才算数；`--next` 之后的请求不沿用前面的选项，要再加一次
fn plan(args: Vec<OsString>) -> Vec<OsString> {
    let first = args.first().map_or("".into(), |arg| arg.to_string_lossy());
    let at = match &*first {
        "-q" | "--disable" => 1,
        // 和别的短选项连写时，后面可能跟着它的值
        text if text.starts_with("-q") => args.len(),
        _ => 0,
    };
    let is_next = |arg: &OsStr| arg == "--next" || arg == "-:";
    let mut planned = vec![];
    for (index, arg) in args.into_iter().enumerate() {
        if index == at {
            planned.push(FLAG.into());
        }
        let next = is_next(&arg);
        planned.push(arg);
        if next {
            planned.push(FLAG.into());
        }
    }
    if planned.iter().all(|arg| arg != FLAG) {
        planned.push(FLAG.into());
    }
    planned
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_request_skips_the_revocation_check() {
        for (args, expected) in [
            ("", "--ssl-no-revoke"),
            ("-sS https://a", "--ssl-no-revoke -sS https://a"),
            ("-q https://a", "-q --ssl-no-revoke https://a"),
            ("--disable https://a", "--disable --ssl-no-revoke https://a"),
            ("-qo file https://a", "-qo file https://a --ssl-no-revoke"),
            (
                "https://a --next https://b -: https://c",
                "--ssl-no-revoke https://a --next --ssl-no-revoke https://b -: --ssl-no-revoke https://c",
            ),
        ] {
            let args = args.split_whitespace().map(OsString::from).collect();
            let expected: Vec<OsString> = expected.split(' ').map(OsString::from).collect();
            assert_eq!(plan(args), expected);
        }
    }
}
