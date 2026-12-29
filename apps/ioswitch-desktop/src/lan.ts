// 局域网里信任的设备：第一次连时问，设置页里查看、删除和手动添加
import { invoke } from "@tauri-apps/api/core";

import type { Device, Snapshot } from "./types";
import { closeDialog, dialog, esc, icon, openDialog, toast } from "./ui";

interface Host {
    snapshot: () => Snapshot | null;
    draw: () => void;
    refresh: () => Promise<void>;
}

let host: Host | null = null;

/** 正在问的这台。关掉弹窗就是不允许 */
let asking: NonNullable<Snapshot["lan"]> | null = null;
let seen = 0;
/** 正在等管理员确认的：弹窗里的、设置里添加的，或者要删除的那个地址 */
let waiting: string | null = null;
let adding = false;

const ASK = "ask";
const ADD = "add";

const label = ({ net, name }: Device) => name ?? net;
const spinner = `${icon("run", "spin")}等待管理员确认`;

/** 正开着别的弹窗时，等它关掉再问 */
export function askLan(snapshot: Snapshot | null) {
    const lan = snapshot?.lan ?? null;
    // 等得太久，那边已经放弃了
    if (asking && lan?.seq !== asking.seq && !waiting) {
        asking = null;
        closeDialog();
    }
    if (!lan || lan.seq <= seen || dialog.open || waiting) return;
    seen = lan.seq;
    asking = lan;
    drawAsk();
}

function drawAsk() {
    if (!asking) return;
    const name = label(asking);
    const off = waiting ? "disabled" : "";
    openDialog(
        `允许连接 ${name}？`,
        '<div class="dbody"><p>在那上面运行的程序用它自己的网络，不走节点</p></div>',
        `<button type="button" class="btn" data-action="close-dialog" ${off}>不允许</button><button type="button" class="btn primary" data-action="lan-allow" ${off}>${waiting === ASK ? spinner : "允许"}</button>`,
        "confirm",
    );
}

/** 要管理员确认的操作，返回做没做成 */
async function run(what: string, command: string, args: Record<string, unknown>, done: string): Promise<boolean> {
    waiting = what;
    drawAsk();
    host?.draw();
    let problem = "";
    try {
        await invoke(command, args);
    } catch (error) {
        problem = String(error);
    }
    waiting = null;
    await host?.refresh();
    host?.draw();
    toast(problem || done, Boolean(problem));
    return !problem;
}

async function allow(lan: NonNullable<Snapshot["lan"]>) {
    const ok = await run(ASK, "allow_lan", { seq: lan.seq }, `已允许连接 ${label(lan)}`);
    if (!ok) return drawAsk();
    asking = null;
    closeDialog();
}

export function lanRow({ trusted }: Snapshot): string {
    const off = waiting ? "disabled" : "";
    const right =
        waiting === ADD
            ? `<span class="place" role="status">${spinner}</span>`
            : adding
              ? `<form class="key-form" id="lan-add"><input class="field" name="address" placeholder="例如 192.168.1.20" autocomplete="off" spellcheck="false" aria-label="设备的 IP" /><button type="submit" class="btn primary" ${off}>添加</button><button type="button" class="link" data-action="lan-cancel" ${off}>取消</button></form>`
              : `<button type="button" class="link" data-action="lan-new" ${off}>添加</button>`;
    const device = (item: Device) =>
        `<div class="device" data-key="${esc(item.net)}"><span class="grow cut">${esc(label(item))}${item.name ? `<span class="muted">${esc(item.net)}</span>` : ""}</span>${waiting === item.net ? `<span class="place" role="status">${spinner}</span>` : `<button type="button" class="link danger" data-action="lan-remove" data-id="${esc(item.net)}" aria-label="删除 ${esc(label(item))}" ${off}>删除</button>`}</div>`;
    return `<div class="lan-pref" data-key="lan"><div class="key-pref" data-key="head"><span class="key-name">信任的局域网设备</span>${right}</div>${trusted.length ? `<div class="devices" data-key="list">${trusted.map(device).join("")}</div>` : ""}</div>`;
}

export function bindLan(next: Host) {
    host = next;
    document.addEventListener("click", event => {
        const button = event.target instanceof Element ? event.target.closest<HTMLElement>("[data-action]") : null;
        const action = button?.dataset.action;
        if (!action?.startsWith("lan-") || waiting) return;
        const net = button?.dataset.id;
        if (action === "lan-allow" && asking) void allow(asking);
        else if (action === "lan-remove" && net) void run(net, "untrust_device", { net }, "已删除，以后连接要重新允许");
        else if (action === "lan-new" || action === "lan-cancel") {
            adding = action === "lan-new";
            next.draw();
            if (adding) document.querySelector<HTMLInputElement>("#lan-add input")?.focus();
        }
    });
    document.addEventListener("submit", event => {
        const form = event.target;
        if (!(form instanceof HTMLFormElement) || form.id !== "lan-add") return;
        event.preventDefault();
        const address = String(new FormData(form).get("address") ?? "").trim();
        if (!address) return form.querySelector("input")?.focus();
        void run(ADD, "trust_device", { address }, "已添加，现在可以连接").then(ok => {
            if (ok) adding = false;
            next.draw();
        });
    });
    // 等管理员确认时不能关，不然不知道成没成
    dialog.addEventListener("cancel", event => {
        if (waiting === ASK) event.preventDefault();
    });
    dialog.addEventListener("close", () => {
        // 这个事件会晚到，弹窗可能已经在问下一台
        if (dialog.open) return;
        if (asking && waiting !== ASK) void invoke("dismiss_lan", { seq: asking.seq });
        asking = null;
        askLan(next.snapshot());
    });
}
