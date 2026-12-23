import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";

import { dirty } from "./run-tests.ts";

const root = join(import.meta.dirname, "..");
const read = (file: string) => readFileSync(join(root, file), "utf8");

/** 只留下启动 Node 要用的变量，再加上指定的 */
function run(args: string[], extra: Record<string, string>) {
    const { PATH, SystemRoot = "" } = process.env;
    const env = { PATH, SystemRoot, ...extra };
    return spawnSync(process.execPath, [join(root, "scripts/run-tests.ts"), ...args], {
        cwd: root,
        encoding: "utf8",
        env,
    });
}

test("认出 Agent、别的代理工具和正在用的 IOSwitch 的终端", () => {
    const clean = { PATH: "x", http_proxy: "http://127.0.0.1:1", CLAUDE_CONFIG_DIR: "x", IOSWITCH_E2E_NODE: "x" };
    assert.deepEqual(dirty(clean), []);
    assert.deepEqual(dirty({ ...clean, CLAUDECODE: "1" }), ["CLAUDECODE"]);
    assert.deepEqual(dirty({ ...clean, FASWITCH_CONTEXT: "1", IOSWITCH_CONNECTION: "x" }), [
        "FASWITCH_CONTEXT",
        "IOSWITCH_CONNECTION",
    ]);
});

test("不干净就不跑，并给出该用的命令", () => {
    const found = run(["rust", "browser::"], { CLAUDECODE: "1" });
    assert.equal(found.status, 2, found.stderr);
    assert.match(found.stderr, /未执行.*CLAUDECODE/);
    assert.match(found.stderr, /pnpm test:clean "pnpm test:rust browser::"/);
    assert.equal(found.stdout, "");
    // 只列出要跑哪些不受影响，干净的环境不拦
    const files = "crates/ioswitch-terminal/src/pipe.rs";
    assert.equal(run(["verify", "--list", files], { CLAUDECODE: "1" }).status, 0);
    assert.equal(run(["verify", "scripts/verify.ts"], {}).status, 0);
});

test("要干净环境的命令都走总入口", () => {
    const { scripts } = JSON.parse(read("package.json")) as { scripts: Record<string, string> };
    const names = Object.keys(scripts).filter(name => /^verify$|^test:(?:rust|e2e)/.test(name));
    assert.ok(names.length > 5);
    for (const name of names) {
        assert.match(scripts[name], /^node scripts\/run-tests\.ts /, name);
        const found = run(scripts[name].split(" ").slice(2), { CLAUDECODE: "1" });
        assert.equal(found.status, 2, `${name}\n${found.stderr}`);
    }
});

test("每个 Rust 测试程序都带护栏", () => {
    const files = execFileSync("git", ["ls-files", "--cached", "--others", "--exclude-standard", "apps", "crates"], {
        cwd: root,
        encoding: "utf8",
    })
        .split("\n")
        .filter(file =>
            /\/(?:tests|examples)\/[^/]+\.rs$|\/src\/lib\.rs$|^apps\/ioswitch-cli\/src\/main\.rs$/.test(file),
        )
        .filter(file => !file.startsWith("crates/clean-env/") && existsSync(join(root, file)));
    assert.ok(files.length > 5, files.join("\n"));
    for (const file of files) assert.match(read(file), /^use clean_env as _;$/m, `${file} 缺少 use clean_env as _;`);
});
