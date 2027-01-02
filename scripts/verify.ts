// 按改动选 CI 不跑的测试并逐个运行，最后输出 PR 用的测试结果表。CI 跑的不在这里重跑。
// 打包和别的测试同时跑，它只占 CPU，优先级调低不抢测试的。
// 结果按测的代码内容记，跑完一项存一项。内容没变就不重跑：没提交时测过的，提交后接着算；
// 只改注释、单元测试或不相关的文件，合并 main，中途被打断，都不用从头再来。
// 会影响电脑操作的（开窗口、点击、装卸应用）不在 pnpm verify 里跑，只列出来。
// pnpm verify --effect 才跑它们，中途不问，能无人值守。在哪台电脑上跑都行，把生成的测试表放进 PR。
// pnpm verify --list 只列出要跑的测试；后面跟文件路径时按这些文件选，不看 Git，也不沿用。
// pnpm verify --release 发布前用，CI 不跑的全部跑一遍，只沿用同一份代码上通过的，不生成测试表。
import { execFileSync, spawn } from "node:child_process";
import { mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { version } from "node:os";
import { join } from "node:path";
import { parseArgs, stripVTControlCharacters } from "node:util";

import {
    browser,
    changedFiles,
    changedSince,
    current,
    inBranch,
    intrusive,
    plan,
    release,
    stale,
    type Code,
    type Step,
} from "./test-plan.ts";
import { low } from "./turn.ts";

const root = join(import.meta.dirname, "..");
const output = join(root, "target/pr-tests.md");
const record = join(root, "target/pr-tests.json");

interface Row {
    name: string;
    result: string;
    ok: boolean | undefined;
}

/** 测的是哪份代码。测的时候还没提交的，提交以后才有 commit。 */
export type Result = Row & { tested: Code; commit?: string };

/** 每项测试最近一次通过的结果。 */
export type Results = Partial<Record<Step, Result>>;

const bundle: Step = "pnpm -C apps/ioswitch-desktop bundle";

interface Finished {
    code: number;
    output: string;
}

/** 后台的不直接打印，由调用方等它结束再打印。 */
function run(command: string, background = false): Promise<Finished> {
    return new Promise(resolve => {
        const stdin = background ? "ignore" : "inherit";
        // 装卸应用的用例没有这个变量就不做事，免得直接跑 --ignored 时误删开发者的应用
        const env = { ...process.env, IOSWITCH_TEST_INSTALLS: command.includes("real_install") ? "1" : undefined };
        const start = () => spawn(command, { cwd: root, env, shell: true, stdio: [stdin, "pipe", "pipe"] });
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

    const e2e = [...text.matchAll(/^通过 (\d+)，失败 (\d+)，未执行 (\d+)$/gm)].at(-1);
    if (e2e) {
        name += "（真实线路）";
        result = `${e2e[1]} 项通过、${e2e[2]} 失败、${e2e[3]} 未执行`;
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

/** 从测过的代码到现在，没有改过影响这项测试的文件。 */
const holds = (step: Step, files: string[] | undefined) => files !== undefined && !stale(files).has(step);

/** 不用重跑的测试。 */
export function valid(steps: Step[], results: Results, since: (tested: Code) => string[] | undefined): Set<Step> {
    return new Set(steps.filter(step => results[step]?.tested && holds(step, since(results[step].tested))));
}

/** 结果算在哪个提交上：原来的还在分支里就不变，不在的换成内容一样的当前提交。还没提交就没有。 */
function anchor(step: Step, { commit, tested }: Result, head: Code, short: string): string | undefined {
    if (commit && inBranch(commit, head.commit) && holds(step, changedSince({ commit, tree: commit }, head))) {
        return commit;
    }
    return holds(step, changedSince(tested, head)) ? short : undefined;
}

/** 界面看过什么是人填进表里的，重新生成时带上。 */
export function filled(markdown: string): Pick<Row, "result" | "ok"> | undefined {
    const row = /^\| 浏览器看界面[^|]*\| (.+?)(?:（沿用 [0-9a-f]+）)? \| (✅|❌) \|$/m.exec(markdown);
    return row ? { result: row[1].replace(/\\\|/g, "|"), ok: row[2] === "✅" } : undefined;
}

function read(file: string): string {
    try {
        return readFileSync(file, "utf8");
    } catch {
        return "";
    }
}

function save(results: Results) {
    mkdirSync(join(root, "target"), { recursive: true });
    writeFileSync(record, JSON.stringify(results, undefined, 4));
}

/** 在虚拟机里跑完的也记进来，pnpm verify 就不会再跑，并写进测试表。失败的下次重跑。 */
export function keep(step: Step, row: Row, tested: Code) {
    const results = JSON.parse(read(record) || "{}") as Results;
    if (row.ok) results[step] = { ...row, tested };
    else delete results[step];
    save(results);
}

/** 按改动要跑、还没有有效结果的测试。 */
export function pending(): Step[] {
    const now = current();
    const steps = plan(changedFiles());
    const kept = valid(steps, JSON.parse(read(record) || "{}") as Results, tested => changedSince(tested, now));
    return steps.filter(step => !kept.has(step));
}

export async function verify(args: string[]): Promise<number> {
    const { values, positionals } = parseArgs({
        args,
        options: {
            list: { type: "boolean" },
            release: { type: "boolean" },
            effect: { type: "boolean" },
        },
        allowPositionals: true,
    });
    const steps = values.release ? release : plan(positionals.length ? positionals : changedFiles());
    if (!steps.length) {
        if (values.list) return 0;
        rmSync(output, { force: true });
        console.log("这次改动要跑的测试 CI 都会跑，PR 正文不用写测试小节。");
        return 0;
    }
    const start = current();
    const results = JSON.parse(read(record) || "{}") as Results;
    const kept = values.release
        ? new Set(steps.filter(step => results[step]?.tested?.tree === start.tree))
        : positionals.length
          ? new Set<Step>()
          : valid(steps, results, tested => changedSince(tested, start));
    if (values.list) {
        const note = (step: Step) =>
            kept.has(step) ? "（上次的结果还有效）" : intrusive[step] ? `（要用 --effect 跑：${intrusive[step]}）` : "";
        console.log(steps.map(step => step + note(step)).join("\n"));
        return 0;
    }
    const blocked = values.effect ? [] : steps.filter(step => !kept.has(step) && intrusive[step]);
    const ready = steps.filter(step => !blocked.includes(step));
    const old = read(output);
    if (kept.has(browser)) Object.assign(results[browser]!, filled(old));
    if (!values.release) rmSync(output, { force: true });

    const rows: Results = {};
    /** 跑的时候又改了相关代码的，测的不是任何一份完整的代码 */
    const moved = new Set<Step>();
    const finish = (step: Step, row: Row, tested: Code) => {
        rows[step] = { ...row, tested };
        if (!holds(step, changedSince(tested, current()))) moved.add(step);
        // 失败的下次重跑
        if (row.ok === false || moved.has(step)) delete results[step];
        else results[step] = rows[step];
        save(results);
    };
    const bundling = steps.includes(bundle) && !kept.has(bundle) ? run(bundle, true) : undefined;
    if (bundling) console.log(`\n== ${bundle}（在后台同时跑，结果最后显示）`);
    for (const step of ready) {
        if (kept.has(step)) {
            rows[step] = results[step];
            continue;
        }
        const tested = step === bundle ? start : current();
        if (step === browser) {
            finish(step, { name: browser, result: "待填：看过的操作", ok: undefined }, tested);
            continue;
        }
        console.log(`\n== ${step}`);
        const { code, output: text } = await (step === bundle && bundling ? bundling : run(step));
        if (step === bundle) console.log(text);
        finish(step, describe(step, code, text), tested);
    }

    const { commit } = current();
    const head = { commit, tree: commit };
    const short = execFileSync("git", ["rev-parse", "--short", commit], { cwd: root, encoding: "utf8" }).trim();
    for (const step of ready) {
        const row = rows[step]!;
        row.commit = moved.has(step) ? undefined : anchor(step, row, head, short);
    }
    save(results);
    const all = ready.map(step => rows[step]!);
    const failed = all.some(row => row.ok === false);

    console.log("\n== 测试结果\n");
    if (!values.release && !blocked.length && all.every(row => row.commit)) {
        const markdown = table(all as (Row & { commit: string })[], short);
        writeFileSync(output, `## 测试\n\n${markdown}\n`);
        const again = kept.size === steps.length ? "测完之后的改动不影响这些测试，没有重跑。" : "";
        console.log(`${markdown}\n\n${again}已写入 target/pr-tests.md，原样放进 PR 正文。`);
    } else {
        for (const step of ready) {
            const row = rows[step]!;
            console.log(
                `${mark(row.ok)}  ${row.name}  ${row.result}${moved.has(step) ? "（跑的时候又改了，要重跑）" : ""}`,
            );
        }
        if (blocked.length) {
            console.log("\n这些会影响电脑操作，没有跑：\n");
            for (const step of blocked) console.log(`- ${step}\n  ${intrusive[step]}`);
            const command = `pnpm verify${values.release ? " --release" : ""} --effect`;
            console.log(
                `\n提 PR 前用 ${command} 跑。它们会先装上这份代码的断网保护，规则不同时会换掉整台电脑的，正在用的 IOSwitch 终端和网页版可能被关掉。\n窗口类的可以用 pnpm vm 在虚拟机里跑，跑完再运行一次 pnpm verify 生成测试表。\n也可以在别的电脑上切到同一个分支跑，把那里的 target/pr-tests.md 放进 PR 正文。`,
            );
        } else if (!values.release) {
            console.log("\n有影响这些测试的改动还没提交，先不生成 PR 测试表。提交后再跑 pnpm verify，通过的不会重测。");
        }
    }
    if (failed || moved.size) return 1;
    return blocked.length ? 2 : 0;
}
