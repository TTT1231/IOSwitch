// 构建 ioswitch.exe，放到桌面程序旁边的 cli 子目录：桌面端按这个位置找窗口助手和检查程序。
// 子目录里的 ssh 是终端用的 ssh、scp、sftp 和 curl，claude、codex 和 agy 用来让它们用默认账号的数据，code 用来单独开一个 VS Code，powershell 是让 Windows PowerShell 5.1 走代理的模块，都由 ioswitch.exe 自己生成。
// 参数是桌面产物所在的目录名，默认 debug；release 时用发布构建，供安装包打包
import { spawn, spawnSync } from "node:child_process";
import { once } from "node:events";
import { copyFileSync, mkdirSync, readFileSync } from "node:fs";
import { join } from "node:path";

const root = join(import.meta.dirname, "..");
const cliCrate = join(root, "apps/ioswitch-cli");
const desktop = join(root, "apps/ioswitch-desktop/src-tauri");
/** 把微软的运行库编译进去。Tauri 只管桌面程序，ioswitch.exe 要自己加 */
const STATIC = 'target.x86_64-pc-windows-msvc.rustflags=["-C","target-feature=+crt-static"]';

/** 要另外装微软运行库才能启动。全新的电脑上没有，安装程序第一步就用 ioswitch.exe，会装不上 */
export const needsRuntime = (program: Buffer) => /VCRUNTIME\d+(?:_\d+)?\.dll/i.test(program.toString("latin1"));

/** 返回 cli 子目录里的 ioswitch.exe，旁边有它要用的 ssh 和 claude。失败时返回 undefined */
export async function buildCli(layout = "debug"): Promise<string | undefined> {
    const release = layout === "release";
    const args = ["build", "--manifest-path", join(cliCrate, "Cargo.toml")];
    if (release) args.push("--release", "--config", STATIC);
    const [status] = await once(spawn("cargo", args, { cwd: root, stdio: "inherit" }), "close");
    if (status !== 0) return undefined;
    const built = join(cliCrate, "target", release ? "release" : "debug", "ioswitch.exe");
    if (release && needsRuntime(readFileSync(built))) {
        console.error("ioswitch.exe 要另外装 VCRUNTIME140.dll 才能启动，检查有没有设 RUSTFLAGS");
        return undefined;
    }
    const target = join(desktop, "target", layout, "cli");
    mkdirSync(target, { recursive: true });
    const cli = join(target, "ioswitch.exe");
    copyFileSync(built, cli);
    const shims = spawnSync(built, ["__shims", join(target, "ssh")], { stdio: "inherit" });
    if (shims.error) throw shims.error;
    return shims.status === 0 ? cli : undefined;
}

if (import.meta.main && !(await buildCli(process.argv[2]))) {
    console.error("ioswitch.exe 构建失败");
    process.exitCode = 1;
}
