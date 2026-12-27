// 构建 ioswitch.exe，放到桌面程序旁边的 cli 子目录：桌面端按这个位置找窗口助手和检查程序。
// 子目录里的 ssh 是终端用的 ssh、scp、sftp 和 curl，claude 用来让 Claude Code 走档案，codex 用来避开商店版 PowerShell，agy 用来让它用默认账号的数据，code 用来单独开一个 VS Code，都由 ioswitch.exe 自己生成。
// 参数是桌面产物所在的目录名，默认 debug；release 时用发布构建，供安装包打包
import { spawn, spawnSync } from "node:child_process";
import { once } from "node:events";
import { copyFileSync, mkdirSync } from "node:fs";
import { join } from "node:path";

const root = join(import.meta.dirname, "..");
const cliCrate = join(root, "apps/ioswitch-cli");
const desktop = join(root, "apps/ioswitch-desktop/src-tauri");

/** 返回 cli 子目录里的 ioswitch.exe，旁边有它要用的 ssh 和 claude。失败时返回 undefined */
export async function buildCli(layout = "debug"): Promise<string | undefined> {
    const release = layout === "release";
    const args = ["build", "--manifest-path", join(cliCrate, "Cargo.toml"), ...(release ? ["--release"] : [])];
    const [status] = await once(spawn("cargo", args, { cwd: root, stdio: "inherit" }), "close");
    if (status !== 0) return undefined;
    const built = join(cliCrate, "target", release ? "release" : "debug", "ioswitch.exe");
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
