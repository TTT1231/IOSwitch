import assert from "node:assert/strict";
import { test } from "node:test";

import { switchedText } from "../apps/ioswitch-desktop/src/cli.ts";

test("换默认账号后，只说还没换的和要登录的", () => {
    const using = (name: string, terminals: number, vscode: boolean) => ({ name, terminals, vscode });
    const cases: [Parameters<typeof switchedText>[1], string][] = [
        [{ using: [], sign_in: null }, "默认账号已换成 B"],
        [{ using: [], sign_in: "codex" }, "默认账号已换成 B。第一次敲 codex 时要登录"],
        [
            { using: [using("A", 2, true)], sign_in: null },
            "默认账号已换成 B。2 个终端和 VS Code 还在用 A，重新打开后才换",
        ],
        [
            { using: [using("A", 1, false), using("C", 0, true)], sign_in: "agy" },
            "默认账号已换成 B。1 个终端还在用 A，VS Code 还在用 C，重新打开后才换。第一次敲 agy 时要登录",
        ],
    ];
    for (const [switched, text] of cases) assert.equal(switchedText("B", switched), text);
});
