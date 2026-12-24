import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { test } from "node:test";

import { needsTurn } from "./test-rust.ts";
import { turn } from "./turn.ts";

const windows = { skip: process.platform !== "win32" && "只在 Windows 上用", timeout: 30_000 };

test("成批的和要真窗口的用例排队，按名字跑几个不排", () => {
    for (const args of [[], ["--profile", "fast"], ["--no-fail-fast"], ["windows_terminal", "--", "--ignored"]]) {
        assert.ok(needsTurn(args), args.join(" "));
    }
    for (const args of [["subscription"], ["browser::", "--no-fail-fast"]]) assert.ok(!needsTurn(args), args.join(" "));
});

test("一次只轮到一个，让出或被强制结束后轮到下一个", windows, async () => {
    const pipe = String.raw`\\.\pipe\ioswitch-test-turn-${process.pid}`;
    const url = JSON.stringify(new URL("turn.ts", import.meta.url).href);
    // 拿到以后像跑测试那样一直占着
    const code = `import { turn } from ${url};
        await turn(${JSON.stringify(pipe)});
        console.log("GOT");
        setInterval(() => {}, 1000);`;
    const release = await turn(pipe);
    const child = spawn(process.execPath, ["--input-type=module", "-e", code], {
        stdio: ["ignore", "pipe", "inherit"],
    });
    let output = "";
    child.stdout.setEncoding("utf8").on("data", (text: string) => (output += text));
    const seen = async (pattern: RegExp) => {
        while (!pattern.test(output)) await once(child.stdout, "data");
    };
    try {
        await seen(/排队中/);
        assert.doesNotMatch(output, /GOT/);
        release();
        await seen(/GOT/);

        let mine = false;
        const next = turn(pipe).then(done => {
            mine = true;
            return done;
        });
        await new Promise(resolve => setTimeout(resolve, 1500));
        assert.ok(!mine, "别人占着时不该轮到");
        child.kill();
        (await next)();
    } finally {
        release();
        child.kill();
    }
});
