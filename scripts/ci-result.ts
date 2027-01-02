// 等 PR 的检查跑完，只说结论：全过了打印一行，没过的打印失败的用例和报错。
// pnpm ci:result [PR 编号]，不写编号就是当前分支的 PR。--now 不等，只看现在。
// 退出码 0 是全过，1 是有没过的，2 是还没跑完或者看不了。
import { execFileSync } from "node:child_process";
import { setTimeout as sleep } from "node:timers/promises";
import { parseArgs, stripVTControlCharacters } from "node:util";

/** ci.yml 里最后跑的一项，别的都跑完才有它。刚推送时检查还没建齐，不等它会误以为跑完了 */
const LAST = "rust result";
const LIMIT = 90 * 60_000;

export interface Check {
    name: string;
    status: string;
    conclusion: string;
    startedAt: string;
    detailsUrl: string;
}

export interface Pull {
    number: number;
    title: string;
    state: string;
    isDraft: boolean;
    headRefOid: string;
    mergeable: string;
    url: string;
    checks: Check[];
}

export function gh(args: string[]): string {
    return execFileSync("gh", args, { encoding: "utf8", maxBuffer: 1 << 28, stdio: ["ignore", "pipe", "pipe"] });
}

/** 重跑过的只看最近一次。 */
export function latest(checks: Check[]): Check[] {
    const found = new Map<string, Check>();
    for (const check of checks) {
        const old = found.get(check.name);
        if (!old || check.startedAt >= old.startedAt) found.set(check.name, check);
    }
    return [...found.values()];
}

export function view(pr?: string): Pull {
    const fields = "number,title,state,isDraft,headRefOid,mergeable,url,statusCheckRollup";
    const json = JSON.parse(gh(["pr", "view", ...(pr ? [pr] : []), "--json", fields])) as Omit<Pull, "checks"> & {
        statusCheckRollup: (Check & { __typename: string })[];
    };
    const { statusCheckRollup: rollup, ...pull } = json;
    return { ...pull, checks: latest(rollup.filter(check => check.__typename === "CheckRun")) };
}

const good = (check: Check) => ["SUCCESS", "SKIPPED", "NEUTRAL"].includes(check.conclusion);

/** 跑完了没有，哪些没过。 */
export function judge(checks: Check[]): { done: boolean; failed: Check[]; running: string[] } {
    const finished = checks.filter(check => check.status === "COMPLETED");
    return {
        done: finished.length === checks.length && checks.some(check => check.name === LAST),
        failed: finished.filter(check => !good(check)),
        running: checks.filter(check => check.status !== "COMPLETED").map(check => check.name),
    };
}

const sign =
    /^\s*(?:FAIL|TIMEOUT|SIGABRT|ABORT) \[|panicked at|^error(?:\[|:)|^\s*✖ |: error TS\d+|✗|^\s*× |^\S+ --- FAILED/;

/** 从一项检查的日志里挑出失败的地方。认不出来就给报错前的最后几行。 */
export function digest(log: string, limit = 60): string[] {
    const lines = stripVTControlCharacters(log)
        .split(/\r?\n/)
        .map(line => line.replace(/^\uFEFF?\d{4}-\d\d-\d\dT[\d:.]+Z ?/, ""));
    const keep = new Set<number>();
    const around = (at: number, before: number, after: number) => {
        for (let i = Math.max(0, at - before); i <= Math.min(lines.length - 1, at + after); i++) {
            // 后面是 GitHub 自己的清理
            if (i > at && lines[i].startsWith("##[error]")) break;
            keep.add(i);
        }
    };
    for (const [i, line] of lines.entries()) if (sign.test(line)) around(i, 0, line.includes("panicked") ? 6 : 3);
    if (!keep.size) {
        const end = lines.findIndex(line => line.startsWith("##[error]"));
        around(end < 0 ? lines.length - 1 : end, 15, 0);
    }
    // 同一个失败会在跑的时候和最后的汇总里各出现一次
    const seen = new Set<string>();
    const picked = [...keep]
        .sort((a, b) => a - b)
        .map(i => lines[i].trimEnd().slice(0, 300))
        .filter(line => line && !/^##\[(?:group|endgroup)\]/.test(line) && !seen.has(line) && seen.add(line));
    return picked.length > limit ? [...picked.slice(0, limit), `……还有 ${picked.length - limit} 行`] : picked;
}

function explain(check: Check): string {
    const job = /\/job\/(\d+)/.exec(check.detailsUrl)?.[1];
    const head = `\n== ${check.name}（${check.conclusion}）${check.detailsUrl}`;
    if (!job) return head;
    try {
        return [head, ...digest(gh(["api", `repos/{owner}/{repo}/actions/jobs/${job}/logs`]))].join("\n");
    } catch (error) {
        return `${head}\n没能读到日志：${(error as Error).message.split("\n")[0]}`;
    }
}

/** 一直等到跑完。网络偶尔断一下不算，连续几次才算。 */
export async function settle(pr?: string): Promise<Pull> {
    const started = Date.now();
    for (let broken = 0; ;) {
        let pull: Pull | undefined;
        try {
            pull = view(pr);
            broken = 0;
        } catch (error) {
            if (++broken >= 5) throw error;
        }
        if (pull) {
            // 和 main 冲突时 GitHub 不跑检查，等多久都没有
            if (pull.mergeable === "CONFLICTING") return pull;
            if (judge(pull.checks).done) return pull;
        }
        if (Date.now() - started > LIMIT) throw new Error(`等了 ${LIMIT / 60_000} 分钟还没跑完`);
        await sleep(20_000);
    }
}

/** 打印结论，返回退出码。 */
export function report(pull: Pull): number {
    const { done, failed, running } = judge(pull.checks);
    const name = `#${pull.number} ${pull.headRefOid.slice(0, 7)}`;
    if (pull.mergeable === "CONFLICTING") {
        console.log(`${name}：和 main 冲突，GitHub 不跑检查。先合入 main 解决冲突再推送`);
        return 1;
    }
    if (failed.length) {
        console.log(`❌ ${name}：${failed.length} 项没过${running.length ? `，${running.length} 项还在跑` : ""}`);
        // 汇总的那项只是跟着别的一起失败
        const causes = failed.filter(check => check.name !== LAST);
        console.log((causes.length ? causes : failed).map(explain).join("\n"));
        return 1;
    }
    if (!done) {
        console.log(`${name}：还没跑完${running.length ? `，在跑 ${running.join("、")}` : ""}`);
        return 2;
    }
    console.log(`✅ ${name}：${pull.checks.length} 项检查全过`);
    return 0;
}

async function main(): Promise<number> {
    const { values, positionals } = parseArgs({ options: { now: { type: "boolean" } }, allowPositionals: true });
    const [pr] = positionals;
    const pull = values.now ? view(pr) : await settle(pr);
    const code = report(pull);
    const head = execFileSync("git", ["rev-parse", "HEAD"], { encoding: "utf8" }).trim();
    if (!pr && head !== pull.headRefOid) console.log(`注意：本机是 ${head.slice(0, 7)}，和 PR 上的不一样`);
    return code;
}

if (import.meta.main) {
    try {
        process.exitCode = await main();
    } catch (error) {
        const { stderr, message } = error as Error & { stderr?: string };
        console.error(stderr?.trim() || message);
        process.exitCode = 2;
    }
}
