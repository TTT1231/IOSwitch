// 按改动的文件选 CI 不跑的测试。pnpm verify 照着跑，PR 正文检查照着核对。
// 静态检查、脚本测试和全部 Rust 用例（含两个长用例）由 CI 跑，结果看 PR 的检查，不在本机重跑，也不写进 PR。
import { execFileSync } from "node:child_process";

export const browser = "浏览器看界面（模拟数据）";

const tauri = "apps/ioswitch-desktop/src-tauri/";
const net = `${tauri}src/network/`;
const e2e = `${tauri}tests/e2e/`;

/** 按这个顺序跑：快的在前，抢焦点、弹 UAC 和打包放最后。 */
const steps = [
    "pnpm test:rust store_powershell -- --ignored",
    "pnpm test:rust windows_terminal -- --ignored",
    "pnpm test:rust autorun -- --ignored",
    "cargo test --manifest-path crates/ioswitch-terminal/Cargo.toml remote -- --ignored",
    "pnpm test:e2e",
    "pnpm test:e2e:smoke",
    "pnpm test:e2e:subscription",
    "pnpm test:e2e:failure",
    "pnpm test:e2e:doh",
    "pnpm test:e2e:desktop",
    "pnpm test:rust elevation -- --ignored",
    "pnpm -C apps/ioswitch-desktop bundle",
    browser,
] as const;

type Step = (typeof steps)[number];

const rules: [RegExp, Step[]][] = [
    [/^apps\/ioswitch-desktop\/src\//, [browser]],
    // 终端的窗口、窗口助手、按键和中断
    [
        new RegExp(
            `^apps/ioswitch-cli/src/(?:helper|ctrl)\\.rs$|^${net}terminal\\.rs$|^${tauri}src/terminals\\.rs$|^${tauri}tests/acceptance/windows\\.rs$`,
        ),
        ["pnpm test:rust windows_terminal -- --ignored"],
    ],
    // 受管终端的作业。商店版 PowerShell 和普通 Shell 不一样，CI 的机器没有装
    [
        new RegExp(
            `^apps/ioswitch-cli/src/helper\\.rs$|^${net}(?:terminal|process)\\.rs$|^crates/ioswitch-terminal/src/process\\.rs$`,
        ),
        ["pnpm test:rust store_powershell -- --ignored"],
    ],
    // 核对对方权限
    [
        /^crates\/ioswitch-terminal\/src\/process\.rs$|^apps\/ioswitch-cli\/src\/client\.rs$/,
        ["pnpm test:rust elevation -- --ignored"],
    ],
    // Cmd 的启动脚本
    [/^crates\/ioswitch-terminal\/src\/shell\.rs$/, ["pnpm test:rust autorun -- --ignored"]],
    // 管道的创建
    [
        /^crates\/ioswitch-terminal\/src\/pipe\.rs$/,
        ["cargo test --manifest-path crates/ioswitch-terminal/Cargo.toml remote -- --ignored"],
    ],
    // 内核启停、进程管理、档案、节点切换、代理环境、配置生成
    [
        new RegExp(
            `^${net}(?:mod|process|controller|store|config|clash)\\.rs$|^${tauri}src/app\\.rs$|^crates/ioswitch-terminal/src/env\\.rs$|^${tauri}examples/terminal\\.rs$|^${e2e}(?!desktop\\.rs$|ui\\.rs$)`,
        ),
        ["pnpm test:e2e"],
    ],
    // 配置生成、线路规则、DNS
    [
        new RegExp(`^${net}(?:config|clash|base\\.yaml|observe)|^${tauri}examples/doh-check\\.rs$`),
        ["pnpm test:e2e:doh"],
    ],
    [
        new RegExp(`^${net}(?:base\\.yaml|observe\\.rs|ipcheck\\.rs|download\\.rs|subscription\\.rs)$`),
        ["pnpm test:e2e:smoke"],
    ],
    // 订阅下载和更新
    [new RegExp(`^${net}(?:download|subscription)\\.rs$|^${tauri}src/proxies\\.rs$`), ["pnpm test:e2e:subscription"]],
    // 中转、断线和恢复
    [
        new RegExp(`^${net}(?:mod|config|clash)\\.rs$|^${e2e}(?:line\\.rs|simulate\\.rs|relay\\.mjs)$`),
        ["pnpm test:e2e:failure"],
    ],
    // 窗口、托盘、退出、单实例。只同步界面验收里的按钮文字不跑
    [
        new RegExp(`^${tauri}src/(?:tray|lib|main|badge)\\.rs$|^${tauri}(?:tauri\\.conf\\.json|capabilities/)`),
        ["pnpm test:e2e:desktop"],
    ],
    // 打包配置、内置内核、图标、安装钩子，安装时维护 PATH、查旧命令行是否占用
    [
        new RegExp(
            `^${tauri}(?:tauri\\.bundle\\.json|tauri\\.conf\\.json|windows/|icons/|build\\.rs)|^apps/ioswitch-cli/src/(?:path|inuse)\\.rs$`,
        ),
        ["pnpm -C apps/ioswitch-desktop bundle"],
    ],
];

/** CI 跑的命令：静态检查、脚本测试，以及不带 --ignored 的 Rust 测试。 */
export function inCi(command: string): boolean {
    if (/(?:^|\s)--ignored(?:\s|$)/.test(command)) return false;
    return /^pnpm (?:test|lint|typecheck|check:[\w:]+)$|^pnpm test:rust(?::fast)?(?:\s|$)|^cargo test(?:\s|$)|^node --test(?:\s|$)/.test(
        command.trim(),
    );
}

/** 改了这些文件要在本机跑的测试，按执行顺序。 */
export function plan(files: string[]): Step[] {
    const picked = new Set<Step>();
    for (const file of files.map(f => f.replace(/\\/g, "/"))) {
        for (const [pattern, add] of rules) if (pattern.test(file)) add.forEach(step => picked.add(step));
    }
    // 完整验收已经包含冒烟
    if (picked.has("pnpm test:e2e")) picked.delete("pnpm test:e2e:smoke");
    return steps.filter(step => picked.has(step));
}

function git(...args: string[]): string {
    return execFileSync("git", args, { encoding: "utf8" });
}

const lines = (text: string) => text.split(/\r?\n/).filter(Boolean);

/** CI 用 PR 的两端比较；本机比较 main 的分叉点和工作区，包括没提交的改动。 */
export function changedFiles(): string[] {
    // 只给脚本测试用，换行分隔
    if (process.env.IOSWITCH_CHANGED_FILES !== undefined) return lines(process.env.IOSWITCH_CHANGED_FILES);
    const { BASE_SHA: base, HEAD_SHA: head } = process.env;
    if (base && head) return lines(git("diff", "--name-only", `${base}...${head}`));
    let main = "origin/main";
    try {
        git("rev-parse", "--verify", "--quiet", main);
    } catch {
        main = "main";
    }
    const fork = git("merge-base", main, "HEAD").trim();
    return [
        ...new Set([
            ...lines(git("diff", "--name-only", fork)),
            ...lines(git("ls-files", "--others", "--exclude-standard")),
        ]),
    ];
}
