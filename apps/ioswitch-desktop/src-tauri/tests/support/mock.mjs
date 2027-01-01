// 验收测试用的本机模拟服务：上游 SOCKS5/HTTP、出口探测、DoH、系统 DNS 和直连目标。
// 用法：node mock.mjs <证书目录> [内网 IPv4]。启动后在 stdout 输出一行端口 JSON。
// 控制接口：GET /?key=value 修改 mode 并返回目前收到的事件：
//   airport=<订阅正文>|down|hang、airport_fail=<状态码>|cut（正文照发，cut 在发完声明的长度前断开）、
//   socks=on|off、doh=on|off、doh_off=cf|google|both、doh_keep=on（DoH 响应后不断开）、exit=<IP>|none、exit_failures=<次数>、exit_delay=<毫秒>（出口探测晚这么久才回应）。
// 中转：fail_relay=<编号> 拒绝连接，hang_relay=<编号> 不回应，relay_key=<密码> 换掉 relay_k 的密码。
// 出口和 DNS 检查：check_loc=<网站看到的地区>、check_trace=ok|limit、check_delay=<毫秒>、
//   check_dns=<逗号分开的 DNS 服务器>、check_geo=<IP>=<地区>,…（没列的按 check_loc）、
//   check_more=on|off（browserleaks 和 surfshark 打不开）、
//   check_google=<登录页、服务条款、YouTube 认成的地区，逗号分开，- 是打不开>（没写的按 check_loc）。ipapi.is 的密钥是 bad 时按无效处理。
//   check_asn=<ASN 注册地>、check_score=<IPPure 系数>、check_risk=<逗号分开的风险标记，例如 vpn,tor>。
// 网页版的核对页用 JSONP 问出口：web_exit=<IP> 只改它看到的出口，web_hang=<次数> 不回应，web_drop=<次数> 断开连接。
//   ipapi=hold 暂扣下一次补查，ipapi=release 放行。只有暂扣的那次返回 VPN 标记。
import dgram from "node:dgram";
import { readFileSync } from "node:fs";
import http from "node:http";
import https from "node:https";
import net from "node:net";
import { gzipSync } from "node:zlib";

const [dir, lanIp] = process.argv.slice(2);
const events = {
    socks: [],
    http: [],
    doh: [],
    doh_cf: [],
    doh_google: [],
    dns: [],
    airport_dns: [],
    direct: [],
    subscription: [],
    relay: [],
    routes: [],
    airport: [],
    airport_requests: [],
    exit_failures: 0,
    check: [],
    web_exit: 0,
    claude_requests: [],
};
const mode = {
    socks: "on",
    doh: "on",
    doh_off: "",
    exit: "203.0.113.24",
    exit_failures: "0",
    exit_delay: "0",
    subscription: "a",
    check_loc: "JP",
    check_trace: "ok",
    check_delay: "0",
    check_dns: "198.51.100.53",
    check_geo: "",
    check_more: "on",
    check_google: "",
    check_asn: "JP",
    check_score: "6",
    check_risk: "",
    relay_key: "k1",
    claude_oauth: "ok",
    claude_web: "ok",
};
const sockets = new Set();
let releaseIpapi;
// 关闭某台 DoH 时要连已经建立的隧道一起断开，否则内核可能复用旧连接继续解析。
const dohSockets = new Map();
const tlsOptions = {
    key: readFileSync(`${dir}/key.pem`),
    cert: readFileSync(`${dir}/cert.pem`),
};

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

const dohHandler = resolver => async (req, res) => {
    const url = new URL(req.url, "https://mock");
    if (url.pathname !== "/dns-query") return res.end("via-upstream");
    const chunks = [];
    for await (const chunk of req) chunks.push(chunk);
    const query = chunks.length ? Buffer.concat(chunks) : Buffer.from(url.searchParams.get("dns"), "base64url");
    const { name, reply } = answer(query, "198.51.100.10");
    events.doh.push(name);
    if (resolver) events[resolver].push(name);
    res.setHeader("content-type", "application/dns-message");
    // 每个 DoH 响应后断开连接，避免解析器之间复用隧道掩盖某台机器的故障与重连。
    // doh_keep=on 时保持连接，像真实的 DoH 一样复用同一条隧道
    if (mode.doh_keep !== "on") res.setHeader("connection", "close");
    res.end(reply);
};

/** 出口和 DNS 检查：/trace/<网站>、/dnsdetection/<会话>-<标签>、/json/<IP>、/ippure、
 *  /browserleaks/<标签>、/surfshark/<标签>、/ipapi/<IP>/<密钥>、/rdap/<IP>、/asn/<ASN>、/map/<地址> */
async function ipCheck(url, res) {
    const [, kind, name = ""] = url.pathname.split("/");
    const tagged = ["dnsdetection", "browserleaks", "surfshark"].includes(kind);
    events.check.push(tagged ? `/${kind}/` : url.pathname);
    const geo = Object.fromEntries(mode.check_geo.split(",").map(pair => pair.split("=")));
    const country = ip => geo[ip] ?? mode.check_loc;
    const servers = mode.check_dns.split(",");
    if (kind === "trace") {
        await new Promise(ok => setTimeout(ok, Number(mode.check_delay)));
        if (mode.check_trace === "limit") {
            res.statusCode = 429;
            return res.end();
        }
        return res.end(`fl=1\nip=${mode.exit}\nloc=${mode.check_loc}\n`);
    }
    if (kind === "dnsdetection") {
        const ip = Object.fromEntries(servers.map(server => [server, 1]));
        return res.end(JSON.stringify({ session: name.split("-")[0], ip }));
    }
    if (kind === "ipapi") {
        const key = url.pathname.split("/")[3];
        if (key === "bad") {
            res.statusCode = 403;
            return res.end(JSON.stringify({ error_code: "ERR_FORBIDDEN_INVALID_API_KEY" }));
        }
        const risks = mode.check_risk.split(",");
        const held = mode.ipapi === "hold";
        if (held) {
            mode.ipapi = "";
            events.ipapi = "waiting";
            // 补查线程写回或丢弃结果后才释放独立的 HTTP 客户端。提前断线不能算旧响应晚到。
            res.socket.once("close", () => {
                events.ipapi = res.writableFinished ? "done" : "aborted";
            });
            await new Promise(resolve => {
                releaseIpapi = resolve;
            });
        }
        return res.end(
            JSON.stringify({
                ip: name,
                is_vpn: held || risks.includes("vpn"),
                is_proxy: risks.includes("proxy"),
                is_tor: risks.includes("tor"),
                is_crawler: risks.includes("crawler"),
                is_abuser: risks.includes("abuser"),
                company: { abuser_score: "0.0098 (Elevated)" },
            }),
        );
    }
    if (kind === "ippure") {
        return res.end(
            JSON.stringify({
                ip: mode.exit,
                asn: 64500,
                asOrganization: "Mock ISP",
                countryCode: mode.check_loc,
                city: "Tokyo",
                fraudScore: Number(mode.check_score),
                isResidential: false,
                isBroadcast: false,
            }),
        );
    }
    if (kind === "rdap") {
        // 和真的一样先转给所在地区的登记机构
        if (!url.searchParams.has("moved")) {
            res.statusCode = 303;
            res.setHeader("location", `https://check.test${url.pathname}?moved`);
            return res.end();
        }
        const label = "1-1 Mock\nTokyo";
        const entities = [{ roles: ["registrant"], vcardArray: ["vcard", [["adr", { label }, "text", []]]] }];
        return res.end(
            JSON.stringify({ startAddress: name, endAddress: name, type: "ASSIGNED", country: "JP", entities }),
        );
    }
    if (kind === "asn") {
        const data = { located_resources: [{ location: mode.check_asn }], parameters: { resource: name } };
        return res.end(JSON.stringify({ data }));
    }
    if (kind === "map") return res.end('["spotlit"]');
    if (kind === "google") {
        const pages = ["login", "terms", "youtube"];
        const code = mode.check_google.split(",")[pages.indexOf(name)] || mode.check_loc;
        if (code === "-") {
            res.statusCode = 503;
            return res.end();
        }
        if (name === "youtube") return res.end(`)]}'\n[["yt.sw.adr",null,[[["en","${code}",null,"${mode.exit}"]]]]]`);
        if (name === "terms") {
            const country = { JP: "Japan", US: "United States", TW: "Taiwan" }[code];
            return res.end(`<p><a role="button">Country version:</a> ${country}</p>`);
        }
        // 和真的一样：很大，压缩过，地区在最后
        res.setHeader("content-encoding", "gzip");
        return res.end(
            gzipSync(`${"x".repeat(1_300_000)}<a href="https://accounts.google.com/TOS?loc=${code}&amp;hl=en">`),
        );
    }
    if (kind === "browserleaks" || kind === "surfshark") {
        if (mode.check_more === "off") {
            res.statusCode = 503;
            return res.end();
        }
        const entry = ip =>
            kind === "browserleaks"
                ? [country(ip), "Mock, Tokyo", "Mock DNS"]
                : { CountryCode: country(ip), City: "Osaka", ISP: "Mock DNS" };
        return res.end(JSON.stringify(Object.fromEntries(servers.map(ip => [ip, entry(ip)]))));
    }
    res.end(JSON.stringify({ ip: name, country_code: country(name) }));
}

/** 恢复时间写得很远：桌面端会丢掉已经过去的，写近了到那天用例就失败。 */
function claudeApi(req, url, res) {
    events.claude_requests.push({
        path: url.pathname,
        auth: req.headers.authorization || "",
        beta: req.headers["anthropic-beta"] || "",
        cookie: req.headers.cookie || "",
    });
    res.setHeader("content-type", "application/json");
    if (url.pathname === "/api/oauth/profile") {
        if (["401", "403", "429"].includes(mode.claude_oauth)) {
            res.statusCode = Number(mode.claude_oauth);
            return res.end();
        }
        if (mode.claude_oauth === "free") {
            return res.end(
                JSON.stringify({
                    account: { uuid: "a", email: "free@b.test", has_claude_max: false, has_claude_pro: false },
                    organization: { uuid: "org-a", organization_type: "claude_free" },
                }),
            );
        }
        return res.end(
            JSON.stringify({
                account: { uuid: "a", email: "desktop@b.test", has_claude_max: true, has_claude_pro: false },
                organization: { uuid: "org-a", organization_type: "claude_max" },
            }),
        );
    }
    if (url.pathname === "/api/oauth/usage") {
        const code = { 401: 401, usage_401: 401, 403: 403, usage_403: 403, 429: 429, usage_429: 429 }[
            mode.claude_oauth
        ];
        if (code) {
            res.statusCode = code;
            return res.end();
        }
        if (mode.claude_oauth === "free") return res.end(JSON.stringify({}));
        return res.end(
            JSON.stringify({
                five_hour: { utilization: 28.4, resets_at: "2099-01-01T05:00:00.000000+00:00" },
                seven_day: { utilization: 61.0, resets_at: "2099-01-07T00:00:00.000000+00:00" },
            }),
        );
    }
    if (url.pathname === "/api/account") {
        if (["401", "403", "429"].includes(mode.claude_web)) {
            res.statusCode = Number(mode.claude_web);
            return res.end();
        }
        return res.end(
            JSON.stringify({
                uuid: "a",
                email_address: "web@b.test",
                memberships: [
                    {
                        organization: {
                            uuid: "org-a",
                            organization_type: "claude_pro",
                            capabilities: ["chat", "claude_pro"],
                        },
                    },
                ],
            }),
        );
    }
    if (/^\/api\/organizations\/[^/]+\/usage$/.test(url.pathname)) {
        if (["401", "403", "429"].includes(mode.claude_web)) {
            res.statusCode = Number(mode.claude_web);
            return res.end();
        }
        return res.end(
            JSON.stringify({
                five_hour: { utilization: 42.0, resets_at: "2099-01-01T06:00:00+00:00" },
                seven_day: { utilization: 70.0, resets_at: "2099-01-07T00:00:00+00:00" },
            }),
        );
    }
    res.statusCode = 404;
    return res.end();
}

// 默认 TLS 服务处理出口探测；两台解析器各有独立入口，便于按解析器核对 DoH 走向。
const tls = https.createServer(tlsOptions, async (req, res) => {
    const url = new URL(req.url, "https://mock");
    if (url.pathname.startsWith("/api/")) return claudeApi(req, url, res);
    if (/^\/(trace|dnsdetection|json|browserleaks|surfshark|ipapi|google|rdap|asn|map)\/|^\/ippure$/.test(url.pathname))
        return ipCheck(url, res);
    const callback = url.searchParams.get("callback");
    if (url.pathname === "/ip" && callback) {
        events.web_exit += 1;
        const hang = Number(mode.web_hang || 0);
        if (hang > 0) {
            mode.web_hang = String(hang - 1);
            return;
        }
        const drop = Number(mode.web_drop || 0);
        if (drop > 0) mode.web_drop = String(drop - 1);
        if (drop > 0 || mode.exit === "none") return req.socket.destroy();
        res.setHeader("content-type", "application/javascript");
        return res.end(`${callback}(${JSON.stringify({ ip: mode.web_exit || mode.exit })});`);
    }
    if (url.pathname === "/ip") {
        await new Promise(ok => setTimeout(ok, Number(mode.exit_delay)));
        const remaining = Number(mode.exit_failures || 0);
        if (remaining > 0) {
            mode.exit_failures = String(remaining - 1);
            events.exit_failures += 1;
            return req.socket.destroy();
        }
        return mode.exit === "none" ? req.socket.destroy() : res.end(mode.exit);
    }
    if (url.pathname === "/dns-query") return dohHandler(null)(req, res);
    res.end("via-upstream");
});
const tlsCf = https.createServer(tlsOptions, dohHandler("doh_cf"));
const tlsGoogle = https.createServer(tlsOptions, dohHandler("doh_google"));

const direct = http.createServer((req, res) => {
    events.direct.push(req.headers.host);
    res.end("direct");
});
const direct6 = http.createServer((_, res) => res.end("direct6"));
const lanA = http.createServer((_, res) => res.end("lan"));
const lanB = http.createServer((_, res) => res.end("lan"));

// 系统和机场都能解析出同一地址，分开记录才能发现请求走错了解析器。
async function listenDns(queries) {
    const dns = dgram.createSocket("udp4");
    dns.on("message", (message, from) => {
        const { name, reply } = answer(message, "127.0.0.1");
        queries.push(name);
        dns.send(reply, from.port, from.address);
    });
    await new Promise(ok => dns.bind(0, "127.0.0.1", ok));
    return dns.address().port;
}

// 用中转发往 ISP 的源端口关联两端的同一条连接，区分业务、出口探测和绕过中转的请求。
const relayByPort = new Map();
function record(isp, socket, target) {
    events[isp].push(target);
    events.routes.push({ isp, target, relay: relayByPort.get(socket.remotePort) ?? null });
}

const isDohHost = host => host === "1.1.1.1" || host === "8.8.8.8";
const dohOff = host =>
    mode.doh === "off" ||
    mode.doh_off === "both" ||
    (mode.doh_off === "cf" && host === "1.1.1.1") ||
    (mode.doh_off === "google" && host === "8.8.8.8");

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
        record("socks", socket, `${host}:${port}`);
        if (isDohHost(host) && dohOff(host)) return socket.end(Buffer.from([5, 5, 0, 1, 0, 0, 0, 0, 0, 0]));
        if (isDohHost(host)) {
            dohSockets.set(socket, host);
            socket.on("close", () => dohSockets.delete(socket));
        }
        const targetPort =
            host === "subscription.test" && port === ports.subscription
                ? ports.subscription
                : port !== 443
                  ? ports.site
                  : host === "1.1.1.1"
                    ? ports.tls_cf
                    : host === "8.8.8.8"
                      ? ports.tls_google
                      : ports.tls;
        const target = net.connect(targetPort, "127.0.0.1", () => {
            socket.write(Buffer.from([5, 0, 0, 1, 0, 0, 0, 0, 0, 0]));
            target.write(rest);
            socket.pipe(target).pipe(socket);
        });
        target.on("error", () => socket.destroy());
        socket.on("close", () => target.destroy());
    };
    socket.on("data", onData);
});

// 模拟 HTTP 代理上游：普通请求按绝对 URI 转发，HTTPS 走 CONNECT。
const httpProxy = http.createServer((req, res) => {
    let url;
    try {
        url = new URL(req.url);
    } catch {
        res.writeHead(400);
        return res.end();
    }
    record("http", req.socket, `${url.hostname}:${url.port || 80}`);
    const targetPort = url.hostname === "127.0.0.1" ? Number(url.port) || 80 : ports.site;
    const upstream = http.request(
        {
            host: "127.0.0.1",
            port: targetPort,
            path: `${url.pathname}${url.search}`,
            method: req.method,
            headers: req.headers,
        },
        reply => {
            res.writeHead(reply.statusCode, reply.headers);
            reply.pipe(res);
        },
    );
    upstream.on("error", () => res.destroy());
    req.pipe(upstream);
});
httpProxy.on("connect", (req, clientSocket, head) => {
    const [host, rawPort] = req.url.split(":");
    const port = Number(rawPort) || 443;
    record("http", clientSocket, `${host}:${port}`);
    const targetPort =
        port !== 443
            ? ports.site
            : host === "1.1.1.1"
              ? ports.tls_cf
              : host === "8.8.8.8"
                ? ports.tls_google
                : ports.tls;
    const target = net.connect(targetPort, "127.0.0.1", () => {
        clientSocket.write("HTTP/1.1 200 Connection Established\r\n\r\n");
        if (head && head.length) target.write(head);
        target.pipe(clientSocket).pipe(target);
    });
    target.on("error", () => clientSocket.destroy());
    clientSocket.on("error", () => {});
    clientSocket.on("close", () => target.destroy());
});

// 带密钥的中转建立过的通道。机场换了密钥后它们不断开，但不再转发
const keyedTunnels = new Set();
const relayAuth = () => "Basic " + Buffer.from("u:" + mode.relay_key).toString("base64");

// 中转只允许到本次模拟的两个 ISP 端口，和分段测线路用的 probe.test。缺少这一跳时 ISP 仍可达，测试必须能识别。
// keyed 的中转按 relay_key 核对用户 u 的密码，密码不对的新连接被拒绝
function relay(id, keyed = false) {
    const server = http.createServer();
    server.on("connect", (req, client, head) => {
        client.on("error", () => {});
        events.relay.push(id + " " + req.url);
        // 收下请求但一直不回应，模拟中转失去响应
        if (mode.hang_relay === id) return;
        const port =
            req.url === "probe.test:80"
                ? ports.site
                : [ports.socks, ports.http].find(value => req.url === "127.0.0.1:" + value);
        if (!port || mode.fail_relay === id) return client.destroy();
        const key = mode.relay_key;
        if (keyed && req.headers["proxy-authorization"] !== relayAuth())
            return client.end("HTTP/1.1 407 Proxy Authentication Required\r\n\r\n");
        const target = net.connect(port, "127.0.0.1", () => {
            const source = target.localPort;
            relayByPort.set(source, id);
            target.once("close", () => relayByPort.delete(source));
            client.write("HTTP/1.1 200 Connection Established\r\n\r\n");
            target.write(head);
            target.pipe(client).pipe(target);
            if (!keyed) return;
            const tunnel = { client, target, key };
            keyedTunnels.add(tunnel);
            client.once("close", () => keyedTunnels.delete(tunnel));
        });
        target.on("error", () => client.destroy());
        client.on("close", () => target.destroy());
    });
    return server;
}

const relayA = relay("a");

const subscription = http.createServer((req, res) => {
    const state = mode.subscription;
    if (req.url === "/business") return res.end("business");
    const url = new URL(req.url, "http://mock");
    if (url.pathname.startsWith("/airport-secret")) {
        events.airport_requests.push({
            raw: req.url,
            path: decodeURIComponent(url.pathname),
            params: Object.fromEntries(url.searchParams),
        });
        // 一种跳转给完整地址，另一种给相对地址
        const moved = "/airport-secret/moved?token=moved%2B1";
        if (url.pathname === "/airport-secret/301")
            return res.writeHead(301, { location: `http://${req.headers.host}${moved}` }).end();
        if (url.pathname === "/airport-secret/302") return res.writeHead(302, { location: moved }).end();
        events.airport.push(req.headers["user-agent"]);
        if (mode.airport_fail === "cut") {
            // 收到的部分本身是可用的配置，没核对长度就会被当成新内容
            res.writeHead(200, { "content-length": Buffer.byteLength(mode.airport) + 100 });
            return res.write(mode.airport, () => req.socket.end());
        }
        if (mode.airport_fail) return res.writeHead(Number(mode.airport_fail)).end(mode.airport);
        if (mode.airport === "hang") return;
        if (mode.airport === "down") return res.writeHead(503).end();
        res.setHeader("subscription-userinfo", "upload=1; download=2; total=10; expire=1824287356");
        res.setHeader("content-disposition", "attachment; filename*=UTF-8''%E6%9C%BA%E5%9C%BA.yaml");
        return res.end(mode.airport);
    }
    if (req.url !== "/private-test-path") {
        events.subscription.push("unexpected");
        return res.writeHead(404).end();
    }
    events.subscription.push(state);
    if (state === "reset") return req.socket.destroy();
    if (state === "down") return res.writeHead(503).end();
    if (state === "broken") return res.end("proxies: [");
    const node = { name: "中转 04", type: "http", server: "127.0.0.1", port: ports.relay_b };
    if (state === "a") node.port = ports.relay_a;
    if (state === "edge") node.port = ports.http;
    if (state === "direct") node.type = "direct";
    const proxies = [{ ...node, type: "http", name: "中转 041", port: ports.relay_a }];
    if (state !== "missing") proxies.push(node);
    const reply = () => res.end(JSON.stringify({ proxies }));
    if (state === "slow") setTimeout(reply, 1500);
    else reply();
});

const control = http.createServer((req, res) => {
    const url = new URL(req.url, "http://mock");
    for (const [key, value] of url.searchParams) mode[key] = value;
    if (mode.ipapi === "release") {
        releaseIpapi?.();
        releaseIpapi = undefined;
        mode.ipapi = "";
    }
    if (mode.close_relay === "a") relayA.close();
    // 旧密钥的通道不断也不通，和机场换密钥后多数节点的表现一样
    for (const { client, target, key } of keyedTunnels) {
        if (key === mode.relay_key) continue;
        target.unpipe(client);
        client.unpipe(target);
        target.pause();
    }
    if (mode.socks === "off") for (const socket of sockets) socket.destroy();
    for (const [socket, host] of dohSockets) if (dohOff(host)) socket.destroy();
    res.end(JSON.stringify(events));
});

ports.dns = await listenDns(events.dns);
ports.airport_dns = await listenDns(events.airport_dns);
ports.site = await listen(site);
ports.tls = await listen(tls);
ports.tls_cf = await listen(tlsCf);
ports.tls_google = await listen(tlsGoogle);
ports.socks = await listen(socks);
ports.http = await listen(httpProxy);
ports.relay_a = await listen(relayA);
ports.relay_b = await listen(relay("b"));
ports.relay_k = await listen(relay("k", true));
ports.subscription = await listen(subscription);
ports.direct = await listen(direct);
ports.direct6 = await listen(direct6, "::1");
ports.control = await listen(control);
if (lanIp) {
    ports.lan_a = await listen(lanA, lanIp);
    ports.lan_b = await listen(lanB, lanIp);
}
console.log(JSON.stringify(ports));
