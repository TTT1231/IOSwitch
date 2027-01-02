// 运行 Rust 测试。参数是桌面端测试名的一部分，例如 pnpm test:rust subscription
// 先构建 ioswitch.exe：桌面端的受管终端和 terminal_cli_ 用例都要用它。
// 不带测试名时完整运行，另外分别测日志、共享模块和命令行三个工程；带测试名时只筛选桌面端
import { spawn, spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import { delimiter, join } from "node:path";

import { runAside } from "./aside.ts";
import { buildCli } from "./build-cli.ts";
import { prepare } from "./terminals.ts";
import { low, turn, type Kind } from "./turn.ts";

const root = join(import.meta.dirname, "..");
const crate = join(root, "apps/ioswitch-desktop/src-tauri");
const cliCrate = join(root, "apps/ioswitch-cli");
const shared = join(root, "crates/ioswitch-terminal");
const log = join(root, "crates/ioswitch-log");
const core = process.env.IOSWITCH_MIHOMO ?? join(crate, "binaries/mihomo-x86_64-pc-windows-msvc.exe");

/** 在单独的桌面里跑，不影响用户用电脑。 */
function cargoAside(args: string[], cwd: string, env: NodeJS.ProcessEnv = {}): boolean {
    const command = ["cargo", ...args].map(arg => (/^[\w:=.\\/-]+$/.test(arg) ? arg : `"${arg}"`)).join(" ");
    return runAside(command, cwd, { ...process.env, ...env }) === 0;
}

function cargo(args: string[], cwd: string, env: NodeJS.ProcessEnv = {}, quiet = false): boolean {
    const { error, status } = spawnSync("cargo", args, {
        cwd,
        env: { ...process.env, ...env },
        stdio: quiet ? "ignore" : "inherit",
    });
    if (error) throw error;
    return status === 0;
}

/** 只编译。几个工程的产物目录不同，可以同时编译；输出攒到结束再打印，免得混在一起 */
function build(args: string[], cwd: string): Promise<boolean> {
    return new Promise((resolve, reject) => {
        const child = low(() => spawn("cargo", args, { cwd, stdio: ["ignore", "pipe", "pipe"] }));
        let output = "";
        for (const stream of [child.stdout, child.stderr]) {
            stream.setEncoding("utf8").on("data", (text: string) => (output += text));
        }
        child.once("error", reject);
        child.once("close", code => {
            process.stderr.write(output);
            resolve(code === 0);
        });
    });
}

/** 桌面端要编译的测试程序 */
const targets = ["--lib", "--test", "acceptance", "--example", "terminal"];

/** 指定的测试名，没有就是完整运行。`--profile` 后面的值不算测试名 */
function filters(args: string[]): string[] {
    const end = args.indexOf("--");
    const own = end < 0 ? args : args.slice(0, end);
    return own.filter((arg, i) => !arg.startsWith("-") && own[i - 1] !== "--profile");
}

/** 会不会跑到真实窗口的用例。它们标了 `#[ignore]`，名字都以 windows 开头 */
export function opensWindows(args: string[]): boolean {
    const names = filters(args);
    return args.includes("--ignored") && (!names.length || names.some(name => name.startsWith("windows")));
}

/** 要用户的桌面才能跑：发真实按键和鼠标的 windows，要点管理员确认的 elevation 和 real_install。其他用例都在单独的桌面里跑。 */
export function needsScreen(args: string[]): boolean {
    return (
        opensWindows(args) ||
        (args.includes("--ignored") && filters(args).some(name => /^(?:elevation|real_install)/.test(name)))
    );
}

/** 占哪一类的名额：要用户桌面的，和成批跑的。按名字跑几个不用等 */
export function kindOf(args: string[]): Kind | undefined {
    if (needsScreen(args)) return "screen";
    return filters(args).length ? undefined : "rust";
}

export async function testRust(args: string[]): Promise<boolean> {
    if (!existsSync(core)) {
        console.error(`找不到 Mihomo 内核：${core}\n获取方式见 src-tauri/binaries/README.md`);
        return false;
    }
    if (opensWindows(args)) {
        try {
            process.env.PATH = [...prepare(), process.env.PATH].join(delimiter);
        } catch (error) {
            console.error(error instanceof Error ? error.message : error);
            return false;
        }
    }
    // test:gui 只跑开窗口的，另外几个工程由 CI 跑
    const projects =
        filters(args).length || args.includes("gui") || process.env.IOSWITCH_SKIP_CRATES ? [] : [log, shared, cliCrate];
    const crates = projects.map(project => ["test", "--manifest-path", join(project, "Cargo.toml")]);
    console.log("\n== 编译");
    const [cli, ...built] = await Promise.all([
        low(() => buildCli()),
        ...crates.map(test => build([...test, "--no-run"], root)),
        build(["test", "--no-run", ...targets], crate),
    ]);
    if (!cli) {
        console.error("ioswitch.exe 构建失败");
        return false;
    }
    if (built.includes(false)) return false;
    // 受管终端和网页版要有断网保护才打得开。装过的马上返回，没装过的弹一次管理员确认
    if (spawnSync(cli, ["__fence", "install"], { stdio: "inherit" }).status !== 0) {
        console.error("断网保护没有装上，要在 Windows 的管理员确认里点「是」");
        return false;
    }
    // Cargo 不能在 Cargo.toml 里声明命令行工具，缺少时在这里安装
    if (!cargo(["nextest", "--version"], crate, {}, true)) {
        console.log("首次运行，正在安装 cargo-nextest，需要几分钟");
        if (!cargo(["install", "--locked", "cargo-nextest"], crate)) return false;
    }
    // 编译完才等名额，不让别人干等。逐个跑，不和编译抢 CPU
    const kind = kindOf(args);
    const done = kind && (await turn(kind));
    let ok = true;
    for (const test of crates) {
        console.log(`\n== cargo test ${test[2].slice(root.length + 1)}`);
        ok = cargoAside(test, root) && ok;
    }
    console.log("\n== 桌面端");
    const desktop = (needsScreen(args) ? cargo : cargoAside)(
        // 按名字筛选却一个用例都没跑到，算失败
        ["nextest", "run", "--no-tests=fail", ...targets, ...args],
        crate,
        { IOSWITCH_MIHOMO: core, IOSWITCH_CLI: cli },
    );
    done?.();
    return desktop && ok;
}
