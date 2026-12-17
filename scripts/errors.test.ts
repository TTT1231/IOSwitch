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
