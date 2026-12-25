import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

const script = fileURLToPath(new URL("./check-pr.ts", import.meta.url));
const sha = "4e01e78a1b2c3d4e5f60718293a4b5c6d7e8f901";
const head = "| 测试 | 运行结果 | 符合预期 |\n| --- | --- | --- |";
const e2e = "| `pnpm test:e2e`（模拟线路） | 49 项通过、0 失败、0 未执行 | ✅ |";
// 改了内核配置：要跑切换、冒烟、断线和 DoH。整套完整验收包含前两段
const config = "apps/ioswitch-desktop/src-tauri/src/network/config.rs";
const rows = [
    e2e,
    "| `pnpm test:e2e:failure`（模拟线路） | 9 项通过、0 失败、0 未执行 | ✅ |",
    "| `pnpm test:e2e:doh` | 通过 | ✅ |",
];

function run(body: string | undefined, changed: string, ...args: string[]) {
    const env: NodeJS.ProcessEnv = { ...process.env, HEAD_SHA: sha, IOSWITCH_CHANGED_FILES: changed };
    delete env.PR_BODY;
    if (body !== undefined) env.PR_BODY = body;
    const result = spawnSync(process.execPath, [script, ...args], { encoding: "utf8", env });
    if (result.error) throw result.error;
    return result;
}

function check(status: number, body: string, message?: string, changed = config) {
    const result = run(body, changed);
    assert.equal(result.status, status, result.stderr || body);
    if (message) assert.match(result.stderr, new RegExp(message));
}

const pr = (...section: string[]) =>
    `## 改动\n\n- 修复下载超时\n\n## 测试\n\n测试的提交：${sha.slice(0, 7)}，Windows 10。\n\n${section.join("\n")}\n`;

test("只需要 CI 测试的改动不用写测试小节", () => {
    check(0, "## 改动\n\n- 补充文档\n", undefined, "docs/desktop/not-do.md\nscripts/check-pr.ts");
    check(0, "## 改动\n\n- 调整测速\n", undefined, "apps/ioswitch-desktop/src-tauri/src/network/latency.rs");
});

test("要在本机跑的测试缺了测试小节时，列出要跑什么", () => {
    check(
        1,
        "## 改动\n\n- 改配置\n",
        "按改动要在本机跑：pnpm test:e2e:switch、pnpm test:e2e:smoke、pnpm test:e2e:failure、pnpm test:e2e:doh。",
    );
    check(1, "## 改动\n\n- 改界面\n", "浏览器看界面", "apps/ioswitch-desktop/src/main.ts");
});

test("接受三列测试表，前后可以有其他小节和 Claude Code 署名", () => {
    check(0, pr(head, ...rows));
    check(0, `${pr(head, "| `pnpm test:e2e:doh` | 第一次超时 | ❌ |", ...rows)}\n## 备注\n\n随便写\n`);
    check(
        0,
        `${pr(head, ...rows).replace(/\n/g, "\r\n")}\r\n🤖 Generated with [Claude Code](https://claude.com/claude-code)\r\n`,
    );
});

test("CI 跑的测试不写进表", () => {
    for (const row of [
        "| `pnpm check:ci:static` | 通过 | ✅ |",
        "| `pnpm test` | 12 项通过 | ✅ |",
        "| `pnpm test:rust`（本机模拟） | 240 项通过 | ✅ |",
        "| `pnpm test:rust line_` | 2 项通过 | ✅ |",
        "| `cargo test --manifest-path apps/ioswitch-cli/Cargo.toml` | 32 项通过 | ✅ |",
        "| CI：title、static & unit、desktop rust | 全部通过 | ✅ |",
    ]) {
        check(1, pr(head, ...rows, row), "CI 跑的测试");
    }
    check(0, pr(head, ...rows, "| `pnpm test:rust windows_terminal -- --ignored` | 4 项通过 | ✅ |"));
});

test("测试小节重复、为空或没写测试的提交都拒绝", () => {
    check(1, `${pr(head, ...rows)}\n## 测试\n\n${head}\n${e2e}\n`, "只能有一个");
    check(1, `${pr()}\n## 备注\n`, "没有测试结果表");
    check(1, `## 测试\n\n${head}\n${e2e}\n`, "测试的提交");
});

test("测试的提交要写对，而且在分支里", () => {
    check(0, pr(head, ...rows).replace(sha.slice(0, 7), sha));
    check(1, pr(head, ...rows).replace(sha.slice(0, 7), "903048e"), "不在这个分支里");
    check(1, pr(head, ...rows).replace(sha.slice(0, 7), "4e01e"), "测试的提交");
    check(1, pr(head, ...rows).replace(sha.slice(0, 7), `${sha.slice(0, 7)}0z`), "测试的提交");
});

test("测完只改文档，结果继续有效；改了相关代码要重跑", t => {
    const repo = mkdtempSync(join(tmpdir(), "pr repo-"));
    t.after(() => rmSync(repo, { recursive: true, force: true }));
    const git = (...args: string[]) => execFileSync("git", args, { cwd: repo, encoding: "utf8" }).trim();
    const commit = (file: string, ...options: string[]) => {
        mkdirSync(dirname(join(repo, file)), { recursive: true });
        writeFileSync(join(repo, file), String(Math.random()));
        git("add", "-A");
        git("-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--no-verify", "-m", file, ...options);
        return git("rev-parse", "HEAD");
    };
    git("init", "-q");
    const base = commit("README.md");
    const checkAt = (status: number, tested: string, current: string, table: string[], message?: string) => {
        const env: NodeJS.ProcessEnv = { ...process.env, BASE_SHA: base, HEAD_SHA: current };
        delete env.IOSWITCH_CHANGED_FILES;
        env.PR_BODY = pr(head, ...table).replace(sha.slice(0, 7), tested.slice(0, 7));
        const result = spawnSync(process.execPath, [script], { cwd: repo, encoding: "utf8", env });
        assert.equal(result.status, status, result.stderr);
        if (message) assert.match(result.stderr, new RegExp(message));
    };

    const tested = commit(config);
    const docs = commit("docs/desktop/not-do.md");
    checkAt(0, tested, docs, rows);
    // 只影响冒烟的改动，也让包含冒烟的完整验收作废，不影响 DoH
    const smoke = commit("apps/ioswitch-desktop/src-tauri/src/network/ipcheck.rs");
    checkAt(1, tested, smoke, rows, "`pnpm test:e2e`.*ipcheck\\.rs");
    const reused = rows.slice(1).map(row => row.replace(" | ✅", `（沿用 ${tested.slice(0, 7)}） | ✅`));
    checkAt(0, smoke, smoke, [e2e, ...reused]);
    // 沿用的结果也要核对
    const changed = commit(config);
    checkAt(1, changed, changed, [e2e, ...reused], "`pnpm test:e2e:failure`.*config\\.rs");
    // 改写过的提交 CI 拿不到，本机还留着也不算
    const amended = commit("docs/desktop/not-do.md", "--amend");
    checkAt(1, changed, amended, rows, "不在这个分支里");
});

test("表外的段落和列表都拒绝", () => {
    check(1, pr("在 Windows 10 本机运行：", "", head, ...rows), "表外不写说明");
    check(1, pr("* `pnpm test:e2e`：49 个通过"), "表外不写说明");
    check(1, pr(head, ...rows, "", "界面用模拟数据在浏览器里操作过"), "表外不写说明");
});

test("表头、分隔行、列数和空单元格都要对", () => {
    check(1, pr("| 命令 | 结果 |", "| --- | --- |", "| `pnpm test:e2e` | 通过 |"), "表头");
    check(1, pr("| 测试 | 运行结果 | 符合预期 |", e2e), "表头下面");
    check(1, pr(head), "至少要有一行");
    check(1, pr(head, "| `pnpm test:e2e` | 通过 |"), "3 列");
    check(1, pr(head, "|  | 通过 | ✅ |"), "测试命令");
    check(1, pr(head, "| `pnpm test:e2e` |  | ✅ |"), "运行结果");
});

test("符合预期只能是 ✅ 或 ❌，❌ 放在最前面", () => {
    for (const verdict of ["通过", "待填", "✔", ""]) {
        check(1, pr(head, `| \`pnpm test:e2e\` | 通过 | ${verdict} |`), "✅ 或 ❌");
    }
    check(1, pr(head, ...rows, "| `pnpm test:e2e:smoke` | 2 个失败 | ❌ |"), "最前面");
});

test("按改动核对该跑的测试，只认跑通的行和完整命令", () => {
    const without = (name: string) => rows.filter(row => !row.includes(`\`${name}\``));
    check(1, pr(head, e2e), "pnpm test:e2e:failure、pnpm test:e2e:doh。");
    check(1, pr(head, "| `pnpm test:e2e:doh` | 失败 | ❌ |", ...without("pnpm test:e2e:doh")), "pnpm test:e2e:doh。");
    const smoke = "| `pnpm test:e2e:smoke` | 通过 | ✅ |";
    check(1, pr(head, ...without("pnpm test:e2e"), smoke), "写进表：pnpm test:e2e:switch。");
    check(0, pr(head, ...without("pnpm test:e2e"), smoke, "| `pnpm test:e2e:switch` | 通过 | ✅ |"));
    const ui = "apps/ioswitch-desktop/src/main.ts";
    check(1, pr(head, e2e), "浏览器看界面", ui);
    check(0, pr(head, "| 浏览器看界面（模拟数据） | 切档、换节点 | ✅ |"), undefined, ui);
});

test("从文件读取正文，缺少输入时给出用法", t => {
    const dir = mkdtempSync(join(tmpdir(), "pr body-"));
    t.after(() => rmSync(dir, { recursive: true, force: true }));
    const path = join(dir, "body.md");
    writeFileSync(path, pr(head, ...rows));
    assert.equal(run(undefined, config, "--file", path).status, 0);
    writeFileSync(path, pr("随便写"));
    const failed = run(undefined, config, "--file", path);
    assert.equal(failed.status, 1);
    assert.match(failed.stderr, /\| 测试 \| 运行结果 \| 符合预期 \|/);
    assert.match(run(undefined, config).stderr, /用法/);
});
