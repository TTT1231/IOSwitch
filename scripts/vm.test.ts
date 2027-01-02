import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { join } from "node:path";
import { test } from "node:test";

import { intrusive, release, stepOf } from "./test-plan.ts";
import { brief, choose, finder, groupOf, listed, readLog, settings } from "./vm.ts";

test("要人点确认和要真实节点的不放进虚拟机", () => {
    const groups = release.filter(groupOf);
    assert.ok(groups.length > 5);
    for (const step of groups) assert.ok(intrusive[step], step);
    for (const step of release) {
        if (/elevation|real_install|e2e|bundle|verify/.test(step)) assert.equal(groupOf(step), undefined, step);
    }
    assert.equal(groupOf("pnpm test:gui"), "gui");
    // 记进结果的名字，测试表的检查要认得出是哪一项
    for (const step of groups) assert.equal(stepOf(`\`${step}\`（虚拟机）`), step);
});

test("可以按名字选，写错了说有哪些", () => {
    assert.deepEqual(choose(["gui"]), ["pnpm test:gui"]);
    assert.deepEqual(choose([], true), release.filter(groupOf));
    assert.throws(() => choose(["gui", "elevation"]), /没有这几组：elevation。可以选 gui、/);
});

test("只有真的按键的那组用看得见的桌面，一次一个", () => {
    assert.deepEqual(settings("windows_terminal"), {
        name: "windows_terminal",
        screen: true,
        ignored: true,
        most: 1,
        limit: 600,
    });
    assert.ok(!settings("gui").screen && !settings("gui").ignored);
});

const log = (...lines: string[]) => `\uFEFF${["开始 abc 2027-01-03T10:00:00", ...lines].join("\r\n")}\r\n`;

test("上次留下的结果不当成这次的", () => {
    assert.equal(readLog(log("结束 x"), "abd"), undefined);
    assert.equal(readLog("", "abc"), undefined);
});

test("读出每组的结果和失败的输出", () => {
    const text = log(
        "== gui 3",
        "通过 browser::a 3",
        "失败 browser::b 9",
        "    panicked at x.rs",
        "超时 browser::c 300",
    );
    const running = readLog(text, "abc")!;
    assert.ok(!running.ended);
    assert.deepEqual(running.groups.get("gui"), { total: 3, passed: 1, failed: ["browser::b", "browser::c"] });
    assert.deepEqual(running.details, ["失败 browser::b 9", "    panicked at x.rs", "超时 browser::c 300"]);
    const broken = readLog(log("== gui 3", "通过 browser::a 3", "中断 磁盘 满了", "结束 x"), "abc")!;
    assert.ok(broken.ended);
    assert.equal(broken.broken, "磁盘 满了");
});

test("失败的输出去掉没用的行，每个用例有上限", () => {
    const many = Array.from({ length: 40 }, (_, i) => `    line ${i}`);
    const short = brief(["失败 a 1", "    running 1 test", ...many, "失败 b 1", "    test result: FAILED", "    原因"]);
    assert.equal(short.length, 1 + 25 + 2);
    assert.deepEqual(short.slice(-2), ["失败 b 1", "    原因"]);
});

test("只取 nextest 选中的用例", () => {
    const testcases = {
        "browser::a": { "filter-match": { status: "matches" } },
        "quota::b": { "filter-match": { status: "mismatch" } },
    };
    const json = JSON.stringify({ "rust-suites": { x: { "binary-path": "C:\\a.exe", testcases } } });
    assert.deepEqual(listed(json), { program: "C:\\a.exe", tests: ["browser::a"] });
});

test("发给虚拟机的命令放得进命令行，单引号不会断开", () => {
    const tail = String.raw`.claude\worktrees\a-very-long-worktree-name-for-this-feature-1a2b3c\apps\ioswitch-desktop\src-tauri\target\vm-test`;
    const script = finder(tail, "ioswitch", "abcd1234", "it's，10:00:00 开始");
    assert.match(script, /-Who 'it''s，/);
    // Windows 的 Cmd 一行最多 8191 个字符
    assert.ok(Buffer.from(script, "utf16le").toString("base64").length < 7000);
});

test("虚拟机里跑的脚本没有语法错误", { skip: process.platform !== "win32" && "要 Windows PowerShell" }, () => {
    for (const file of ["start.ps1", "run.ps1"]) {
        const path = join(import.meta.dirname, "vm", file);
        // 只解析，不执行
        const script = `$e = $null; $text = [IO.File]::ReadAllText('${path}'); [void][Management.Automation.Language.Parser]::ParseInput($text, [ref]$null, [ref]$e); $e | ForEach-Object Message; exit $e.Count`;
        const { status, stdout } = spawnSync("powershell.exe", ["-NoProfile", "-Command", script], {
            encoding: "utf8",
        });
        assert.equal(status, 0, `${file}\n${stdout}`);
    }
});
