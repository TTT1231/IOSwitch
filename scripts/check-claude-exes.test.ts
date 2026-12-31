import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";

import { auditExes, blockedPrograms, collectExes, isClaudeInstallDir } from "./check-claude-exes.ts";

const root = join(import.meta.dirname, "..");

test("从 fence.rs 读得出 Claude 拦截程序后缀", () => {
    const source = readFileSync(join(root, "crates/ioswitch-terminal/src/fence.rs"), "utf8");
    const programs = blockedPrograms(source);
    assert.deepEqual(programs, ["\\anthropicclaude\\update.exe", "\\claude.exe", "\\cowork-svc.exe"]);
});

test("只允许扫描 Claude 专属安装目录，拒绝公共目录", () => {
    assert.ok(isClaudeInstallDir(String.raw`C:\Program Files\WindowsApps\Claude_20.3155.2.0_x64__pzs8sxrjxfjjc`));
    assert.ok(isClaudeInstallDir(String.raw`C:\Users\me\AppData\Local\AnthropicClaude`));
    for (const bad of [
        "C:\\",
        String.raw`C:\Program Files`,
        String.raw`C:\Program Files\WindowsApps`,
        String.raw`C:\Users\me\AppData\Local`,
        String.raw`C:\Windows\System32`,
    ]) {
        assert.ok(!isClaudeInstallDir(bad), bad);
    }
});

test("识别已拦截、已核对无害和新增未核对的 .exe", t => {
    const dir = mkdtempSync(join(tmpdir(), "claude-exes-"));
    t.after(() => rmSync(dir, { recursive: true, force: true }));
    const touch = (rel: string) => {
        const file = join(dir, rel);
        mkdirSync(join(file, ".."), { recursive: true });
        writeFileSync(file, "");
        return file;
    };
    touch("app/claude.exe");
    touch("app/resources/cowork-svc.exe");
    touch("app/resources/chrome-native-host.exe");
    touch("app/resources/app.asar.unpacked/node_modules/node-pty/prebuilds/win32-x64/conpty/OpenConsole.exe");
    touch("app/resources/readme.txt");

    const rules = ["\\claude.exe", "\\cowork-svc.exe", "\\anthropicclaude\\update.exe"];
    const first = auditExes(collectExes(dir), rules);
    assert.equal(first.blocked.length, 2);
    assert.equal(first.ignored.length, 2);
    assert.deepEqual(first.unknown, []);

    const added = touch("app/resources/new-background-helper.exe");
    const second = auditExes(collectExes(dir), rules);
    assert.deepEqual(second.unknown, [added]);
});
