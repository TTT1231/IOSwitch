// 只跑 Rust 单元测试，名字里带这些词的：pnpm test:unit journal proxies::tests
// 不装断网保护，不启动内核，不开窗口，不影响正在用的 IOSwitch。pnpm test:rust 会装断网保护，规则不同时会换掉整台电脑的。
// 在 Agent 的终端里直接运行就行，会自己转到干净的测试终端。只打印失败的和总数。
import { spawnSync } from "node:child_process";
import { join } from "node:path";

import { withCore } from "./check-core.ts";
import { dirty } from "./run-tests.ts";
import { submit } from "./test-service.ts";

const root = join(import.meta.dirname, "..");
const projects = [
    "apps/ioswitch-desktop/src-tauri",
    "apps/ioswitch-cli",
    "crates/ioswitch-terminal",
    "crates/ioswitch-log",
];

/** 参数只能是测试名，不让 --ignored 混进来：那些会影响整台电脑。 */
export function refuse(names: string[]): string | undefined {
    if (!names.length) return "要写测试名的一部分，例如 pnpm test:unit journal";
    const bad = names.filter(name => !/^[\w:]+$/.test(name));
    if (bad.length) return `只能写测试名，不能带 ${bad.join(" ")}`;
}

/** nextest 的总数行。没有用例时不算。 */
export function totals(output: string): { passed: number; failed: number } {
    const line = /tests? run: (\d+) passed([^\n]*)/.exec(output);
    const more = [...(line?.[2] ?? "").matchAll(/(\d+) (?:failed|timed out)/g)];
    return { passed: Number(line?.[1] ?? 0), failed: more.reduce((sum, m) => sum + Number(m[1]), 0) };
}

function test(project: string, names: string[]): { passed: number; ok: boolean } {
    const args = ["nextest", "run", "--manifest-path", join(root, project, "Cargo.toml")];
    args.push(project.endsWith("cli") ? "--bins" : "--lib", "--cargo-quiet", "--no-fail-fast", "--no-tests=pass");
    args.push("--status-level=none", "--final-status-level=none", "--failure-output=final", "--color=never", ...names);
    const { error, status, stdout, stderr } = spawnSync("cargo", args, {
        cwd: root,
        encoding: "utf8",
        maxBuffer: 1 << 28,
    });
    if (error) throw error;
    const { passed, failed } = totals(stderr);
    if (status !== 0) console.log(`== ${project}\n${(stderr + stdout).trim()}\n`);
    else if (passed) console.log(`${project}：${passed} 项通过`);
    return { passed: passed + failed, ok: status === 0 };
}

async function main(names: string[]): Promise<number> {
    const reason = refuse(names);
    if (reason) {
        console.error(`未执行：${reason}`);
        return 2;
    }
    if (dirty(process.env).length) return submit("pwsh", `node scripts/test-unit.ts ${names.join(" ")}`, root);
    const results = await withCore(() => Promise.resolve(projects.map(project => test(project, names))));
    if (!results.every(result => result.ok)) return 1;
    if (results.some(result => result.passed)) return 0;
    console.error(`没有名字里带 ${names.join("、")} 的单元测试`);
    return 1;
}

if (import.meta.main) process.exitCode = await main(process.argv.slice(2));
