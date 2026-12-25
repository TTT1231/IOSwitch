import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, utimesSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { test, type TestContext } from "node:test";

import { changedFiles, changedSince, current, essence, plan } from "./test-plan.ts";

const net = "apps/ioswitch-desktop/src-tauri/src/network/";
const cli = "apps/ioswitch-cli/src/helper.rs";

/** 一个临时仓库，当前目录换过去：main 上有一份代码，再从它分出 work 分支 */
function repo(t: TestContext) {
    const back = process.cwd();
    const dir = mkdtempSync(join(tmpdir(), "plan repo-"));
    process.chdir(dir);
    t.after(() => {
        process.chdir(back);
        rmSync(dir, { recursive: true, force: true });
    });
    for (const name of ["IOSWITCH_CHANGED_FILES", "BASE_SHA", "HEAD_SHA"]) delete process.env[name];
    const git = (...args: string[]) =>
        execFileSync("git", ["-c", "user.name=t", "-c", "user.email=t@t", ...args], { encoding: "utf8" }).trim();
    const write = (file: string, text: string) => {
        mkdirSync(dirname(join(dir, file)), { recursive: true });
        writeFileSync(join(dir, file), text);
    };
    const commit = (...args: string[]) => {
        git("add", "-A");
        git("commit", "-q", "--no-verify", "-m", "x", ...args);
    };
    git("init", "-q", "-b", "main");
    git("config", "core.autocrlf", "false");
    for (const file of [`${net}process.rs`, `${net}config.rs`, `${net}ipcheck.rs`, cli]) write(file, "fn a() {}\n");
    commit();
    git("checkout", "-q", "-b", "work");
    return { git, write, commit };
}

test("没提交时测过的，提交或改写提交之后内容一样就接着算", t => {
    const { git, write, commit } = repo(t);
    write(`${net}process.rs`, "fn b() {}\n");
    write("new.txt", "新加的文件也算");
    const index = readFileSync(join(".git", "index"));
    const tested = current();
    assert.deepEqual(readFileSync(join(".git", "index")), index, "不能动暂存区");
    assert.deepEqual(changedFiles().sort(), [`${net}process.rs`, "new.txt"].sort());

    commit();
    assert.deepEqual(changedSince(tested, current()), []);
    commit("--amend", "--allow-empty");
    assert.deepEqual(changedSince(tested, current()), []);
    write(`${net}process.rs`, "fn c() {}\n");
    assert.deepEqual(changedSince(tested, current()), [`${net}process.rs`]);
    assert.equal(changedSince({ commit: git("rev-parse", "HEAD"), tree: "0".repeat(40) }, current()), undefined);
});

test("和提交在同一秒里改的文件也看得到，哪怕大小没变", t => {
    const { git, write } = repo(t);
    // Linux 上还会比较改不了的 ctime，关掉才能固定复现
    git("config", "core.trustctime", "false");
    const file = `${net}process.rs`;
    const second = new Date("2026-01-01T00:00:00Z");
    utimesSync(file, second, second);
    git("add", "-A");
    write(file, "fn b() {}\n");
    utimesSync(file, second, second);
    utimesSync(join(".git", "index"), second, second);
    assert.deepEqual(changedFiles(), [file]);
});

test("合并 main 带进来的改动不让测过的作废，自己改的和两边都改的照算", t => {
    const { git, write, commit } = repo(t);
    write(cli, "fn mine() {}\n");
    commit();
    const tested = current();
    git("checkout", "-q", "main");
    write(`${net}config.rs`, "fn theirs() {}\n");
    commit();
    git("checkout", "-q", "work");
    git("merge", "-q", "--no-edit", "main");
    assert.deepEqual(changedSince(tested, current()), []);
    assert.deepEqual(changedFiles(), [cli]);

    write(`${net}config.rs`, "fn theirs_and_mine() {}\n");
    assert.deepEqual(changedSince(tested, current()), [`${net}config.rs`]);
    // 改回去也算改过：测的时候有这段改动
    git("checkout", "-q", "main", "--", cli);
    assert.ok(changedSince(tested, current())?.includes(cli));
});

test("只改单元测试和注释，不用跑本机的测试", t => {
    const { write } = repo(t);
    const tests = "#[cfg(test)]\nmod tests {\n    #[test]\n    fn t() {\n        assert!(true);\n    }\n}\n";
    write(`${net}ipcheck.rs`, `//! 说明\nfn a() {}\n\n${tests}`);
    assert.deepEqual(plan(changedFiles()), []);
    write(`${net}ipcheck.rs`, `fn a() { b() }\n\n${tests}`);
    assert.ok(plan(changedFiles()).includes("pnpm test:e2e:smoke"));
});

test("去掉单元测试时，不误删它后面的代码", () => {
    const source =
        "fn a() {}\n#[cfg(test)]\nmod tests {\n    fn t() {}\n}\nfn b() {} // 行尾的留着\n    // 整行的去掉\n";
    assert.equal(essence(source), "fn a() {}\nfn b() {} // 行尾的留着\n");
    assert.notEqual(essence('let url = "https://a";\n'), essence('let url = "https://b";\n'));
});
