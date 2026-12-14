import { readFileSync } from "node:fs";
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
        const lines = readFileSync(path, "utf8").split(/\r?\n/);
        if (values.file) {
            title = lines.find(line => line.trim() && !line.startsWith("#")) ?? "";
            // 保留 Git 自动生成的合并、回退和 autosquash 消息。
            if (/^(?:Merge |Revert "|(?:fixup|squash|amend)! )/.test(title)) return;
        } else {
            title = lines[0].replace(prNumber, "");
            if (title === lines[0] || prNumber.test(title)) return "Squash 标题末尾应有一个 PR 编号，例如 (#42)。";
            const body = lines.slice(2).filter(line => line.trim());
            if (lines[1] !== "" || !body.length || body.some(line => !/^- \S/.test(line))) {
                return "Squash 标题后空一行，正文用「- 改动说明」逐项列出。";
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
