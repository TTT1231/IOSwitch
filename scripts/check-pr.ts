import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { parseArgs } from "node:util";

import { changedFiles, changedSince, covers, inBranch, inCi, plan, stale, stepOf } from "./test-plan.ts";

const heading = "## 测试";
const columns = ["测试", "运行结果", "符合预期"];
const example = [
    heading,
    "",
    "测试的提交：4e01e78，Windows 10。",
    "",
    `| ${columns.join(" | ")} |`,
    "| --- | --- | --- |",
    "| `pnpm test:e2e:smoke`（真实线路） | 13 项通过、0 失败、0 未执行 | ✅ |",
    "| `pnpm test:e2e:desktop` | 通过 | ✅ |",
].join("\n");

/** 按未转义的竖线拆分表格行，代码里的 \| 不算分隔。 */
function cells(line: string): string[] | undefined {
    const row = line.trim();
    if (!row.startsWith("|") || !row.endsWith("|") || row.length < 2) return;
    return row
        .slice(1, -1)
        .split(/(?<!\\)\|/)
        .map(cell => cell.trim());
}

/** 测完只改了不影响这项测试的文件，结果继续有效。 */
function outdated(name: string, commit: string, sha: string): string | undefined {
    if (sha.startsWith(commit)) return;
    const files = inBranch(commit, sha) && changedSince({ commit, tree: commit }, { commit: sha, tree: sha });
    if (!files)
        return `测试的提交 ${commit} 不在这个分支里，要重跑测试并更新结果。测完再改要新加提交，不要改写测过的提交。`;
    const step = stepOf(name);
    const cause = files.filter(file => (step ? stale([file]).has(step) : stale([file]).size));
    if (cause.length) return `${name} 是在 ${commit} 上测的，之后又改了 ${cause.join("、")}，要重跑并更新结果。`;
}

function check(body: string, sha: string, required: string[]): string | undefined {
    const lines = body
        .replace(/\r\n?/g, "\n")
        .split("\n")
        .filter(line => !line.startsWith("🤖 Generated with"));
    const starts = lines.flatMap((line, i) => (line.trim() === heading ? [i] : []));
    if (starts.length > 1) return `PR 正文只能有一个「${heading}」小节。`;
    if (!starts.length) {
        if (!required.length) return; // 要跑的测试 CI 都跑了
        return `按改动要在本机跑：${required.join("、")}。用 pnpm verify 跑，会影响电脑操作的加上 --effect，把它生成的「${heading}」小节放进 PR 正文。`;
    }
    const start = starts[0] + 1;
    const end = lines.findIndex((line, i) => i >= start && /^#{1,2}\s/.test(line));
    const section = lines.slice(start, end < 0 ? undefined : end).filter(line => line.trim());

    const commit = /^测试的提交：([0-9a-f]{7,40})(?![0-9a-f])/.exec(section[0] ?? "")?.[1];
    if (!commit) return `「${heading}」第一行写「测试的提交：<提交编号>」，再放测试结果表。`;
    section.shift();

    if (!section.length) return `「${heading}」下面没有测试结果表。`;
    const extra = section.find(line => !cells(line));
    if (extra !== undefined) return `「${heading}」里只放测试结果表，表外不写说明：${extra.trim()}`;

    const [head, divider, ...rows] = section.map(line => cells(line)!);
    if (head.join("|") !== columns.join("|")) return `表头应为「| ${columns.join(" | ")} |」。`;
    if (divider?.length !== 3 || divider.some(cell => !/^:?-{3,}:?$/.test(cell))) {
        return "表头下面应是「| --- | --- | --- |」。";
    }
    if (!rows.length) return "测试结果表至少要有一行。";

    let passed = false;
    for (const [i, row] of rows.entries()) {
        const where = `第 ${i + 1} 行`;
        if (row.length !== 3) return `${where}应有 3 列，现在是 ${row.length} 列。`;
        const [name, result, verdict] = row;
        if (!name) return `${where}没写测试命令。`;
        const command = [...name.matchAll(/`([^`]+)`/g)].map(m => m[1]).find(inCi);
        if (command || /^CI\b/.test(name))
            return `${where}是 CI 跑的测试，结果看 PR 的检查，不用写进表：${command ?? name}`;
        if (!result) return `${where}没写运行结果。`;
        if (verdict !== "✅" && verdict !== "❌") return `${where}的「符合预期」只能填 ✅ 或 ❌。`;
        if (verdict === "✅") passed = true;
        else if (passed) return `${where}是 ❌，不符合预期的行放在表格最前面。`;
        const error = outdated(name, /（沿用 ([0-9a-f]{7,40})）$/.exec(result)?.[1] ?? commit, sha);
        if (error) return error;
    }

    const done = new Set<string>(rows.filter(row => row[2] === "✅").flatMap(row => covers(stepOf(row[0]))));
    const missing = required.filter(step => !done.has(step));
    if (missing.length)
        return `按改动还要跑通这些测试并写进表：${missing.join("、")}。用 pnpm verify 跑并生成测试表，会影响电脑操作的加上 --effect。`;
}

function main(): string | undefined {
    const { values, positionals } = parseArgs({ options: { file: { type: "string" } }, allowPositionals: true });
    let body: string | undefined;
    if (values.file && !positionals.length) body = readFileSync(values.file, "utf8");
    else if (!values.file && !positionals.length) body = process.env.PR_BODY;
    if (body === undefined) return "用法：pnpm check:pr --file <PR 正文文件>，或通过 PR_BODY 环境变量传入。";
    // CI 传入 PR 最新的提交；本机提 PR 前就是当前提交
    const sha = process.env.HEAD_SHA || execFileSync("git", ["rev-parse", "HEAD"], { encoding: "utf8" }).trim();
    const error = check(body, sha, plan(changedFiles()));
    if (error) return `${error}\n\n测试结果的格式，pnpm verify 会生成：\n\n${example}`;
}

try {
    const error = main();
    if (error) {
        console.error(error);
        process.exitCode = 1;
    }
} catch (error) {
    console.error(error instanceof Error ? error.message : String(error));
    process.exitCode = 1;
}
