// 在单独的 Windows 桌面里跑测试，打开的窗口用户看不到，也不抢焦点。
import { spawnSync } from "node:child_process";
import { join } from "node:path";

const crate = join(import.meta.dirname, "../crates/aside");
let built = false;

/** 用 Cmd 跑一条命令，返回退出码。CI 上没有人在用电脑，直接跑。 */
export function runAside(command: string, cwd: string, env: NodeJS.ProcessEnv = process.env): number {
    if (process.env.CI) return exec(command, [], cwd, env, true);
    if (!built) {
        const code = exec("cargo", ["build", "--quiet", "--manifest-path", join(crate, "Cargo.toml")], cwd, env);
        if (code !== 0) throw new Error("crates/aside 构建失败");
        built = true;
    }
    return exec(join(crate, "target/debug/aside.exe"), [`cmd.exe /d /s /c "${command}"`], cwd, env);
}

function exec(file: string, args: string[], cwd: string, env: NodeJS.ProcessEnv, shell = false): number {
    const { error, status } = spawnSync(file, args, { cwd, env, shell, stdio: "inherit" });
    if (error) throw error;
    return status ?? 1;
}
