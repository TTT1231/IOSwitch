import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { realpathSync } from "node:fs";
import { connect, type Server } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { text } from "node:stream/consumers";
import { test } from "node:test";
import { setTimeout as sleep } from "node:timers/promises";

import { forwarded, host, loginEnv, serve, stop, submit, terminalPipe } from "./test-service.ts";

const root = realpathSync.native(join(import.meta.dirname, ".."));
const windows = { skip: process.platform !== "win32" && "只在 Windows 上用", timeout: 30_000 };

interface Client {
    child: ReturnType<typeof spawn>;
    closed: Promise<{ code: number | null; output: string }>;
    /** 等输出里出现这段文字，返回匹配结果 */
    until: (pattern: RegExp) => Promise<RegExpExecArray>;
}

const pipeName = () => String.raw`\\.\pipe\ioswitch-test-${process.pid}-${Math.random().toString(36).slice(2)}`;

/** 起一个用独立管道的终端，按真实的客户端提交。客户端带着别的代理工具的变量。 */
async function withService(body: (send: (shell: string, command: string, cwd?: string) => Client) => Promise<void>) {
    const pipe = pipeName();
    const server = serve(pipe);
    await once(server, "listening");
    const clients: Client[] = [];
    try {
        await body((shell, command, cwd = root) => {
            const args = [shell, command, cwd, pipe].map(arg => JSON.stringify(arg)).join(", ");
            const url = JSON.stringify(new URL("test-service.ts", import.meta.url).href);
            const code = `import { submit } from ${url};\nprocess.exitCode = await submit(${args});`;
            const child = spawn(process.execPath, ["--input-type=module", "-e", code], {
                env: {
                    ...process.env,
                    FASWITCH_CONTEXT: "1",
                    http_proxy: "http://127.0.0.1:1",
                    IOSWITCH_E2E_NODE: "🇺🇸 美国 01",
                },
            });
            let output = "";
            for (const stream of [child.stdout, child.stderr]) {
                stream.setEncoding("utf8").on("data", (text: string) => (output += text));
            }
            const client: Client = {
                child,
                closed: once(child, "close").then(([status]) => ({ code: status as number | null, output })),
                until: async pattern => {
                    for (;;) {
                        const match = pattern.exec(output);
                        if (match) return match;
                        assert.equal(child.exitCode, null, output);
                        await sleep(50);
                    }
                },
            };
            clients.push(client);
            return client;
        });
    } finally {
        for (const { child } of clients) child.kill();
        server.close();
    }
}

test("只带上线路和内核的变量", () => {
    const env = {
        IOSWITCH_E2E_NODE: "🇺🇸 1x 美国 01",
        IOSWITCH_MIHOMO: "D:\\mihomo.exe",
        IOSWITCH_CONNECTION: "x",
        IOSWITCH_TICKET: "x",
        FASWITCH_CONTEXT: "1",
        http_proxy: "http://127.0.0.1:1",
        PATH: "x",
    };
    assert.deepEqual(Object.keys(forwarded(env)), ["IOSWITCH_E2E_NODE", "IOSWITCH_MIHOMO"]);
});

test("每个工作树的终端用自己的管道，大小写不同算同一个", () => {
    assert.notEqual(terminalPipe("D:\\ioswitch"), terminalPipe("D:\\ioswitch\\.claude\\worktrees\\a"));
    assert.equal(terminalPipe("D:\\ioswitch"), terminalPipe("d:\\IOSwitch"));
});

test("登录环境里没有当前终端的变量", windows, () => {
    process.env.IOSWITCH_LEAK = "1";
    try {
        const names = Object.keys(loginEnv()).map(name => name.toUpperCase());
        for (const name of ["PATH", "SYSTEMROOT", "USERPROFILE", "LOCALAPPDATA", "TEMP"]) {
            assert.ok(names.includes(name), name);
        }
        assert.ok(!names.includes("IOSWITCH_LEAK"));
    } finally {
        delete process.env.IOSWITCH_LEAK;
    }
});

test("四种 Shell 都是干净的环境，输出和退出码原样传回", windows, async () => {
    const powershell = `
"环境[$env:FASWITCH_CONTEXT][$env:http_proxy]"
node -e 'console.log(process.env.IOSWITCH_E2E_NODE); console.error(\`错误输出\`); process.exit(7)'`;
    const commands = {
        pwsh: powershell,
        powershell,
        cmd: `(if not defined FASWITCH_CONTEXT if not defined http_proxy echo 环境[][])& node -e "console.log(process.env.IOSWITCH_E2E_NODE); console.error('错误输出'); process.exit(7)"`,
        bash: `echo "环境[$FASWITCH_CONTEXT][$http_proxy]"
uname -o
node -e 'console.log(process.env.IOSWITCH_E2E_NODE); console.error("错误输出"); process.exit(7)'`,
    };
    await withService(async send => {
        for (const [shell, command] of Object.entries(commands)) {
            const { code, output } = await send(shell, command).closed;
            assert.equal(code, 7, `${shell}\n${output}`);
            for (const text of ["环境[][]", "🇺🇸 美国 01", "错误输出"]) {
                assert.ok(output.includes(text), `${shell} 没有 ${text}\n${output}`);
            }
            if (shell === "bash") assert.match(output, /Msys/);
        }
        const failed = await send("pwsh", "Get-Item 不存在的文件").closed;
        assert.equal(failed.code, 1, failed.output);
    });
});

test("一次只跑一条，断开就停掉正在跑的", windows, async () => {
    await withService(async send => {
        const first = send("pwsh", `node -e 'console.log(\`开始 \${process.pid}\`); setInterval(() => {}, 1000)'`);
        const pid = Number((await first.until(/开始 (\d+)/))[1]);
        const second = send("cmd", "echo 轮到了");
        await second.until(/排队中/);
        first.child.kill();
        const { code, output } = await second.closed;
        assert.equal(code, 0, output);
        assert.match(output, /轮到了/);
        assert.throws(() => process.kill(pid, 0));
    });
});

test("两个终端同时开，各跑各的", windows, async () => {
    await withService(async a => {
        const slow = a("pwsh", "'开始'; Start-Sleep 20");
        await slow.until(/开始/);
        await withService(async b => {
            const { code, output } = await b("cmd", "echo 不用等").closed;
            assert.equal(code, 0, output);
            assert.doesNotMatch(output, /排队中/);
        });
        assert.equal(slow.child.exitCode, null);
    });
});

test("服务没开、Shell 或目录不对都算未执行", windows, async () => {
    await withService(async send => {
        for (const [client, reason] of [
            [send("zsh", "echo 1"), /没有这种 Shell/],
            [send("pwsh", " "), /没有写命令/],
            [send("cmd", "echo 1\necho 2"), /只能跑一行/],
            [send("pwsh", "echo 1", tmpdir()), /这个终端只管/],
        ] as const) {
            const { code, output } = await client.closed;
            assert.equal(code, 2, output);
            assert.match(output, reason);
        }
    });
    assert.equal(await submit("pwsh", "echo 1", root, pipeName(), pipeName()), 2);
});

test("没有终端就请总服务创建，关掉或空闲后再用时重新创建", windows, async () => {
    const [pipe, hosted] = [pipeName(), pipeName()];
    const opened: string[] = [];
    let terminal: Server | undefined;
    const service = host(hosted, worktree => {
        opened.push(worktree);
        terminal = serve(pipe, 300);
    });
    await once(service, "listening");
    const run = () => submit("cmd", "exit 3", root, pipe, hosted);
    try {
        assert.equal(await run(), 3);
        assert.equal(await run(), 3);
        assert.equal(opened.length, 1, "终端开着时不重复创建");
        await stop(pipe);
        assert.equal(terminal?.listening, false);
        assert.equal(await run(), 3);
        assert.equal(opened.length, 2);
        assert.ok(terminal);
        await once(terminal, "close");
        assert.equal(await run(), 3);
        assert.deepEqual(opened, [root, root, root]);
    } finally {
        await stop(pipe);
        await stop(pipe);
        service.close();
    }
});

test("跑着的时候不算空闲，关掉终端会停掉正在跑的", windows, async () => {
    const pipe = pipeName();
    const idle = serve(pipe, 100);
    const closed = once(idle, "close");
    await once(idle, "listening");
    assert.equal(await submit("pwsh", "Start-Sleep 1; exit 4", root, pipe, pipeName()), 4);
    await closed;
    await once(serve(pipe), "listening");
    const running = submit("pwsh", "Start-Sleep 25", root, pipe, pipeName());
    await sleep(1500);
    await stop(pipe);
    assert.equal(await running, 2);
});

test("总服务只认自己仓库的工作树", windows, async () => {
    const hosted = pipeName();
    const service = host(hosted, () => assert.fail("不该创建"));
    await once(service, "listening");
    try {
        for (const worktree of [tmpdir(), join(root, "scripts"), "Z:\\不存在"]) {
            const socket = connect(hosted);
            socket.write(`${JSON.stringify({ worktree })}\n`);
            assert.match(await text(socket), /不是这个仓库的工作树/);
        }
    } finally {
        service.close();
    }
});
