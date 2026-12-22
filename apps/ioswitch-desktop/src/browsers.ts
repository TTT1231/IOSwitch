import { invoke } from "@tauri-apps/api/core";

import type { BrowserId, CheckedItem, Snapshot, WebState } from "./types";
import { esc, icon, toast } from "./ui";

const LOGO: Record<BrowserId, string> = {
    edge: '<svg viewBox="0 0 24 24" aria-hidden="true"><defs><linearGradient id="edge-sea" x1="3" y1="20" x2="21" y2="8" gradientUnits="userSpaceOnUse"><stop stop-color="#0c59a4"/><stop offset="1" stop-color="#1b9de2"/></linearGradient><linearGradient id="edge-wave" x1="2" y1="10" x2="22" y2="8" gradientUnits="userSpaceOnUse"><stop stop-color="#1f8fd6"/><stop offset=".5" stop-color="#2dc3c0"/><stop offset="1" stop-color="#5fd651"/></linearGradient></defs><path fill="url(#edge-sea)" d="M20.6 17.4A10 10 0 1 1 2 12c1-4 5-5.500 8-4.500-2 1.200-3 3.200-3 5.300 0 3.700 3.200 6.700 7.300 6.700 2.300 0 4.600-.8 6.300-2.100z"/><path fill="url(#edge-wave)" d="M2 12C2.200 6.300 6.700 2 12.200 2 18 2 22 6.200 22 10.700c0 3-2.300 5-5.200 5-2.200 0-3.600-.8-3.600-1.700 0-.7.8-1 .8-2.500 0-2.300-2.200-4.200-5-4.200C5.700 7.300 2.900 9 2 12z"/></svg>',
    chrome: '<svg viewBox="0 0 24 24" aria-hidden="true"><path fill="#ea4335" d="M12 2a10 10 0 0 1 8.660 5H12a5 5 0 0 0-4.330 2.500L3.340 7A10 10 0 0 1 12 2z"/><path fill="#fbbc05" d="M20.660 7A10 10 0 0 1 12 22l4.330-7.500A5 5 0 0 0 12 7z"/><path fill="#34a853" d="M12 22A10 10 0 0 1 3.340 7l4.330 7.500A5 5 0 0 0 16.330 14.500z"/><circle cx="12" cy="12" r="5" fill="#fff"/><circle cx="12" cy="12" r="3.900" fill="#4285f4"/></svg>',
};

export const browserName = (id: BrowserId) => (id === "edge" ? "Edge" : "Chrome");

/** 默认选 Edge，没装就选装了的那个 */
export const defaultBrowser = (snapshot: Snapshot): BrowserId =>
    snapshot.browsers.find(item => item.available)?.id ?? "edge";

/** 并排的浏览器单选，没装的不能选 */
export function browserPicker(snapshot: Snapshot, chosen: BrowserId): string {
    const items = snapshot.browsers.map(
        ({ id, name, available }) =>
            `<label class="browser" data-key="${id}">
                <input type="radio" name="browser" value="${id}" ${id === chosen ? "checked" : ""} ${available ? "" : "disabled"} />
                ${LOGO[id]}<span class="grow">${name}</span>${available ? icon("check", "tick") : "<small>未安装</small>"}
            </label>`,
    );
    const none = snapshot.browsers.every(item => !item.available);
    return `<div class="browsers" role="radiogroup" aria-label="浏览器">${items.join("")}</div>${none ? '<p class="s-warn">请先安装 Edge 或 Chrome</p>' : ""}`;
}

// ===== 检查结果里的浏览器环境 =====

/** 展开着的那个网页版 */
let expanded = "";
let saving = false;

const ITEMS = [
    ["exit", "出口"],
    ["language", "语言"],
    ["timezone", "时区"],
] as const;

const RESULT: Record<CheckedItem["result"], string> = {
    same: "一致",
    different: "不一致",
    unknown: "未能检查",
    own: "沿用浏览器设置",
};

/** 先说已经确认的差异，其次是没查到的，全部相符才算一致 */
function verdict(check: NonNullable<WebState["check"]>): [text: string, tone: string] {
    const found = (result: CheckedItem["result"]) =>
        ITEMS.filter(([key]) => check[key].result === result).map(([, name]) => name);
    const different = found("different");
    if (different.length) return [`${different.join("、")}不一致`, "s-warn"];
    if (found("unknown").length) return ["检查未完成", "s-warn"];
    return ["一致", "s-pass"];
}

function detail(item: CheckedItem, show: (text: string) => string): string {
    const actual = item.actual ? esc(show(item.actual)) : "";
    if (item.result === "different") return `预期 ${esc(show(item.expected ?? ""))}，实际 ${actual}`;
    return [actual, RESULT[item.result]].filter(Boolean).join(" · ");
}

/** `showIp` 沿用出口 IP 的隐藏规则，`masked` 是账号的信息保护 */
export function environmentSection(snapshot: Snapshot, showIp: (ip: string) => string, masked: boolean): string {
    const profile = snapshot.profiles.find(item => item.id === snapshot.current);
    if (!profile) return "";
    const target = snapshot.environment;
    const waiting = snapshot.manager.ip_check?.items[0]?.status === "checking" ? "正在查" : "查不到地区";
    const rows = snapshot.manager.web.flatMap(web => {
        const account = profile.accounts.find(item => item.id === web.account);
        if (!account || !web.open || !web.check) return [];
        const { check } = web;
        const [text, tone] = verdict(check);
        const open = expanded === web.account;
        const name = masked ? account.kind : `${account.kind} · ${account.name}`;
        const lines = ITEMS.map(
            ([key, label]) =>
                `<div class="qrow"><span class="qname">${label}</span><span class="qvalue ${check[key].result === "different" ? "warn" : ""}">${detail(check[key], key === "exit" ? showIp : value => value)}</span></div>`,
        );
        return [
            `<li data-key="${web.account}">
                <button type="button" class="env-row" data-action="environment" data-id="${web.account}" aria-expanded="${open}">
                    ${LOGO[web.browser]}<span class="grow cut">${esc(name)}</span><span class="${tone}">${text}</span>${icon("down")}
                </button>
                <div class="fold ${open ? "shown" : ""}" ${open ? "" : "inert"}><div>${lines.join("")}</div></div>
            </li>`,
        ];
    });
    return `<section class="check-item" data-key="environment">
        <div class="head"><span class="name">浏览器环境</span></div>
        <div class="environment">
            <label class="qrow"><span class="qname">语言跟随出口</span><span class="qvalue">${esc(target ? (target.language ?? "没有对应的语言") : waiting)}</span><input type="checkbox" role="switch" class="switch" id="follow-language" ${profile.follow_language ? "checked" : ""} ${saving ? "disabled" : ""} /></label>
            <div class="qrow"><span class="qname">出口地区的时区</span><span class="qvalue">${esc(target ? (target.timezone ?? "有多个时区，不能确定") : waiting)}</span></div>
            ${rows.length ? `<ul class="env-list">${rows.join("")}</ul>` : ""}
        </div>
    </section>`;
}

interface Host {
    snapshot: () => Snapshot | null;
    refresh: () => Promise<void>;
    redraw: () => void;
}

export function bindEnvironment(host: Host) {
    document.addEventListener("click", event => {
        const button =
            event.target instanceof Element ? event.target.closest<HTMLElement>('[data-action="environment"]') : null;
        if (!button) return;
        const id = button.dataset.id ?? "";
        expanded = expanded === id ? "" : id;
        host.redraw();
    });
    document.addEventListener("change", async event => {
        const input = event.target;
        const profile = host.snapshot()?.current;
        if (!(input instanceof HTMLInputElement) || input.id !== "follow-language" || !profile) return;
        const on = input.checked;
        saving = true;
        host.redraw();
        let problem = "";
        try {
            await invoke("set_follow_language", { profile, on });
        } catch (error) {
            problem = String(error);
            input.checked = !on;
        }
        saving = false;
        await host.refresh();
        host.redraw();
        toast(problem || "下次打开网页版时生效", Boolean(problem));
    });
}
