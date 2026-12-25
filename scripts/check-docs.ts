// 检查行为文档有没有跟上代码：「」里的界面文字要在代码里找得到。
import { execFileSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";

const root = join(import.meta.dirname, "..");
const BEHAVIOR = "docs/desktop/behavior-core.md";

/** 代码里本来就没有的文字。文档不再用的要删掉。 */
const foreign = [
    // Chrome 自己的文字
    "由贵单位管理",
    // 机场起的节点名
    "剩余流量",
    "套餐到期",
];

const HOLE = "\0";
const squeeze = (text: string) => text.replace(/\s+/g, "");

/** 去掉注释和 Rust 单元测试，只留会显示出来的内容。 */
function strip(source: string): string {
    return source
        .replace(/\r/g, "")
        .replace(/^#\[cfg\(test\)\]\nmod [\s\S]*$/m, "")
        .replace(/\/\*[\s\S]*?\*\//g, "")
        .replace(/^\s*(?:\/\/|;).*$/gm, "")
        .replace(/\\\n\s*/g, "");
}

/** 代码里的文字片段。变量的位置换成 HOLE。 */
export function pieces(source: string): string[] {
    const text = strip(source).replace(/\\"/g, "”");
    let holes = text;
    for (let before = ""; before !== holes;) {
        before = holes;
        holes = holes.replace(/\$?\{[^{}\n]*\}/g, HOLE);
    }
    const parts = [text, holes].flatMap(all => all.split(/["`<>\n]/));
    return [...new Set(parts.map(squeeze))].filter(part => /\p{Script=Han}/u.test(part));
}

const escape = (text: string) => text.replace(/[\\^$.*+?()[\]{}|]/g, "\\$&");

export function checkQuotes(markdown: string, sources: string[], known = foreign): string[] {
    const all = [...new Set(sources.flatMap(pieces))];
    const plain = all.join("\n");
    // 固定的文字太少，什么都能匹配上
    const templates = all
        .filter(part => part.includes(HOLE) && (part.match(/\p{Script=Han}/gu)?.length ?? 0) >= 2)
        .map(part => new RegExp(`^${part.split(HOLE).map(escape).join(".+")}$`, "u"));
    const problems: string[] = [];
    const used = new Set<string>();
    for (const [i, line] of markdown.split(/\r?\n/).entries()) {
        for (const [, quote] of line.matchAll(/「([^」]+)」/g)) {
            if (known.includes(quote)) {
                used.add(quote);
                continue;
            }
            const text = squeeze(quote);
            if (!/\p{Script=Han}/u.test(text)) continue;
            if (plain.includes(text) || templates.some(template => template.test(text))) continue;
            // 分几处拼起来显示的，例如「受管状态 已受管」，每一段都要找得到
            const words = quote.split(/\s+|…|“[^”]*”/).filter(word => /\p{Script=Han}/u.test(word));
            if (words.length && words.every(word => plain.includes(word))) continue;
            problems.push(`${BEHAVIOR}:${i + 1}：代码里没有「${quote}」`);
        }
    }
    for (const quote of known) if (!used.has(quote)) problems.push(`scripts/check-docs.ts：文档里已经没有「${quote}」`);
    return problems;
}

if (import.meta.main) {
    const files = execFileSync("git", ["ls-files", "-z", "--cached", "--others", "--exclude-standard"], {
        cwd: root,
        encoding: "utf8",
    })
        .split("\0")
        .filter(file => file && existsSync(join(root, file)));
    const read = (file: string) => readFileSync(join(root, file), "utf8");
    const sources = files.filter(file =>
        /^(?:apps|crates)\/(?:[^/]+\/)+(?:src|windows)\/.*\.(?:ts|rs|html|json|nsh)$/.test(file),
    );
    const problems = checkQuotes(read(BEHAVIOR), sources.map(read));
    if (problems.length) {
        console.error(problems.join("\n"));
        process.exitCode = 1;
    }
}
