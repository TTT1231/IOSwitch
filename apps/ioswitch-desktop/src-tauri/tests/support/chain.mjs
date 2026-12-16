// 多级子进程链：node → node → node。每一层把自己的 PID 写入文件后保持运行，
// 供验收测试核对 PowerShell 控制台启动的进程树在停止档案后全部退出。
// 用法：node chain.mjs <输出目录> [层级，默认 0]。
import { spawn } from "node:child_process";
import { writeFileSync } from "node:fs";
import { join } from "node:path";

const [dir, raw = "0"] = process.argv.slice(2);
const depth = Number(raw);
writeFileSync(join(dir, `chain-${depth}.pid`), String(process.pid));
if (depth < 2) {
    spawn(process.execPath, [process.argv[1], dir, String(depth + 1)], { stdio: "ignore" });
}
setInterval(() => {}, 1000);
