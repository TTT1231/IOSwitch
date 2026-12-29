// 右下角的弹窗。弹哪条、留多久由后端决定，这里只画
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

import { words, type Notice } from "./notice-text";

/** 微软 Fluent UI System Icons（MIT）。危险只用这一个，不分颜色 */
const DANGER =
    '<path d="M9.13841 3.70704C10.3662 1.43109 13.6314 1.43093 14.8591 3.70704L21.6023 16.209C22.7698 18.3741 21.2018 21.0016 18.7419 21.002H5.25462C2.79479 21.0016 1.22676 18.3741 2.39426 16.209L9.13841 3.70704ZM12.0007 15C11.4486 15.0002 11.0008 15.4479 11.0007 16C11.0007 16.5522 11.4486 16.9998 12.0007 17C12.5528 16.9998 13.0007 16.5522 13.0007 16C13.0006 15.4479 12.5528 15.0002 12.0007 15ZM12.0007 7.50001C11.5867 7.50019 11.2508 7.83598 11.2507 8.25001V12.75C11.2507 13.1641 11.5867 13.4998 12.0007 13.5C12.4148 13.4998 12.7507 13.1641 12.7507 12.75V8.25001C12.7506 7.83599 12.4147 7.50021 12.0007 7.50001Z"/>';
const GOOD =
    '<path d="M12 2C17.5228 2 22 6.47715 22 12C22 17.5228 17.5228 22 12 22C6.47715 22 2 17.5228 2 12C2 6.47715 6.47715 2 12 2ZM15.2197 8.96967L10.75 13.4393L8.78033 11.4697C8.48744 11.1768 8.01256 11.1768 7.71967 11.4697C7.42678 11.7626 7.42678 12.2374 7.71967 12.5303L10.2197 15.0303C10.5126 15.3232 10.9874 15.3232 11.2803 15.0303L16.2803 10.0303C16.5732 9.73744 16.5732 9.26256 16.2803 8.96967C15.9874 8.67678 15.5126 8.67678 15.2197 8.96967Z"/>';

const corner = document.querySelector<HTMLElement>("#corner")!;

async function draw() {
    const card = await invoke<(Notice & { id: number }) | null>("notice_ready");
    if (!card) return;
    const [title, why] = words(card);
    const good = card.scene === "back";
    // 每次都换成新的元素，动画才会重新播
    corner.innerHTML = `<div class="notice ${good ? "good" : ""}"><button class="open"><svg class="sign" viewBox="0 0 24 24" aria-hidden="true">${good ? GOOD : DANGER}</svg><span><b>${title}</b><small>${why}</small></span></button><button class="x" aria-label="关掉提示"><svg viewBox="0 0 10 10"><path d="m1 1 8 8M9 1 1 9"/></svg></button></div>`;
    corner.onclick = event => {
        const button = event.target instanceof Element ? event.target.closest("button") : null;
        if (button) void invoke(button.className === "x" ? "close_notice" : "open_notice", { id: card.id });
    };
}

document.addEventListener("contextmenu", event => event.preventDefault());
await listen("notice", () => void draw());
await listen("leave", () => corner.firstElementChild?.classList.add("bye"));
await draw();
