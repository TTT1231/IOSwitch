// 核对抄进代码的官方名单：Claude 的服务器地址和三家支持的地区。只报差异，不改代码。
// 官网随时会改，所以由 .github/workflows/official.yml 每周跑，不放进 PR 的检查。
import { readFileSync } from "node:fs";
import { join } from "node:path";

const root = join(import.meta.dirname, "..");
const RULES = "apps/ioswitch-desktop/src-tauri/src/network/rules.rs";
const FENCE = "crates/ioswitch-terminal/src/fence.rs";
const ADDRESSES = "https://platform.claude.com/docs/en/api/ip-addresses.md";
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

/** 官方文档里别人连 Claude 用的地址段。同一页还有 Claude 往外连的，不能混进来。 */
export function inbound(markdown: string): Set<string> {
    const part = /^## Inbound IP addresses$([\s\S]*?)(?=^## )/m.exec(markdown)?.[1] ?? "";
    const blocks = Array.from(part.matchAll(/^```.*$([\s\S]*?)^```$/gm), match => match[1]);
    return new Set(blocks.flatMap(block => block.split(/\s+/)).filter(line => /^[\da-f.:]+\/\d+$/i.test(line)));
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
            return `${address.replace(/(?::0)+$/, "::")}/${prefix}`;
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

if (import.meta.main) {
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
}
