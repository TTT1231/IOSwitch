import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test, type TestContext } from "node:test";
import { fileURLToPath } from "node:url";

const script = fileURLToPath(new URL("./check-msg.ts", import.meta.url));

function check(status: number, ...args: string[]) {
    const result = spawnSync(process.execPath, [script, ...args], { encoding: "utf8" });
    if (result.error) throw result.error;
    assert.equal(result.status, status, result.stderr || args.join(" "));
    if (status !== 0) assert.ok(result.stderr.trim());
}

function messageFile(t: TestContext, message: string) {
    const dir = mkdtempSync(join(tmpdir(), "commit msg-"));
    t.after(() => rmSync(dir, { recursive: true, force: true }));
    const path = join(dir, "COMMIT_EDITMSG");
    writeFileSync(path, message);
    return path;
}

test("标题允许省略范围、破坏性变更标记和中文摘要", () => {
    check(0, "docs: 补充开发说明");
    check(0, "feat(request)!: 移除旧接口");
    check(0, "fix!: change defaults");
});

test("拒绝未知类型、空范围、空摘要和多行 PR 标题", () => {
    for (const title of ["update: foo", "fix(): foo", "fix:   ", "fix:缺少空格", "fix: ok\nbody", "fixup! feat: foo"]) {
        check(1, title);
    }
});

test("commit-msg 只读首行，允许 Git 生成的消息", t => {
    const path = messageFile(t, "# 注释\r\n\r\nfix(utils): 修复合并\r\n\r\n详细原因");
    check(0, `--file=${path}`);
    check(1, "--", `--file=${path}`);
    check(0, "--file", messageFile(t, "fixup! fix(utils): 修复合并"));
    check(0, "--file", messageFile(t, "Merge branch 'main'"));
    check(1, "--file", messageFile(t, "随便写\n\nfix: 正文不能替代标题"));
});

test("Squash 消息需要 PR 编号、空行和变更列表", t => {
    const title = "chore(deps): 更新依赖 (#42)";
    check(0, "--squash", messageFile(t, `${title}\r\n\r\n- 更新 axios\r\n- 更新 qs\r\n`));
    for (const message of [
        "chore: 更新依赖\n\n- 更新 axios",
        `${title} (#42)\n\n- 更新 axios`,
        `${title}\n- 更新 axios`,
        `${title}\n\n`,
        `${title}\n\n更新 axios`,
    ]) {
        check(1, "--squash", messageFile(t, message));
    }
});
