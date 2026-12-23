//! 测试程序里写一行 `use clean_env as _;`，它就在 main 之前检查环境，带着 Claude 或 FAswitch 的变量时直接退出。
//! 放在这里而不是每个用例里：不管是 pnpm、cargo test、nextest 还是直接运行程序都会经过，新加的用例也不会漏。
//! 判断的变量和 scripts/run-tests.ts 一致。
#![cfg(windows)]

/// C 运行库在 main 之前依次调用这一段里的函数
#[used]
#[unsafe(link_section = ".CRT$XCU")]
static CHECK: extern "C" fn() = check;

extern "C" fn check() {
    let mut found: Vec<_> = std::env::vars_os()
        .filter_map(|(name, _)| name.into_string().ok())
        .filter(|name| {
            let name = name.to_uppercase();
            name == "CLAUDECODE" || name.starts_with("FASWITCH_")
        })
        .collect();
    if found.is_empty() {
        return;
    }
    found.sort();
    eprintln!(
        "未执行：当前终端不干净，测试结果不可信（{}）。\n改在干净的终端里跑：pnpm test:clean \"<测试命令>\"，见 docs/testing.md",
        found.join("、")
    );
    std::process::exit(2);
}
