import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { kindLogo, KINDS } from "./accounts";
import { closeDialog, dialog, esc, icon, openDialog, toast } from "./ui";

const apps = ["ChatGPT", "Claude Desktop", "Antigravity", "Codex CLI", "Claude CLI", "Agy CLI"].map((name, index) => ({
    name,
    index,
    installed: "",
    latest: "",
    progress: "",
    error: "",
    waiting: false,
}));
type App = (typeof apps)[number];
let draw: () => void;
let isRunning: () => boolean = () => false;
let checking = false;
let local = false;
const busy = () => apps.some(a => a.progress || a.waiting);
function newer(a: App) {
    if (a.installed === "已安装") return true;
    const parts = a.installed.split(".").map(Number);
    for (const [i, n] of a.latest.split(".").map(Number).entries()) {
        if (n !== (parts[i] ?? 0)) return n > (parts[i] ?? 0);
    }
    return false;
}
const pending = () =>
    apps.filter(a => a.installed && a.installed !== "已安装" && a.latest && newer(a) && !a.progress && !a.waiting);

/** 最新版本一天只联网查一次，重启后也算。点刷新和重试马上查 */
const KEPT = "latest-apps";
const DAY = 24 * 60 * 60_000;
function kept(): string[] | undefined {
    try {
        const { at, versions } = JSON.parse(localStorage.getItem(KEPT) ?? "") as { at: number; versions: string[] };
        const age = Date.now() - at;
        if (age >= 0 && age < DAY && versions.length === apps.length && versions.every(Boolean)) return versions;
    } catch {
        // 还没存过，或者存的坏了，重新查
    }
    return undefined;
}

async function latestApps(force: boolean): Promise<string[]> {
    const old = force ? undefined : kept();
    if (old) return old;
    const versions = await invoke<string[]>("latest_apps");
    localStorage.setItem(KEPT, JSON.stringify({ at: Date.now(), versions }));
    return versions;
}

export async function checkApps(running: boolean, force = false) {
    if (checking || busy()) return;
    if (!running) {
        if (local && !force) return;
        checking = true;
        draw();
        try {
            const versions = await invoke<string[]>("installed_apps");
            if (versions.length !== apps.length) throw new Error("没有读到应用版本");
            local = true;
            for (const a of apps) {
                a.installed = versions[a.index];
                a.error = "";
            }
        } catch (e) {
            toast(String(e), true);
            local = false;
        } finally {
            checking = false;
            draw();
        }
        return;
    }
    checking = true;
    draw();
    try {
        const versions = await invoke<string[]>("installed_apps");
        if (versions.length !== apps.length) throw new Error("没有读到应用版本");
        local = true;
        for (const a of apps) {
            a.installed = versions[a.index];
            a.error = "";
        }
        draw();
        try {
            // 一次查全部，不一个一个查
            const latest = await latestApps(force);
            for (const a of apps) {
                a.latest = latest[a.index] ?? "";
                if (!a.latest) a.error = "没有找到可安装的版本";
            }
        } catch (e) {
            for (const a of apps) {
                a.latest = "";
                a.error = String(e);
            }
        }
        const failed = apps.filter(a => a.error);
        if (force) {
            const count = pending().length;
            if (failed.length) toast(failed[0].error, true);
            else toast(count ? "有 " + count + " 项可更新" : "暂无可用更新");
        }
    } catch (e) {
        toast(String(e), true);
        local = false;
    } finally {
        checking = false;
        draw();
    }
}

function product(a: App, running: boolean, logo = "") {
    const btn = (action: string, text: string, hint: string, disabled = false) =>
        `<button class="dl-action" data-download="${action}" data-index="${a.index}" aria-label="${text} ${a.name}" data-tip="${esc(hint)}" ${disabled ? "disabled" : ""}>${text}</button>`;
    const status = a.progress || a.installed;
    const action = a.installed ? "更新" : "安装";
    let op = "";
    if (a.progress) {
        if (a.progress !== "安装中" && a.progress !== "等待管理员确认")
            op = btn("cancel", "取消", "取消下载", a.progress === "取消中");
    } else if (a.waiting) op = btn("resume", "继续", "关闭程序后继续");
    else if (!running) op = "";
    else if (!local || (!a.latest && !a.error)) op = checking ? icon("run", "spin") : btn("check", "重试", "重新检查");
    else if (a.error) op = btn(a.latest ? "start" : "check", "重试", a.error, checking);
    else if (!a.installed || newer(a))
        op = btn("start", action, action + (a.installed ? "至 " : " ") + a.latest, checking);
    else
        op = `<span class="dl-latest" role="img" aria-label="${a.name} 已是最新版本" data-tip="已是最新版本">${icon("check")}</span>`;
    const percent = /^\d+%$/.test(status) ? `<progress max="100" value="${parseInt(status)}"></progress>` : "";
    return `<div class="dl-item" data-key="app-${a.index}">${logo}<span class="dl-name">${a.name}</span><span class="dl-version">${percent}${esc(status)}</span><div class="dl-op">${op}</div></div>`;
}
export function downloads(running: boolean) {
    return `<section class="card group" data-key="downloads">
 <div class="row group-head">${icon("download")}<h2 class="grow">下载和安装</h2>
 ${running ? "" : `<span class="dl-note">激活档案后可检查更新和安装</span>`}
 <button class="link dl-scan" data-download="check" aria-label="检查更新" data-tip="${running ? "检查更新" : "请先激活档案"}" ${checking || busy() || !running ? "disabled" : ""}>${icon("sync", checking ? "spin" : "")}</button>
 ${running && pending().length > 1 ? `<button class="link" data-download="all" ${checking ? "disabled" : ""}>全部更新</button>` : ""}</div>
 ${KINDS.map((kind, i) => `<div class="dl-pair" data-key="${kind}">${product(apps[i], running, kindLogo(kind).replaceAll("gemini-", "download-"))}${product(apps[i + 3], running)}</div>`).join("")}
 </section>`;
}
function confirmClose(a: App) {
    if (dialog.open) return;
    const action = a.installed ? "更新" : "安装";
    openDialog(
        action + a.name,
        `<div class="dbody"><p>继续会关闭正在运行的 ${a.name}，未保存的内容可能丢失。请先保存工作。</p></div>`,
        `<button class="btn" data-action="close-dialog" autofocus>取消</button><button class="btn primary" data-download="confirm" data-index="${a.index}">关闭并${action}</button>`,
        "confirm",
    );
    dialog.addEventListener(
        "close",
        () => {
            a.waiting = false;
            draw();
        },
        { once: true },
    );
}

async function install(a: App, confirmed = false) {
    if (a.progress || checking || !a.latest) return;
    a.progress = "下载中";
    a.error = "";
    a.waiting = false;
    draw();
    try {
        const result = await invoke<string>("install_app", { index: a.index, ver: a.latest, confirmed });
        if (result === "running") {
            a.waiting = true;
            confirmClose(a);
        } else {
            toast(a.name + (a.installed ? " 已更新" : " 已安装"));
            a.installed = a.latest;
        }
    } catch (e) {
        if (String(e) !== "已取消") {
            a.error = String(e);
            toast(a.name + "：" + a.error, true);
        }
    } finally {
        a.progress = "";
        draw();
    }
}

export function bindDownloads(redraw: () => void, running: () => boolean) {
    draw = redraw;
    isRunning = running;
    void listen<[number, string]>("app-download", ({ payload: [i, text] }) => {
        const a = apps[i];
        if (!a?.progress || a.progress === "取消中") return;
        a.progress = text;
        draw();
    });
    document.addEventListener("click", e => {
        const button = (e.target as Element).closest<HTMLButtonElement>("[data-download]");
        if (!button || button.disabled) return;
        const a = apps[Number(button.dataset.index)];
        switch (button.dataset.download) {
            case "check":
                void checkApps(isRunning(), true);
                break;
            case "all":
                for (const item of pending()) void install(item);
                break;
            case "start":
                void install(a);
                break;
            case "resume":
                confirmClose(a);
                break;
            case "confirm":
                closeDialog();
                void install(a, true);
                break;
            case "cancel":
                a.progress = "取消中";
                draw();
                void invoke("cancel_download", { index: a.index });
                break;
        }
    });
}
