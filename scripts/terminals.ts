// 真实窗口用例要用的终端程序：WezTerm 和 Alacritty 的官方免安装版。
// 版本固定，放在主工作树的 target/terminals，所有工作树共用，不提交。没有就自动下载，核对校验值后才用。
// 升级时改版本、地址和校验值，会下载到新目录。
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, renameSync, rmSync } from "node:fs";
import { dirname, join } from "node:path";

export interface Terminal {
    /** 目录名，带版本 */
    name: string;
    url: string;
    sha256: string;
    /** 用来认出已经备好的程序，桌面端也按这个文件名找 */
    exe: string;
}

const terminals: Terminal[] = [
    {
        name: "wezterm-20240203-110809-5046fc22",
        url: "https://github.com/wezterm/wezterm/releases/download/20240203-110809-5046fc22/WezTerm-windows-20240203-110809-5046fc22.zip",
        sha256: "57e5d03b585303d81e8b8e96d1230362852eb39aca92b3b29c7a42cfb82f9ac4",
        exe: "wezterm-gui.exe",
    },
    {
        name: "alacritty-0.17.0",
        url: "https://github.com/alacritty/alacritty/releases/download/v0.17.0/Alacritty-v0.17.0-portable.exe",
        sha256: "5ad70ddc5c2a2bfe84084a2c4c73558e9360914f035a902d7a69277be7249f1f",
        exe: "alacritty.exe",
    },
];

const system = (file: string) => join(process.env.SystemRoot ?? String.raw`C:\Windows`, "System32", file);

/** 主工作树的目录。在别的工作树里运行也是同一个 */
export function mainRoot(cwd = import.meta.dirname): string {
    const args = ["rev-parse", "--path-format=absolute", "--git-common-dir"];
    const git = execFileSync("git", args, { cwd, encoding: "utf8" }).trim();
    return dirname(git);
}

/** 主工作树的 target/terminals */
export const shared = (cwd?: string) => join(mainRoot(cwd), "target", "terminals");

function download({ name, url, sha256, exe }: Terminal, dir: string) {
    console.log(`正在下载 ${name} 到 ${dir}，只下载一次`);
    mkdirSync(dir, { recursive: true });
    // 先放临时目录，核对并解压完再改名，中断了也不会留下半份
    const temp = mkdtempSync(join(dir, "temp-"));
    try {
        const file = join(temp, "download");
        const limits = ["--connect-timeout", "20", "--speed-limit", "1024", "--speed-time", "30", "--retry", "3"];
        execFileSync(system("curl.exe"), ["-fsSL", ...limits, "-o", file, url], { stdio: "inherit" });
        const actual = createHash("sha256").update(readFileSync(file)).digest("hex");
        if (actual !== sha256) throw new Error(`校验值不对，应为 ${sha256}，实际是 ${actual}`);
        const app = join(temp, "app");
        mkdirSync(app);
        if (url.endsWith(".zip")) {
            // 压缩包里只有一层目录，去掉它
            execFileSync(system("tar.exe"), ["-xf", file, "-C", app, "--strip-components", "1"]);
        } else renameSync(file, join(app, exe));
        // 别的工作树可能刚好先放好了
        if (!existsSync(join(dir, name, exe))) renameSync(app, join(dir, name));
    } catch (error) {
        const reason = error instanceof Error ? error.message : String(error);
        throw new Error(`没能备好 ${name}：${reason}\n可以自己下载 ${url}，把 ${exe} 放到 ${join(dir, name)}`, {
            cause: error,
        });
    } finally {
        rmSync(temp, { recursive: true, force: true, maxRetries: 5 });
    }
}

/** 备好全部终端程序，返回要加进 PATH 的目录。 */
export function prepare(dir = shared(), items = terminals): string[] {
    return items.map(item => {
        if (!existsSync(join(dir, item.name, item.exe))) download(item, dir);
        return join(dir, item.name);
    });
}
