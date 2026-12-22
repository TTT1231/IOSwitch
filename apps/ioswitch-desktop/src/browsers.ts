import chromeLogo from "./assets/chrome.svg";
import edgeLogo from "./assets/edge.svg";
import type { BrowserId, CheckedItem, Snapshot, WebState } from "./types";
import { esc, icon, MISSING } from "./ui";

/** 两家的正式图标。用图片引入，同一页放几个也不会串用渐变 */
const logo = (src: string) => `<img class="browser-logo" src="${src}" alt="" />`;
const LOGO: Record<BrowserId, string> = { edge: logo(edgeLogo), chrome: logo(chromeLogo) };

export const browserLogo = (id: BrowserId) => LOGO[id];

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

const ITEMS = [
    ["exit", "出口"],
    ["language", "语言"],
    ["timezone", "时区"],
] as const;

const RESULT: Record<CheckedItem["result"], string> = {
    same: "一致",
    different: "不一致",
    unknown: MISSING,
    own: "沿用浏览器设置",
};

const TONE: Partial<Record<CheckedItem["result"], string>> = { different: "warn", unknown: "failed" };

/** 先说已经确认的差异，其次是没查到的，全部相符才算一致 */
function verdict(check: NonNullable<WebState["check"]>): [text: string, tone: string] {
    const found = (result: CheckedItem["result"]) =>
        ITEMS.filter(([key]) => check[key].result === result).map(([, name]) => name);
    const different = found("different");
    if (different.length) return [`${different.join("、")}不一致`, "s-warn"];
    if (found("unknown").length) return [MISSING, "s-bad"];
    return ["一致", "s-pass"];
}

function detail(item: CheckedItem, show: (text: string) => string): string {
    const actual = item.actual ? esc(show(item.actual)) : "";
    if (item.result === "different") return `预期 ${esc(show(item.expected ?? ""))}，实际 ${actual}`;
    return [actual, RESULT[item.result]].filter(Boolean).join(" · ");
}

/** 打开着的网页版和出口一不一致，一个都没开时不显示。`showIp` 沿用出口 IP 的隐藏规则，`masked` 是账号列表的眼睛关着 */
export function environmentSection(snapshot: Snapshot, showIp: (ip: string) => string, masked: boolean): string {
    const profile = snapshot.profiles.find(item => item.id === snapshot.current);
    if (!profile) return "";
    const rows = snapshot.manager.web.flatMap(web => {
        const account = profile.accounts.find(item => item.id === web.account);
        if (!account || !web.open || !web.check) return [];
        const { check } = web;
        const [text, tone] = verdict(check);
        const open = expanded === web.account;
        const name = masked ? account.kind : `${account.kind} · ${account.name}`;
        const lines = ITEMS.map(
            ([key, label]) =>
                `<div class="qrow"><span class="qname">${label}</span><span class="qvalue ${TONE[check[key].result] ?? ""}">${detail(check[key], key === "exit" ? showIp : value => value)}</span></div>`,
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
    if (!rows.length) return "";
    return `<section class="check-item" data-key="environment">
        <div class="head"><span class="name">浏览器环境</span></div>
        <ul class="env-list">${rows.join("")}</ul>
    </section>`;
}

export function bindEnvironment(redraw: () => void) {
    document.addEventListener("click", event => {
        const button =
            event.target instanceof Element ? event.target.closest<HTMLElement>('[data-action="environment"]') : null;
        if (!button) return;
        const id = button.dataset.id ?? "";
        expanded = expanded === id ? "" : id;
        redraw();
    });
}
