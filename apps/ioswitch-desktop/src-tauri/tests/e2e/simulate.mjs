// 没有档案时代替真实线路：两个节点、一个中转和一份 HTTP 订阅，只监听 127.0.0.1。
// 用法：node simulate.mjs <本次验收的临时目录>。配置写到其中的 simulated 目录，就绪后输出一行 ready。
// stdin 收到 counts 时回复两个节点各自转发的连接数。收到 stop 或 stdin 关闭时退出，
// 没收到 stop 就关闭说明验收程序已被中断，由这里删除临时目录。
import { spawnSync } from "node:child_process";
import { mkdirSync, rmSync, writeFileSync } from "node:fs";
import http from "node:http";
import net from "node:net";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { setTimeout } from "node:timers/promises";

const work = process.argv[2];
const owner = process.ppid;
const dir = join(work, "simulated");
const env = process.env;
// 本机可能只能经代理访问外网。地址和凭据只留在内存里，不输出也不写入文件。
const proxy = env.https_proxy || env.http_proxy;
const upstream = proxy ? new URL(proxy) : undefined;
if (upstream && upstream.protocol !== "http:") process.exit(2);

const listen = server =>
    new Promise((ok, no) => {
        server.on("error", no);
        server.listen(0, "127.0.0.1", () => ok(server.address().port));
    });

function pipe(client, remote, head) {
    client.write("HTTP/1.1 200 OK\r\n\r\n");
    if (head.length) remote.write(head);
    client.pipe(remote).pipe(client);
    client.on("close", () => remote.destroy());
    remote.on("close", () => client.destroy());
}

/** 节点的出口。有系统代理就再转一次，否则直连。 */
function dial(target, connected, failed) {
    if (!upstream) {
        const { hostname, port } = new URL(`http://${target}`);
        const remote = net.connect(Number(port || 80), hostname, () => connected(remote));
        remote.on("error", failed);
        return;
    }
    const headers = { host: target };
    if (upstream.username) {
        const user = `${decodeURIComponent(upstream.username)}:${decodeURIComponent(upstream.password)}`;
        headers["proxy-authorization"] = `Basic ${Buffer.from(user).toString("base64")}`;
    }
    http.request({ host: upstream.hostname, port: upstream.port || 80, method: "CONNECT", path: target, headers })
        .on("connect", (reply, remote, head) => {
            remote.on("error", failed);
            if (reply.statusCode !== 200) return failed();
            if (head.length) remote.unshift(head);
            connected(remote);
        })
        .on("response", failed)
        .on("error", failed)
        .end();
}

function connectProxy(open) {
    const server = http.createServer((_, reply) => reply.writeHead(405).end());
    server.on("connect", (request, client, head) => {
        const failed = () => client.destroy();
        client.on("error", failed);
        open(request.url, remote => pipe(client, remote, head), failed);
    });
    return listen(server);
}

const counts = [0, 0];
const ports = await Promise.all(
    counts.map((_, index) =>
        connectProxy((target, connected, failed) => {
            counts[index] += 1;
            dial(target, connected, failed);
        }),
    ),
);
// 中转只通向第一个节点，验收绕过它或连到别处都会失败。
const relay = await connectProxy((target, connected, failed) => {
    if (target !== `127.0.0.1:${ports[0]}`) return failed();
    const remote = net.connect(ports[0], "127.0.0.1", () => connected(remote));
    remote.on("error", failed);
});
const body = `proxies:\n  - {name: 模拟中转, type: http, server: 127.0.0.1, port: ${relay}}\n`;
const subscription = await listen(http.createServer((_, reply) => reply.end(body)));

mkdirSync(dir);
writeFileSync(
    join(dir, "nodes.yaml"),
    `proxies:
  - {name: 模拟节点 1, type: http, server: 127.0.0.1, port: ${ports[0]}}
  - {name: 模拟节点 2, type: http, server: 127.0.0.1, port: ${ports[1]}}
`,
);
writeFileSync(join(dir, "relay.yaml"), body);
writeFileSync(
    join(dir, "subscription.yaml"),
    `proxies:
  - {name: 模拟节点 1, type: http, server: 127.0.0.1, port: ${ports[0]}, dialer-proxy: relay}
proxy-providers:
  sub: {type: http, url: "http://127.0.0.1:${subscription}/", path: ./relay.yaml, interval: 3600, proxy: DIRECT}
proxy-groups:
  - {name: relay, type: select, use: [sub]}
`,
);
console.log("ready");

let stopped = false;
for await (const command of createInterface({ input: process.stdin })) {
    if (command === "stop") {
        stopped = true;
        break;
    }
    console.log(JSON.stringify(counts));
}
if (!stopped) {
    // 内核和终端随验收程序一起结束。正好在启动终端时中断，会剩下一个还没受管的挂起进程。
    const children = `Get-CimInstance Win32_Process -Filter 'ParentProcessId=${owner}' | Where-Object ProcessId -ne ${process.pid}`;
    spawnSync(
        "powershell.exe",
        ["-NoProfile", "-Command", `${children} | ForEach-Object { Stop-Process -Force -Id $_.ProcessId }`],
        {
            stdio: "ignore",
            windowsHide: true,
        },
    );
}
// 文件可能稍后才释放。
for (let left = stopped ? 0 : 100; left > 0; left -= 1) {
    try {
        rmSync(work, { recursive: true, force: true });
        break;
    } catch {
        await setTimeout(100);
    }
}
process.exit();
