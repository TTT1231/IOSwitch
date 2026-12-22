import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";

import { needsNode, plainError } from "../apps/ioswitch-desktop/src/errors.ts";

const backend = join(import.meta.dirname, "../apps/ioswitch-desktop/src-tauri/src");
const prefixes: Record<string, string> = {
    Config: "配置无效：",
    Core: "内核启动失败：",
    Exit: "出口核对失败：",
    App: "应用启动失败：",
    Command: "",
};

/** 后端源码里用 Error::… 返回的报错，拼上 Display 加的前缀，参数用“某”代替 */
function backendErrors(): string[] {
    return readdirSync(backend, { recursive: true, encoding: "utf8" })
        .filter(file => file.endsWith(".rs"))
        .flatMap(file => {
            const source = readFileSync(join(backend, file), "utf8").split(/#\[cfg\(test\)\]\s*mod /)[0] ?? "";
            const pattern = /Error::(Config|Core|Exit|App|Command)\(\s*(?:format!\(\s*)?"([^"\n]*)"/g;
            return [...source.matchAll(pattern)].map(
                ([, kind = "", text = ""]) => prefixes[kind] + text.replace(/\{[^}]*\}/g, "某"),
            );
        })
        .filter(text => /\p{Script=Han}/u.test(text));
}

test("后端报错不把内部用语显示给用户", () => {
    const errors = backendErrors();
    assert.ok(errors.length > 40, `只找到 ${errors.length} 条报错，提取规则可能已经失效`);
    const jargon = /内核|出口|核对|受管|绑定|管理接口|配置无效|校验|底稿|监听/;
    const leaked = errors.filter(error => jargon.test(plainError(error)));
    assert.deepEqual(leaked, [], "在 errors.ts 里给这些报错加上看得懂的说法");
});

test("能换节点解决的报错给出换节点", () => {
    for (const error of [
        "出口核对失败：无法通过档案线路访问检测服务：首次尝试：io: unexpected end of file；重试：timeout: global",
        "出口核对失败：期望 1.1.1.1，实际 2.2.2.2",
        "出口从 1.1.1.1 变成 2.2.2.2，已停止受管应用",
        "配置无效：找不到节点“香港 01”",
    ]) {
        assert.ok(needsNode(error), error);
    }
    assert.equal(needsNode("内核启动失败：端口 7890 已被其他程序占用"), false);
    assert.equal(needsNode(null), false);
});

test("保留端口、节点名这些有用的信息，看得懂的报错不改", () => {
    assert.match(plainError("内核启动失败：端口 7890 已被其他程序占用"), /7890/);
    assert.match(plainError("配置无效：找不到节点“香港 01”"), /“香港 01”/);
    assert.equal(plainError("档案“工作”已存在，换个名字"), "档案“工作”已存在，换个名字");
    assert.doesNotMatch(plainError("TypeError: x is undefined"), /TypeError/);
});

test("受管终端打不开时说清楚原因和下一步", () => {
    const cases: [string, RegExp][] = [
        [
            "应用启动失败：商店版 PowerShell 在这里不能用。请在设置里换成系统自带的 PowerShell，或独立安装、解压的 PowerShell 7（pwsh.exe）。",
            /^商店版 PowerShell 在这里不能用。请在设置里换成系统自带的 PowerShell/,
        ],
        ["应用启动失败：PowerShell 7：缺少 ioswitch.exe，请重新安装 IOSwitch", /重新安装 IOSwitch/],
        ["应用启动失败：档案已停止或切换，终端没有打开，请重试", /档案已停止或切换/],
        ["应用启动失败：Git Bash：启动脚本执行太久，终端没有打开", /启动脚本执行太久/],
        ["应用启动失败：Git Bash：终端在启动脚本执行完之前退出了", /启动脚本执行完之前退出/],
        ["应用启动失败：代理设置冲突，未能连接。请检查启动脚本和代理设置后重试", /代理设置冲突/],
        ["应用启动失败：Cmd：无法接管终端窗口：进程没有进入作业", /换一种窗口/],
        ["应用启动失败：Cmd：没有等到终端打开", /换一种窗口/],
    ];
    for (const [error, expected] of cases) {
        const shown = plainError(error);
        assert.match(shown, expected, error);
        assert.doesNotMatch(shown, /作业|接管|受管/, error);
    }
});
