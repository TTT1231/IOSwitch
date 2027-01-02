// 核对要打包的 Mihomo 是不是官方那一份。它不在 git 里，每台电脑自己放，放错了或被换掉都看不出来。
// CI 从官方发布页下载后也跑一次，证明这里的校验值是对的。
import { createHash } from "node:crypto";
import { copyFileSync, existsSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { join } from "node:path";

import { mainRoot } from "./terminals.ts";

const CORE = "apps/ioswitch-desktop/src-tauri/binaries/mihomo-x86_64-pc-windows-msvc.exe";
/** v1.19.36 的 mihomo-windows-amd64-v1.exe */
const SHA256 = "2f36ba5c4168001334f949a3017a6baed7a31dafe106a0d5ac3f492eb1cebcad";

export const official = (program: Buffer) => createHash("sha256").update(program).digest("hex") === SHA256;

/** 这台电脑上现成的官方内核：这个工作树、主工作树、已安装的 IOSwitch 带的。 */
export function findCore(): string | undefined {
    const installed = process.env.LOCALAPPDATA && join(process.env.LOCALAPPDATA, "IOSwitch/mihomo.exe");
    const found = [join(import.meta.dirname, "..", CORE), join(mainRoot(), CORE), installed];
    return found.filter(file => file !== undefined).find(file => existsSync(file) && official(readFileSync(file)));
}

/** 编译桌面端要有这个文件。没有就放一份现成的，连现成的都没有就先放空的，编译完删掉。 */
export async function withCore<T>(work: () => Promise<T>): Promise<T> {
    const target = join(import.meta.dirname, "..", CORE);
    // 空的是上次中途被结束留下的
    if (existsSync(target) && statSync(target).size) return work();
    const core = findCore();
    if (core) copyFileSync(core, target);
    else writeFileSync(target, "");
    try {
        return await work();
    } finally {
        if (!core) rmSync(target, { force: true });
    }
}

if (import.meta.main) {
    let program: Buffer | undefined;
    try {
        program = readFileSync(join(import.meta.dirname, "..", CORE));
    } catch {
        // 下面一起报
    }
    if (!program || !official(program)) {
        console.error(
            `${program ? "不是官方的 Mihomo" : "找不到 Mihomo"}：${CORE}\n按 src-tauri/binaries/README.md 重新放`,
        );
        process.exitCode = 1;
    }
}
