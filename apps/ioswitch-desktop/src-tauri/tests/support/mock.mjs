// 验收测试用的本机模拟服务：上游 SOCKS5、出口探测、DoH、系统 DNS 和直连目标。
// 用法：node mock.mjs <证书目录> [内网 IPv4]。启动后在 stdout 输出一行端口 JSON。
import dgram from "node:dgram";
import { readFileSync } from "node:fs";
import http from "node:http";
import https from "node:https";
import net from "node:net";

const [dir, lanIp] = process.argv.slice(2);
const events = { socks: [], doh: [], dns: [], direct: [] };
const mode = { socks: "on", doh: "on", exit: "203.0.113.24" };
const sockets = new Set();

const listen = (server, host = "127.0.0.1") =>
    new Promise((ok, no) => {
        server.on("error", no);
        server.listen(0, host, () => ok(server.address().port));
    });

/** 取出查询域名，并回答一个 A 记录。 */
function answer(query, ip) {
    const labels = [];
    let at = 12;
    while (query[at]) {
        labels.push(query.toString("latin1", at + 1, at + 1 + query[at]));
        at += query[at] + 1;
    }
    const isA = query.readUInt16BE(at + 1) === 1;
    const head = Buffer.from(query.subarray(0, at + 5));
    head.writeUInt16BE(0x8180, 2);
    head.writeUInt16BE(isA ? 1 : 0, 6);
    head.writeUInt32BE(0, 8);
    const record = Buffer.from([0xc0, 12, 0, 1, 0, 1, 0, 0, 0, 1, 0, 4, ...ip.split(".").map(Number)]);
    return { name: labels.join("."), reply: isA ? Buffer.concat([head, record]) : head };
}

const site = http.createServer((req, res) => {
    if (req.url === "/slow") {
        const timer = setInterval(() => res.write("."), 100);
        res.on("close", () => clearInterval(timer));
        return;
    }
    res.end("via-upstream");
});

const tls = https.createServer(
    { key: readFileSync(`${dir}/key.pem`), cert: readFileSync(`${dir}/cert.pem`) },
    async (req, res) => {
        const url = new URL(req.url, "https://mock");
        if (url.pathname === "/ip") return mode.exit === "none" ? req.socket.destroy() : res.end(mode.exit);
        if (url.pathname !== "/dns-query") return res.end("via-upstream");
        const chunks = [];
        for await (const chunk of req) chunks.push(chunk);
        const query = chunks.length ? Buffer.concat(chunks) : Buffer.from(url.searchParams.get("dns"), "base64url");
        const { name, reply } = answer(query, "198.51.100.10");
        events.doh.push(name);
        res.setHeader("content-type", "application/dns-message");
        res.end(reply);
    },
);

const direct = http.createServer((req, res) => {
    events.direct.push(req.headers.host);
    res.end("direct");
});
const direct6 = http.createServer((_, res) => res.end("direct6"));
const lanA = http.createServer((_, res) => res.end("lan"));
const lanB = http.createServer((_, res) => res.end("lan"));

const dns = dgram.createSocket("udp4");
dns.on("message", (message, from) => {
    const { name, reply } = answer(message, "127.0.0.1");
    events.dns.push(name);
    dns.send(reply, from.port, from.address);
});

const ports = {};
const socks = net.createServer(socket => {
    sockets.add(socket);
    socket.on("close", () => sockets.delete(socket)).on("error", () => {});
    if (mode.socks === "off") return socket.destroy();
    let data = Buffer.alloc(0);
    let greeted = false;
    const onData = chunk => {
        data = Buffer.concat([data, chunk]);
        if (!greeted) {
            if (data.length < 2 || data.length < 2 + data[1]) return;
            data = data.subarray(2 + data[1]);
            greeted = true;
            socket.write(Buffer.from([5, 0]));
        }
        if (data.length < 5) return;
        const size = { 1: 4, 3: data[4] + 1, 4: 16 }[data[3]];
        if (data.length < 6 + size) return;
        const raw = data.subarray(4, 4 + size);
        const host =
            data[3] === 3 ? raw.toString("latin1", 1) : data[3] === 1 ? [...raw].join(".") : raw.toString("hex");
        const port = data.readUInt16BE(4 + size);
        const rest = data.subarray(6 + size);
        socket.off("data", onData);
        events.socks.push(`${host}:${port}`);
        if (mode.doh === "off" && (host === "1.1.1.1" || host === "8.8.8.8"))
            return socket.end(Buffer.from([5, 5, 0, 1, 0, 0, 0, 0, 0, 0]));
        const target = net.connect(port === 443 ? ports.tls : ports.site, "127.0.0.1", () => {
            socket.write(Buffer.from([5, 0, 0, 1, 0, 0, 0, 0, 0, 0]));
            target.write(rest);
            socket.pipe(target).pipe(socket);
        });
        target.on("error", () => socket.destroy());
        socket.on("close", () => target.destroy());
    };
    socket.on("data", onData);
});

const control = http.createServer((req, res) => {
    const url = new URL(req.url, "http://mock");
    for (const [key, value] of url.searchParams) mode[key] = value;
    if (mode.socks === "off") for (const socket of sockets) socket.destroy();
    res.end(JSON.stringify(events));
});

await new Promise(ok => dns.bind(0, "127.0.0.1", ok));
ports.dns = dns.address().port;
ports.site = await listen(site);
ports.tls = await listen(tls);
ports.socks = await listen(socks);
ports.direct = await listen(direct);
ports.direct6 = await listen(direct6, "::1");
ports.control = await listen(control);
if (lanIp) {
    ports.lan_a = await listen(lanA, lanIp);
    ports.lan_b = await listen(lanB, lanIp);
}
console.log(JSON.stringify(ports));
