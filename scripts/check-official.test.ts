import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";

import {
    DRIFT_LABEL,
    DRIFT_TITLE,
    blocked,
    differences,
    inbound,
    issueBody,
    listed,
    normalizeCidr,
    regions,
    syncIssue,
} from "./check-official.ts";

const root = join(import.meta.dirname, "..");
const names = [
    ...["Albania", "Åland Islands", "Bosnia &amp; Herzegovina", "Cabo Verde", "Congo (DRC)", "Congo (Brazzaville)"],
    ...["Germany", "Myanmar", "Palestine", "Serbia", "St. Lucia", "The Bahamas", "Türkiye", "Turkey", "Japan"],
    ...["Ukraine (with certain exceptions)", "United States of America", "Vietnam", "Yemen", "Zambia", "Zimbabwe"],
];
const expected = "AL AX BA CV CD CG DE MM PS RS LC BS TR JP UA US VN YE ZM ZW".split(" ");

test("三种排版都认得出地区", () => {
    const list = `<ul class="a">${names.map(name => `<li>${name}</li>`).join("\n")}</ul>`;
    const lines = `<p>${names.join("<br/>")}</p>`;
    const languages = `<ul>${Array.from({ length: 30 }, (_, i) => `<li>Language ${i}</li>`).join("")}</ul>`;
    for (const html of [list, lines, `${languages}<ul><li>Use in Japan</li></ul>${list}`]) {
        assert.deepEqual(regions(html), { found: new Set(expected), unknown: [] });
    }
    // 分成两列的合在一起
    const other = `<ul>${Array.from({ length: 20 }, () => "<li>France</li>").join("")}</ul>`;
    assert.ok(regions(list + other).found.has("FR") && regions(list + other).found.has("JP"));
    assert.deepEqual(regions(list.replace("Japan", "Atlantis")).unknown, ["Atlantis"]);
});

test("只取连 Claude 用的地址段", () => {
    const page = [
        "## Outbound IP addresses",
        "```text wrap\n203.0.113.0/24\n```",
        "## Inbound IP addresses",
        "说明里的 198.51.100.0/24 不算",
        "### IPv4\n\n```text wrap\n192.0.2.0/24\n198.51.100.0/25\n```",
        "### IPv6\n\n```text wrap\n2001:db8::/48\n```",
        "## Cloud platforms",
    ].join("\n\n");
    assert.deepEqual([...inbound(page)], ["192.0.2.0/24", "198.51.100.0/25", "2001:db8::/48"]);
});

test("读得出代码里的名单", () => {
    const rules = readFileSync(join(root, "apps/ioswitch-desktop/src-tauri/src/network/rules.rs"), "utf8");
    for (const name of ["CLAUDE", "GPT", "GEMINI"]) {
        const list = listed(rules, name);
        assert.ok(list.size > 150 && list.has("JP") && !list.has("CN"), name);
    }
    const fence = blocked(readFileSync(join(root, "crates/ioswitch-terminal/src/fence.rs"), "utf8"));
    assert.ok(fence.has("160.79.104.0/23"), [...fence].join());
    assert.ok(fence.has("2607:6bc0::/48"), [...fence].join());
});

test("多了、少了和读不出来都要报", () => {
    const [a, b] = [new Set(["JP", "US"]), new Set(["JP", "TW"])];
    assert.deepEqual(differences("名单", a, a), []);
    assert.deepEqual(differences("名单", a, b), ["名单：官网多了 US", "名单：官网没有 TW"]);
    assert.match(differences("名单", new Set(), a)[0], /读不出名单/);
    assert.match(differences("名单", a, new Set())[0], /读不出来/);
});

test("IPv6 CIDR 规范化忽略大小写和零段写法差异", () => {
    assert.equal(normalizeCidr("2607:6BC0:0:0:0:0:0:0/48"), "2607:6bc0::/48");
    assert.equal(normalizeCidr("2607:6bc0:0000:0000:0001::/64"), "2607:6bc0:0:0:1::/64");
    assert.equal(normalizeCidr("2607:6bc0:0000:0000:0000:0001:0002:0003/128"), "2607:6bc0::1:2:3/128");
    assert.equal(normalizeCidr("2001:db8:0:1:0:0:0:1/128"), "2001:db8:0:1::1/128");
    assert.equal(normalizeCidr("160.79.104.0/23"), "160.79.104.0/23");
});

test("巡检告警 Issue：无则创建、有则更新、恢复后关闭、一直正常则静默", async () => {
    const calls: { method: string; url: string; body?: unknown }[] = [];
    const mock = (open: { number: number; pull_request?: unknown }[]) => {
        calls.length = 0;
        const request: typeof fetch = async (input, init) => {
            const url = String(input);
            const method = init?.method ?? "GET";
            const body = typeof init?.body === "string" ? JSON.parse(init.body) : undefined;
            calls.push({ method, url, body });
            if (method === "GET") return new Response(JSON.stringify(open), { status: 200 });
            if (url.endsWith("/labels")) return new Response("{}", { status: 422 });
            return new Response("{}", { status: 200 });
        };
        return request;
    };

    const base = { repo: "owner/repo", token: "fake", runUrl: "https://github.com/owner/repo/actions/runs/1" };

    // 正常且无未关闭 Issue：静默
    assert.equal(await syncIssue({ ...base, problems: [], request: mock([]) }), "noop");
    assert.equal(calls.length, 1);

    // 有差异且无未关闭 Issue（忽略带相同标签的 PR）：创建标签（已存在 422 忽略）+ 新建 Issue
    assert.equal(
        await syncIssue({
            ...base,
            problems: ["Claude 的地址段：官网多了 1.2.3.0/24"],
            request: mock([{ number: 7, pull_request: {} }]),
        }),
        "created",
    );
    assert.deepEqual(
        calls.map(c => `${c.method} ${new URL(c.url).pathname}`),
        ["GET /repos/owner/repo/issues", "POST /repos/owner/repo/labels", "POST /repos/owner/repo/issues"],
    );
    assert.deepEqual(calls[2].body, {
        title: DRIFT_TITLE,
        body: issueBody(["Claude 的地址段：官网多了 1.2.3.0/24"], base.runUrl),
        labels: [DRIFT_LABEL],
    });

    // 已有未关闭 Issue：直接更新正文，不重复新建
    assert.equal(await syncIssue({ ...base, problems: ["页面打不开"], request: mock([{ number: 42 }]) }), "updated");
    assert.deepEqual(
        calls.map(c => `${c.method} ${new URL(c.url).pathname}`),
        ["GET /repos/owner/repo/issues", "PATCH /repos/owner/repo/issues/42"],
    );

    // 恢复正常且有未关闭 Issue：评论并自动关闭
    assert.equal(await syncIssue({ ...base, problems: [], request: mock([{ number: 42 }]) }), "closed");
    assert.deepEqual(
        calls.map(c => `${c.method} ${new URL(c.url).pathname}`),
        [
            "GET /repos/owner/repo/issues",
            "POST /repos/owner/repo/issues/42/comments",
            "PATCH /repos/owner/repo/issues/42",
        ],
    );
});
