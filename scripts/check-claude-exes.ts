// 发布前核对本机已安装的 Claude Desktop 目录里的全部 `.exe`：
// 必须要么已被 crates/ioswitch-terminal/src/fence.rs 拦下，要么在本脚本的已知无害清单里。
// 只读扫描程序安装目录，不读取任何账号数据或配置，也不改动防火墙规则。
import { execFileSync } from "node:child_process";
import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import { join } from "node:path";
import { parseArgs } from "node:util";

const root = join(import.meta.dirname, "..");
const FENCE = "crates/ioswitch-terminal/src/fence.rs";

/** 已人工核对过、不需要放进 `fence.rs` 的辅助程序后缀（统一小写反斜杠）。 */
export const IGNORED: Record<string, string> = {
    "\\chrome-native-host.exe": "Chrome 扩展本地消息宿主，仅与浏览器经 stdio 通信",
    "\\claude-make-data-folder.exe": "本地建目录辅助工具，不联网",
    "\\claude-ssh-askpass.exe": "SSH 凭据提示助手，不直接联网",
    "\\claude-ssh-broker.exe": "SSH 代理桥接助手，桌面端自带 SSH 由 remote.rs 拦下",
    "\\claude-ssh-proxy.exe": "SSH 连接代理助手，桌面端自带 SSH 由 remote.rs 拦下",
    "\\conpty\\openconsole.exe": "node-pty 自带的 Windows ConPTY 控制台宿主，不联网",
    "\\github-mcp\\github-mcp-server.exe": "内置 GitHub MCP 工具，受管启动时继承断网标记",
};

/** 仅允许扫描 Claude Desktop 专属安装目录，防止误扫公共目录。 */
export function isClaudeInstallDir(dir: string): boolean {
    const name =
        dir
            .replace(/[\\/]+$/, "")
            .split(/[\\/]/)
            .pop() ?? "";
    return /^claude_.+__pzs8sxrjxfjjc$/i.test(name) || /^anthropicclaude$/i.test(name);
}

/** 从 `fence.rs` 里提取 Claude 防护匹配的程序路径后缀（`When::Program(...)`）。 */
export function blockedPrograms(source: string): string[] {
    const sections = [
        /fn claude_rules\(\)[\s\S]*?^}/m.exec(source)?.[0] ?? "",
        /fn claude_own_programs\(\)[\s\S]*?^}/m.exec(source)?.[0] ?? "",
    ].join("\n");
    const found = new Set<string>();
    for (const match of sections.matchAll(/When::Program\((?:r#"([^"]+)"#|r"([^"]+)"|"([^"]+)")\)/g)) {
        const raw = match[1] ?? match[2] ?? match[3]?.replace(/\\\\/g, "\\");
        if (raw) found.add(raw.toLowerCase());
    }
    return [...found].sort();
}

/** 递归列出目录下的全部 `.exe` 路径（按小写反斜杠排序）。 */
export function collectExes(dir: string): string[] {
    const found: string[] = [];
    const walk = (current: string) => {
        for (const entry of readdirSync(current, { withFileTypes: true })) {
            if (entry.isSymbolicLink()) continue;
            const full = join(current, entry.name);
            if (entry.isDirectory()) walk(full);
            else if (entry.isFile() && /\.exe$/i.test(entry.name)) found.push(full);
        }
    };
    walk(dir);
    return found.sort((a, b) => a.toLowerCase().localeCompare(b.toLowerCase()));
}

export interface Audit {
    blocked: string[];
    ignored: string[];
    unknown: string[];
}

const normalizePath = (file: string) => file.replace(/\//g, "\\").toLowerCase();

/** 对比扫描到的 `.exe` 与 `fence.rs` 规则及已核对的辅助程序清单。 */
export function auditExes(exes: string[], rules: string[], ignored: Record<string, string> = IGNORED): Audit {
    const ignoredSuffixes = Object.keys(ignored).map(s => s.toLowerCase());
    const ruleSuffixes = rules.map(s => s.toLowerCase());
    const result: Audit = { blocked: [], ignored: [], unknown: [] };
    for (const exe of exes) {
        const norm = normalizePath(exe);
        if (ruleSuffixes.some(suffix => norm.endsWith(suffix))) result.blocked.push(exe);
        else if (ignoredSuffixes.some(suffix => norm.endsWith(suffix))) result.ignored.push(exe);
        else result.unknown.push(exe);
    }
    return result;
}

/** 查找本机安装的 Claude Desktop 目录（MSIX 包目录和旧版 Squirrel 目录）。 */
function discoverClaudeDirs(): string[] {
    const found: string[] = [];
    if (process.platform === "win32") {
        try {
            const cmd =
                "(Get-AppxPackage -Name Claude | Where-Object PackageFamilyName -eq 'Claude_pzs8sxrjxfjjc' | Select-Object -First 1).InstallLocation";
            const msix = execFileSync("powershell.exe", ["-NoProfile", "-Command", cmd], {
                encoding: "utf8",
                stdio: ["ignore", "pipe", "ignore"],
            }).trim();
            if (msix && isClaudeInstallDir(msix) && existsSync(msix)) found.push(msix);
        } catch {
            // 未装 MSIX 或 PowerShell 不可用时继续查旧版目录
        }
        const local = process.env.LOCALAPPDATA;
        if (local) {
            const legacy = join(local, "AnthropicClaude");
            if (isClaudeInstallDir(legacy) && existsSync(legacy) && statSync(legacy).isDirectory()) {
                found.push(legacy);
            }
        }
    }
    return found;
}

if (import.meta.main) {
    const { values } = parseArgs({ options: { dir: { type: "string", multiple: true } } });
    const rules = blockedPrograms(readFileSync(join(root, FENCE), "utf8"));
    if (!rules.length) {
        console.error(`从 ${FENCE} 读不出 Claude 拦截程序列表`);
        process.exitCode = 1;
    } else {
        const dirs = values.dir?.length ? values.dir : discoverClaudeDirs();
        if (!dirs.length) {
            console.error("未执行：本机未安装 Claude Desktop");
            process.exitCode = 2;
        } else {
            const exes = dirs.flatMap(collectExes);
            const result = auditExes(exes, rules);
            if (result.unknown.length) {
                console.error("发现未核对的 Claude 安装目录 .exe，请确认是否会独立联网：");
                for (const file of result.unknown) console.error(`- ${file}`);
                console.error(
                    `\n如会独立联网，请在 ${FENCE} 的 claude_own_programs() 或 claude_rules() 中补上；\n如确认为无害辅助程序，请在 scripts/check-claude-exes.ts 的 IGNORED 中写明原因并补充。`,
                );
                process.exitCode = 1;
            } else {
                console.log(
                    `已核对 ${exes.length} 个程序（已拦截 ${result.blocked.length} 个，已核对无害 ${result.ignored.length} 个）`,
                );
            }
        }
    }
}
