import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { test } from "node:test";

import { intrusive, covers, inCi, plan, release } from "./test-plan.ts";
import { describe, filled, table, valid } from "./verify.ts";

const tauri = "apps/ioswitch-desktop/src-tauri/";
const net = `${tauri}src/network/`;

test("CI 已经跑的改动，本机不用再跑", () => {
    assert.deepEqual(plan([]), []);
    assert.deepEqual(
        plan(["docs/desktop/not-do.md", "AGENTS.md", "scripts/check-pr.ts", ".github/workflows/ci.yml"]),
        [],
    );
    assert.deepEqual(plan([`${net}latency.rs`, "scripts/test-rust.ts", `${tauri}tests/acceptance.rs`]), []);
});

test("界面改动在浏览器里看，只同步界面验收的文字不跑桌面验收", () => {
    const ui = ["浏览器看界面（模拟数据）"];
    assert.deepEqual(plan(["apps/ioswitch-desktop/src/main.ts", "apps/ioswitch-desktop/src/errors.ts"]), ui);
    assert.deepEqual(plan([`${tauri}tests/e2e/ui.rs`, `${tauri}tests/e2e/desktop.rs`]), []);
});

test("只有真实线路才测得出的改动跑真实验收，其余交给 CI", () => {
    const smoke = "pnpm test:e2e:smoke";
    for (const file of ["config.rs", "clash.rs", "base.yaml", "ipcheck.rs"]) {
        assert.deepEqual(plan([`${net}${file}`]), [smoke], file);
    }
    const ci = [
        ...["mod.rs", "store.rs", "controller.rs", "rules.rs", "download.rs", "subscription.rs"].map(
            file => net + file,
        ),
        `${tauri}src/app.rs`,
        `${tauri}src/proxies.rs`,
        "crates/ioswitch-terminal/src/env.rs",
        "crates/ioswitch-terminal/src/ssh.rs",
        "apps/ioswitch-cli/shims/ssh",
    ];
    assert.deepEqual(plan(ci), []);
    // 会打开浏览器和桌面应用窗口的不在 CI 上跑
    for (const file of [`${net}browser.rs`, `${tauri}src/browser/check.html`, `${tauri}src/accounts.rs`]) {
        assert.deepEqual(plan([file]), ["pnpm test:gui"], file);
    }
    assert.ok(release.includes("pnpm test:gui") && !inCi("pnpm test:gui"));
    assert.deepEqual(plan([`${tauri}src/tray.rs`]), ["pnpm test:e2e:desktop"]);
    assert.deepEqual(plan([`${tauri}tests/e2e/taskbar.rs`]), ["pnpm test:e2e:desktop"]);
    assert.deepEqual(plan([`${tauri}tests\\e2e\\web.rs`]), ["pnpm test:e2e:web"]);
});

test("没有哪个文件会选到完整验收，它包含的段都选得到", () => {
    const root = join(import.meta.dirname, "..");
    const files = execFileSync("git", ["ls-files"], { cwd: root, encoding: "utf8" }).split("\n");
    const picked = plan(files);
    assert.ok(!picked.includes("pnpm test:e2e"));
    for (const part of covers("pnpm test:e2e").slice(1)) assert.ok(picked.includes(part), part);
});

test("发布前跑到每个标了 #[ignore] 的用例，只能在 CI 上跑的除外", () => {
    const [full, ...parts] = covers("pnpm test:e2e");
    assert.ok(release.includes(full));
    assert.ok(release.includes("pnpm verify:claude-exes"));
    for (const part of parts) assert.ok(!release.includes(part), part);

    const root = join(import.meta.dirname, "..");
    const files = execFileSync("git", ["ls-files", "apps", "crates"], { cwd: root, encoding: "utf8" }).split("\n");
    const ignored = files
        .filter(file => file.endsWith(".rs") && existsSync(join(root, file)))
        .flatMap(file =>
            [...readFileSync(join(root, file), "utf8").matchAll(/#\[ignore[^\n]*\]\s*fn (\w+)/g)].map(m => m[1]),
        );
    assert.ok(ignored.length > 10);
    const filters = release.flatMap(step => /(\w+) -- --ignored$/.exec(step)?.[1] ?? []);
    // 会改注册表、系统时区和语言，删掉断网保护的只在 CI 跑；uac_child 由 elevation 的用例启动
    const missed = ignored.filter(
        name => !/^(?:autorun|fence|sandbox|system_language|system_zone|uac_child)_/.test(name),
    );
    assert.deepEqual(
        missed.filter(name => !filters.some(filter => name.includes(filter))),
        [],
    );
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
    assert.deepEqual(plan([`${tauri}src/installs.rs`]), ["pnpm test:rust real_install -- --ignored"]);
    assert.deepEqual(plan([`${tauri}src/terminals.rs`]), ["pnpm test:rust windows_terminal -- --ignored"]);
    assert.deepEqual(plan(["crates/ioswitch-terminal/src/shell.rs"]), []);
    assert.deepEqual(plan(["crates/ioswitch-terminal/src/pipe.rs", "apps/ioswitch-cli/src/path.rs"]), [
        "cargo test --manifest-path crates/ioswitch-terminal/Cargo.toml remote -- --ignored",
    ]);
    assert.deepEqual(plan([`${tauri}windows/hooks.nsh`]), ["pnpm -C apps/ioswitch-desktop bundle"]);
});

test("会影响电脑操作的测试都写了会怎样", () => {
    for (const step of release) assert.equal(step in intrusive, step.startsWith("pnpm test:"), step);
});

test("区分 CI 跑的命令", () => {
    for (const command of [
        "pnpm test",
        "pnpm lint",
        "pnpm check:ci:static",
        "pnpm test:rust",
        "pnpm test:rust line_",
        "cargo test --manifest-path apps/ioswitch-cli/Cargo.toml",
        "node --test scripts/check-pr.test.ts",
    ]) {
        assert.ok(inCi(command), command);
    }
    for (const command of [
        "pnpm test:e2e",
        "pnpm verify:claude-exes",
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
    const e2e = describe("pnpm test:e2e", 0, "通过  主节点/git\n真实网络验收    通过\n通过 49，失败 0，未执行 0\n");
    assert.deepEqual([e2e.name, e2e.result], ["`pnpm test:e2e`（真实线路）", "49 项通过、0 失败、0 未执行"]);
    const missing = describe("pnpm test:e2e:smoke", 2, "未执行  请指定 IOSWITCH_E2E_CONFIG 和 IOSWITCH_E2E_NODE");
    assert.deepEqual([missing.result, missing.ok], ["未执行", false]);
    assert.equal(describe("pnpm -C apps/ioswitch-desktop bundle", 0, "Finished 1 bundle").result, "通过");
});

test("只重跑测完之后受影响的测试，沿用的结果写明是哪个提交", () => {
    const steps = plan([`${net}config.rs`, `${tauri}src/tray.rs`]);
    const old = (step: string) => ({ name: `\`${step}\``, result: "通过", ok: true, commit: "aaaaaaa" });
    const tested = { commit: "aaaaaaa", tree: "aaaaaaa" };
    const results = Object.fromEntries(steps.map(step => [step, { ...old(step), tested }]));
    const after = (files: string[] | undefined) => [...valid(steps, results, () => files)];
    assert.deepEqual(after(["docs/desktop/not-do.md", "scripts/check-pr.ts"]), steps);
    assert.deepEqual(
        after([`${net}ipcheck.rs`]),
        steps.filter(step => step !== "pnpm test:e2e:smoke"),
    );
    assert.deepEqual(after([`${net}config.rs`, `${tauri}src/tray.rs`]), []);
    assert.deepEqual(after(undefined), []);
    assert.deepEqual([...valid(steps, {}, () => [])], []);

    const [first, second] = steps.map(old);
    assert.match(table([first, second], "bbbbbbb"), /^测试的提交：aaaaaaa(?![\s\S]*沿用)/);
    const mixed = table([{ ...first, commit: "bbbbbbb" }, second], "bbbbbbb");
    assert.match(mixed, /^测试的提交：bbbbbbb/);
    assert.match(mixed, /desktop` \| 通过（沿用 aaaaaaa） \| ✅/);
});

test("重新生成测试表时，带上人填过的界面结果", () => {
    const row = (result: string, mark: string) => `| 测试 |\n| 浏览器看界面（模拟数据） | ${result} | ${mark} |\n`;
    assert.deepEqual(filled(row("切档、换节点", "✅")), { result: "切档、换节点", ok: true });
    assert.deepEqual(filled(row("切档（沿用 aaaaaaa）", "✅")), { result: "切档", ok: true });
    assert.equal(filled(row("待填：看过的操作", "待填")), undefined);
    assert.equal(filled(""), undefined);
});

test("从没提交到提交、改写提交，每项测试只在失败或受影响时重跑", t => {
    const dir = mkdtempSync(join(tmpdir(), "verify repo-"));
    t.after(() => rmSync(dir, { recursive: true, force: true }));
    const at = (file: string) => join(dir, file);
    const write = (file: string, text: string) => {
        mkdirSync(dirname(at(file)), { recursive: true });
        writeFileSync(at(file), text);
    };
    const env: NodeJS.ProcessEnv = { ...process.env };
    for (const name of ["IOSWITCH_CHANGED_FILES", "BASE_SHA", "HEAD_SHA"]) delete env[name];
    const git = (...args: string[]) =>
        execFileSync("git", ["-c", "user.name=t", "-c", "user.email=t@t", ...args], {
            cwd: dir,
            encoding: "utf8",
            env,
        }).trim();
    const commit = (...args: string[]) => {
        git("add", "-A");
        git("commit", "-q", "--no-verify", "-m", "x", ...args);
    };

    // 假的验收：记下跑了哪项，target/fail 里写的那项失败
    write(
        "fake.mjs",
        `import { appendFileSync, readFileSync } from "node:fs";
const name = process.argv[2];
appendFileSync("target/ran", name + " ");
const failed = readFileSync("target/fail", "utf8") === name;
console.log(failed ? "通过 1，失败 1，未执行 0" : "通过 2，失败 0，未执行 0");
process.exitCode = failed ? 1 : 0;
`,
    );
    const scripts = { "test:e2e:smoke": "node fake.mjs smoke", "test:e2e:desktop": "node fake.mjs desktop" };
    write("package.json", JSON.stringify({ type: "module", scripts }));
    write(".gitignore", "target\n");
    for (const file of ["verify.ts", "test-plan.ts", "turn.ts"]) {
        write(`scripts/${file}`, "");
        copyFileSync(join(import.meta.dirname, file), at(`scripts/${file}`));
    }
    git("init", "-q", "-b", "main");
    git("config", "core.autocrlf", "false");
    commit();
    git("checkout", "-q", "-b", "work");

    const verify = (status: number, ran: string, args = ["--effect"]) => {
        write("target/ran", "");
        const code = 'process.exitCode = await (await import("./scripts/verify.ts")).verify(process.argv.slice(1));';
        const found = spawnSync(process.execPath, ["--input-type=module", "-e", code, "--", ...args], {
            cwd: dir,
            encoding: "utf8",
            env,
        });
        assert.equal(found.status, status, found.stdout + found.stderr);
        assert.equal(readFileSync(at("target/ran"), "utf8").trim(), ran, found.stdout);
    };
    const tested = () => /^测试的提交：(\w+)/m.exec(readFileSync(at("target/pr-tests.md"), "utf8"))?.[1];

    write(`${tauri}src/tray.rs`, "fn a() {}\n");
    write(`${net}ipcheck.rs`, "fn broken() {}\n");
    write("target/fail", "smoke");
    verify(2, "", []);
    verify(1, "smoke desktop");
    write("target/fail", "");
    write(`${net}ipcheck.rs`, "fn fixed() {}\n");
    verify(0, "smoke");
    assert.ok(!existsSync(at("target/pr-tests.md")), "还没提交，不生成测试表");

    commit();
    verify(0, "");
    assert.equal(tested(), git("rev-parse", "--short", "HEAD"));
    commit("--amend", "--allow-empty", "--date=2020-01-01T00:00:00");
    verify(0, "");
    assert.equal(tested(), git("rev-parse", "--short", "HEAD"));
    write(`${tauri}src/tray.rs`, "fn b() {}\n");
    verify(2, "", []);
    assert.ok(!existsSync(at("target/pr-tests.md")), "还有没跑的，不生成测试表");
    verify(0, "desktop");
});
