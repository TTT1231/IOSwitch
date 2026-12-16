// 模拟桌面应用：记录自己和子进程的代理环境，然后保持运行。
import { spawn } from "node:child_process";
import { writeFileSync } from "node:fs";

const [file, child] = process.argv.slice(2);
writeFileSync(child ? `${file}.child.json` : `${file}.json`, JSON.stringify({ pid: process.pid, env: process.env }));
if (!child) spawn(process.execPath, [process.argv[1], file, "child"], { stdio: "ignore" });
setInterval(() => {}, 1000);
