// 测试的总入口：pnpm verify、test:rust 和 test:e2e 都从这里进，先检查环境再分发。
// 绕过这里直接用 cargo 时，由测试程序自己拦，见 crates/clean-env。
import { join } from "node:path";

import { runAside } from "./aside.ts";
import { testRust } from "./test-rust.ts";
import { low, turn } from "./turn.ts";
import { verify } from "./verify.ts";

const desktop = join(import.meta.dirname, "../apps/ioswitch-desktop");
const manifest = "--quiet --manifest-path src-tauri/Cargo.toml";
const buildCli = "node ../../scripts/build-cli.ts";
const buildTerminal = `cargo build ${manifest} --example terminal`;
const terminal = String.raw`src-tauri\target\debug\examples\terminal.exe`;
const e2e = `${manifest} --profile e2e --features desktop-e2e`;
/** 界面验收自己的前端产物，不和同时在跑的打包共用 dist。路径从 src-tauri 算起 */
const dist = "target/e2e/dist";

/** 真实验收，在桌面端目录里依次执行，有一步失败就停。
 * 前面的步骤只编译，最后一步才真正跑，跑之前等名额。多出来的参数接在最后一步后面。 */
const suites: Record<string, string[]> = {
    "e2e:smoke": [buildCli, buildTerminal, `${terminal} --smoke`],
    // 完整验收，和它里面能单独跑的几段
    e2e: [buildCli, buildTerminal, `${terminal} --full`],
    ...Object.fromEntries(
        ["tools", "ssh", "web", "switch"].map(part => [
            `e2e:${part}`,
            [buildCli, buildTerminal, `${terminal} --${part}`],
        ]),
    ),
    "e2e:desktop": [
        `pnpm exec vite build --outDir src-tauri/${dist} --emptyOutDir`,
        `${buildCli} e2e`,
        `cargo build ${e2e} --bin ioswitch-desktop --example terminal`,
        `cargo run ${e2e} --example terminal -- --desktop`,
    ],
    "e2e:doh": [`cargo build ${manifest} --example doh-check`, `cargo run ${manifest} --example doh-check -- --env`],
    "e2e:rules": [buildCli, buildTerminal, `${terminal} --rules`],
    "e2e:subscription": [buildCli, buildTerminal, `${terminal} --subscription`],
    "e2e:failure": [buildCli, buildTerminal, `${terminal} --failure`],
};

/** 会影响测试结果的变量：Agent 和别的代理工具的终端，还有正在用的 IOSwitch 的终端。 */
export function dirty(env: NodeJS.ProcessEnv): string[] {
    return Object.keys(env)
        .filter(name => /^(?:CLAUDECODE$|FASWITCH_|IOSWITCH_CONNECTION$)/i.test(name))
        .sort();
}

async function accept(suite: string, args: string[]): Promise<number> {
    const steps = suites[suite];
    if (!steps) {
        console.error(`没有这个测试：${suite}`);
        return 1;
    }
    const env = { ...process.env };
    if (suite === "e2e:desktop") env.TAURI_CONFIG = JSON.stringify({ build: { frontendDist: dist } });
    for (const [i, step] of steps.entries()) {
        const last = i === steps.length - 1;
        if (last) await turn("e2e");
        const status = last
            ? runAside([step, ...args].join(" "), desktop, env)
            : low(() => runAside(step, desktop, env));
        if (status !== 0) return status;
    }
    return 0;
}

async function main([name = "", ...args]: string[]): Promise<number> {
    const found = dirty(process.env);
    // 只列出要跑哪些，不受环境影响
    if (found.length && !(name === "verify" && args.includes("--list"))) {
        const command = ["pnpm", name === "verify" ? name : `test:${name}`, ...args].join(" ");
        console.error(
            `未执行：当前终端不干净，测试结果不可信（${found.join("、")}）。\n改在干净的终端里跑：pnpm test:clean "${command}"`,
        );
        return 2;
    }
    if (name === "verify") return verify(args);
    if (name === "rust") return (await testRust(args)) ? 0 : 1;
    return accept(name, args);
}

if (import.meta.main) process.exitCode = await main(process.argv.slice(2));
