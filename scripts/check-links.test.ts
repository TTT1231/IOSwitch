import assert from "node:assert/strict";
import { join } from "node:path";
import { test } from "node:test";

import { check } from "./check-links.ts";

const dir = join(import.meta.dirname, "..");
const docs: Record<string, string> = {
    [join(dir, "AGENTS.md")]:
        "[测试](docs/desktop/not-do.md#写进-pr) [外链](https://example.com) [本文](#项目目录)\n\n## 项目目录\n",
    [join(dir, "docs/desktop/not-do.md")]:
        "# 测试策略\n\n## 写进 PR\n\n## `pnpm test` 的结果\n\n## 重复\n\n## 重复\n\n```\n## 代码里的不算\n```\n",
};
const read = (path: string) => docs[path] ?? "";

test("文件存在、锚点对得上标题时通过", () => {
    assert.deepEqual(check([join(dir, "AGENTS.md")], read), []);
    docs[join(dir, "README.md")] =
        "[a](docs/desktop/not-do.md#pnpm-test-的结果) [b](docs/desktop/not-do.md#重复-1) [c](./docs/desktop/not-do.md)";
    assert.deepEqual(check([join(dir, "README.md")], read), []);
});

test("找不到文件或锚点时报出位置", () => {
    docs[join(dir, "README.md")] =
        "第一行\n[a](docs/nope.md) [b](docs/desktop/not-do.md#没有这节) [c](docs/desktop/not-do.md#代码里的不算)";
    const problems = check([join(dir, "README.md")], read);
    assert.equal(problems.length, 3);
    assert.match(problems[0], /^README\.md:2：找不到 docs\/nope\.md/);
    assert.match(problems[1], /#没有这节/);
});
