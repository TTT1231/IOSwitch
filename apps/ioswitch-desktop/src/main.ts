import { invoke } from "@tauri-apps/api/core";

const status = document.querySelector<HTMLParagraphElement>("#status");

// 调用 Rust 侧的 app_info 命令，确认前后端 IPC 已打通
invoke<string>("app_info")
    .then(info => {
        if (status) status.textContent = info;
    })
    .catch((error: unknown) => {
        if (status) status.textContent = `调用后端失败：${String(error)}`;
    });
