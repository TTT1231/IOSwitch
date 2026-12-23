import assert from "node:assert/strict";
import { test } from "node:test";

import { checkQuotes, checkTree, tree } from "./check-docs.ts";

const agents = `# 项目

\`\`\`text
apps/desktop/             桌面端
├── src/                  界面
│   ├── main.ts           入口
│   └── assets/           图标
└── core/
    ├── src/
    │   └── a.rs、a.html  核对页
    └── config.json       配置
docs/
└── testing.md            测试
\`\`\`
`;
const files = [
    "apps/desktop/src/main.ts",
    "apps/desktop/src/styles.css",
    "apps/desktop/src/assets/logo.svg",
    "apps/desktop/core/src/a.rs",
    "apps/desktop/core/src/a.html",
    "apps/desktop/core/config.json",
    "docs/testing.md",
];

test("目录树按缩进拼出完整路径", () => {
    assert.deepEqual(
        tree(agents).map(item => item.path),
        [
            "apps/desktop/",
            "apps/desktop/src/",
            "apps/desktop/src/main.ts",
            "apps/desktop/src/assets/",
            "apps/desktop/core/",
            "apps/desktop/core/src/",
            "apps/desktop/core/src/a.rs",
            "apps/desktop/core/src/a.html",
            "apps/desktop/core/config.json",
            "docs/",
            "docs/testing.md",
        ],
    );
    assert.deepEqual(checkTree(agents, files), []);
});

test("目录里漏了代码文件，或写了不存在的文件时报出来", () => {
    assert.deepEqual(checkTree(agents, [...files, "apps/desktop/src/google.ts"]), [
        "AGENTS.md：目录里漏了 apps/desktop/src/google.ts",
    ]);
    const [problem, ...rest] = checkTree(
        agents,
        files.filter(file => !file.endsWith("a.html")),
    );
    assert.match(problem, /^AGENTS\.md:10：目录里的 apps\/desktop\/core\/src\/a\.html 不存在/);
    assert.deepEqual(rest, []);
    assert.equal(checkTree("# 没有目录", files).length, 1);
});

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
