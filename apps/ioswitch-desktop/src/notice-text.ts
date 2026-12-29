// 弹窗里的字。大字说出了什么事，小字说原因或该做什么

export type Cause = "exit" | "core" | "fence" | "config";

export type Notice =
    | { scene: "closed"; cause: Cause }
    | { scene: "left" | "app" | "bare" | "cut" | "back" }
    | { scene: "unfit"; platforms: Platform[] }
    | { scene: "remote"; platform: Platform; wsl: boolean };

type Platform = "GPT" | "Claude" | "Gemini";

const APPS: Record<Platform, string> = { GPT: "ChatGPT ", Claude: "Claude 桌面应用", Gemini: "Antigravity " };

const CAUSES: Record<Cause, string> = {
    exit: "节点的 IP 变了",
    core: "代理程序意外停止",
    fence: "断网保护失效",
    config: "节点配置被改动",
};

const WORDS: Record<Exclude<Notice["scene"], "closed" | "unfit" | "remote">, [title: string, why: string]> = {
    left: ["有应用没关掉", "请手动关闭终端和应用"],
    app: ["Claude 桌面应用已关闭", "Claude 防护失效了"],
    bare: ["Claude 防护失效了", "可能会露出真实 IP"],
    cut: ["节点连不上", "暂时不能联网"],
    back: ["节点恢复了", "可以继续用了"],
};

export function words(notice: Notice): [title: string, why: string] {
    if (notice.scene === "closed") return ["应用已全部关闭", CAUSES[notice.cause]];
    if (notice.scene === "remote")
        return notice.wsl
            ? [`已拦下 ${APPS[notice.platform]}的 WSL`, "它会在 WSL 里用真实 IP 登录"]
            : [`已拦下 ${APPS[notice.platform]}的 SSH`, "它会在那台机器上用真实 IP 登录"];
    if (notice.scene !== "unfit") return WORDS[notice.scene];
    // 三个平台都写上一行放不下
    const names = notice.platforms.length > 2 ? "现在的账号" : ` ${notice.platforms.join("、")}`;
    return [`节点不适合${names}`, "建议换一个节点"];
}
