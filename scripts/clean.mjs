// 删除构建产物：node_modules、dist、target，带 --del-lock 时连 pnpm-lock.yaml 一起删。
// 只用 Node 内置模块，删掉 node_modules 之后还能再跑。
import { promises as fs } from "node:fs";
import { join } from "node:path";

const SKIP = new Set([".git", ".idea", ".vscode"]);
const targets = new Set(["node_modules", "dist", "target"]);
if (process.argv.includes("--del-lock")) targets.add("pnpm-lock.yaml");

/** Dirent 不跟随符号链接，不会进到 pnpm 软链指向的目录里 */
async function clean(dir) {
    const entries = await fs.readdir(dir, { withFileTypes: true }).catch(() => []);
    await Promise.all(
        entries.map(async entry => {
            if (SKIP.has(entry.name)) return;
            const path = join(dir, entry.name);
            if (targets.has(entry.name)) {
                try {
                    await fs.rm(path, { recursive: true, force: true });
                    console.log(`已删除 ${path}`);
                } catch (error) {
                    console.error(`删除失败 ${path}：${error.message}`);
                }
            } else if (entry.isDirectory()) await clean(path);
        }),
    );
}

const start = Date.now();
console.log(`清理 ${process.cwd()} 里的 ${[...targets].join("、")}`);
await clean(process.cwd());
console.log(`完成，用时 ${((Date.now() - start) / 1000).toFixed(1)} 秒`);
