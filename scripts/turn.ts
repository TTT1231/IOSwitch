// 几个工作树同时跑测试时，每一类最多同时跑几份。再多就互相抢 CPU，用例开始超时，重跑反而更慢。
// 每个名额是一个全机唯一的管道，占着就是轮到了。进程结束或被强制结束时系统会收回，不会留下死锁。
import { once } from "node:events";
import { createServer, type Server } from "node:net";
import { availableParallelism, constants, getPriority, setPriority } from "node:os";
import { setTimeout as sleep } from "node:timers/promises";

/** e2e 是真实验收，大部分时间在等网络。rust 是成批的 Rust 测试，一套就能用掉大半 CPU。screen 要用用户的桌面 */
export type Kind = "e2e" | "rust" | "screen";

/** 每一类同时跑几份，按 CPU 的线程数算。用户的桌面只有一个，按键和焦点不能共用 */
export function limit(kind: Kind, threads = availableParallelism()): number {
    if (kind === "screen") return 1;
    return Math.max(1, Math.floor(threads / (kind === "e2e" ? 4 : 16)));
}

/** 用低优先级启动，子进程会继承，启动后马上恢复。编译和打包不排队，这样才不会把正在跑的测试挤到超时。 */
export function low<T>(start: () => T): T {
    const before = getPriority();
    setPriority(constants.priority.PRIORITY_BELOW_NORMAL);
    try {
        return start();
    } finally {
        setPriority(before);
    }
}

/** 占住一个空着的名额，都有人占着就返回 undefined */
async function take(pipes: string[]): Promise<Server | undefined> {
    for (const pipe of pipes) {
        const server = createServer(socket => socket.destroy());
        try {
            server.listen(pipe);
            await once(server, "listening");
            return server;
        } catch (error) {
            if ((error as NodeJS.ErrnoException).code !== "EADDRINUSE") throw error;
        }
    }
    return undefined;
}

/** 等到有名额。返回的函数让给下一个；不调用的话，进程结束时自动让出。 */
export async function turn(
    kind: Kind,
    count = limit(kind),
    prefix = String.raw`\\.\pipe\ioswitch-test-turn`,
): Promise<() => void> {
    const pipes = Array.from({ length: count }, (_, i) => `${prefix}-${kind}-${i}`);
    const started = Date.now();
    for (let waited = false; ; waited = true) {
        const server = await take(pipes);
        if (server) {
            if (waited) console.log(`排了 ${Math.round((Date.now() - started) / 1000)} 秒，开始跑`);
            server.unref();
            return () => void server.close();
        }
        if (!waited) console.log(`\n别的工作树已经在跑 ${count} 份同类测试，排队中。轮到了会自动开始，不用停掉重来`);
        await sleep(1000);
    }
}
