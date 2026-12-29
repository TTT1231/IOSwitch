// 没装断网保护时请用户授权安装
import { invoke } from "@tauri-apps/api/core";

import { closeDialog, dialog, openDialog, toast } from "./ui";

/** 装好后接着做的事 */
let next = () => {};

function draw(waiting: boolean) {
    openDialog(
        "安装断网保护",
        '<div class="dbody"><p>装好后才能打开终端和网页版，还会拦下直连 Claude 的程序</p></div>',
        `<button type="button" class="btn" data-action="close-dialog">取消</button><button type="button" class="btn primary" autofocus data-action="fence-install" ${waiting ? "disabled" : ""}>${waiting ? "等待管理员确认" : "授权安装"}</button>`,
        "confirm",
    );
}

/** 问要不要装断网保护，装好后执行 `done` */
export function askFence(done: () => void) {
    next = done;
    draw(false);
}

/** 没装断网保护时问要不要装，装好后执行 `again`。是别的问题时返回假 */
export function offerFence(problem: string, again: () => void): boolean {
    if (!problem.includes("还没有安装断网保护")) return false;
    next = again;
    draw(false);
    return true;
}

let offered = false;

/** 第一次读到状态时，还没装过直连 Claude 防护就问一次。没点「是」的，下次打开再问 */
export function offerAtStart(missing: boolean, done: () => void) {
    if (offered) return;
    offered = true;
    if (!missing || dialog.open) return;
    next = done;
    draw(false);
}

async function install() {
    draw(true);
    try {
        await invoke("install_fence");
    } catch (error) {
        // 等的时候可能已经关掉了弹窗
        if (dialog.open) draw(false);
        return toast(String(error), true);
    }
    closeDialog();
    next();
}

dialog.addEventListener("click", event => {
    const button = (event.target as HTMLElement).closest<HTMLButtonElement>('[data-action="fence-install"]');
    if (button && !button.disabled) void install();
});
