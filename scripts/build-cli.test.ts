import assert from "node:assert/strict";
import { test } from "node:test";

import { needsRuntime } from "./build-cli.ts";
import { official } from "./check-core.ts";

test("认得出要另外装微软运行库的程序", () => {
    const program = (...names: string[]) => Buffer.from(`MZ\0\xff${names.join("\0")}\0`, "latin1");
    for (const name of ["VCRUNTIME140.dll", "VCRUNTIME140_1.dll", "vcruntime140.dll"]) {
        assert.ok(needsRuntime(program("KERNEL32.dll", name)), name);
    }
    assert.ok(!needsRuntime(program("KERNEL32.dll", "ntdll.dll", "api-ms-win-core-synch-l1-2-0.dll")));
});

test("不是官方的内核不能打包", () => {
    assert.ok(!official(Buffer.from("MZ")));
});
