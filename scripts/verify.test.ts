import assert from "node:assert/strict";
import { test } from "node:test";

import { inCi, plan } from "./test-plan.ts";
import { describe, table, valid } from "./verify.ts";

const tauri = "apps/ioswitch-desktop/src-tauri/";
const net = `${tauri}src/network/`;

test("CI 已经跑的改动，本机不用再跑", () => {
    assert.deepEqual(plan([]), []);
    assert.deepEqual(plan(["docs/testing.md", "AGENTS.md", "scripts/check-pr.ts", ".github/workflows/ci.yml"]), []);
    assert.deepEqual(plan([`${net}latency.rs`, "scripts/test-rust.ts", `${tauri}tests/acceptance.rs`]), []);
});

test("界面改动在浏览器里看，只同步界面验收的文字不跑桌面验收", () => {
    const ui = ["浏览器看界面（模拟数据）"];
    assert.deepEqual(plan(["apps/ioswitch-desktop/src/main.ts", "apps/ioswitch-desktop/src/errors.ts"]), ui);
    assert.deepEqual(plan([`${tauri}tests/e2e/ui.rs`, `${tauri}tests/e2e/desktop.rs`]), []);
});

test("后端改动按模块加上真实验收，完整验收已包含冒烟", () => {
    assert.deepEqual(plan([`${net}config.rs`]), ["pnpm test:e2e", "pnpm test:e2e:failure", "pnpm test:e2e:doh"]);
    assert.deepEqual(plan([`${net}ipcheck.rs`]), ["pnpm test:e2e:smoke"]);
    assert.deepEqual(plan([`${net}ipcheck.rs`, `${tauri}src/app.rs`]), ["pnpm test:e2e"]);
    assert.deepEqual(plan([`${tauri}src/proxies.rs`]), ["pnpm test:e2e:subscription"]);
    assert.deepEqual(plan([`${tauri}src/tray.rs`]), ["pnpm test:e2e:desktop"]);
    assert.deepEqual(plan([`${tauri}tests/e2e/taskbar.rs`]), ["pnpm test:e2e:desktop"]);
    assert.deepEqual(plan([`${tauri}tests\\e2e\\workflow.rs`]), ["pnpm test:e2e"]);
});

test("命令行和共享模块加上要真窗口、UAC 和本机服务的用例，以及打包", () => {
    assert.deepEqual(plan(["apps/ioswitch-cli/src/helper.rs"]), [
        "pnpm test:rust store_powershell -- --ignored",
        "pnpm test:rust windows_terminal -- --ignored",
    ]);
    assert.deepEqual(plan(["crates/ioswitch-terminal/src/process.rs"]), [
        "pnpm test:rust store_powershell -- --ignored",
        "pnpm test:rust elevation -- --ignored",
    ]);
    assert.deepEqual(plan([`${tauri}src/terminals.rs`]), ["pnpm test:rust windows_terminal -- --ignored"]);
    assert.deepEqual(plan(["crates/ioswitch-terminal/src/shell.rs"]), []);
    assert.deepEqual(plan(["crates/ioswitch-terminal/src/pipe.rs", "apps/ioswitch-cli/src/path.rs"]), [
        "cargo test --manifest-path crates/ioswitch-terminal/Cargo.toml remote -- --ignored",
        "pnpm -C apps/ioswitch-desktop bundle",
    ]);
});

test("区分 CI 跑的命令", () => {
    for (const command of [
        "pnpm test",
        "pnpm lint",
        "pnpm check:ci:static",
        "pnpm test:rust",
        "pnpm test:rust:fast",
        "pnpm test:rust line_",
        "cargo test --manifest-path apps/ioswitch-cli/Cargo.toml",
        "node --test scripts/check-pr.test.ts",
    ]) {
        assert.ok(inCi(command), command);
    }
    for (const command of [
        "pnpm test:e2e",
        "pnpm test:rust windows_terminal -- --ignored",
        "cargo test --manifest-path crates/ioswitch-terminal/Cargo.toml remote -- --ignored",
        "pnpm -C apps/ioswitch-desktop bundle",
    ]) {
        assert.ok(!inCi(command), command);
    }
});

test("从各种测试的输出里读出用例数", () => {
    const ignored = "pnpm test:rust windows_terminal -- --ignored";
    const rust = [
        "test result: ok. 30 passed; 0 failed; 1 ignored; 0 measured",
        "test result: ok. 12 passed; 0 failed; 0 ignored; 0 measured",
        "     Summary [  61.2s] 198 tests run: 198 passed (2 slow), 10 skipped",
    ].join("\n");
    assert.deepEqual(describe(ignored, 0, rust), {
        name: `\`${ignored}\``,
        result: "240 项通过，11 项跳过或忽略",
        ok: true,
    });
    const failed = describe(ignored, 1, "     Summary [ 1.0s] 5 tests run: 4 passed, 1 failed, 2 skipped");
    assert.deepEqual([failed.result, failed.ok], ["退出码 1：4 项通过，1 项失败，2 项跳过或忽略", false]);
    assert.equal(describe("node --test x", 0, "ℹ tests 12\nℹ pass 12\nℹ fail 0\nℹ skipped 0\n").result, "12 项通过");
    const e2e = describe(
        "pnpm test:e2e",
        0,
        "通过  主节点/git\n线路类型        模拟线路\n模拟线路：通过 49，失败 0，未执行 0\n",
    );
    assert.deepEqual([e2e.name, e2e.result], ["`pnpm test:e2e`（模拟线路）", "49 项通过、0 失败、0 未执行"]);
    const real = describe("pnpm test:e2e:smoke", 0, "通过 13，失败 0，未执行 0\n");
    assert.equal(real.name, "`pnpm test:e2e:smoke`（真实线路）");
    const missing = describe("pnpm test:e2e:doh", 2, "未执行  请指定 IOSWITCH_E2E_CONFIG 和 IOSWITCH_E2E_NODE");
    assert.deepEqual([missing.result, missing.ok], ["未执行", false]);
    assert.equal(describe("pnpm -C apps/ioswitch-desktop bundle", 0, "Finished 1 bundle").result, "通过");
});

test("只重跑测完之后受影响的测试，沿用的结果写明是哪个提交", () => {
    const steps = plan([`${net}config.rs`]);
    const old = (step: string) => ({ name: `\`${step}\``, result: "通过", ok: true, commit: "aaaaaaa" });
    const results = Object.fromEntries(steps.map(step => [step, old(step)]));
    const after = (files: string[] | undefined) => [...valid(steps, results, () => files)];
    assert.deepEqual(after(["docs/testing.md", "scripts/check-pr.ts"]), steps);
    assert.deepEqual(after([`${net}ipcheck.rs`]), ["pnpm test:e2e:failure", "pnpm test:e2e:doh"]);
    assert.deepEqual(after([`${net}config.rs`]), []);
    assert.deepEqual(after(undefined), []);
    assert.deepEqual([...valid(steps, {}, () => [])], []);

    const [first, second] = steps.map(old);
    assert.match(table([first, second], "bbbbbbb"), /^测试的提交：aaaaaaa(?![\s\S]*沿用)/);
    const mixed = table([{ ...first, commit: "bbbbbbb" }, second], "bbbbbbb");
    assert.match(mixed, /^测试的提交：bbbbbbb/);
    assert.match(mixed, /failure` \| 通过（沿用 aaaaaaa） \| ✅/);
});
