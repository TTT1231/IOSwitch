import assert from "node:assert/strict";
import { test } from "node:test";

import { words, type Notice } from "../apps/ioswitch-desktop/src/notice-text.ts";

test("弹窗的文字和定稿的一致", () => {
    const cases: [Notice, string, string][] = [
        [{ scene: "closed", cause: "exit" }, "应用已全部关闭", "节点的 IP 变了"],
        [{ scene: "closed", cause: "core" }, "应用已全部关闭", "代理程序意外停止"],
        [{ scene: "closed", cause: "fence" }, "应用已全部关闭", "断网保护失效"],
        [{ scene: "closed", cause: "config" }, "应用已全部关闭", "节点配置被改动"],
        [{ scene: "left" }, "有应用没关掉", "请手动关闭终端和应用"],
        [{ scene: "app" }, "Claude 桌面应用已关闭", "Claude 防护失效了"],
        [{ scene: "bare" }, "Claude 防护失效了", "可能会露出真实 IP"],
        [{ scene: "cut" }, "节点连不上", "暂时不能联网"],
        [{ scene: "unfit", platforms: ["Claude"] }, "节点不适合 Claude", "建议换一个节点"],
        [{ scene: "back" }, "节点恢复了", "可以继续用了"],
        [
            { scene: "remote", platform: "Claude", wsl: false },
            "已拦下 Claude 桌面应用的 SSH",
            "它会在那台机器上用真实 IP 登录",
        ],
        [{ scene: "remote", platform: "GPT", wsl: true }, "已拦下 ChatGPT 的 WSL", "它会在 WSL 里用真实 IP 登录"],
    ];
    for (const [notice, title, why] of cases) assert.deepEqual(words(notice), [title, why]);
});

test("几个平台一起不适合时一行写得下", () => {
    const title = (...platforms: ("GPT" | "Claude" | "Gemini")[]) => words({ scene: "unfit", platforms })[0];
    assert.equal(title("Claude", "GPT"), "节点不适合 Claude、GPT");
    assert.equal(title("Claude", "GPT", "Gemini"), "节点不适合现在的账号");
});
