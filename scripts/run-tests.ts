// 测试的总入口：pnpm verify、test:rust 和 test:e2e 都从这里进，先检查环境再分发。
// 绕过这里直接用 cargo 时，由测试程序自己拦，见 crates/clean-env。
import { spawnSync } from "node:child_process";
import { join } from "node:path";

import { testRust } from "./test-rust.ts";
import { verify } from "./verify.ts";

const desktop = join(import.meta.dirname, "../apps/ioswitch-desktop");
const manifest = "--quiet --manifest-path src-tauri/Cargo.toml";
const buildCli = "node ../../scripts/build-cli.ts";
const buildTerminal = `cargo build ${manifest} --example terminal`;
const terminal = String.raw`src-tauri\target\debug\examples\terminal.exe`;
const e2e = `${manifest} --profile e2e --features desktop-e2e`;

/** 真实验收，在桌面端目录里依次执行，有一步失败就停。多出来的参数接在最后一步后面。 */
const suites: Record<string, string[]> = {
    "e2e:smoke": [buildCli, buildTerminal, `${terminal} --smoke`],
    e2e: [buildCli, buildTerminal, `${terminal} --full`],
    "e2e:desktop": [
        "pnpm exec vite build",
        `${buildCli} e2e`,
        `cargo build ${e2e} --bin ioswitch-desktop`,
        `cargo run ${e2e} --example terminal -- --desktop`,
    ],
    "e2e:doh": [`cargo run ${manifest} --example doh-check -- --env`],
    "e2e:subscription": [buildCli, buildTerminal, `${terminal} --subscription`],
    "e2e:failure": [buildCli, buildTerminal, `${terminal} --failure`],
};

/** 会影响测试结果的变量：Agent 和别的代理工具的终端，还有正在用的 IOSwitch 的终端。 */
export function dirty(env: NodeJS.ProcessEnv): string[] {
    return Object.keys(env)
        .filter(name => /^(?:CLAUDECODE$|FASWITCH_|IOSWITCH_CONNECTION$)/i.test(name))
        .sort();
}

function accept(suite: string, args: string[]): number {
    const steps = suites[suite];
    if (!steps) {
        console.error(`没有这个测试：${suite}`);
        return 1;
    }
    for (const [i, step] of steps.entries()) {
        const command = i === steps.length - 1 ? [step, ...args].join(" ") : step;
        const { error, status } = spawnSync(command, { cwd: desktop, shell: true, stdio: "inherit" });
        if (error) throw error;
        if (status !== 0) return status ?? 1;
    }
    return 0;
}

async function main([name = "", ...args]: string[]): Promise<number> {
    const found = dirty(process.env);
    // 只列出要跑哪些，不受环境影响
    if (found.length && !(name === "verify" && args.includes("--list"))) {
        const command = ["pnpm", name === "verify" ? name : `test:${name}`, ...args].join(" ");
        console.error(
            `未执行：当前终端不干净，测试结果不可信（${found.join("、")}）。\n改在干净的终端里跑：pnpm test:clean "${command}"，见 docs/testing.md`,
        );
        return 2;
    }
    if (name === "verify") return verify(args);
    if (name === "rust") return testRust(args) ? 0 : 1;
    return accept(name, args);
}

if (import.meta.main) process.exitCode = await main(process.argv.slice(2));
