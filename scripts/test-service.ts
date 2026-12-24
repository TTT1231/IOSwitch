// 给 Agent 用的干净终端。Agent 自己的终端带着别的代理工具的变量，测出来的不算数。
// pnpm test:service 由用户启动一次，是总服务，只负责给提出请求的工作树创建终端，所有工作树共用。
// pnpm test:clean [--shell pwsh|powershell|cmd|bash] <命令> 把命令交给当前工作树的终端跑，没有终端就先请总服务创建，
// 输出和退出码原样传回；不写命令就从标准输入读，多行脚本和带引号的命令用这个。
// pnpm test:service stop 关掉当前工作树的终端，下次用时再创建。空闲久了也会自己关。
// 每次运行都向 Windows 重新要一份登录时的环境，总服务自己从哪里启动、带着什么变量都不影响测试。
import { type ChildProcess, execFileSync, spawn, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, realpathSync } from "node:fs";
import { connect, createServer, type Server, type Socket } from "node:net";
import { tmpdir } from "node:os";
import { basename, dirname, join } from "node:path";
import { createInterface } from "node:readline";
import { text } from "node:stream/consumers";
import { setTimeout as sleep } from "node:timers/promises";

import { dirty } from "./run-tests.ts";

/** 终端空闲多久自己关掉 */
const IDLE = 5 * 60_000;
const root = realpathSync.native(join(import.meta.dirname, ".."));

const named = (kind: string, path: string) =>
    String.raw`\\.\pipe\ioswitch-test-${kind}-${createHash("sha256").update(path.toLowerCase()).digest("hex").slice(0, 16)}`;

const title = (worktree: string) => `IOSwitch 测试 ${basename(worktree)}`;

/** 每个工作树的终端各用一个管道，互不排队。 */
export const terminalPipe = (worktree: string) => named("terminal", worktree);

/** 同一个仓库的所有工作树找到同一个总服务。 */
const hostPipe = () => named("host", repository(root));

const shells = ["pwsh", "powershell", "cmd", "bash"] as const;
type Shell = (typeof shells)[number];

export interface Request {
    shell: Shell;
    command: string;
    cwd: string;
    env: Record<string, string>;
}

type Reply =
    | { type: "waiting"; ahead: number }
    | { type: "output"; stream: "stdout" | "stderr"; data: string }
    | { type: "exit"; code: number }
    | { type: "refused"; reason: string };

/** 线路和内核由发起的一方指定，其他变量一律不带过去。 */
export function forwarded(env: NodeJS.ProcessEnv): Record<string, string> {
    return Object.fromEntries(
        Object.entries(env).filter(
            (entry): entry is [string, string] =>
                entry[1] !== undefined && /^IOSWITCH_(?:E2E_\w+|MIHOMO)$/.test(entry[0]),
        ),
    );
}

/** Git for Windows 自带的 Bash。直接写 bash 会先找到 System32 里 WSL 的那个。 */
function gitBash(env: Record<string, string>): string {
    const git = execFileSync("where.exe", ["git.exe"], { encoding: "utf8", env }).split(/\r?\n/)[0];
    return join(dirname(git), "..", "bin", "bash.exe");
}

/** 不加载用户的配置文件，里面可能设了代理。 */
function launch({ shell, command }: Request, env: Record<string, string>): { file: string; args: string[] } {
    if (shell === "bash") return { file: gitBash(env), args: ["--noprofile", "--norc", "-c", command] };
    if (shell === "cmd") return { file: "cmd.exe", args: ["/d", "/s", "/c", `"${command}"`] };
    // PowerShell 默认只用 0 和 1 退出，外部程序的退出码要自己传出来
    const script = `${command}\n$ok = $?; if ($LASTEXITCODE) { exit $LASTEXITCODE }; if (-not $ok) { exit 1 }`;
    const encoded = Buffer.from(`$ProgressPreference = 'SilentlyContinue'\n${script}`, "utf16le").toString("base64");
    return {
        file: `${shell}.exe`,
        args: ["-NoLogo", "-NoProfile", "-OutputFormat", "Text", "-EncodedCommand", encoded],
    };
}

function powershell(script: string, stdin: "ignore" | "inherit"): string {
    const { SystemRoot = String.raw`C:\Windows`, TEMP, TMP } = process.env;
    return execFileSync(
        join(SystemRoot, String.raw`System32\WindowsPowerShell\v1.0\powershell.exe`),
        ["-NoProfile", "-NonInteractive", "-EncodedCommand", Buffer.from(script, "utf16le").toString("base64")],
        // 从 PowerShell 7 继承的 PSModulePath 会让 5.1 找错模块，只给最少的变量
        // 不改控制台的那次不要出现在窗口里，它会改掉标题
        {
            encoding: "utf8",
            env: { SystemRoot, TEMP, TMP },
            stdio: [stdin, "pipe", "pipe"],
            windowsHide: stdin === "ignore",
        },
    );
}

/** Windows 给新登录的用户准备的环境，和从开始菜单打开的程序一样。 */
export function loginEnv(): Record<string, string> {
    const script = `
$ErrorActionPreference = 'Stop'
Add-Type -Namespace IOSwitch -Name Login -MemberDefinition @'
[DllImport("userenv.dll", SetLastError = true)] public static extern bool CreateEnvironmentBlock(out IntPtr block, IntPtr token, bool inherit);
[DllImport("userenv.dll")] public static extern bool DestroyEnvironmentBlock(IntPtr block);
'@
$block = [IntPtr]::Zero
$token = [Security.Principal.WindowsIdentity]::GetCurrent([Security.Principal.TokenAccessLevels]'Query,Duplicate').Token
if (-not [IOSwitch.Login]::CreateEnvironmentBlock([ref]$block, $token, $false)) { throw 'CreateEnvironmentBlock' }
$text = New-Object Text.StringBuilder
$at = $block
while ($line = [Runtime.InteropServices.Marshal]::PtrToStringUni($at)) {
    [void]$text.Append($line).Append([char]0)
    $at = [IntPtr]::Add($at, ($line.Length + 1) * 2)
}
[void][IOSwitch.Login]::DestroyEnvironmentBlock($block)
[Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($text.ToString()))
`;
    const output = powershell(script, "ignore");
    const env: Record<string, string> = {};
    for (const line of Buffer.from(output.trim(), "base64").toString("utf8").split("\0")) {
        const at = line.indexOf("=", 1);
        if (at > 0) env[line.slice(0, at)] = line.slice(at + 1);
    }
    if (!Object.keys(env).some(name => name.toLowerCase() === "path")) throw new Error("没有读到登录环境");
    return env;
}

function git(cwd: string, ...args: string[]): string {
    const output = execFileSync("git", ["rev-parse", "--path-format=absolute", ...args], {
        cwd,
        encoding: "utf8",
        stdio: ["ignore", "pipe", "ignore"],
    });
    return realpathSync.native(output.trim());
}

/** 工作树可以放在主工作树的目录里，不能只比较路径的开头。 */
const worktreeOf = (cwd: string) => git(cwd, "--show-toplevel");
const repository = (cwd: string) => git(cwd, "--git-common-dir");

function check({ shell, command, cwd }: Request): string | undefined {
    if (!shells.includes(shell)) return `没有这种 Shell：${shell}，可以用 ${shells.join("、")}`;
    if (!command.trim()) return "没有写命令";
    if (shell === "cmd" && /[\r\n]/.test(command.trim())) return "Cmd 一次只能跑一行";
    try {
        if (worktreeOf(cwd) === root) return undefined;
    } catch {
        // 目录不存在或者不是 Git 仓库
    }
    return `这个终端只管 ${root}，不能在 ${cwd} 里跑`;
}

function kill(child: ChildProcess) {
    if (child.pid !== undefined && child.exitCode === null) {
        spawnSync("taskkill", ["/T", "/F", "/PID", String(child.pid)], { stdio: "ignore" });
    }
}

const send = (socket: Socket, reply: Reply) => {
    if (socket.writable) socket.write(`${JSON.stringify(reply)}\n`);
};

/** 命令可能改掉窗口标题和代码页，每次跑之前复原。不是 UTF-8 时 PowerShell 和 Cmd 的中文传回去是乱码。 */
function resetConsole() {
    process.title = title(root);
    const { stdout } = spawnSync("chcp.com", { encoding: "latin1", stdio: ["inherit", "pipe", "ignore"] });
    // 切换会清屏，已经是就不切
    if (!stdout?.includes("65001")) spawnSync("chcp.com", ["65001"], { stdio: ["inherit", "ignore", "ignore"] });
}

/** 跑一条命令。发起的一方断开就结束整个进程树。 */
function run(request: Request, socket: Socket): Promise<number> {
    const env = { ...loginEnv(), ...request.env };
    const { file, args } = launch(request, env);
    return new Promise(resolve => {
        const child = spawn(file, args, {
            cwd: request.cwd,
            env,
            // 和手动在这个终端里敲命令一样，留着控制台输入
            stdio: ["inherit", "pipe", "pipe"],
            windowsVerbatimArguments: request.shell === "cmd",
        });
        const stop = () => kill(child);
        // pnpm 和 Cmd 会一直改窗口标题，改回来才认得出是哪个工作树
        const titled = setInterval(() => (process.title = title(root)), 1000);
        let timer: NodeJS.Timeout | undefined;
        const finish = (code: number) => {
            clearInterval(titled);
            clearTimeout(timer);
            socket.off("close", stop);
            child.stdout.destroy();
            child.stderr.destroy();
            resolve(code);
        };
        socket.once("close", stop);
        for (const stream of ["stdout", "stderr"] as const) {
            child[stream].on("data", (chunk: Buffer) => {
                process[stream].write(chunk);
                send(socket, { type: "output", stream, data: chunk.toString("base64") });
            });
        }
        child.once("error", error => {
            send(socket, {
                type: "output",
                stream: "stderr",
                data: Buffer.from(`${error.message}\n`).toString("base64"),
            });
            finish(1);
        });
        child.once("close", code => finish(code ?? 1));
        // 测试留下的后台进程可能一直占着输出，命令本身结束后不再等它
        child.once("exit", code => (timer = setTimeout(() => finish(code ?? 1), 3000)));
    });
}

/** 一个工作树的终端。一次只跑一条：它们共用编译产物，正在跑的程序换不掉。不同的工作树互不影响。 */
export function serve(pipe = terminalPipe(root), idle = IDLE): Server {
    let ahead = 0;
    let last: Promise<void> = Promise.resolve();
    let timer: NodeJS.Timeout | undefined;
    const sockets = new Set<Socket>();

    /** 没有人连着才开始算空闲。管道先关再退出，这之后来的请求会重新创建终端 */
    function rest() {
        clearTimeout(timer);
        if (!sockets.size) timer = setTimeout(() => server.close(), idle);
    }

    async function handle(socket: Socket, request: Request) {
        if (socket.destroyed) return;
        resetConsole();
        console.log(`\n== ${request.shell}> ${request.command.trim()}\n   ${request.cwd}`);
        let code: number;
        try {
            code = await run(request, socket);
        } catch (error) {
            console.error(error);
            send(socket, { type: "refused", reason: `没能开始：${(error as Error).message}` });
            socket.end();
            return;
        }
        console.log(socket.destroyed ? "\n== 对方断开，已停止" : `\n== 退出码 ${code}`);
        send(socket, { type: "exit", code });
        socket.end();
    }

    /** 断开其他人，正在跑的会跟着结束，等它结束了再关 */
    async function stop(socket: Socket) {
        for (const other of sockets) if (other !== socket) other.destroy();
        await last;
        server.close();
        socket.end();
    }

    const server = createServer(socket => {
        sockets.add(socket);
        clearTimeout(timer);
        socket.once("close", () => {
            sockets.delete(socket);
            if (server.listening) rest();
        });
        socket.on("error", () => socket.destroy());
        firstLine(socket, line => {
            let request: Request;
            let reason: string | undefined;
            try {
                const { stop: stopping, shell, command, cwd, env } = JSON.parse(line) as Request & { stop?: boolean };
                if (stopping) {
                    void stop(socket);
                    return;
                }
                request = { shell, command: String(command), cwd, env: forwarded(env) };
                reason = check(request);
            } catch {
                reason = "看不懂的请求";
            }
            if (reason) {
                send(socket, { type: "refused", reason });
                socket.end();
                return;
            }
            if (ahead) send(socket, { type: "waiting", ahead });
            ahead++;
            last = last.then(() => handle(socket, request)).finally(() => ahead--);
        });
    });
    server.once("close", () => clearTimeout(timer));
    return server.listen(pipe, rest);
}

function firstLine(socket: Socket, then: (line: string) => void) {
    createInterface({ input: socket })
        .on("error", () => {})
        .once("line", then);
}

/** 在新的最小化窗口里打开这个工作树的终端，用的是它自己的代码。 */
function openTerminal(worktree: string) {
    const script = join(worktree, "scripts/test-service.ts");
    // start /min 不抢焦点。起始目录不放在工作树里，空闲时不妨碍删除工作树
    const command = `start "${title(worktree)}" /min /d "${tmpdir()}" "${process.execPath}" "${script}" terminal`;
    const { error, status } = spawnSync("cmd.exe", ["/d", "/s", "/c", `"${command}"`], {
        env: loginEnv(),
        stdio: "ignore",
        windowsVerbatimArguments: true,
    });
    if (error) throw error;
    if (status !== 0) throw new Error(`退出码 ${status}`);
}

/** 总服务。只认自己仓库的工作树，只创建终端，不执行别的。 */
export function host(pipe = hostPipe(), open = openTerminal): Server {
    // 创建终端要经过 Cmd，它会改掉标题，创建完再改回来
    const retitle = () => (process.title = "IOSwitch 总测试服务");
    function create(line: string): string | undefined {
        let worktree = "";
        try {
            worktree = String((JSON.parse(line) as { worktree: string }).worktree);
            if (worktreeOf(worktree) !== worktree || repository(worktree) !== repository(root)) throw new Error();
        } catch {
            return `不是这个仓库的工作树：${worktree}`;
        }
        if (!existsSync(join(worktree, "scripts/test-service.ts")))
            return "这个工作树里还没有测试服务，先更新 main 的代码";
        try {
            open(worktree);
        } catch (error) {
            return `没能创建终端：${(error as Error).message}`;
        }
        retitle();
        console.log(`${new Date().toLocaleTimeString()}  创建终端  ${worktree}`);
        return undefined;
    }
    return createServer(socket => {
        socket.on("error", () => socket.destroy());
        firstLine(socket, line => socket.end(`${JSON.stringify({ error: create(line) })}\n`));
    }).listen(pipe, retitle);
}

/** 连上管道。对方没启动时返回 undefined。 */
function reach(pipe: string): Promise<Socket | undefined> {
    return new Promise((resolve, reject) => {
        const socket = connect(pipe, () => {
            socket.off("error", failed);
            // 之后断开都由 close 处理
            socket.on("error", () => {});
            resolve(socket);
        });
        const failed = (error: NodeJS.ErrnoException) => (error.code === "ENOENT" ? resolve(undefined) : reject(error));
        socket.once("error", failed);
    });
}

/** 请总服务创建终端，等它可以用。 */
async function create(pipe: string, hosted: string): Promise<Socket> {
    const socket = await reach(hosted);
    if (!socket) {
        throw new Error("总测试服务没有启动。请用户在自己的终端里运行 pnpm test:service，启动一次就行，所有工作树共用");
    }
    socket.write(`${JSON.stringify({ worktree: root })}\n`);
    const { error } = JSON.parse((await text(socket)) || '{"error":"总测试服务中途断开"}') as { error?: string };
    if (error) throw new Error(error);
    for (const end = Date.now() + 30_000; Date.now() < end; await sleep(100)) {
        const terminal = await reach(pipe);
        if (terminal) return terminal;
    }
    throw new Error("终端创建后一直没有启动");
}

/** 交给当前工作树的终端跑。没能创建、拒绝或中途断开都算未执行，返回 2。 */
export async function submit(
    shell: string,
    command: string,
    cwd: string,
    pipe = terminalPipe(root),
    hosted?: string,
): Promise<number> {
    let code: number | undefined;
    const lost = (message: string) => {
        console.error(`未执行：${message}`);
        code = 2;
    };
    let socket: Socket;
    try {
        socket = (await reach(pipe)) ?? (await create(pipe, hosted ?? hostPipe()));
    } catch (error) {
        lost((error as Error).message);
        return 2;
    }
    createInterface({ input: socket })
        .on("error", () => {})
        .on("line", line => {
            const reply = JSON.parse(line) as Reply;
            if (reply.type === "output") process[reply.stream].write(Buffer.from(reply.data, "base64"));
            else if (reply.type === "waiting") console.error(`前面还有 ${reply.ahead} 条命令，排队中`);
            else if (reply.type === "refused") lost(reply.reason);
            else code = reply.code;
        });
    socket.write(`${JSON.stringify({ shell, command, cwd, env: forwarded(process.env) })}\n`);
    await new Promise(resolve => socket.once("close", resolve));
    if (code === undefined) lost("终端中途关闭，这次的结果不算");
    return code ?? 2;
}

/** 关掉当前工作树的终端，正在跑的一起结束。本来就没开也算关好了。 */
export async function stop(pipe = terminalPipe(root)): Promise<void> {
    const socket = await reach(pipe);
    if (!socket) return;
    const closed = new Promise(resolve => socket.once("close", resolve));
    socket.resume().write('{"stop":true}\n');
    await closed;
}

/** 控制台窗口里点一下就会进入选择状态，输出写不进去，测试跟着卡住。只改这个窗口。 */
function disableQuickEdit() {
    const script = `
Add-Type -Namespace IOSwitch -Name Console -MemberDefinition @'
[DllImport("kernel32.dll")] public static extern IntPtr GetStdHandle(int id);
[DllImport("kernel32.dll")] public static extern bool GetConsoleMode(IntPtr handle, out uint mode);
[DllImport("kernel32.dll")] public static extern bool SetConsoleMode(IntPtr handle, uint mode);
'@
$handle = [IOSwitch.Console]::GetStdHandle(-10)
$mode = 0
if ([IOSwitch.Console]::GetConsoleMode($handle, [ref]$mode)) {
    [void][IOSwitch.Console]::SetConsoleMode($handle, ($mode -band (-bnot 0x40)) -bor 0x80)
}`;
    powershell(script, "inherit");
}

function start(terminal: boolean) {
    if (process.platform !== "win32") throw new Error("测试服务只能在 Windows 上运行");
    if (terminal ? dirty(process.env).length : process.env.CLAUDECODE) {
        console.error("这是 Claude 的终端，从这里启动测试还是会受干扰。请用户在 VS Code 或自己打开的终端里运行。");
        process.exitCode = 1;
        return;
    }
    if (terminal) {
        disableQuickEdit();
        resetConsole();
    }
    const server = terminal ? serve() : host();
    server.once("listening", () =>
        console.log(
            terminal
                ? `${root} 的测试终端\n空闲 ${IDLE / 60_000} 分钟后自动关闭。`
                : "总测试服务已启动，所有工作树共用，一直开着就行。按 Ctrl+C 停止。",
        ),
    );
    server.once("error", (error: NodeJS.ErrnoException) => {
        // 两条命令同时要求创建时，后开的那个终端直接退出
        const running = error.code === "EADDRINUSE";
        console.error(running ? "已经在别的窗口里运行了。" : error.message);
        process.exitCode = 1;
    });
    if (terminal) server.once("close", () => process.exit());
}

if (import.meta.main) {
    const [mode, ...args] = process.argv.slice(2);
    if (mode === "run") {
        const shell = args[0] === "--shell" ? args.splice(0, 2)[1] : "pwsh";
        const command = args.length ? args.join(" ") : await text(process.stdin);
        process.exitCode = await submit(shell, command, process.cwd());
    } else if (mode === "stop") {
        await stop();
        console.log("这个工作树的测试终端已关闭，下次用时会重新创建。");
    } else if (mode === undefined || mode === "terminal") start(mode === "terminal");
    else {
        console.error(`不认识的参数 ${mode}`);
        process.exitCode = 1;
    }
}
