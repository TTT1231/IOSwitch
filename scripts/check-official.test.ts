import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";

import { blocked, differences, inbound, listed, regions } from "./check-official.ts";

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
