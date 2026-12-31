// 核对要打包的 Mihomo 是不是官方那一份。它不在 git 里，每台电脑自己放，放错了或被换掉都看不出来。
// CI 从官方发布页下载后也跑一次，证明这里的校验值是对的。
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { join } from "node:path";

const CORE = "apps/ioswitch-desktop/src-tauri/binaries/mihomo-x86_64-pc-windows-msvc.exe";
/** v1.19.36 的 mihomo-windows-amd64-v1.exe */
const SHA256 = "2f36ba5c4168001334f949a3017a6baed7a31dafe106a0d5ac3f492eb1cebcad";

export const official = (program: Buffer) => createHash("sha256").update(program).digest("hex") === SHA256;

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
