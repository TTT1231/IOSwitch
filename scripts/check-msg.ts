import { readFileSync, writeFileSync } from "node:fs";
import { parseArgs } from "node:util";

const types = ["feat", "fix", "refactor", "perf", "test", "docs", "ci", "chore"];
const header = /^([a-z]+)(?:\([^()\s]+\))?!?: \S[^\r\n]*$/;
const prNumber = / \(#[1-9]\d*\)$/;

function check(): string | undefined {
    const { values, positionals } = parseArgs({
        options: { file: { type: "string" }, squash: { type: "string" } },
        allowPositionals: true,
    });
    const path = values.file ?? values.squash;
    let title: string;
    if (positionals.length === 1 && path === undefined) {
        title = positionals[0];
    } else if (!positionals.length && path && !(values.file && values.squash)) {
        const message = readFileSync(path, "utf8");
        const lines = message.replace(/\r?\n$/, "").split(/\r?\n/);
        if (values.file) {
            title = lines.find(line => line.trim() && !line.startsWith("#")) ?? "";
            if (title.startsWith("Merge ")) {
                // --no-edit 会把 Git 生成的冲突清单一并提交。
                const cleaned = message.replace(/(?:\r?\n)+# Conflicts:(?:\r?\n#\t[^\r\n]+)+(?=\r?\n|$)/g, "");
                if (cleaned !== message) writeFileSync(path, cleaned);
                return;
            }
            if (/^(?:Revert "|(?:fixup|squash|amend)! )/.test(title)) return;
        } else {
            title = lines[0].replace(prNumber, "");
            if (title === lines[0] || prNumber.test(title)) return "Squash 标题末尾应有一个 PR 编号，例如 (#42)。";
            const body = lines.slice(2);
            if (lines[1] !== "" || !body.length || body.some(line => !/^- \S/.test(line))) {
                return "Squash 标题后空一行，正文用「- 改动说明」连续列出，条目之间不留空行。";
            }
            for (const line of body) {
                const change = line.slice(2);
                if (/^#+(?:\s|$)/.test(change)) return "Squash 正文不要使用 Markdown 标题。";
                const type = header.exec(change)?.[1];
                if (type && types.includes(type)) return "Squash 正文直接写改动，省略 fix(ci): 等提交前缀。";
            }
        }
    } else {
        return '用法：pnpm check:msg "标题" 或 pnpm check:msg --file|--squash <消息文件>';
    }

    const match = header.exec(title);
    if (!match) return "标题格式应为 type(scope): 摘要，范围可省略。例如 fix(request): 修复下载超时";
    if (!types.includes(match[1])) return `不支持的提交类型，请使用 ${types.join("、")}。`;
}

try {
    const error = check();
    if (error) {
        console.error(error);
        process.exitCode = 1;
    }
} catch (error) {
    console.error(error instanceof Error ? error.message : String(error));
    process.exitCode = 1;
}
