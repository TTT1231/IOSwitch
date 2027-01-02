import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { test } from "node:test";

import { kindOf } from "./test-rust.ts";
import { limit, turn } from "./turn.ts";

const windows = { skip: process.platform !== "win32" && "只在 Windows 上用", timeout: 30_000 };

test("成批的和要用户桌面的各等各的名额，按名字跑几个不用等", () => {
    for (const args of [[], ["--profile", "fast"], ["--no-fail-fast"]]) assert.equal(kindOf(args), "rust");
    for (const name of ["windows_terminal", "elevation"]) assert.equal(kindOf([name, "--", "--ignored"]), "screen");
    assert.equal(kindOf(["--", "--ignored", "--skip", "autorun"]), "screen");
    for (const args of [["subscription"], ["browser::", "--no-fail-fast"], ["store_powershell", "--", "--ignored"]]) {
        assert.equal(kindOf(args), undefined, args.join(" "));
    }
});

test("名额跟着 CPU 走，用户的桌面和虚拟机始终只有一个", () => {
    assert.deepEqual([limit("e2e", 16), limit("rust", 16), limit("screen", 16)], [4, 1, 1]);
    assert.deepEqual([limit("e2e", 2), limit("rust", 2), limit("screen", 64), limit("vm", 64)], [1, 1, 1, 1]);
});

test("名额满了才排队，让出或被强制结束后轮到下一个，各类互不影响", windows, async () => {
    const prefix = String.raw`\\.\pipe\ioswitch-test-turn-${process.pid}`;
    const url = JSON.stringify(new URL("turn.ts", import.meta.url).href);
    // 拿到以后像跑测试那样一直占着
    const code = `import { turn } from ${url};
        await turn("e2e", 2, ${JSON.stringify(prefix)});
        console.log("GOT");
        setInterval(() => {}, 1000);`;
    const releases = [await turn("e2e", 2, prefix), await turn("e2e", 2, prefix)];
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
        assert.match(output, /（.+，\d+:\d+:\d+ 开始/, "要说清楚谁占着");
        assert.doesNotMatch(output, /GOT/);
        (await turn("rust", 1, prefix))();
        releases[1]();
        await seen(/GOT/);

        let mine = false;
        const next = turn("e2e", 2, prefix).then(done => {
            mine = true;
            return done;
        });
        await new Promise(resolve => setTimeout(resolve, 1500));
        assert.ok(!mine, "名额占满时不该轮到");
        child.kill();
        (await next)();
    } finally {
        for (const release of releases) release();
        child.kill();
    }
});
