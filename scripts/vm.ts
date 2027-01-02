// 在虚拟机里跑会影响电脑操作的测试：编译、排队、启动、等结果，最后记进 pnpm verify 的结果里。
// pnpm vm 按改动选；pnpm vm gui claude_real 只跑这几组；--all 全部；--list 只列出来。
// 虚拟机只有一台。编译不排队，要用它时才排：先占本机的名额，同时只有一个工作树拿得到；
// 再看虚拟机里有没有没跑完的。上一个会话中途退出时名额会马上让出来，但它的测试还在里面跑。
// 连接方式写在主工作树的 .env.vm 里，不提交。虚拟机要通过 VMware 的共享文件夹看得到仓库。
import { spawn } from "node:child_process";
import { createHash, randomBytes } from "node:crypto";
import {
    copyFileSync,
    cpSync,
    existsSync,
    mkdirSync,
    readdirSync,
    readFileSync,
    realpathSync,
    rmSync,
    symlinkSync,
    unlinkSync,
    writeFileSync,
} from "node:fs";
import { basename, dirname, join, relative, win32 } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";
import { parseArgs, parseEnv } from "node:util";

import { findCore, withCore } from "./check-core.ts";
import { dirty } from "./run-tests.ts";
import { mainRoot, prepare } from "./terminals.ts";
import { changedFiles, current, intrusive, plan, release, type Step } from "./test-plan.ts";
import { submit } from "./test-service.ts";
import { low, turn } from "./turn.ts";
import { keep, pending } from "./verify.ts";

const root = realpathSync.native(join(import.meta.dirname, ".."));
const desktop = "apps/ioswitch-desktop/src-tauri";
const out = join(root, desktop, "target/vm-test");
/** 测试程序里写着编译时的路径，虚拟机里也要有。每个工作树用自己的，几个一起编译不会撞 */
const link = `C:\\ioswitch-${createHash("sha256").update(root.toLowerCase()).digest("hex").slice(0, 8)}`;

/** 这么久没有新结果就不等了。要比最慢的用例的时限长 */
const STALLED = 17 * 60_000;

/** 能在虚拟机里跑的是哪一组。要人点管理员确认的、要真实节点的不行。 */
export function groupOf(step: Step): string | undefined {
    if (step === "pnpm test:gui") return "gui";
    const name = /^pnpm test:rust (\w+) -- --ignored$/.exec(step)?.[1];
    return name && !["elevation", "real_install"].includes(name) ? name : undefined;
}

const all = release.filter(groupOf);

/** 一组用例怎么跑，和 pnpm 跑的时候一样。 */
export function settings(name: string) {
    return {
        name,
        /** 要真的按键和点鼠标，用虚拟机正在显示的桌面 */
        screen: name === "windows_terminal",
        ignored: name !== "gui",
        /** 同时跑几个 */
        most: name === "gui" ? 2 : 1,
        /** 一个用例最多跑几秒 */
        limit: name === "line_" ? 900 : name === "windows_terminal" ? 600 : 300,
    };
}

interface Result {
    total: number;
    passed: number;
    failed: string[];
}

export interface Outcome {
    groups: Map<string, Result>;
    /** 失败的用例和它们的输出 */
    details: string[];
    broken?: string;
    ended: boolean;
}

/** 读虚拟机写回来的结果。第一行不是这次的编号，就是上次留下的。 */
export function readLog(log: string, run: string): Outcome | undefined {
    const lines = log.replace(/^\uFEFF/, "").split(/\r?\n/);
    if (!lines[0].startsWith(`开始 ${run} `)) return undefined;
    const outcome: Outcome = { groups: new Map(), details: [], ended: false };
    let group: Result | undefined;
    for (const line of lines.slice(1)) {
        const [word, ...rest] = line.split(" ");
        if (word === "==") {
            group = { total: Number(rest[1]), passed: 0, failed: [] };
            outcome.groups.set(rest[0], group);
        } else if (word === "通过" && group) group.passed++;
        else if ((word === "失败" || word === "超时") && group) {
            group.failed.push(rest[0]);
            outcome.details.push(line);
        } else if (word === "中断") outcome.broken = rest.join(" ");
        else if (word === "结束") outcome.ended = true;
        else if (line.startsWith("    ") && line.trim()) outcome.details.push(line);
    }
    return outcome;
}

const complete = (result: Result | undefined): result is Result =>
    result !== undefined && result.passed + result.failed.length === result.total;

/** 失败的输出只留用得上的，每个用例最多 25 行。全文在 result.log。 */
export function brief(details: string[]): string[] {
    const noise = /^ +(?:running \d+ test|test result:|failures:|stack backtrace|note: run with|test .* \.\.\. )/;
    let count = 0;
    return details.flatMap(line => {
        if (!line.startsWith(" ")) count = 0;
        else if (noise.test(line) || ++count > 25) return [];
        return [line.slice(0, 300)];
    });
}

interface Host {
    target: string;
    key: string;
}

function host(): Host | undefined {
    const file = join(mainRoot(), ".env.vm");
    const { VM_SSH: target, VM_KEY: key } = existsSync(file) ? parseEnv(readFileSync(file, "utf8")) : {};
    if (target && key) return { target, key };
    console.error(`未执行：没有设置虚拟机。在 ${file} 里写：\nVM_SSH=用户名@虚拟机的地址\nVM_KEY=SSH 私钥的完整路径`);
    return undefined;
}

function run(file: string, args: string[], env: NodeJS.ProcessEnv = process.env, timeout?: number) {
    return new Promise<{ code: number; stdout: string; stderr: string }>((resolve, reject) => {
        const child = low(() => spawn(file, args, { env, timeout, cwd: root, stdio: ["ignore", "pipe", "pipe"] }));
        const output = { stdout: "", stderr: "" };
        for (const name of ["stdout", "stderr"] as const) {
            child[name].setEncoding("utf8").on("data", (text: string) => (output[name] += text));
        }
        child.once("error", reject);
        child.once("close", code => resolve({ code: code ?? 1, ...output }));
    });
}

async function cargo(args: string[], target: string): Promise<string> {
    const { code, stdout, stderr } = await run("cargo", args, {
        ...process.env,
        CARGO_TARGET_DIR: target,
        // 虚拟机里没有装微软的运行库
        CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS: "-C target-feature=+crt-static",
    });
    if (code) throw new Error(`编译失败：cargo ${args[0]}\n${stderr.trimEnd().split("\n").slice(-60).join("\n")}`);
    return stdout;
}

interface Listed {
    "rust-suites": Record<
        string,
        { "binary-path": string; testcases: Record<string, { "filter-match": { status: string } }> }
    >;
}

/** 用例名单由 nextest 按 .config/nextest.toml 给出，不另外写一份。 */
export function listed(json: string): { program: string; tests: string[] } {
    const [suite] = Object.values((JSON.parse(json) as Listed)["rust-suites"]);
    const tests = Object.entries(suite.testcases).filter(([, test]) => test["filter-match"].status === "matches");
    return { program: suite["binary-path"], tests: tests.map(([name]) => name) };
}

/** 编译并放进共享文件夹，返回每组有哪些用例。代码和上次一样就直接用上次的。 */
async function pack(tree: string): Promise<Record<string, string[]>> {
    const stamp = join(out, "packed.json");
    if (existsSync(stamp)) {
        const old = JSON.parse(readFileSync(stamp, "utf8")) as { tree: string; tests: Record<string, string[]> };
        if (old.tree === tree) {
            console.log("代码和上次打包时一样，不重新编译");
            return old.tests;
        }
    }
    const core = findCore();
    if (!core) throw new Error(`找不到官方的 Mihomo，按 ${desktop}/binaries/README.md 放一份`);
    console.log("正在编译");
    const files = join(out, "files");
    rmSync(stamp, { force: true });
    rmSync(files, { recursive: true, force: true, maxRetries: 5 });
    mkdirSync(files, { recursive: true });
    if (!existsSync(link)) symlinkSync(root, link, "junction");
    else if (realpathSync.native(link) !== root) throw new Error(`${link} 已经被别的东西占用`);
    try {
        const crate = `${link}/${desktop}`;
        const target = `${crate}/target/vm`;
        const list = async (name: string) => {
            const args = ["nextest", "list", "--manifest-path", `${crate}/Cargo.toml`, "--test", "acceptance"];
            const which = name === "gui" ? ["--profile", "gui"] : ["--run-ignored", "only", name];
            return listed(await cargo([...args, "--message-format", "json", ...which], target));
        };
        const tests: Record<string, string[]> = {};
        const program = await withCore(async () => {
            const [gui] = await Promise.all([
                list("gui"),
                cargo(["build", "--manifest-path", `${link}/apps/ioswitch-cli/Cargo.toml`], `${target}-cli`),
                cargo(["build", "--manifest-path", `${link}/crates/aside/Cargo.toml`], `${target}-aside`),
            ]);
            // 已经编译好了，剩下的只是列名单
            for (const name of all.map(step => groupOf(step)!)) {
                tests[name] = name === "gui" ? gui.tests : (await list(name)).tests;
                if (!tests[name].length) throw new Error(`${name} 一个用例都没有选到`);
            }
            return gui.program;
        });
        const cli = join(files, "cli/ioswitch.exe");
        mkdirSync(dirname(cli));
        copyFileSync(program, join(files, "acceptance.exe"));
        copyFileSync(`${target}-aside/debug/aside.exe`, join(files, "aside.exe"));
        copyFileSync(`${target}-cli/debug/ioswitch.exe`, cli);
        copyFileSync(core, join(files, "mihomo.exe"));
        const shims = await run(cli, ["__shims", join(files, "cli/ssh")]);
        if (shims.code) throw new Error(`生成 ssh 等程序失败：${shims.stderr}`);
        const node = dirname(realpathSync.native(process.execPath));
        for (const file of ["node.exe", "npm", "npm.cmd", "npm.ps1", "node_modules/npm"]) {
            cpSync(join(node, file), join(files, file), { recursive: true });
        }
        cpSync(join(root, desktop, "tests/support"), join(files, desktop, "tests/support"), { recursive: true });
        for (const dir of prepare()) cpSync(dir, join(files, "terminals", basename(dir)), { recursive: true });
        // 编译的时候又改了代码，说不清测的是哪一份
        if (current().tree !== tree) throw new Error("编译的时候代码又改了，再跑一次");
        writeFileSync(stamp, JSON.stringify({ tree, tests }));
        return tests;
    } finally {
        unlinkSync(link);
    }
}

const clock = () => new Date().toLocaleTimeString("zh-CN", { hour12: false });
const quote = (text: string) => `'${text.replace(/'/g, "''")}'`;

/** 在虚拟机里先找到共享文件夹，再运行里面的 start.ps1。整个脚本太长，放不进命令行。 */
export function finder(tail: string, repository: string, id: string, who: string, check = false): string {
    return `$ProgressPreference = 'SilentlyContinue'
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
$root = '\\\\vmware-host\\Shared Folders'
$tops = @($root) + @(Get-ChildItem $root -Directory -ErrorAction SilentlyContinue | ForEach-Object FullName)
$share = $tops | ForEach-Object { Join-Path $_ ${quote(win32.join(repository, tail))}; Join-Path $_ ${quote(tail)} } | Where-Object { Test-Path -LiteralPath "$_\\start.ps1" } | Select-Object -First 1
if (!$share) { 'FAIL 虚拟机里看不到共享的仓库文件夹'; exit }
& "$share\\start.ps1" -Run ${quote(id)} -Who ${quote(who)}${check ? " -Check" : ""}`;
}

/** 把 start.ps1 和 run.ps1 放进共享文件夹。 */
function share() {
    mkdirSync(out, { recursive: true });
    const scripts = join(import.meta.dirname, "vm");
    for (const file of readdirSync(scripts)) {
        // PowerShell 5.1 没有 BOM 就按系统代码页读，中文会乱
        writeFileSync(join(out, file), `\uFEFF${readFileSync(join(scripts, file), "utf8")}`);
    }
}

/** 让虚拟机开始跑。里面还有没跑完的就等，登录时被断开就重试。
 * check 是编译前先看一眼，锁屏、没开机这些要人处理的马上报，不白编译几分钟。别人正在用、碰巧连不上都不管。 */
async function start({ target, key }: Host, id: string, check = false) {
    const tail = relative(mainRoot(), out).replaceAll("/", "\\");
    if (tail.startsWith("..")) throw new Error("这个工作树不在仓库的文件夹里，虚拟机看不到它");
    const script = finder(tail, basename(mainRoot()), id, `${basename(root)}，${clock()} 开始`, check);
    const encoded = Buffer.from(script, "utf16le").toString("base64");
    const ssh = join(process.env.SystemRoot ?? String.raw`C:\Windows`, String.raw`System32\OpenSSH\ssh.exe`);
    const options = ["BatchMode=yes", "StrictHostKeyChecking=yes", "ConnectTimeout=15"].flatMap(one => ["-o", one]);
    const command = `powershell -NoProfile -ExecutionPolicy Bypass -OutputFormat Text -EncodedCommand ${encoded}`;
    let told = false;
    let resets = 0;
    let silent = 0;
    for (;;) {
        const { stdout, stderr } = await run(ssh, ["-i", key, ...options, target, command], process.env, 180_000);
        const [, word, text] = /^(STARTED|READY|BUSY|FAIL)\b ?(.*?)\r?$/m.exec(stdout) ?? [];
        if (word === "STARTED" || word === "READY" || (check && word === "BUSY")) return;
        if (word === "FAIL") throw new Error(text);
        if (word === "BUSY") {
            if (!told) console.log(`虚拟机里还有没跑完的测试（${text}），等它结束`);
            told = true;
            await sleep(20_000);
            continue;
        }
        // 原因没查到：SSH 有时一登录就被断开，隔一会儿又能连上。关机和地址不对时是超时，多试没用
        const reason = (stderr || stdout).trim().split(/\r?\n/).at(-1) ?? "";
        const reset = /reset|closed/i.test(reason);
        if (check && reset) return;
        if (reset ? ++resets > 10 : ++silent > 2) {
            throw new Error(`连不上虚拟机，看看有没有开机、有没有被挂起：${reason}`);
        }
        console.log(`连接虚拟机失败，稍后重试：${reason}`);
        await sleep(reset ? 45_000 : 5_000);
    }
}

/** 等结果写回来，每跑完一组打印一行。 */
async function wait(id: string): Promise<Outcome> {
    const file = join(out, "result.log");
    const printed = new Set<string>();
    let size = -1;
    let changed = Date.now();
    for (;;) {
        await sleep(3000);
        let log = "";
        try {
            log = readFileSync(file, "utf8");
        } catch {
            // 还没写，或者虚拟机正在写
        }
        const outcome = readLog(log, id);
        for (const [name, result] of outcome?.groups ?? []) {
            if (printed.has(name) || !complete(result)) continue;
            printed.add(name);
            const { passed, failed } = result;
            console.log(`${failed.length ? "❌" : "✅"} ${name}：${passed} 项通过，${failed.length} 项失败`);
        }
        if (outcome?.ended) return outcome;
        if (log.length !== size) {
            size = log.length;
            changed = Date.now();
        } else if (Date.now() - changed > STALLED) {
            throw new Error(
                `虚拟机 ${STALLED / 60_000} 分钟没有新结果，看看它有没有被挂起或者卡住。已有的结果：${file}`,
            );
        }
    }
}

/** 选哪些测试。写了名字就按名字，没写按改动，已经测过还有效的不跑。 */
export function choose(names: string[], everything = false): Step[] {
    if (everything) return all;
    if (!names.length) return pending().filter(groupOf);
    const unknown = names.filter(name => !all.some(step => groupOf(step) === name));
    if (unknown.length) throw new Error(`没有这几组：${unknown.join("、")}。可以选 ${all.map(groupOf).join("、")}`);
    return all.filter(step => names.includes(groupOf(step)!));
}

async function main(args: string[]): Promise<number> {
    const { values, positionals } = parseArgs({
        args,
        options: { all: { type: "boolean" }, list: { type: "boolean" } },
        allowPositionals: true,
    });
    const steps = choose(positionals, values.all);
    // Agent 的终端带着别的代理工具的变量，编译和测试都不算数，转到这个工作树的测试终端里跑
    const forward = steps.length > 0 && !values.list && dirty(process.env).length > 0;
    if (!positionals.length && !values.all && !forward) {
        const left = plan(changedFiles()).filter(step => intrusive[step] && !groupOf(step));
        if (left.length) console.log(`这些虚拟机里跑不了，要另外处理：\n${left.map(step => `- ${step}`).join("\n")}\n`);
    }
    if (!steps.length) {
        console.log("没有要在虚拟机里跑的。要重跑就写上名字，例如 pnpm vm gui");
        return 0;
    }
    if (values.list) {
        console.log(steps.map(step => `${groupOf(step)}\t${step}`).join("\n"));
        return 0;
    }
    const config = host();
    if (!config) return 2;
    if (forward) return submit("pwsh", ["node scripts/vm.ts", ...args].join(" "), root);

    const code = current();
    share();
    await start(config, "check", true);
    const tests = await pack(code.tree);
    const done = await turn("vm");
    try {
        const id = randomBytes(4).toString("hex");
        const groups = steps.map(step => ({ ...settings(groupOf(step)!), tests: tests[groupOf(step)!] }));
        writeFileSync(join(out, "plan.json"), JSON.stringify({ local: link, groups }));
        rmSync(join(out, "shots"), { recursive: true, force: true });
        await start(config, id);
        const count = groups.reduce((sum, group) => sum + group.tests.length, 0);
        console.log(`虚拟机开始跑，${groups.length} 组共 ${count} 项`);
        const outcome = await wait(id);

        let bad = outcome.broken !== undefined;
        for (const step of steps) {
            const result = outcome.groups.get(groupOf(step)!);
            if (!complete(result)) {
                bad = true;
                continue;
            }
            const ok = !result.failed.length;
            bad ||= !ok;
            keep(step, { name: `\`${step}\`（虚拟机）`, result: `${result.passed} 项通过`, ok }, code);
        }
        if (outcome.details.length) console.log(`\n${brief(outcome.details).join("\n")}`);
        if (outcome.broken) console.error(`\n没有跑完：${outcome.broken}`);
        console.log(
            bad
                ? `\n全部输出在 ${join(out, "result.log")}，截图在旁边的 shots`
                : "\n全部通过，已记下。提交后运行 pnpm verify 生成测试表",
        );
        return bad ? 1 : 0;
    } finally {
        done();
    }
}

if (import.meta.main) {
    try {
        process.exitCode = await main(process.argv.slice(2));
    } catch (error) {
        console.error(`未执行：${error instanceof Error ? error.message : String(error)}`);
        process.exitCode = 2;
    }
}
