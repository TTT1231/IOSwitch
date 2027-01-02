import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";

import { digest, judge, latest, type Check } from "./ci-result.ts";
import { compose } from "./pr.ts";
import { refuse, totals } from "./test-unit.ts";

const check = (name: string, conclusion = "SUCCESS", startedAt = "2027-01-03T01:00:00Z"): Check => ({
    name,
    status: conclusion ? "COMPLETED" : "IN_PROGRESS",
    conclusion,
    startedAt,
    detailsUrl: "",
});

test("检查没建齐或没跑完都不算跑完", () => {
    assert.ok(!judge([]).done);
    assert.ok(!judge([check("title")]).done, "刚推送时只有先建的几项");
    assert.ok(!judge([check("rust result"), check("static & unit", "")]).done);
    const all = judge([check("rust result"), check("sandbox", "SKIPPED")]);
    assert.ok(all.done && !all.failed.length);
    const ci = readFileSync(new URL("../.github/workflows/ci.yml", import.meta.url), "utf8");
    assert.match(ci, /name: rust result\n/, "改了名字要同步改 ci-result.ts");
});

test("重跑过的只看最近一次", () => {
    const checks = [check("body", "FAILURE"), check("body", "SUCCESS", "2027-01-03T02:00:00Z")];
    assert.deepEqual(judge(latest(checks)).failed, []);
    assert.equal(judge(latest([...checks].reverse())).failed.length, 0);
});

test("从日志里只挑出失败的用例，重复的只留一次", () => {
    const at = "2027-01-03T01:02:03.1234567Z ";
    const noise = Array.from({ length: 500 }, (_, i) => `${at}        PASS [   0.1s] case_${i}`);
    const fail = `${at}        \u001B[31mFAIL\u001B[0m [   3.2s] app browser::opens`;
    const found = digest(
        [...noise, fail, `${at}thread 'x' panicked at src/a.rs:1:2:`, `${at}没有打开`, fail].join("\n"),
    );
    assert.deepEqual(found, [
        "        FAIL [   3.2s] app browser::opens",
        "thread 'x' panicked at src/a.rs:1:2:",
        "没有打开",
    ]);
});

test("认不出来的失败给出报错前的几行", () => {
    const found = digest(
        ["准备", "第 1 行没写运行结果。", "##[error]Process completed with exit code 1.", "清理"].join("\n"),
    );
    assert.ok(found.includes("第 1 行没写运行结果。") && !found.includes("清理"));
});

test("测试表放在最后、署名之前，旧的换掉", () => {
    const table = "## 测试\n\n新表\n";
    const signed = "🤖 Generated with [Claude Code](https://claude.com/claude-code)";
    const expected = `## 改动\n\n- a\n\n## 测试\n\n新表\n\n${signed}\n`;
    assert.equal(compose(`## 改动\n\n- a\n\n${signed}\n`, table), expected);
    assert.equal(compose(expected.replace("新表", "旧表"), table), expected);
    assert.equal(compose(expected, ""), `## 改动\n\n- a\n\n${signed}\n`, "不用测的改动不留测试小节");
    assert.equal(compose("## 改动\r\n\r\n- a\r\n", ""), "## 改动\n\n- a\n");
});

test("单元测试只收测试名，数得出通过和失败", () => {
    assert.ok(refuse([]));
    assert.ok(refuse(["journal", "--ignored"]));
    assert.ok(refuse(["a;b"]));
    assert.equal(refuse(["network::journal", "proxies"]), undefined);
    const summary = (text: string) => totals(`     Summary [   0.1s] ${text}`);
    assert.deepEqual(summary("3 tests run: 3 passed, 20 skipped"), { passed: 3, failed: 0 });
    assert.deepEqual(summary("3 tests run: 1 passed, 1 failed, 1 timed out, 2 skipped"), { passed: 1, failed: 2 });
    assert.deepEqual(totals(""), { passed: 0, failed: 0 });
});
