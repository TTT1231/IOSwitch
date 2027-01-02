// 提 PR 和合并里不用动脑的步骤。改动说明由人或 Agent 写，别的都在这里。
// pnpm pr --body <文件> [--title <标题>] [--draft]：合入 main、检查、放进测试表、推送，没有 PR 就建，有就更新正文。
// pnpm pr:merge <PR 编号> [--body <文件>]：等检查跑完，全过才用 squash 合并。只在用户说了合并以后用。
import { execFileSync, spawnSync } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { parseArgs } from "node:util";

import { gh, report, settle } from "./ci-result.ts";
import { changedFiles, intrusive, plan } from "./test-plan.ts";
import { pending, verify } from "./verify.ts";
import { groupOf } from "./vm.ts";

const root = join(import.meta.dirname, "..");
const heading = "## 测试";

/** 要先处理再重来的情况，只打印原因。 */
class Stop extends Error {}

function git(...args: string[]): string {
    return execFileSync("git", args, { cwd: root, encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] }).trim();
}

/** 跑一个检查脚本，没过就停下，通过时不出声。 */
function check(script: string, ...args: string[]) {
    const { status, stdout, stderr } = spawnSync(process.execPath, [join(import.meta.dirname, script), ...args], {
        cwd: root,
        encoding: "utf8",
    });
    if (status !== 0) throw new Stop((stderr + stdout).trim());
}

/** 换上新的测试表。原来有的去掉，放在最后，署名留在表的后面。 */
export function compose(body: string, table: string): string {
    const lines = body.replace(/\r\n?/g, "\n").trimEnd().split("\n");
    const start = lines.findIndex(line => line.trim() === heading);
    if (start >= 0) {
        const next = lines.findIndex((line, i) => i > start && /^#{1,2}\s|^🤖 Generated with/.test(line));
        lines.splice(start, (next < 0 ? lines.length : next) - start);
    }
    const at = lines.findIndex(line => line.startsWith("🤖 Generated with"));
    const signed = at < 0 ? [] : lines.splice(at);
    const parts = [lines.join("\n"), table, signed.join("\n")].map(part => part.trim());
    return `${parts.filter(Boolean).join("\n\n")}\n`;
}

/** 合入 main。有冲突就留在那里，解决后再运行一次。 */
function update() {
    git("fetch", "--quiet", "origin", "main");
    if (git("rev-list", "--count", "HEAD..origin/main") === "0") return;
    const { status, stdout, stderr } = spawnSync("git", ["merge", "--no-edit", "origin/main"], {
        cwd: root,
        encoding: "utf8",
    });
    if (status === 0) {
        console.log("已合入最新的 main");
        return;
    }
    const conflicts = git("diff", "--name-only", "--diff-filter=U");
    if (!conflicts) throw new Stop(`没能合入 main：\n${(stderr + stdout).trim()}`);
    throw new Stop(`和 main 冲突，解决并提交后再运行一次：\n${conflicts}`);
}

/** 已经有的结果写成测试表。还有没测的就停下，说清楚用什么命令测。 */
async function table(): Promise<string> {
    if (!plan(changedFiles()).length) return "";
    const left = pending();
    if (left.length) {
        const lines = left.map(
            step => `- ${step}：用 ${groupOf(step) ? "pnpm vm" : `pnpm verify${intrusive[step] ? " --effect" : ""}`}`,
        );
        throw new Stop(`还有测试没跑，或者测完又改了代码：\n${lines.join("\n")}`);
    }
    // 都有结果了，只生成表，不会再跑
    const log = console.log;
    console.log = () => {};
    try {
        await verify([]);
    } finally {
        console.log = log;
    }
    return readFileSync(join(root, "target/pr-tests.md"), "utf8");
}

async function open(args: string[]): Promise<number> {
    const { values } = parseArgs({
        args,
        options: { title: { type: "string" }, body: { type: "string" }, draft: { type: "boolean" } },
    });
    if (!values.body || !existsSync(values.body))
        throw new Stop("用法：pnpm pr --body <正文文件> [--title <标题>] [--draft]");
    const branch = git("branch", "--show-current");
    if (!branch || branch === "main") throw new Stop("先切到自己的分支");
    if (git("status", "--porcelain")) throw new Stop("还有没提交的改动，先提交");
    const list = gh(["pr", "list", "--head", branch, "--state", "open", "--json", "number,url"]);
    const [existing] = JSON.parse(list) as { number: number; url: string }[];
    if (!existing && !values.title) throw new Stop("新建 PR 要写 --title");
    if (values.title) check("check-msg.ts", "--", values.title);

    update();
    if (git("rev-parse", "HEAD") === git("rev-parse", "origin/main")) throw new Stop("这个分支没有改动");
    check("check-links.ts");
    check("check-docs.ts");
    const body = join(root, "target/pr-body.md");
    mkdirSync(join(root, "target"), { recursive: true });
    writeFileSync(body, compose(readFileSync(values.body, "utf8"), await table()));
    check("check-pr.ts", "--file", body);

    const push = spawnSync("git", ["push", "--quiet", "-u", "origin", `HEAD:refs/heads/${branch}`], {
        cwd: root,
        encoding: "utf8",
    });
    if (push.status !== 0) throw new Stop(`没能推送：\n${(push.stderr + push.stdout).trim()}`);
    const title = values.title ? ["--title", values.title] : [];
    if (existing) {
        gh(["pr", "edit", String(existing.number), "--body-file", body, ...title]);
        console.log(`已更新 ${existing.url}`);
    } else {
        const draft = values.draft ? ["--draft"] : [];
        const url = gh(["pr", "create", "--base", "main", "--head", branch, "--body-file", body, ...title, ...draft]);
        console.log(`已创建 ${url.trim()}`);
    }
    console.log("用 pnpm ci:result 看检查结果");
    return 0;
}

async function merge(args: string[]): Promise<number> {
    const { values, positionals } = parseArgs({
        args,
        options: { body: { type: "string" } },
        allowPositionals: true,
    });
    const [pr] = positionals;
    if (!/^\d+$/.test(pr ?? "")) throw new Stop("用法：pnpm pr:merge <PR 编号> [--body <合并说明文件>]");
    const pull = await settle(pr);
    if (pull.state !== "OPEN") throw new Stop(`#${pr} 已经是 ${pull.state}`);
    if (report(pull) !== 0) throw new Stop("没有合并");
    const subject = `${pull.title} (#${pull.number})`;
    check("check-msg.ts", "--", pull.title);
    const body = values.body ? ["--body-file", values.body] : [];
    if (pull.isDraft) gh(["pr", "ready", pr]);
    // 等的时候又推了新提交就不合并，新的还没检查过
    gh(["pr", "merge", pr, "--squash", "--match-head-commit", pull.headRefOid, "--subject", subject, ...body]);
    console.log(`已合并 ${subject}`);
    return 0;
}

if (import.meta.main) {
    const [mode, ...args] = process.argv.slice(2);
    try {
        process.exitCode = await (mode === "merge" ? merge(args) : open(args));
    } catch (error) {
        const { stderr, message } = error as Error & { stderr?: string };
        console.error(stderr?.trim() || message);
        process.exitCode = 1;
    }
}
