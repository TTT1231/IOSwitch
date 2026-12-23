// 检查文档有没有跟上代码：AGENTS.md 的目录和实际文件一致，行为文档「」里的界面文字在代码里找得到。
import { execFileSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";

const root = join(import.meta.dirname, "..");
const BEHAVIOR = "docs/desktop/behavior-core.md";

/** 代码里本来就没有的文字。文档不再用的要删掉。 */
const foreign = [
    // 终端标题的例子，节点名是用户的
    "PowerShell 美国01",
    "Cmd 美国01",
    "Git Bash 美国01",
    // Google 地图、Edge 和 Chrome 自己的文字
    "在 Google 地图中打开",
    "导入收藏夹",
    "继续浏览上次打开的网页",
    "由贵单位管理",
    // 机场起的节点名
    "剩余流量",
    "套餐到期",
];

export interface Listed {
    path: string;
    line: number;
}

/** 读出目录树里的每一项。一行写了几个文件的用顿号隔开。 */
export function tree(markdown: string): Listed[] {
    const lines = markdown.split(/\r?\n/);
    const start = lines.findIndex((line, i) => line.startsWith("```") && /^\S+\/\s/.test(lines[i + 1] ?? ""));
    const found: Listed[] = [];
    const parents: string[] = [];
    for (let i = start + 1; start >= 0 && i < lines.length && !lines[i].startsWith("```"); i++) {
        const match = /^((?:[│ ] {3})*(?:[├└]── )?)(\S+)/.exec(lines[i]);
        if (!match) continue;
        const depth = match[1].length / 4;
        parents.length = depth;
        const names = match[2].split("、");
        for (const name of names) found.push({ path: parents.join("") + name, line: i + 1 });
        parents.push(names[0]);
    }
    return found;
}

/** 目录里写了的要存在；逐个列出代码文件的目录，不能漏掉同类的文件。 */
export function checkTree(markdown: string, files: string[]): string[] {
    const listed = tree(markdown);
    if (!listed.length) return ["AGENTS.md：没有读到项目目录"];
    const problems: string[] = [];
    const paths = new Set(listed.map(item => item.path));
    const groups = new Set<string>();
    for (const { path, line } of listed) {
        const exists = path.endsWith("/") ? files.some(file => file.startsWith(path)) : files.includes(path);
        if (!exists) problems.push(`AGENTS.md:${line}：目录里的 ${path} 不存在`);
        const code = /^(.*\/src\/(?:.*\/)?)[^/]+(\.(?:ts|rs))$/.exec(path);
        if (code) groups.add(`${code[1]}*${code[2]}`);
    }
    for (const file of files) {
        const name = file.slice(file.lastIndexOf("/") + 1);
        const group = file.slice(0, -name.length) + "*" + name.slice(name.lastIndexOf("."));
        if (groups.has(group) && !paths.has(file)) problems.push(`AGENTS.md：目录里漏了 ${file}`);
    }
    return problems;
}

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
    const problems = [...checkTree(read("AGENTS.md"), files), ...checkQuotes(read(BEHAVIOR), sources.map(read))];
    if (problems.length) {
        console.error(problems.join("\n"));
        process.exitCode = 1;
    }
}
