import { execFileSync } from "node:child_process";
import { readFileSync, statSync } from "node:fs";
import { basename } from "node:path";

/** 验收和桌面端写出的个人数据：档案、控制信息、出口和 DoH 报告 */
const privateFiles = [
    /^profiles\.json$/,
    /^mihomo-controller\.json$/,
    /^ioswitch-(?:e2e|report)-.*\.jsonl$/,
    /^ioswitch-doh-.*\.json$/,
];
const share = /\b(?:vmess|vless|ssr?|trojan|hysteria2?|hy2|tuic|anytls|wireguard|snell):\/\/([^\s"'`<>]+)/gi;
const server = /\bserver:\s*["']?([a-z0-9][a-z0-9.-]*|\[[0-9a-f:]+\])(?=["',}\]\s#]|$)/gi;
const subscription = /\bhttps?:\/\/([^/\s"'`<>?#]+)[^\s"'`<>]*[?&](?:token|key|sub|subscribe|password|passwd|uuid)=/gi;

/** 本机、私网、文档保留和测试用的地址可以出现在代码里。bare 为真时，不带点的词当作变量名放过 */
function allowed(target: string, bare = false): boolean {
    const authority = target.replace(/[?#].*$/, "");
    const hostPort = authority
        .slice(authority.lastIndexOf("@") + 1)
        .replace(/\/.*$/, "")
        .toLowerCase();
    const host = /^\[([^\]]*)\]/.exec(hostPort)?.[1] ?? hostPort.replace(/:\d*$/, "");
    if (/^[{$<%]/.test(host)) return true;
    if (/^(?:localhost|::1|0\.0\.0\.0)$|\.localhost$/.test(host)) return true;
    if (/^(?:127|10)\.|^192\.168\.|^172\.(?:1[6-9]|2\d|3[01])\.|^(?:192\.0\.2|198\.51\.100|203\.0\.113)\./.test(host))
        return true;
    if (/(?:^|\.)example(?:\.(?:com|net|org))?$|\.(?:test|invalid)$/.test(host)) return true;
    return bare && /^[a-z_][\w-]*$/.test(host);
}

function scan(path: string): string[] {
    const name = basename(path);
    if (privateFiles.some(pattern => pattern.test(name))) return [`${path}：个人档案或验收报告，不要提交`];
    let stat;
    try {
        stat = statSync(path);
    } catch {
        return []; // 暂存区里删掉的文件
    }
    if (!stat.isFile() || stat.size > 2 * 1024 * 1024) return [];
    const text = readFileSync(path, "utf8");
    if (text.includes("\0")) return [];
    const found: string[] = [];
    for (const [i, line] of text.split(/\r?\n/).entries()) {
        for (const [pattern, what] of [
            [share, "节点分享链接"],
            [server, "节点地址"],
            [subscription, "带凭据的订阅链接"],
        ] as const) {
            for (const match of line.matchAll(pattern)) {
                if (!allowed(match[1], pattern === server))
                    found.push(`${path}:${i + 1}：疑似${what} ${match[0].slice(0, 60)}`);
            }
        }
    }
    return found;
}

function main(): boolean {
    const args = process.argv.slice(2);
    const files =
        args[0] === "--all"
            ? execFileSync("git", ["ls-files", "-z"], { encoding: "utf8" }).split("\0").filter(Boolean)
            : args;
    if (!files.length && args[0] !== "--all") {
        console.error("用法：node scripts/check-secrets.ts --all | <文件...>");
        return false;
    }
    const found = files
        .filter(file => !/^scripts\/check-secrets(?:\.test)?\.ts$/.test(file.replace(/\\/g, "/")))
        .flatMap(scan);
    if (!found.length) return true;
    console.error(
        `${found.join("\n")}\n\n个人配置、订阅、节点凭据和报告不能进仓库。测试里用 127.0.0.1、*.test、*.invalid 或 192.0.2.x 这类地址。`,
    );
    return false;
}

if (!main()) process.exitCode = 1;
