// 检查仓库里 Markdown 的相对链接和锚点：文件要存在，锚点要对得上标题。
import { execFileSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { dirname, join, relative } from "node:path";

const root = join(import.meta.dirname, "..");

/** GitHub 的标题锚点：小写，去掉标点，空格换成连字符，重名的加 -1、-2。 */
function anchors(markdown: string): Set<string> {
    const seen = new Map<string, number>();
    const result = new Set<string>();
    let fenced = false;
    for (const line of markdown.split(/\r?\n/)) {
        if (/^\s*(?:```|~~~)/.test(line)) fenced = !fenced;
        const heading = !fenced && /^#{1,6}\s+(.*?)\s*#*\s*$/.exec(line);
        if (!heading) continue;
        const base = heading[1]
            .replace(/`([^`]*)`/g, "$1")
            .replace(/\[([^\]]*)\]\([^)]*\)/g, "$1")
            .toLowerCase()
            .replace(/[^\p{L}\p{N}\s_-]/gu, "")
            .replace(/\s/g, "-");
        const count = seen.get(base) ?? 0;
        seen.set(base, count + 1);
        result.add(count ? `${base}-${count}` : base);
    }
    return result;
}

export function check(files: string[], read = (path: string) => readFileSync(path, "utf8")): string[] {
    const cache = new Map<string, Set<string>>();
    const anchorsOf = (path: string) => {
        if (!cache.has(path)) cache.set(path, anchors(read(path)));
        return cache.get(path)!;
    };
    const problems: string[] = [];
    for (const file of files) {
        const text = read(file).replace(/^\s*(?:```|~~~)[\s\S]*?^\s*(?:```|~~~)/gm, block =>
            block.replace(/[^\n]/g, " "),
        );
        for (const [i, line] of text.split(/\r?\n/).entries()) {
            for (const match of line.matchAll(/\]\(<?([^)\s>]+)>?(?:\s+"[^"]*")?\)/g)) {
                const link = match[1];
                if (/^[a-z][\w+.-]*:/i.test(link)) continue; // http:、mailto: 等
                const [path, anchor] = link.split("#", 2);
                const target = path ? join(dirname(file), decodeURIComponent(path)) : file;
                const where = `${relative(root, file).replace(/\\/g, "/")}:${i + 1}`;
                if (!existsSync(target)) problems.push(`${where}：找不到 ${link}`);
                else if (anchor && target.endsWith(".md") && !anchorsOf(target).has(decodeURIComponent(anchor))) {
                    problems.push(`${where}：${path || "本文"}里没有标题对应锚点 #${anchor}`);
                }
            }
        }
    }
    return problems;
}

if (import.meta.main) {
    const files = execFileSync("git", ["ls-files", "-z", "*.md"], { cwd: root, encoding: "utf8" })
        .split("\0")
        .filter(Boolean)
        .map(file => join(root, file));
    const problems = check(files);
    if (problems.length) {
        console.error(problems.join("\n"));
        process.exitCode = 1;
    }
}
