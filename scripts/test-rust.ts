// 运行桌面端的 Rust 测试。参数是测试名的一部分，例如 pnpm test:rust subscription
import { spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import { join } from "node:path";

const crate = join(import.meta.dirname, "../apps/ioswitch-desktop/src-tauri");
const core = process.env.IOSWITCH_MIHOMO ?? join(crate, "binaries/mihomo-x86_64-pc-windows-msvc.exe");

function cargo(args: string[], quiet = false): boolean {
    const { error, status } = spawnSync("cargo", args, {
        cwd: crate,
        env: { ...process.env, IOSWITCH_MIHOMO: core },
        stdio: quiet ? "ignore" : "inherit",
    });
    if (error) throw error;
    return status === 0;
}

function main(): boolean {
    if (!existsSync(core)) {
        console.error(`找不到 Mihomo 内核：${core}\n获取方式见 src-tauri/binaries/README.md`);
        return false;
    }
    // Cargo 不能在 Cargo.toml 里声明命令行工具，缺少时在这里安装
    if (!cargo(["nextest", "--version"], true)) {
        console.log("首次运行，正在安装 cargo-nextest，需要几分钟");
        if (!cargo(["install", "--locked", "cargo-nextest"])) return false;
    }
    return cargo([
        "nextest",
        "run",
        "--lib",
        "--test",
        "acceptance",
        "--example",
        "terminal",
        "--example",
        "doh-check",
        ...process.argv.slice(2),
    ]);
}

if (!main()) process.exitCode = 1;
