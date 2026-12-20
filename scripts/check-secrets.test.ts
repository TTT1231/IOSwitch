import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test, type TestContext } from "node:test";
import { fileURLToPath } from "node:url";

const script = fileURLToPath(new URL("./check-secrets.ts", import.meta.url));

function scan(t: TestContext, files: Record<string, string>) {
    const dir = mkdtempSync(join(tmpdir(), "secrets-"));
    t.after(() => rmSync(dir, { recursive: true, force: true }));
    const paths = Object.entries(files).map(([name, text]) => {
        const path = join(dir, name);
        mkdirSync(join(path, ".."), { recursive: true });
        writeFileSync(path, text);
        return path;
    });
    const result = spawnSync(process.execPath, [script, ...paths], { encoding: "utf8" });
    if (result.error) throw result.error;
    return result;
}

// 拼出来，免得这个文件自己像凭据
const scheme = (name: string) => `${name}://`;

test("本机、私网、文档保留和测试地址放行", t => {
    const result = scan(t, {
        "a.rs": [
            `let url = "${scheme("trojan")}pw@127.0.0.1:443";`,
            `"${scheme("ss")}YWVzOnB3@[::1]:8388#local"`,
            `server: 192.0.2.10`,
            `server: node.test`,
            `server: Option<ipc::Server>,`,
            `server: proxy`,
            `format!("${scheme("vless")}{uuid}@{host}:443")`,
            `https://example.invalid/sub?token=secret`,
            `("ALL_PROXY", "socks5://10.0.0.1:1080")`,
        ].join("\n"),
    });
    assert.equal(result.status, 0, result.stderr);
});

test("真实节点、分享链接和订阅凭据拒绝", t => {
    for (const line of [
        `${scheme("vmess")}eyJhZGQiOiIxLjIuMy40In0=`,
        `${scheme("trojan")}pw@hk01.airport.net:443?sni=x#香港`,
        `${scheme("hysteria2")}pw@[2001:db8::1]:443`,
        `  - { name: 日本, type: ss, server: 45.76.1.2, port: 8388 }`,
        `server: "jp.node.cc"`,
        `https://sub.airport.com/api/v1/client/subscribe?token=abc123`,
    ]) {
        const result = scan(t, { "config.yaml": line });
        assert.equal(result.status, 1, line);
        assert.match(result.stderr, /config\.yaml:1：疑似/);
    }
});

test("个人档案和验收报告按文件名拒绝", t => {
    for (const name of [
        "profiles.json",
        "data/mihomo-controller.json",
        "ioswitch-e2e-1a.jsonl",
        "ioswitch-report-1a.jsonl",
        "ioswitch-doh-1-2.json",
    ]) {
        const result = scan(t, { [name]: "{}" });
        assert.equal(result.status, 1, name);
        assert.match(result.stderr, /个人档案或验收报告/);
    }
});

test("没有文件参数时给出用法", () => {
    const result = spawnSync(process.execPath, [script], { encoding: "utf8" });
    assert.equal(result.status, 1);
    assert.match(result.stderr, /用法/);
});
