// 几个工作树轮流跑测试。同时跑会互相拖慢，成批用例偶尔失败，再重跑更慢。
// 占着一个全机唯一的管道就是轮到了，进程结束或被强制结束时系统会收回，不会留下死锁。
import { once } from "node:events";
import { createServer } from "node:net";
import { setTimeout as sleep } from "node:timers/promises";

/** 等到轮到自己。返回的函数让给下一个；不调用的话，进程结束时自动让出。 */
export async function turn(pipe = String.raw`\\.\pipe\ioswitch-test-turn`): Promise<() => void> {
    const started = Date.now();
    for (let waited = false; ; waited = true) {
        const server = createServer(socket => socket.destroy());
        try {
            server.listen(pipe);
            await once(server, "listening");
        } catch (error) {
            if ((error as NodeJS.ErrnoException).code !== "EADDRINUSE") throw error;
            if (!waited) console.log("\n别的工作树正在跑测试，排队中。轮到了会自动开始，不用停掉重来");
            await sleep(1000);
            continue;
        }
        if (waited) console.log(`排了 ${Math.round((Date.now() - started) / 1000)} 秒，开始跑`);
        server.unref();
        return () => void server.close();
    }
}
