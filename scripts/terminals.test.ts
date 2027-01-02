import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { pathToFileURL } from "node:url";

import { prepare, shared, type Terminal } from "./terminals.ts";
import { needsScreen, opensWindows } from "./test-rust.ts";

const windows = { skip: process.platform !== "win32" && "只在 Windows 上用" };

test("只有跑真实窗口的用例才准备终端程序", () => {
    for (const line of ["windows_terminal -- --ignored", "--profile ci windows:: -- --ignored", "-- --ignored"]) {
        assert.ok(opensWindows(line.split(" ")), line);
    }
    for (const line of ["windows_terminal", "elevation -- --ignored", "--profile ci autorun -- --ignored", "links"]) {
        assert.ok(!opensWindows(line.split(" ")), line);
    }
});

test("只有要真实按键和管理员确认的用例占用用户的桌面", () => {
    for (const line of [
        "windows_terminal -- --ignored",
        "elevation -- --ignored",
        "real_install -- --ignored",
        "-- --ignored --skip autorun",
    ]) {
        assert.ok(needsScreen(line.split(" ")), line);
    }
    for (const line of ["windows_terminal", "store_powershell -- --ignored", "browser::", "--profile ci"]) {
        assert.ok(!needsScreen(line.split(" ")), line);
    }
});

test("所有工作树用同一个目录", () => {
    const dir = mkdtempSync(join(tmpdir(), "ioswitch-terminals-"));
    try {
        const git = (cwd: string, ...args: string[]) => execFileSync("git", args, { cwd, stdio: "ignore" });
        const main = join(dir, "main");
        mkdirSync(main);
        git(main, "init");
        git(
            main,
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t.test",
            "commit",
            "--allow-empty",
            "--no-verify",
            "-m",
            "t",
        );
        git(main, "worktree", "add", join(dir, "other"));
        assert.equal(shared(join(dir, "other")), shared(main));
        assert.match(shared(main), /[\\/]main[\\/]target[\\/]terminals$/);
    } finally {
        rmSync(dir, { recursive: true, force: true, maxRetries: 5 });
    }
});

test("核对校验值后才放好，已经有的不再下载", windows, () => {
    const dir = mkdtempSync(join(tmpdir(), "ioswitch 终端-"));
    try {
        const source = join(dir, "source");
        mkdirSync(join(source, "App-1.0"), { recursive: true });
        writeFileSync(join(source, "App-1.0", "app.exe"), "app");
        const zip = join(dir, "app.zip");
        const tar = join(process.env.SystemRoot ?? "", "System32", "tar.exe");
        execFileSync(tar, ["-a", "-cf", zip, "-C", source, "App-1.0"]);
        const single = join(dir, "Single-portable.exe");
        writeFileSync(single, "single");

        const item = (name: string, file: string, exe: string): Terminal => ({
            name,
            url: pathToFileURL(file).href,
            sha256: createHash("sha256").update(readFileSync(file)).digest("hex"),
            exe,
        });
        const items = [item("app-1.0", zip, "app.exe"), item("single-2.0", single, "single.exe")];
        const out = join(dir, "target", "terminals");
        const wrong = items.map(x => ({ ...x, sha256: "0".repeat(64) }));
        assert.throws(() => prepare(out, wrong), /没能备好 app-1\.0：校验值不对[\s\S]*可以自己下载/);
        assert.deepEqual(readdirSync(out), [], "校验不过也留下了文件");

        assert.deepEqual(prepare(out, items), [join(out, "app-1.0"), join(out, "single-2.0")]);
        assert.equal(readFileSync(join(out, "app-1.0", "app.exe"), "utf8"), "app");
        assert.equal(readFileSync(join(out, "single-2.0", "single.exe"), "utf8"), "single");
        assert.deepEqual(readdirSync(out).sort(), ["app-1.0", "single-2.0"], "留下了临时文件");

        rmSync(zip);
        rmSync(single);
        prepare(out, items);
        assert.ok(existsSync(join(out, "app-1.0", "app.exe")));
    } finally {
        rmSync(dir, { recursive: true, force: true, maxRetries: 5 });
    }
});
