import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";
import { createContext, runInContext } from "node:vm";

const page = readFileSync(
    join(import.meta.dirname, "../apps/ioswitch-desktop/src-tauri/src/browser/check.html"),
    "utf8",
);
const code = /<script>([\s\S]*)<\/script>/.exec(page)?.[1] ?? "";

/** 在模拟的浏览器里跑核对页，返回交回的结果。`packets` 回答第几次查本机端口收到的包 */
function check(packets: (count: number) => Promise<string>, limit: number): Promise<{ guarded: boolean | null }> {
    return new Promise(done => {
        let asked = 0;
        const answer = async (path: string, init: { body?: string }) => {
            if (path === "report") done(JSON.parse(init.body ?? ""));
            const text = path === "packets" ? await packets(++asked) : "en";
            return { ok: true, text: async () => text };
        };
        class RTCPeerConnection {
            iceGatheringState = "complete";
            createDataChannel() {}
            createOffer = async () => ({});
            setLocalDescription = async () => {};
            close() {}
        }
        const window: Record<string, unknown> = { RTCPeerConnection, close() {} };
        // 出口检测服务马上回答
        const append = (script: { src: string; onload(): void }) => {
            const name = new URL(script.src).searchParams.get("callback") ?? "";
            (window[name] as (value: unknown) => void)({ ip: "203.0.113.7" });
        };
        const document = { createElement: () => ({ remove() {} }), head: { append } };
        const config = { exit: "https://exit.test/", request: 1000, stun: 1, webrtc: Date.now() + limit };
        const navigator = { languages: ["en"] };
        runInContext(
            code.replace("__CONFIG__", JSON.stringify(config)),
            createContext({
                window,
                document,
                navigator,
                fetch: answer,
                RTCPeerConnection,
                AbortSignal,
                performance,
                setTimeout,
                clearTimeout,
            }),
        );
    });
}

test("本机请求超时一次，接着测 WebRTC 有没有防护", async () => {
    const report = await check(async count => {
        if (count === 1) throw new Error("timeout");
        return "0";
    }, 5000);
    assert.equal(report.guarded, true);
});

test("一直测不成，或者本机端口收到了包，都不算有防护", async () => {
    const broken = await check(async () => {
        throw new Error("timeout");
    }, 300);
    assert.equal(broken.guarded, false);
    const leaked = await check(async count => String(count), 300);
    assert.equal(leaked.guarded, false);
});
