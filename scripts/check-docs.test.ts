import assert from "node:assert/strict";
import { test } from "node:test";

import { checkQuotes } from "./check-docs.ts";

const source = [
    "// 只在注释里：旧的提示",
    "toast(`已导入 ${names[0]}`);",
    'const text = `<button class="btn">${busy ? "正在切换" : "换节点"}</button>`;',
    'format!("“{name}”里有 {count} 个节点，无法确定")',
    'row("受管状态", if managed { "已受管" } else { "未受管" })',
    "`${label} ${value}`",
    '#[cfg(test)]\nmod tests { const X: &str = "只在测试里"; }',
].join("\n");

test("原样的、带变量的和分开显示的文字都对得上", () => {
    const doc = "「换节点」「正在切换」「已导入 名称」「“组名”里有 3 个节点，无法确定」「受管状态 已受管」「+」";
    assert.deepEqual(checkQuotes(doc, [source], []), []);
});

test("代码里没有的文字报出位置，注释和测试里的不算", () => {
    const problems = checkQuotes("第一行\n「换个节点」「旧的提示」「只在测试里」「受管状态已受管」", [source], []);
    assert.equal(problems.length, 4);
    assert.match(problems[0], /behavior-core\.md:2：代码里没有「换个节点」/);
});

test("名单里的文字放行，文档不再用时提醒删掉", () => {
    assert.deepEqual(checkQuotes("「由贵单位管理」", [source], ["由贵单位管理"]), []);
    assert.equal(checkQuotes("没有引用", [source], ["由贵单位管理"]).length, 1);
});
