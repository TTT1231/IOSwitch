// 按改动的文件选 CI 不跑的测试。pnpm verify 照着跑，PR 正文检查照着核对。
// CI 只跑命令级别的：静态检查、脚本测试和不开窗口的 Rust 用例，结果看 PR 的检查，不在本机重跑，也不写进 PR。
// 真实验收只测 CI 没法测的：真实节点、检测网站和界面。CI 用模拟线路测得到的，在 CI 加用例，不加进真实验收。
// 真实验收在发布前跑一遍，平时只有改到生成线路、检测出口和窗口的代码才跑其中一段。
import { execFileSync } from "node:child_process";
import { copyFileSync, mkdtempSync, rmSync, statSync, utimesSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

export const browser = "浏览器看界面（模拟数据）";

const tauri = "apps/ioswitch-desktop/src-tauri/";
const net = `${tauri}src/network/`;
const e2e = `${tauri}tests/e2e/`;

/** 按这个顺序跑：快的在前，抢焦点、弹 UAC 和打包放最后。 */
const steps = [
    "pnpm verify:claude-exes",
    "pnpm test:gui",
    "pnpm test:rust store_powershell -- --ignored",
    "pnpm test:rust windows_terminal -- --ignored",
    "pnpm test:rust chatgpt_real -- --ignored",
    "pnpm test:rust antigravity_real -- --ignored",
    "pnpm test:rust agy_real -- --ignored",
    "pnpm test:rust vscode_real -- --ignored",
    "pnpm test:rust claude_real -- --ignored",
    "cargo test --manifest-path crates/ioswitch-terminal/Cargo.toml remote -- --ignored",
    "pnpm test:rust line_ -- --ignored",
    "pnpm test:e2e:web",
    "pnpm test:e2e:rules",
    "pnpm test:e2e:smoke",
    "pnpm test:e2e:desktop",
    "pnpm test:rust elevation -- --ignored",
    "pnpm test:rust real_install -- --ignored",
    "pnpm -C apps/ioswitch-desktop bundle",
    browser,
    "pnpm test:e2e",
] as const;

export type Step = (typeof steps)[number];

/** 完整验收和它包含的几段。按改动只会选到段；整套跑过的，段也算跑过。 */
const full: Step = "pnpm test:e2e";
const parts: Step[] = ["pnpm test:e2e:smoke", "pnpm test:e2e:web"];

/** 发布前全部跑一遍：CI 不跑的都在这里。界面在平时的 PR 里看过，不用再填。 */
export const release = steps.filter(step => step !== browser && !parts.includes(step));

/** 会影响电脑操作的测试，只在 pnpm verify --effect 时跑。写的是跑的时候会怎样。 */
export const intrusive: Partial<Record<Step, string>> = {
    "pnpm test:gui": "开很多浏览器和桌面应用窗口，在单独的桌面里看不到，但电脑会变慢",
    "pnpm test:rust store_powershell -- --ignored": "开终端窗口，在单独的桌面里看不到",
    "pnpm test:rust windows_terminal -- --ignored": "开终端窗口，移动鼠标、发按键，跑的时候不能用电脑",
    "pnpm test:rust chatgpt_real -- --ignored": "打开真的 ChatGPT 窗口",
    "pnpm test:rust antigravity_real -- --ignored": "打开真的 Antigravity 窗口",
    "pnpm test:rust agy_real -- --ignored": "运行真的 agy，会打开登录网页",
    "pnpm test:rust vscode_real -- --ignored": "打开真的 VS Code 窗口",
    "pnpm test:rust claude_real -- --ignored": "打开真的 Claude 和 VS Code 窗口",
    "pnpm test:rust line_ -- --ignored": "占用几分钟 CPU",
    "pnpm test:e2e:web": "用真实节点打开浏览器，没指定线路时用当前激活的档案",
    "pnpm test:e2e:rules": "用真实节点和 ipapi 密钥，没指定线路时用当前激活的档案",
    "pnpm test:e2e:smoke": "用真实节点，没指定线路时用当前激活的档案",
    "pnpm test:e2e:desktop": "用真实节点点一遍界面，没指定线路时用当前激活的档案",
    "pnpm test:rust elevation -- --ignored": "弹管理员确认，要人点「是」",
    "pnpm test:rust real_install -- --ignored":
        "卸载再重装 ChatGPT、Claude、Antigravity 和三个命令行工具，开着的会被关掉，应用里的数据可能丢失，还要点管理员确认",
    "pnpm test:e2e": "用真实节点跑完整验收，没指定线路时用当前激活的档案",
};

const rules: [RegExp, Step[]][] = [
    [/^apps\/ioswitch-desktop\/src\//, [browser]],
    // 终端的窗口、窗口助手、按键和中断
    [
        new RegExp(
            `^apps/ioswitch-cli/src/(?:helper|ctrl)\\.rs$|^${net}(?:terminal|window)\\.rs$|^${tauri}src/terminals\\.rs$|^${tauri}tests/acceptance/windows\\.rs$`,
        ),
        ["pnpm test:rust windows_terminal -- --ignored"],
    ],
    // 打开浏览器和桌面应用窗口的用例，GitHub 的机器太慢，跑不稳
    [
        new RegExp(
            `^${tauri}src/browser/|^${net}(?:browser|desktop)\\.rs$|^${tauri}src/(?:accounts|claude|desktop|links|outside|same)\\.rs$|^crates/ioswitch-terminal/src/(?:cowork|remote|webrtc)\\.rs$|^${tauri}tests/acceptance/(?:antigravity|browser|chatgpt|claude_app|links|quota)\\.rs$`,
        ),
        ["pnpm test:gui"],
    ],
    // 受管终端的作业和断网标记。商店版 PowerShell 和普通 Shell 不一样
    [
        new RegExp(
            `^apps/ioswitch-cli/src/helper\\.rs$|^${net}(?:terminal|process)\\.rs$|^crates/ioswitch-terminal/src/(?:process|fence)\\.rs$`,
        ),
        ["pnpm test:rust store_powershell -- --ignored"],
    ],
    // 核对对方权限
    [
        /^crates\/ioswitch-terminal\/src\/process\.rs$|^apps\/ioswitch-cli\/src\/client\.rs$/,
        ["pnpm test:rust elevation -- --ignored"],
    ],
    // 真的卸载、安装和更新应用
    [new RegExp(`^${tauri}src/(?:downloads|installs)\\.rs$`), ["pnpm test:rust real_install -- --ignored"]],
    // 真的 ChatGPT 和 Antigravity：登录页、停止和外面打开的。test:gui 用 Edge 代替，只测流程
    [
        new RegExp(`^${net}desktop\\.rs$|^${tauri}src/(?:desktop|outside)\\.rs$`),
        ["pnpm test:rust chatgpt_real -- --ignored", "pnpm test:rust antigravity_real -- --ignored"],
    ],
    [new RegExp(`^${tauri}tests/acceptance/chatgpt\\.rs$`), ["pnpm test:rust chatgpt_real -- --ignored"]],
    [
        new RegExp(`^${tauri}src/gemini\\.rs$|^${net}antigravity\\.rs$|^${tauri}tests/acceptance/antigravity\\.rs$`),
        ["pnpm test:rust antigravity_real -- --ignored"],
    ],
    // 真的 agy：参数还认不认，登录网页。CI 没有装，那里用脚本代替
    [
        new RegExp(
            `^${tauri}src/gemini\\.rs$|^${net}antigravity\\.rs$|^${tauri}tests/acceptance/agy\\.rs$|^apps/ioswitch-cli/src/agy\\.rs$|^crates/ioswitch-terminal/src/agy\\.rs$`,
        ),
        ["pnpm test:rust agy_real -- --ignored"],
    ],
    // 真的 VS Code：单独的数据目录和代理参数还认不认。CI 没有装，那里用脚本代替
    [
        new RegExp(
            `^${tauri}tests/acceptance/vscode\\.rs$|^apps/ioswitch-cli/src/vscode\\.rs$|^crates/ioswitch-terminal/src/vscode\\.rs$`,
        ),
        ["pnpm test:rust vscode_real -- --ignored"],
    ],
    // 真的 Claude Code、VS Code 插件和桌面应用：没写进文档的参数还认不认，网页里的链接交给谁。CI 用脚本代替
    [
        new RegExp(
            `^${tauri}src/(?:claude|outside)\\.rs$|^${net}desktop\\.rs$|^${tauri}tests/acceptance/claude_app\\.rs$|^apps/ioswitch-cli/src/(?:claude|vscode)\\.rs$|^crates/ioswitch-terminal/src/(?:claude|vscode)\\.rs$`,
        ),
        ["pnpm test:rust claude_real -- --ignored"],
    ],
    // 管道的创建
    [
        /^crates\/ioswitch-terminal\/src\/pipe\.rs$/,
        ["cargo test --manifest-path crates/ioswitch-terminal/Cargo.toml remote -- --ignored"],
    ],
    // 真实节点的协议和线路，出口和 DNS 检测，验收程序自己
    [
        new RegExp(
            `^${net}(?:config\\.rs|clash\\.rs|base\\.yaml|observe\\.rs|ipcheck\\.rs)$|^${tauri}examples/terminal\\.rs$|^${e2e}(?:clients\\.rs|client\\.ps1|evidence\\.rs|verdict\\.rs|workflow\\.rs)$`,
        ),
        ["pnpm test:e2e:smoke"],
    ],
    // 改了验收自己才跑
    [new RegExp(`^${e2e}web\\.rs$`), ["pnpm test:e2e:web"]],
    [new RegExp(`^${e2e}rules\\.rs$`), ["pnpm test:e2e:rules"]],
    // 窗口、托盘、弹窗、退出、单实例，界面验收代替的任务栏。只同步界面验收里的按钮文字不跑
    [
        new RegExp(
            `^${e2e}(?:fixture|taskbar)\\.rs$|^${tauri}src/(?:tray|lib|main|badge|popup)\\.rs$|^${tauri}(?:tauri\\.conf\\.json|capabilities/)`,
        ),
        ["pnpm test:e2e:desktop"],
    ],
    // 打包配置、内置内核、图标、安装钩子。打包只证明安装包做得出来，不会运行钩子调用的命令，改命令不用打
    [
        new RegExp(`^${tauri}(?:tauri\\.bundle\\.json|tauri\\.conf\\.json|windows/|icons/|build\\.rs)`),
        ["pnpm -C apps/ioswitch-desktop bundle"],
    ],
];

/** CI 跑的命令：静态检查、脚本测试，以及不带 --ignored 的 Rust 测试。 */
export function inCi(command: string): boolean {
    if (/(?:^|\s)--ignored(?:\s|$)/.test(command)) return false;
    return /^pnpm (?:test|lint|typecheck|check:[\w:]+)$|^pnpm test:rust(?:\s|$)|^cargo test(?:\s|$)|^node --test(?:\s|$)/.test(
        command.trim(),
    );
}

function pick(files: string[]): Set<Step> {
    const picked = new Set<Step>();
    for (const file of files.map(f => f.replace(/\\/g, "/"))) {
        for (const [pattern, add] of rules) if (pattern.test(file)) add.forEach(step => picked.add(step));
    }
    return picked;
}

/** 改了这些文件要在本机跑的测试，按执行顺序。 */
export function plan(files: string[]): Step[] {
    const picked = pick(files);
    return steps.filter(step => picked.has(step));
}

/** 测完又改了这些文件，结果作废的测试。有一段作废，完整验收也作废。 */
export function stale(files: string[]): Set<Step> {
    const picked = pick(files);
    if (parts.some(part => picked.has(part))) picked.add(full);
    return picked;
}

/** 测试表里的一行是哪个测试。 */
export const stepOf = (name: string) =>
    steps.find(step => (step === browser ? name.startsWith("浏览器") : name.includes(`\`${step}\``)));

/** 跑通了这一项，等于跑通了哪些。 */
export const covers = (step: Step | undefined): Step[] => (step === full ? [full, ...parts] : step ? [step] : []);

function git(args: string[], env = process.env): string {
    // 出错时由调用方决定怎么办，不直接打印
    return execFileSync("git", args, { encoding: "utf8", env, maxBuffer: 1 << 28, stdio: ["ignore", "pipe", "pipe"] });
}

const lines = (text: string) => text.split(/\r?\n/).filter(Boolean);

/** 一份代码：提交，和它上面的文件内容。没有没提交的改动时，tree 就是这个提交的内容。 */
export interface Code {
    commit: string;
    tree: string;
}

/** 工作区现在的内容，包括没提交的和新加的文件。用临时的索引算，不动暂存区。 */
export function current(): Code {
    const dir = mkdtempSync(join(tmpdir(), "ioswitch-index-"));
    try {
        const env = { ...process.env, GIT_INDEX_FILE: join(dir, "index") };
        const index = git(["rev-parse", "--path-format=absolute", "--git-path", "index"]).trim();
        copyFileSync(index, env.GIT_INDEX_FILE);
        // Git 只细看不早于索引的文件。Linux 上复制品的时间会变新，漏掉和索引在同一秒里改、大小没变的文件
        const second = Math.floor(statSync(index).mtimeMs / 1000);
        utimesSync(env.GIT_INDEX_FILE, second, second);
        git(["add", "-A", "--", ":/"], env);
        return { commit: git(["rev-parse", "HEAD"]).trim(), tree: git(["write-tree"], env).trim() };
    } finally {
        rmSync(dir, { recursive: true, force: true });
    }
}

/** 去掉单元测试和整行的注释。只改这些不影响本机要跑的测试，单元测试由 CI 跑。 */
export function essence(source: string): string {
    return source
        .replace(/\r/g, "")
        .replace(/^#\[cfg\(test\)\]\nmod \w+ \{\n[\s\S]*?^\}$/gm, "")
        .replace(/^\s*\/\/.*\n/gm, "")
        .replace(/\n+/g, "\n");
}

function content(tree: string, file: string): string | undefined {
    try {
        return essence(git(["show", `${tree}:${file}`]));
    } catch {
        return undefined; // 这份代码里没有这个文件
    }
}

const compared = new Map<string, string[]>();

/** 两份内容之间改了哪些文件。改名算两个，不然只看得到新名字。 */
function differ(from: string, to: string): string[] {
    const key = `${from} ${to}`;
    let files = compared.get(key);
    if (!files) {
        files = lines(git(["-c", "core.quotePath=false", "diff", "--name-only", "--no-renames", from, to])).filter(
            file => {
                if (!/\.(?:rs|ts)$/.test(file) || !pick([file]).size) return true;
                const before = content(from, file);
                return before === undefined || before !== content(to, file);
            },
        );
        compared.set(key, files);
    }
    return files;
}

const forks = new Map<string, string>();

/** 分支是从 main 的哪个提交分出来的。CI 用 PR 的目标分支。 */
function fork(commit: string): string {
    let found = forks.get(commit);
    if (!found) {
        let main = process.env.BASE_SHA || "origin/main";
        try {
            git(["rev-parse", "--verify", "--quiet", main]);
        } catch {
            main = "main";
        }
        found = git(["merge-base", main, commit]).trim();
        forks.set(commit, found);
    }
    return found;
}

/** CI 用 PR 的两端比较；本机比较 main 的分叉点和工作区，包括没提交的改动。 */
export function changedFiles(): string[] {
    // 只给脚本测试用，换行分隔
    if (process.env.IOSWITCH_CHANGED_FILES !== undefined) return lines(process.env.IOSWITCH_CHANGED_FILES);
    const { BASE_SHA: base, HEAD_SHA: head } = process.env;
    const { commit, tree } = base && head ? { commit: head, tree: head } : current();
    return differ(fork(commit), tree);
}

/** 测过的提交还在不在分支里。改写过历史的提交 CI 拿不到。 */
export function inBranch(commit: string, head: string): boolean {
    try {
        git(["merge-base", "--is-ancestor", commit, head]);
        return true;
    } catch {
        return false;
    }
}

/**
 * 测完之后又改了哪些文件。合并 main 带进来、这个分支没碰过的不算，它们在自己的 PR 里测过。
 * 测过的内容 Git 已经清掉时返回 undefined，没法比较。
 */
export function changedSince(tested: Code, now: Code): string[] | undefined {
    try {
        const own = new Set([tested, now].flatMap(code => differ(fork(code.commit), code.tree)));
        return differ(tested.tree, now.tree).filter(file => own.has(file));
    } catch {
        return undefined;
    }
}
