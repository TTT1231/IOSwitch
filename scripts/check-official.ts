// 核对抄进代码的官方名单：Claude 的服务器地址和三家支持的地区。只报差异，不改代码。
// 官网随时会改，所以由 .github/workflows/official.yml 每周跑，不放进 PR 的检查。
import { readFileSync } from "node:fs";
import { join } from "node:path";

const root = join(import.meta.dirname, "..");
const RULES = "apps/ioswitch-desktop/src-tauri/src/network/rules.rs";
const FENCE = "crates/ioswitch-terminal/src/fence.rs";
const ADDRESSES = "https://platform.claude.com/docs/en/api/ip-addresses.md";
export const DRIFT_LABEL = "upstream-drift";
export const DRIFT_TITLE = "官方名单或 Claude IP 段检查异常";
const REGIONS = [
    { name: "Claude", list: "CLAUDE", url: "https://www.anthropic.com/legal/supported-regions" },
    { name: "GPT", list: "GPT", url: "https://help.openai.com/en/articles/7947663" },
    { name: "Gemini", list: "GEMINI", url: "https://support.google.com/gemini/answer/13575153?hl=en" },
];
/** 官网写了也不算支持的。乌克兰是用户定的，中国大陆的 Gemini 只对 Workspace 开放。 */
const LEFT_OUT: Record<string, string[]> = { CLAUDE: ["UA"], GPT: ["UA"], GEMINI: ["UA", "CN"] };

/** 官网的写法和系统自带的英文名不同的。 */
const ALIASES: Record<string, string> = {
    "cabo verde": "CV",
    "congo brazzaville": "CG",
    "congo drc": "CD",
    "congo democratic republic of": "CD",
    "congo democratic republic of drc": "CD",
    "czech republic": "CZ",
    "democratic republic of the congo": "CD",
    "french southern and antarctic lands": "TF",
    "heard island and mcdonald islands": "HM",
    "hong kong": "HK",
    macau: "MO",
    "mainland china": "CN",
    "republic of the congo": "CG",
    "republic of cyprus": "CY",
    "holy see": "VA",
    myanmar: "MM",
    palestine: "PS",
    turkey: "TR",
    "saint helena ascension and tristan da cunha": "SH",
    "saint vincent and the grenadines": "VC",
    "south georgia and the south sandwich islands": "GS",
    "united states of america": "US",
    "united states minor outlying islands": "UM",
};

function plain(name: string): string {
    return name
        .normalize("NFD")
        .replace(/\p{M}/gu, "")
        .replace(/&/g, " and ")
        .replace(/\bSt\.?\s/g, "Saint ")
        .replace(/[’'.]/g, "")
        .replace(/[^\p{L}]+/gu, " ")
        .trim()
        .toLowerCase()
        .replace(/^the /, "");
}

/** 地区的英文名到代码。东德这类不再使用的代码不收。 */
const codes = new Map<string, string>();
const english = new Intl.DisplayNames(["en"], { type: "region", fallback: "none" });
const letters = [..."ABCDEFGHIJKLMNOPQRSTUVWXYZ"];
for (const code of letters.flatMap(a => letters.map(b => a + b))) {
    if (new Intl.Locale(`und-${code}`).region !== code) continue;
    const name = english.of(code);
    if (name) codes.set(plain(name), code);
}
for (const [name, code] of Object.entries(ALIASES)) codes.set(name, code);

/** 先按全名找，再去掉括号里的说明，例如 Ukraine (with certain exceptions)。 */
function codeOf(name: string): string | undefined {
    return codes.get(plain(name)) ?? codes.get(plain(name.replace(/\(.*?\)/g, "")));
}

function text(html: string): string {
    return html
        .replace(/<[^>]*>/g, "")
        .replace(/&nbsp;|&#160;/g, " ")
        .replace(/&amp;/g, "&")
        .replace(/&#x27;|&#39;|&rsquo;/g, "'")
        .replace(/\s+/g, " ")
        .trim();
}

/** 页面里列出的地区。认得出大部分的列表才算，页面可能分成几列。 */
export function regions(html: string): { found: Set<string>; unknown: string[] } {
    const body = html.replace(/<(script|style)\b[\s\S]*?<\/\1>/g, "");
    const found = new Set<string>();
    const unknown: string[] = [];
    for (const [, , block] of body.matchAll(/<(ul|p)\b[^>]*>((?:(?!<\1\b)[\s\S])*?)<\/\1>/g)) {
        const items = block
            .split(/<br\s*\/?>|<\/li>/)
            .map(text)
            .filter(Boolean);
        const known = items.map(codeOf);
        if (items.length < 20 || known.filter(Boolean).length < items.length * 0.8) continue;
        for (const [i, code] of known.entries()) {
            if (code) found.add(code);
            else unknown.push(items[i]);
        }
    }
    return { found, unknown };
}

/** `rules.rs` 里的一份名单。 */
export function listed(source: string, name: string): Set<string> {
    const body = new RegExp(`const ${name}: &\\[&str\\] = &\\[([^\\]]*)\\]`).exec(source)?.[1] ?? "";
    return new Set(Array.from(body.matchAll(/"([A-Z]{2})"/g), match => match[1]));
}

/** 规范化 IPv4 / IPv6 CIDR（小写并按 RFC 5952 压缩零段），避免因写法不同误报。 */
export function normalizeCidr(cidr: string): string {
    const [rawIp, prefix] = cidr.trim().split("/");
    if (!rawIp || !prefix) return cidr.trim().toLowerCase();
    if (!rawIp.includes(":")) return `${rawIp}/${prefix}`;
    const lower = rawIp.toLowerCase();
    const halves = lower.split("::");
    if (halves.length > 2) return `${lower}/${prefix}`;
    const left = halves[0] ? halves[0].split(":") : [];
    const right = halves[1] ? halves[1].split(":") : [];
    const missing = halves.length === 2 ? 8 - left.length - right.length : 0;
    if (missing < 0 || (halves.length === 1 && left.length !== 8)) return `${lower}/${prefix}`;
    const groups = [...left, ...Array<string>(missing).fill("0"), ...right].map(part =>
        Number.parseInt(part, 16).toString(16),
    );
    if (groups.some(part => part === "NaN")) return `${lower}/${prefix}`;
    let bestStart = -1;
    let bestLen = 0;
    for (let i = 0; i < groups.length;) {
        if (groups[i] !== "0") {
            i++;
            continue;
        }
        let end = i;
        while (end < groups.length && groups[end] === "0") end++;
        const len = end - i;
        if (len >= 2 && len > bestLen) {
            bestStart = i;
            bestLen = len;
        }
        i = end;
    }
    if (bestStart === -1) return `${groups.join(":")}/${prefix}`;
    const head = groups.slice(0, bestStart).join(":");
    const tail = groups.slice(bestStart + bestLen).join(":");
    return `${head}::${tail}/${prefix}`;
}

/** 官方文档里别人连 Claude 用的地址段。同一页还有 Claude 往外连的，不能混进来。 */
export function inbound(markdown: string): Set<string> {
    const part = /(?:^|\r?\n)## Inbound IP addresses\r?\n([\s\S]*?)(?=\r?\n## |$)/.exec(markdown)?.[1] ?? "";
    const blocks = Array.from(part.matchAll(/^```.*$([\s\S]*?)^```$/gm), match => match[1]);
    return new Set(
        blocks
            .flatMap(block => block.split(/\s+/))
            .filter(line => /^[\da-f.:]+\/\d+$/i.test(line))
            .map(normalizeCidr),
    );
}

/** `fence.rs` 里拦直连 Claude 的地址段。 */
export function blocked(source: string): Set<string> {
    const body = /fn claude_rules\(\)[\s\S]*?^}/m.exec(source)?.[0] ?? "";
    const v4 = body.matchAll(/Ipv4Addr::new\((\d+), (\d+), (\d+), (\d+)\),\s*(\d+)/g);
    const v6 = body.matchAll(/Ipv6Addr::new\(([^)]*)\),\s*(\d+)/g);
    return new Set([
        ...Array.from(v4, ([, a, b, c, d, prefix]) => `${a}.${b}.${c}.${d}/${prefix}`),
        ...Array.from(v6, ([, parts, prefix]) => {
            const address = parts
                .split(",")
                .map(part => Number(part).toString(16))
                .join(":");
            return normalizeCidr(`${address}/${prefix}`);
        }),
    ]);
}

export function differences(what: string, official: Set<string>, ours: Set<string>): string[] {
    if (!official.size) return [`${what}：官网的页面变了，读不出名单`];
    if (!ours.size) return [`${what}：代码里的名单换了写法，读不出来`];
    const added = [...official].filter(item => !ours.has(item));
    const removed = [...ours].filter(item => !official.has(item));
    return [
        ...(added.length ? [`${what}：官网多了 ${added.join("、")}`] : []),
        ...(removed.length ? [`${what}：官网没有 ${removed.join("、")}`] : []),
    ];
}

async function download(url: string): Promise<string> {
    let reason = "";
    for (let i = 0; i < 3; i++) {
        try {
            const reply = await fetch(url, { signal: AbortSignal.timeout(20_000) });
            if (reply.ok) return await reply.text();
            reason = `HTTP ${reply.status}`;
        } catch (error) {
            reason = error instanceof Error ? error.message : String(error);
        }
    }
    throw new Error(`打不开 ${url}：${reason}`);
}

export function issueBody(problems: string[], runUrl?: string): string {
    const lines = [
        "定时巡检发现官方名单或 Claude 服务器 IP 段与代码不一致，或官网页面拉取/解析失败：",
        "",
        ...problems.map(problem => `- ${problem}`),
        "",
        `核对官网后请更新 \`${RULES}\` 或 \`${FENCE}\`。`,
    ];
    if (runUrl) lines.push("", `巡检记录：${runUrl}`);
    return lines.join("\n");
}

interface SyncIssueOptions {
    repo: string;
    token: string;
    problems: string[];
    runUrl?: string;
    apiBase?: string;
    request?: typeof fetch;
}

interface GitHubIssue {
    number: number;
    pull_request?: unknown;
}

/** 失败时创建或更新唯一一条带 `upstream-drift` 标签的 Issue；恢复一致时自动关闭。 */
export async function syncIssue({
    repo,
    token,
    problems,
    runUrl,
    apiBase = "https://api.github.com",
    request = fetch,
}: SyncIssueOptions): Promise<"created" | "updated" | "closed" | "noop"> {
    const base = apiBase.replace(/\/$/, "");
    const headers = {
        Accept: "application/vnd.github+json",
        Authorization: `Bearer ${token}`,
        "User-Agent": "ioswitch-official-check",
        "X-GitHub-Api-Version": "2022-11-28",
        "Content-Type": "application/json",
    };
    const api = async (path: string, init: RequestInit = {}, acceptStatuses: number[] = []) => {
        const reply = await request(`${base}${path}`, {
            ...init,
            headers: { ...headers, ...(init.headers as Record<string, string> | undefined) },
            signal: AbortSignal.timeout(20_000),
        });
        if (!reply.ok && !acceptStatuses.includes(reply.status)) {
            throw new Error(`GitHub API ${init.method ?? "GET"} ${path} 失败：HTTP ${reply.status}`);
        }
        return reply;
    };

    const listReply = await api(
        `/repos/${repo}/issues?state=open&labels=${encodeURIComponent(DRIFT_LABEL)}&per_page=10`,
    );
    const items = (await listReply.json()) as GitHubIssue[];
    const existing = items.find(item => !("pull_request" in item && item.pull_request));

    if (!problems.length) {
        if (!existing) return "noop";
        const note = runUrl
            ? `最新巡检已与官网一致，自动关闭。\n\n巡检记录：${runUrl}`
            : "最新巡检已与官网一致，自动关闭。";
        await api(`/repos/${repo}/issues/${existing.number}/comments`, {
            method: "POST",
            body: JSON.stringify({ body: note }),
        });
        await api(`/repos/${repo}/issues/${existing.number}`, {
            method: "PATCH",
            body: JSON.stringify({ state: "closed" }),
        });
        return "closed";
    }

    const body = issueBody(problems, runUrl);
    if (existing) {
        await api(`/repos/${repo}/issues/${existing.number}`, {
            method: "PATCH",
            body: JSON.stringify({ title: DRIFT_TITLE, body }),
        });
        return "updated";
    }

    await api(
        `/repos/${repo}/labels`,
        {
            method: "POST",
            body: JSON.stringify({
                name: DRIFT_LABEL,
                color: "d93f0b",
                description: "上游官方 IP 段或支持地区列表发生变更",
            }),
        },
        [422],
    );
    await api(`/repos/${repo}/issues`, {
        method: "POST",
        body: JSON.stringify({ title: DRIFT_TITLE, body, labels: [DRIFT_LABEL] }),
    });
    return "created";
}

if (import.meta.main) {
    const sync = process.argv.includes("--sync-issue");
    const rules = readFileSync(join(root, RULES), "utf8");
    const checks = [
        async () => {
            const official = inbound(await download(ADDRESSES));
            return differences("Claude 的地址段", official, blocked(readFileSync(join(root, FENCE), "utf8")));
        },
        ...REGIONS.map(({ name, list, url }) => async () => {
            const { found, unknown } = regions(await download(url));
            for (const code of LEFT_OUT[list]) found.delete(code);
            const what = `${name} 支持的地区`;
            return [
                ...differences(what, found, listed(rules, list)),
                ...unknown.map(item => `${what}：认不出 ${item}，在 scripts/check-official.ts 里补上写法`),
            ];
        }),
    ];
    const results = await Promise.allSettled(checks.map(run => run()));
    const problems = results.flatMap(result =>
        result.status === "fulfilled" ? result.value : [(result.reason as Error).message],
    );
    if (problems.length) {
        console.error(problems.join("\n"));
        console.error(`\n核对官网后改 ${RULES} 或 ${FENCE}`);
        process.exitCode = 1;
    } else {
        console.log("和官网一致");
    }
    if (sync) {
        const repo = process.env.GITHUB_REPOSITORY;
        const token = process.env.GITHUB_TOKEN;
        if (!repo || !token) {
            console.error("缺少 GITHUB_REPOSITORY 或 GITHUB_TOKEN，无法同步告警 Issue");
            process.exitCode = 1;
        } else {
            const server = process.env.GITHUB_SERVER_URL || "https://github.com";
            const runId = process.env.GITHUB_RUN_ID;
            const runUrl = runId ? `${server}/${repo}/actions/runs/${runId}` : undefined;
            try {
                const action = await syncIssue({ repo, token, problems, runUrl });
                if (action !== "noop") console.log(`告警 Issue：${action}`);
            } catch (error) {
                console.error(error instanceof Error ? error.message : String(error));
                process.exitCode = 1;
            }
        }
    }
}
