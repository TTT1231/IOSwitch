// 换默认 CLI 账号后说的那句话

/** 换默认 CLI 账号的结果。没装的不提 */
export interface Switched {
    /** 还在用别的账号的终端和 VS Code */
    using: { name: string; terminals: number; vscode: boolean }[];
    /** 没在终端里登录过时，是要登录的命令 */
    sign_in: string | null;
}

const users = (terminals: number, vscode: boolean) =>
    [terminals ? `${terminals} 个终端` : "", vscode ? "VS Code" : ""].filter(Boolean).join("和 ");

/** 还有没换的接着说，没装的后端不会给 */
export function switchedText(name: string, { using, sign_in }: Switched): string {
    const left = using.map(item => {
        const who = users(item.terminals, item.vscode);
        return `${who}${item.vscode ? " " : ""}还在用 ${item.name}`;
    });
    return [
        `默认账号已换成 ${name}`,
        left.length ? `${left.join("，")}，重新打开后才换` : "",
        sign_in ? `第一次敲 ${sign_in} 时要登录` : "",
    ]
        .filter(Boolean)
        .join("。");
}
