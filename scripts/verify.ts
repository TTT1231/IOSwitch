// 按改动选 CI 不跑的测试并逐个运行，最后输出 PR 用的测试结果表。CI 跑的不在这里重跑。
// pnpm verify --list 只列出要跑的测试；后面跟文件路径时按这些文件选，不看 Git。
import { execFileSync, spawn } from "node:child_process";
import { mkdirSync, rmSync, writeFileSync } from "node:fs";
import { version } from "node:os";
import { join } from "node:path";
import { parseArgs, stripVTControlCharacters } from "node:util";

import { browser, changedFiles, plan } from "./test-plan.ts";

const root = join(import.meta.dirname, "..");

interface Row {
    name: string;
    result: string;
    ok: boolean | undefined;
}

function run(command: string): Promise<{ code: number; output: string }> {
    return new Promise(resolve => {
        const child = spawn(command, { cwd: root, shell: true, stdio: ["inherit", "pipe", "pipe"] });
        let output = "";
        for (const [stream, sink] of [
            [child.stdout, process.stdout],
            [child.stderr, process.stderr],
        ] as const) {
            stream.on("data", (chunk: Buffer) => {
                output += chunk.toString();
                sink.write(chunk);
            });
        }
        child.on("error", error => resolve({ code: 1, output: `${output}\n${error.message}` }));
        child.on("close", code => resolve({ code: code ?? 1, output }));
    });
}

const sum = (output: string, pattern: RegExp) => [...output.matchAll(pattern)].reduce((n, m) => n + Number(m[1]), 0);

/** 从输出里读出用例数，读不到就只按退出码写。 */
export function describe(command: string, code: number, output: string): Row {
    const text = stripVTControlCharacters(output);
    let name = `\`${command}\``;
    let result: string | undefined;

    const e2e = [...text.matchAll(/^(模拟线路：)?通过 (\d+)，失败 (\d+)，未执行 (\d+)$/gm)].at(-1);
    if (e2e) {
        name += e2e[1] ? "（模拟线路）" : "（真实线路）";
        result = `${e2e[2]} 项通过、${e2e[3]} 失败、${e2e[4]} 未执行`;
    } else if (/^ℹ pass \d+/m.test(text)) {
        const [pass, fail, skipped] = ["pass", "fail", "skipped"].map(k =>
            sum(text, new RegExp(`^ℹ ${k} (\\d+)`, "gm")),
        );
        result = `${pass} 项通过`;
        if (fail) result += `，${fail} 项失败`;
        if (skipped) result += `，${skipped} 项跳过`;
    } else if (/tests? run:|^test result:/m.test(text)) {
        // nextest 的 Summary 和 cargo test 的 test result 加在一起
        const pass = sum(text, /tests? run: (\d+) passed/g) + sum(text, /^test result: \w+\. (\d+) passed/gm);
        const fail =
            sum(text, /tests? run: \d+ passed[^\n]*?, (\d+) failed/g) +
            sum(text, /^test result: [^\n]*?; (\d+) failed/gm);
        const skipped =
            sum(text, /tests? run: [^\n]*?, (\d+) skipped/g) + sum(text, /^test result: [^\n]*?; (\d+) ignored/gm);
        result = `${pass} 项通过`;
        if (fail) result += `，${fail} 项失败`;
        if (skipped) result += `，${skipped} 项跳过或忽略`;
    }
    if (code === 2) result = result ? `未执行：${result}` : "未执行";
    else if (code !== 0) result = result ? `退出码 ${code}：${result}` : `失败，退出码 ${code}`;
    return { name, result: result ?? "通过", ok: code === 0 };
}

function table(rows: Row[], commit: string): string {
    const sorted = [...rows].sort((a, b) => Number(a.ok !== false) - Number(b.ok !== false));
    const cell = (text: string) => text.replace(/\|/g, "\\|");
    return [
        `测试的提交：${commit}，${version()}。`,
        "",
        "| 测试 | 运行结果 | 符合预期 |",
        "| --- | --- | --- |",
        ...sorted.map(
            row =>
                `| ${cell(row.name)} | ${cell(row.result)} | ${row.ok === undefined ? "待填" : row.ok ? "✅" : "❌"} |`,
        ),
    ].join("\n");
}

async function main(): Promise<number> {
    const { values, positionals } = parseArgs({ options: { list: { type: "boolean" } }, allowPositionals: true });
    const files = positionals.length ? positionals : changedFiles();
    const steps = plan(files);
    if (values.list) {
        console.log(steps.join("\n"));
        return 0;
    }
    const output = join(root, "target/pr-tests.md");
    rmSync(output, { force: true });
    if (!steps.length) {
        console.log("这次改动要跑的测试 CI 都会跑，PR 正文不用写测试小节。");
        return 0;
    }

    const rows: Row[] = [];
    for (const step of steps) {
        if (step === browser) {
            rows.push({ name: browser, result: "待填：看过的操作", ok: undefined });
            continue;
        }
        console.log(`\n== ${step}`);
        const { code, output } = await run(step);
        rows.push(describe(step, code, output));
    }

    const commit = execFileSync("git", ["rev-parse", "--short", "HEAD"], { cwd: root, encoding: "utf8" }).trim();
    const dirty = execFileSync("git", ["status", "--porcelain"], { cwd: root, encoding: "utf8" }).trim();
    console.log("\n== 测试结果\n");
    if (dirty) {
        for (const row of rows)
            console.log(`${row.ok === undefined ? "待填" : row.ok ? "✅" : "❌"}  ${row.name}  ${row.result}`);
        console.log("\n有未提交的改动，测的不是某个提交，不生成 PR 测试表。提交后再跑 pnpm verify。");
    } else {
        const markdown = table(rows, commit);
        mkdirSync(join(root, "target"), { recursive: true });
        writeFileSync(output, `## 测试\n\n${markdown}\n`);
        console.log(`${markdown}\n\n已写入 target/pr-tests.md，原样放进 PR 正文。`);
    }
    return rows.some(row => row.ok === false) ? 1 : 0;
}

if (import.meta.main) process.exitCode = await main();
