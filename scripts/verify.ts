// 按改动选 CI 不跑的测试并逐个运行，最后输出 PR 用的测试结果表。CI 跑的不在这里重跑。
// 打包和别的测试同时跑，它只占 CPU，优先级调低不抢测试的。
// 上次测完只改了不影响某项测试的文件，就沿用它的结果。
// pnpm verify --list 只列出要跑的测试；后面跟文件路径时按这些文件选，不看 Git，也不沿用。
import { execFileSync, spawn } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { constants, getPriority, setPriority, version } from "node:os";
import { join } from "node:path";
import { parseArgs, stripVTControlCharacters } from "node:util";

import { browser, changedFiles, changedSince, plan, stale, type Step } from "./test-plan.ts";

const root = join(import.meta.dirname, "..");
const output = join(root, "target/pr-tests.md");
const record = join(root, "target/pr-tests.json");

interface Row {
    name: string;
    result: string;
    ok: boolean | undefined;
}

/** 每项测试最近一次的结果，和它测的提交。 */
export type Results = Partial<Record<Step, Row & { commit: string }>>;

const bundle: Step = "pnpm -C apps/ioswitch-desktop bundle";

interface Finished {
    code: number;
    output: string;
}

/** 降低本进程的优先级再启动，子进程会继承，启动后马上恢复。 */
function low<T>(start: () => T): T {
    const before = getPriority();
    setPriority(constants.priority.PRIORITY_BELOW_NORMAL);
    try {
        return start();
    } finally {
        setPriority(before);
    }
}

/** 后台的不直接打印，由调用方等它结束再打印。 */
function run(command: string, background = false): Promise<Finished> {
    return new Promise(resolve => {
        const stdin = background ? "ignore" : "inherit";
        const start = () => spawn(command, { cwd: root, shell: true, stdio: [stdin, "pipe", "pipe"] });
        const child = background ? low(start) : start();
        let output = "";
        for (const [stream, sink] of [
            [child.stdout, process.stdout],
            [child.stderr, process.stderr],
        ] as const) {
            stream.on("data", (chunk: Buffer) => {
                output += chunk.toString();
                if (!background) sink.write(chunk);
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

const mark = (ok: Row["ok"]) => (ok === undefined ? "待填" : ok ? "✅" : "❌");

/** 都在同一个提交上测的，只在表头写一次；沿用的旧结果写明是哪个提交。 */
export function table(rows: (Row & { commit: string })[], head: string): string {
    const commit = rows.some(row => row.commit === head) ? head : rows[0].commit;
    const sorted = [...rows].sort((a, b) => Number(a.ok !== false) - Number(b.ok !== false));
    const cell = (text: string) => text.replace(/\|/g, "\\|");
    return [
        `测试的提交：${commit}，${version()}。`,
        "",
        "| 测试 | 运行结果 | 符合预期 |",
        "| --- | --- | --- |",
        ...sorted.map(row => {
            const result = row.commit === commit ? row.result : `${row.result}（沿用 ${row.commit}）`;
            return `| ${cell(row.name)} | ${cell(result)} | ${mark(row.ok)} |`;
        }),
    ].join("\n");
}

/** 不用重跑的测试。 */
export function valid(steps: Step[], results: Results, since: (commit: string) => string[] | undefined): Set<Step> {
    return new Set(
        steps.filter(step => {
            const files = results[step] && since(results[step].commit);
            return files && !stale(files).has(step);
        }),
    );
}

function load(): Results {
    try {
        return JSON.parse(readFileSync(record, "utf8")) as Results;
    } catch {
        return {};
    }
}

export async function verify(args: string[]): Promise<number> {
    const { values, positionals } = parseArgs({ args, options: { list: { type: "boolean" } }, allowPositionals: true });
    const steps = plan(positionals.length ? positionals : changedFiles());
    const results = load();
    const kept = positionals.length ? new Set<Step>() : valid(steps, results, changedSince);
    if (values.list) {
        console.log(steps.map(step => (kept.has(step) ? `${step}（上次的结果还有效）` : step)).join("\n"));
        return 0;
    }
    if (!steps.length) {
        rmSync(output, { force: true });
        console.log("这次改动要跑的测试 CI 都会跑，PR 正文不用写测试小节。");
        return 0;
    }
    if (kept.size === steps.length && existsSync(output)) {
        console.log(`${readFileSync(output, "utf8")}\n测完之后的改动不影响这些测试，结果继续有效，不用重跑。`);
        return 0;
    }
    rmSync(output, { force: true });

    const head = execFileSync("git", ["rev-parse", "--short", "HEAD"], { cwd: root, encoding: "utf8" }).trim();
    /** 没提交的改动影响了哪些测试，这些测的不是 head。中途换了提交时都算 */
    const affected = () => {
        const files = changedSince(head);
        return files ? stale(files) : new Set(steps);
    };
    const before = affected();
    const bundling = steps.includes(bundle) && !kept.has(bundle) ? run(bundle, true) : undefined;
    if (bundling) console.log(`\n== ${bundle}（在后台同时跑，结果最后显示）`);
    for (const step of steps) {
        if (kept.has(step)) continue;
        if (step === browser) {
            results[step] = { name: browser, result: "待填：看过的操作", ok: undefined, commit: head };
            continue;
        }
        console.log(`\n== ${step}`);
        const { code, output: text } = await (step === bundle && bundling ? bundling : run(step));
        if (step === bundle) console.log(text);
        results[step] = { ...describe(step, code, text), commit: head };
    }
    const after = affected();
    const rows = steps.map(step => results[step]!);
    const failed = rows.some(row => row.ok === false);
    const dirty = steps.filter(step => !kept.has(step) && (before.has(step) || after.has(step)));

    console.log("\n== 测试结果\n");
    if (dirty.length) {
        for (const row of rows) console.log(`${mark(row.ok)}  ${row.name}  ${row.result}`);
        console.log("\n有影响这些测试的改动没提交，测的不是某个提交，不生成 PR 测试表。提交后再跑 pnpm verify。");
    } else {
        const markdown = table(rows, head);
        mkdirSync(join(root, "target"), { recursive: true });
        writeFileSync(output, `## 测试\n\n${markdown}\n`);
        console.log(
            `${markdown}\n\n已写入 target/pr-tests.md，原样放进 PR 正文。之后再改要新加提交，改写了这个提交就得重跑。`,
        );
    }
    // 失败的和测的不是某个提交的，下次都要重跑
    for (const step of steps) if (results[step]?.ok === false || dirty.includes(step)) delete results[step];
    mkdirSync(join(root, "target"), { recursive: true });
    writeFileSync(record, JSON.stringify(results, undefined, 4));
    return failed ? 1 : 0;
}
