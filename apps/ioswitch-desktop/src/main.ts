import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

import { bindTips, morph, placeMenu } from "./dom";

type Status = "stopped" | "starting" | "running" | "failed";

interface Check {
    name: string;
    value: string;
}

interface Endpoint {
    proxy_port: number;
    controller_port: number;
    core_pid: number;
}

interface ManagerState {
    status: Status;
    profile: string | null;
    endpoint: Endpoint | null;
    exit_ip: string | null;
    checks: Check[];
    apps: string[];
    subscriptions: Subscription[];
    error: string | null;
}

interface Subscription {
    interval: number;
    updated: number | null;
    failure: { at: number; reason: string } | null;
    missing: boolean;
}

/** 档案和节点相互独立，node 只是档案当前的网络出口 */
interface Profile {
    id: string;
    name: string;
    node: string;
    origin: string | null;
    activated: boolean;
}

interface Node {
    name: string;
    kind: string;
    relay: string | null;
}

interface AppEntry {
    id: string;
    name: string;
    available: boolean;
    reason: string | null;
}

interface CaseInfo {
    id: string;
    title: string;
    command: string;
}

type Verdict = "passed" | "failed" | "unexecuted";

interface TestResult {
    id: string;
    title: string;
    command: string;
    verdict: Verdict;
    output: string;
    route: string | null;
    exit_code: number | null;
    duration_ms: number;
    detail: string | null;
    dns: string | null;
    udp: string | null;
}

interface SwitchRecord {
    from: string;
    to: string;
    old_core_pid: number;
    old_proxy_port: number;
    old_controller_port: number;
}

interface Snapshot {
    manager: ManagerState;
    profiles: Profile[];
    current: string | null;
    source: string;
    source_name: string;
    chosen: string | null;
    origin: string;
    clash_dir: string;
    nodes: Node[];
    config_error: string | null;
    log_file: string;
    core_file: string;
    core_available: boolean;
    saved_exits: Record<string, string>;
    cases: CaseInfo[];
    results: TestResult[];
    last_switch: SwitchRecord | null;
    host_ready: boolean;
    host_error: string | null;
    host_file: string;
    evidence_file: string;
    probe_log_file: string;
    apps: AppEntry[];
    running_tests: boolean;
    resuming: boolean;
}

interface UiState {
    snapshot: Snapshot | null;
    page: "profiles" | "tests";
    action: string | null;
    /** 新建档案页，关闭时为 null */
    setup: { name: string; node: string | null; query: string } | null;
    /** 就地展开的档案或节点列表 */
    menu: { kind: "profile" | "node"; query: string; active: number } | null;
    /** 管理档案里正在改名的一项 */
    renaming: string | null;
    copied: boolean;
    refreshing: Promise<void> | null;
    lastSnapshot: string;
}

const S: UiState = {
    snapshot: null,
    page: "profiles",
    action: null,
    setup: null,
    menu: null,
    renaming: null,
    copied: false,
    refreshing: null,
    lastSnapshot: "",
};

const ICONS: Record<string, string> = {
    layers: '<path d="m12 3 9 5-9 5-9-5zM3 12.5l9 5 9-5M3 17l9 5 9-5"/>',
    shield: '<path d="M12 3 4.5 6v5.5c0 4.6 3.1 7.9 7.5 9.5 4.4-1.6 7.5-4.9 7.5-9.5V6z"/>',
    route: '<circle cx="5.5" cy="18.5" r="2.5"/><circle cx="18.5" cy="5.5" r="2.5"/><path d="M8 18.5h8a3.2 3.2 0 0 0 0-6.5H8a3.2 3.2 0 0 1 0-6.5h8"/>',
    term: '<rect x="3" y="4" width="18" height="16" rx="2"/><path d="m7 9 3 3-3 3M13 15h4"/>',
    sync: '<path d="M20 11a8 8 0 0 0-14.5-3.5L4 9M4 4v5h5M4 13a8 8 0 0 0 14.5 3.5L20 15M20 20v-5h-5"/>',
    play: '<path d="M7 4.5v15l12-7.5z" fill="currentColor"/>',
    check: '<path d="m5 12.5 4.5 4.5L19 7.5"/>',
    x: '<path d="m6 6 12 12M18 6 6 18"/>',
    fail: '<circle cx="12" cy="12" r="9"/><path d="m9 9 6 6M15 9l-6 6"/>',
    pass: '<circle cx="12" cy="12" r="9"/><path d="m8 12.5 2.8 2.8L16 9.5"/>',
    run: '<path d="M12 3a9 9 0 1 0 9 9"/>',
    dash: '<path d="M5 12h14"/>',
    globe: '<circle cx="12" cy="12" r="9"/><path d="M3 12h18M12 3c5 5 5 13 0 18M12 3c-5 5-5 13 0 18"/>',
    code: '<path d="m8 8-4 4 4 4M16 8l4 4-4 4M14 4l-4 16"/>',
    down: '<path d="m7 10 5 5 5-5"/>',
    plus: '<path d="M12 5v14M5 12h14"/>',
    sliders:
        '<path d="M3 7h10M19 7h2M3 17h2M11 17h10"/><circle cx="16" cy="7" r="2.6"/><circle cx="8" cy="17" r="2.6"/>',
    back: '<path d="m14.5 6-6 6 6 6"/>',
    search: '<circle cx="11" cy="11" r="6.5"/><path d="m16 16 4.5 4.5"/>',
    edit: '<path d="M4 20h4L19.5 8.5a2.8 2.8 0 0 0-4-4L4 16zM13.5 6.5l4 4"/>',
    trash: '<path d="M4 7h16M9 7V4h6v3M6 7l1 13h10l1-13"/>',
};

const main = document.querySelector<HTMLElement>("#main")!;
const dialog = document.querySelector<HTMLDialogElement>("#dialog")!;
const menuEl = document.querySelector<HTMLElement>("#menu")!;
const tipEl = document.querySelector<HTMLElement>("#tip")!;
const toastEl = document.querySelector<HTMLElement>("#toast")!;
const kernelEl = document.querySelector<HTMLElement>("#kernel")!;
const navProfiles = document.querySelector<HTMLButtonElement>("#nav-profiles")!;
const navTests = document.querySelector<HTMLButtonElement>("#nav-tests")!;

const icon = (name: string, cls = "") =>
    `<svg class="i ${cls}" viewBox="0 0 24 24" aria-hidden="true">${ICONS[name] ?? ""}</svg>`;

const iconButton = (name: string, label: string, action: string, id = "", off = false) =>
    `<button type="button" class="icon" data-tip="${esc(label)}" aria-label="${esc(label)}" data-action="${action}" data-id="${esc(id)}" ${off ? "disabled" : ""}>${icon(name)}</button>`;

const esc = (value: unknown) =>
    String(value).replace(
        /[&<>"']/g,
        char => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[char]!,
    );

function statusMeta(status: Status): { label: string; dot: string } {
    switch (status) {
        case "running":
            return { label: "运行中", dot: "" };
        case "starting":
            return { label: "正在启动", dot: "warn" };
        case "failed":
            return { label: "失败", dot: "bad" };
        default:
            return { label: "未激活", dot: "off" };
    }
}

function isBusy(snapshot = S.snapshot): boolean {
    return S.action !== null || Boolean(snapshot?.running_tests || snapshot?.resuming);
}

function formatMs(ms: number): string {
    return ms < 1000 ? `${ms} ms` : `${(ms / 1000).toFixed(1)} s`;
}

function verdictLabel(verdict: Verdict): string {
    if (verdict === "passed") return "通过";
    if (verdict === "failed") return "失败";
    return "未执行";
}

let toastTimer: number | undefined;

function toast(text: string, bad = false) {
    toastEl.textContent = text;
    toastEl.classList.toggle("bad", bad);
    if (!toastEl.matches(":popover-open")) toastEl.showPopover();
    clearTimeout(toastTimer);
    toastTimer = window.setTimeout(() => toastEl.hidePopover(), bad ? 6000 : 2400);
}

function openDialog(title: string, body: string, footer = "", wide = false) {
    // 同一个弹窗只更新内容，换成另一个时整体替换，让默认焦点重新生效
    const same = dialog.open && dialog.getAttribute("aria-label") === title;
    const html = `<div class="dhead"><h2>${esc(title)}</h2>${iconButton("x", "关闭", "close-dialog")}</div>${body}${footer ? `<div class="dfoot">${footer}</div>` : ""}`;
    if (same) return morph(dialog, html);
    dialog.className = wide ? "wide" : "";
    dialog.setAttribute("aria-label", title);
    dialog.innerHTML = html;
    if (!dialog.open) dialog.showModal();
    dialog.querySelector<HTMLElement>("[autofocus]")?.focus();
}

function closeDialog() {
    if (dialog.open) dialog.close();
}

function drawRail(snapshot: Snapshot) {
    const meta = statusMeta(snapshot.manager.status);
    const endpoint = snapshot.manager.endpoint;
    const label = endpoint ? `${meta.label}，127.0.0.1:${endpoint.proxy_port}` : meta.label;
    kernelEl.setAttribute("aria-label", label);
    kernelEl.dataset.tip = label;
    morph(kernelEl, snapshot.manager.status === "starting" ? icon("run", "spin") : `<i class="dot ${meta.dot}"></i>`);
    if (S.page === "profiles") navProfiles.setAttribute("aria-current", "page");
    else navProfiles.removeAttribute("aria-current");
    if (S.page === "tests") navTests.setAttribute("aria-current", "page");
    else navTests.removeAttribute("aria-current");
}

function findProfile(snapshot: Snapshot, id: string | null): Profile | undefined {
    return snapshot.profiles.find(profile => profile.id === id);
}

function appIcon(id: string): string {
    if (id === "powershell") return "term";
    if (id === "codex") return "code";
    return "globe";
}

function formatTime(ms: number | null): string {
    if (ms === null) return "还没有成功过";
    const at = new Date(ms);
    const two = (value: number) => String(value).padStart(2, "0");
    return `${two(at.getMonth() + 1)}-${two(at.getDate())} ${two(at.getHours())}:${two(at.getMinutes())}`;
}

/** 当前线路的订阅有问题时返回它，正常时不显示任何提示 */
function brokenSubscription(snapshot: Snapshot): Subscription | undefined {
    const { subscriptions } = snapshot.manager;
    return subscriptions.find(sub => sub.missing) ?? subscriptions.find(sub => sub.failure);
}

function chipsRow(snapshot: Snapshot, profile: Profile): string {
    const { manager } = snapshot;
    const off = isBusy(snapshot) ? "disabled" : "";
    const node = snapshot.nodes.find(item => item.name === profile.node);
    const sub = brokenSubscription(snapshot);
    const chips = [
        `<div class="node" data-key="node"><span class="chip">${icon("route")}<span class="muted">节点</span><b class="cut" data-tip="${esc(profile.node)}" data-tip-cut>${esc(profile.node)}</b></span><button class="chip" data-action="pick-node" aria-haspopup="listbox" aria-expanded="${S.menu?.kind === "node"}" ${off}>换节点${icon("down")}</button></div>`,
    ];
    if (sub) {
        chips.push(
            `<button class="chip enter ${sub.missing ? "bad" : "warn"}" data-key="sub" data-action="subscription">${icon("sync")}${sub.missing ? "中转已失效" : "订阅未更新"}</button>`,
        );
    } else if (!node && !snapshot.config_error && profile.origin === snapshot.origin) {
        chips.push(`<span class="chip enter warn" data-key="lost">${icon("fail")}节点不存在</span>`);
    }
    if (manager.status === "running") {
        if (manager.exit_ip) {
            chips.push(
                `<button class="chip enter" data-key="exit" data-action="copy" data-id="${esc(manager.exit_ip)}" data-tip="复制">${S.copied ? `<span class="s-pass enter" data-key="done">${icon("check")}</span>` : icon("globe")}出口 ${esc(manager.exit_ip)}</button>`,
            );
        }
        chips.push(
            `<button class="chip enter" data-key="checks" data-action="checks"><span class="s-pass">${icon("shield")}</span>检查通过</button>`,
        );
    }
    return `<div class="row chips">${chips.join("")}</div>`;
}

function appsSection(snapshot: Snapshot): string {
    const off = isBusy(snapshot);
    const cards = snapshot.apps.map(app => {
        const count = snapshot.manager.apps.filter(name => name === app.name).length;
        const tag = count
            ? `<span class="tag ok enter" data-key="on">运行中${count > 1 ? ` ${count}` : ""}</span>`
            : app.available
              ? ""
              : `<span class="tag">${esc(app.reason ?? "不可用")}</span>`;
        return `<article class="card" data-key="${esc(app.id)}">
            <div class="logo">${icon(appIcon(app.id))}</div>
            <div class="grow"><div class="row"><h2 class="cut">${esc(app.name)}</h2>${tag}</div></div>
            <button class="btn open" data-action="launch" data-id="${esc(app.id)}" data-tip="${count ? "再开一个" : "启动"}" aria-label="启动 ${esc(app.name)}" ${off || !app.available ? "disabled" : ""}>${icon("play")}</button>
        </article>`;
    });
    return `<section class="enter" data-key="apps"><div class="row bar"><h2>应用</h2></div>${cards.join("")}</section>`;
}

/** 正在关闭或启动运行环境。改名、新建等操作不影响当前页面 */
function isMoving(snapshot: Snapshot): boolean {
    return snapshot.resuming || snapshot.manager.status === "starting" || ["activate", "node"].includes(S.action ?? "");
}

function readySection(snapshot: Snapshot, profile: Profile): string {
    const { manager } = snapshot;
    const busy = isMoving(snapshot);
    const failed = manager.status === "failed" && !busy;
    const text = busy
        ? manager.status === "running"
            ? "正在关闭"
            : "正在启动"
        : failed || profile.activated
          ? "未运行"
          : "未激活";
    return `<section class="ready enter" data-key="ready">
        <div class="logo">${icon("layers")}</div>
        <div class="grow"><h2>${esc(profile.name)}</h2><p class="muted">${text}</p></div>
        <button class="btn primary" data-action="activate" data-id="${esc(profile.id)}" ${busy ? "disabled" : ""}>${busy ? icon("run", "spin") : failed || profile.activated ? "重试" : "激活"}</button>
    </section>${failed ? `<div class="error ready-error enter" data-key="error">${icon("fail")}<span>${esc(manager.error ?? "档案启动失败")}</span></div>` : ""}`;
}

function profilesPage(snapshot: Snapshot): string {
    if (S.setup) return setupPage(snapshot, S.setup);
    const busy = isBusy(snapshot);
    const profile = findProfile(snapshot, snapshot.current);
    const running = snapshot.manager.status === "running";
    const label = profile?.name ?? "选择档案";
    const tools = `<button class="btn picker" data-key="picker" data-action="pick-profile" aria-haspopup="listbox" aria-expanded="${S.menu?.kind === "profile"}" ${busy || !snapshot.profiles.length ? "disabled" : ""}>${icon("layers")}<span class="name grow cut">${esc(label)}</span>${icon("down")}</button>
        ${iconButton("plus", "新建档案", "new-profile", "", busy)}
        ${iconButton("sliders", "管理档案", "manage", "", busy)}`;
    const head = `<div class="row title">
        <h1 class="grow">档案</h1>
        ${snapshot.profiles.length ? tools : ""}
    </div>`;
    const problems = [
        snapshot.core_available ? "" : `没有找到内置内核：${snapshot.core_file}`,
        snapshot.config_error ?? "",
    ]
        .filter(Boolean)
        .map(text => `<div class="error">${icon("fail")}<span>${esc(text)}</span></div>`)
        .join("");
    if (!profile) {
        const any = snapshot.profiles.length > 0;
        return `<div class="wrap enter" data-key="profiles">${head}${problems}<div class="empty blank" data-key="blank"><div class="logo">${icon("layers")}</div><h2>${any ? "没有使用中的档案" : "还没有档案"}</h2><button class="btn primary" data-action="${any ? "pick-profile" : "new-profile"}">${any ? "选择档案" : `${icon("plus")}新建档案`}</button></div></div>`;
    }
    const body = running && !isMoving(snapshot) ? appsSection(snapshot) : readySection(snapshot, profile);
    return `<div class="wrap enter" data-key="profiles">${head}${problems}${chipsRow(snapshot, profile)}${body}</div>`;
}

function setupPage(snapshot: Snapshot, setup: NonNullable<UiState["setup"]>): string {
    const busy = isBusy(snapshot);
    const button = (label: string, action: string) =>
        `<button type="button" class="btn small" data-action="${action}" ${busy ? "disabled" : ""}>${label}</button>`;
    const query = setup.query.trim().toLowerCase();
    const nodes = snapshot.nodes.filter(node => `${node.name} ${node.kind}`.toLowerCase().includes(query));
    // 整个列表只占一个 Tab 停留点，方向键在里面移动
    const stop = nodes.some(node => node.name === setup.node) ? setup.node : nodes[0]?.name;
    const rows = nodes
        .map(node => {
            const exit = snapshot.saved_exits[node.name];
            return `<button type="button" class="option" data-action="setup-node" data-id="${esc(node.name)}" aria-pressed="${node.name === setup.node}" tabindex="${node.name === stop ? 0 : -1}">${icon("check")}<span class="cut grow" data-tip="${esc(node.name)}" data-tip-cut>${esc(node.name)}</span><small>${esc([node.kind, exit].filter(Boolean).join(" · "))}</small></button>`;
        })
        .join("");
    return `<form class="wrap enter" id="setup">
        <div class="row title">${iconButton("back", "返回", "close-setup")}<h1>新建档案</h1></div>
        <div class="group source"><span class="${snapshot.config_error ? "s-bad" : "s-pass"}">${icon(snapshot.config_error ? "fail" : "pass")}</span><span class="cut" data-tip="${esc(snapshot.source)}">${esc(snapshot.source_name)}</span><span class="muted">${snapshot.chosen ? "" : "Clash Verge · "}${snapshot.nodes.length} 个节点</span><span class="actions">${button("重新读取", "reload")}${button("换文件", "source")}</span></div>
        ${snapshot.config_error ? `<div class="error">${icon("fail")}<span>${esc(snapshot.config_error)}</span></div>` : ""}
        <div class="row bar"><h2 class="grow">选择节点</h2>${snapshot.nodes.length > 8 ? `<label class="find">${icon("search")}<input id="setup-query" type="search" placeholder="搜索" aria-label="搜索节点" autocomplete="off" value="${esc(setup.query)}" /></label>` : ""}</div>
        <div class="group" id="setup-list" role="group" aria-label="节点">${rows || `<div class="empty">${query ? "没有找到" : "没有节点"}</div>`}</div>
        <div class="row setup-foot"><input class="field grow" id="setup-name" maxlength="30" autocomplete="off" placeholder="档案名" aria-label="档案名" value="${esc(setup.name)}" /><button class="btn primary" ${busy || !setup.node || !setup.name.trim() ? "disabled" : ""}>创建</button></div>
    </form>`;
}

// ===== 弹窗 =====
interface MenuItem {
    value: string;
    name: string;
    note: string;
    used: boolean;
}

function menuItems(snapshot: Snapshot, kind: "profile" | "node"): MenuItem[] {
    const current = findProfile(snapshot, snapshot.current);
    if (kind === "profile") {
        return snapshot.profiles.map(item => ({
            value: item.id,
            name: item.name,
            note: item.node,
            used: item.id === snapshot.current,
        }));
    }
    return snapshot.nodes.map(item => ({
        value: item.name,
        name: item.name,
        note: [item.kind, snapshot.saved_exits[item.name]].filter(Boolean).join(" · "),
        used: item.name === current?.node,
    }));
}

function menuHits(snapshot: Snapshot): MenuItem[] {
    if (!S.menu) return [];
    const query = S.menu.query.trim().toLowerCase();
    return menuItems(snapshot, S.menu.kind).filter(item => `${item.name} ${item.note}`.toLowerCase().includes(query));
}

function openMenu(kind: "profile" | "node", anchor: HTMLElement) {
    const { snapshot } = S;
    if (!snapshot) return;
    const items = menuItems(snapshot, kind);
    S.menu = {
        kind,
        query: "",
        active: Math.max(
            0,
            items.findIndex(item => item.used),
        ),
    };
    menuEl.innerHTML = "";
    drawMenu();
    menuEl.showPopover();
    placeMenu(menuEl, anchor);
    (menuEl.querySelector<HTMLElement>("input") ?? menuEl).focus();
    showActive("center");
    draw();
}

function closeMenu() {
    if (menuEl.matches(":popover-open")) menuEl.hidePopover();
}

function showActive(block: ScrollLogicalPosition = "nearest") {
    menuEl.querySelector("[data-active]")?.scrollIntoView({ block });
}

function drawMenu() {
    const { menu, snapshot } = S;
    if (!menu || !snapshot) return;
    const hits = menuHits(snapshot);
    menu.active = Math.max(0, Math.min(menu.active, hits.length - 1));
    const long = menuItems(snapshot, menu.kind).length > 6;
    const rows = hits.map(
        (item, index) =>
            `<button class="choice" role="option" tabindex="-1" id="menu-${index}" data-action="pick" data-id="${esc(item.value)}" aria-selected="${item.used}" ${index === menu.active ? "data-active" : ""}><span class="grow"><span class="name cut">${esc(item.name)}</span><small class="cut">${esc(item.note)}</small></span>${item.used ? icon("check") : ""}</button>`,
    );
    morph(
        menuEl,
        `${long ? `<label class="find">${icon("search")}<input id="menu-query" type="search" placeholder="搜索" aria-label="搜索" autocomplete="off" role="combobox" aria-expanded="true" aria-controls="menu-list" aria-activedescendant="menu-${menu.active}" /></label>` : ""}<div id="menu-list" role="listbox">${rows.join("") || '<div class="empty">没有找到</div>'}</div>`,
    );
}

function moveActive(step: number) {
    const { menu, snapshot } = S;
    if (!menu || !snapshot) return;
    const total = menuHits(snapshot).length;
    if (total) menu.active = (menu.active + step + total) % total;
    drawMenu();
    showActive();
}

/** 点一下就生效。有应用在运行时先确认 */
function pick(snapshot: Snapshot, value: string) {
    const { menu } = S;
    if (!menu) return;
    const { kind } = menu;
    const used = menuItems(snapshot, kind).some(item => item.used && item.value === value);
    closeMenu();
    if (used) return;
    if (snapshot.manager.apps.length) confirmPick(snapshot, kind, value);
    else void applyPick(kind, value);
}

function openManage(snapshot: Snapshot) {
    const rows = snapshot.profiles.map(item =>
        item.id === S.renaming
            ? `<form class="choice" id="rename">${icon("layers")}<input class="field" name="value" maxlength="30" value="${esc(item.name)}" aria-label="档案名" autocomplete="off" /></form>`
            : `<div class="choice" data-key="${esc(item.id)}">${icon("layers")}<span class="grow"><span class="name cut">${esc(item.name)}</span><small class="cut">${esc(item.node)}</small></span>${iconButton("edit", "重命名", "rename", item.id)}${iconButton("trash", "删除", "delete", item.id)}</div>`,
    );
    openDialog(
        "管理档案",
        `<div class="choices">${rows.join("") || '<div class="empty">还没有档案</div>'}</div>`,
        `<button class="btn primary" data-action="new-profile">${icon("plus")}新建档案</button>`,
        true,
    );
}

function startRename(snapshot: Snapshot, id: string) {
    S.renaming = id;
    openManage(snapshot);
    const input = dialog.querySelector<HTMLInputElement>("#rename input");
    input?.focus();
    input?.select();
}

/** 回车或移开焦点保存，名字没变时直接退出 */
async function finishRename(value: string | null) {
    const id = S.renaming;
    if (!id || !S.snapshot) return;
    S.renaming = null;
    const name = value?.trim();
    if (name && name !== findProfile(S.snapshot, id)?.name) {
        await perform("rename", "rename_profile", { id, name });
    }
    if (dialog.open && dialog.getAttribute("aria-label") === "管理档案") openManage(S.snapshot);
}

const cancelButton = '<button type="button" class="btn" data-action="close-dialog">取消</button>';

function openSource(snapshot: Snapshot) {
    openDialog(
        "换文件",
        `<form class="dbody" id="source-form"><input class="field" name="value" value="${esc(snapshot.chosen ?? "")}" aria-label="配置文件路径" placeholder="留空使用 Clash Verge 当前订阅" autocomplete="off" autofocus /></form>`,
        `${cancelButton}<button class="btn primary" form="source-form">确定</button>`,
    );
    dialog.querySelector("input")?.select();
}

function openChecks(snapshot: Snapshot) {
    const { checks, endpoint } = snapshot.manager;
    const rows = [
        ...checks,
        ...(endpoint
            ? [
                  { name: "代理入口", value: `127.0.0.1:${endpoint.proxy_port}` },
                  { name: "内核进程", value: `PID ${endpoint.core_pid}` },
              ]
            : []),
    ];
    openDialog(
        "检查结果",
        `<div class="dbody"><ul class="checks">${rows.map(item => `<li><span class="name">${esc(item.name)}</span><span class="value">${esc(item.value)}</span></li>`).join("")}</ul></div>`,
    );
}

function openSubscription(snapshot: Snapshot) {
    const sub = brokenSubscription(snapshot) ?? snapshot.manager.subscriptions[0];
    if (!sub) return closeDialog();
    const rows = [`<li><span class="name">上次成功</span><span class="value">${formatTime(sub.updated)}</span></li>`];
    if (sub.failure) {
        rows.push(
            `<li><span class="name">最近失败</span><span class="value">${formatTime(sub.failure.at)}，${esc(sub.failure.reason)}</span></li>`,
        );
    }
    const busy = S.action === "subscription";
    const effect = sub.missing ? "订阅里没有这个中转了，请换节点。" : "仍在使用旧中转。";
    openDialog(
        sub.missing ? "中转已失效" : "订阅未更新",
        `<div class="dbody"><ul class="checks">${rows.join("")}</ul><p class="note">${effect}</p></div>`,
        `<button class="btn primary" autofocus data-action="refresh-subscription" ${busy ? "disabled" : ""}>${icon(busy ? "run" : "sync", busy ? "spin" : "")}${busy ? "正在更新" : "立即更新"}</button>`,
    );
}

function testsPage(snapshot: Snapshot): string {
    const manager = snapshot.manager;
    const status = manager.status;
    const active = status === "running";
    const current = findProfile(snapshot, snapshot.current);
    const busy = isBusy(snapshot);
    const results = new Map(snapshot.results.map(result => [result.id, result]));
    let passed = 0;
    let failed = 0;
    let unexecuted = 0;
    for (const testCase of snapshot.cases) {
        const verdict = results.get(testCase.id)?.verdict ?? "unexecuted";
        if (verdict === "passed") passed += 1;
        else if (verdict === "failed") failed += 1;
        else unexecuted += 1;
    }
    const cards = snapshot.cases
        .map(testCase => {
            const result = results.get(testCase.id);
            const verdict: Verdict = result?.verdict ?? "unexecuted";
            const mark = verdict === "passed" ? "check" : verdict === "failed" ? "x" : "dash";
            const isRunning = S.action === `test:${testCase.id}`;
            const runDisabled = !active || busy;
            const body = result
                ? `<div class="test-body">
                    ${result.detail ? `<p class="test-detail">${esc(result.detail)}</p>` : ""}
                    ${result.output ? `<pre class="output">${esc(result.output)}</pre>` : ""}
                    ${result.route ? `<div class="route"><span class="route-label">线路</span><pre>${esc(result.route)}</pre></div>` : ""}
                    ${result.dns ? `<div class="route"><span class="route-label">DNS 缓存</span><pre>${esc(result.dns)}</pre></div>` : ""}
                    ${result.udp ? `<div class="route"><span class="route-label">UDP 本地端点</span><pre>${esc(result.udp)}</pre></div>` : ""}
                    <div class="test-meta">退出码 ${result.exit_code === null ? "—" : result.exit_code} · 耗时 ${formatMs(result.duration_ms)}</div>
                </div>`
                : `<div class="test-body"><p class="test-detail">${esc(
                      !active ? "没有激活的档案" : snapshot.running_tests ? "等待运行" : "尚未运行",
                  )}</p></div>`;
            return `<article class="test-card ${verdict}">
                <div class="test-head">
                    <span class="mark">${icon(mark)}</span>
                    <div class="grow">
                        <div class="test-title-row"><span class="test-id">${esc(testCase.id)}</span><span class="test-title">${esc(testCase.title)}</span></div>
                        <code class="test-command">${esc(testCase.command)}</code>
                    </div>
                    <div class="test-actions">
                        <span class="verdict ${verdict}">${verdictLabel(verdict)}</span>
                        <button class="btn small" data-action="run-test" data-id="${testCase.id}" ${runDisabled ? "disabled" : ""}>${isRunning ? `${icon("run", "spin")}运行中` : `${icon("play")}运行`}</button>
                    </div>
                </div>
                ${body}
            </article>`;
        })
        .join("");
    const contextChips: string[] = [
        `<span class="chip">${icon("layers")}档案 ${esc(active ? (current?.name ?? "—") : "未激活")}</span>`,
        `<span class="chip">${icon("route")}节点 ${esc(active ? (current?.node ?? "—") : "—")}</span>`,
        `<span class="chip">${icon("globe")}出口 IP ${esc(manager.exit_ip ?? "—")}</span>`,
    ];
    if (manager.endpoint) {
        contextChips.push(`<span class="chip">${icon("route")}代理 127.0.0.1:${manager.endpoint.proxy_port}</span>`);
    }
    return `<div class="wrap">
        <div class="top">
            <div class="grow">
                <h1>测试</h1>
            </div>
            <button class="btn primary" data-action="run-tests" ${!active || busy ? "disabled" : ""}>${S.action === "test:all" ? `${icon("run", "spin")}正在运行` : `${icon("play")}运行全部`}</button>
        </div>
        ${!active ? `<div class="warnbox">${icon("shield")}<span>请先激活档案</span></div>` : ""}
        ${manager.status === "failed" && manager.error ? `<div class="error">${icon("fail")}<span>${esc(manager.error)}</span></div>` : ""}
        <div>
            <div class="meta-grid">${contextChips.join("")}</div>
        </div>
        <div class="summary">
            <span class="chip">${icon("pass")}通过 <b>${passed}</b></span>
            <span class="chip">${icon("fail")}失败 <b>${failed}</b></span>
            <span class="chip">${icon("dash")}未执行 <b>${unexecuted}</b></span>
        </div>
        <div class="test-list">${cards}</div>
    </div>`;
}

function draw(top = false) {
    const { snapshot } = S;
    if (!snapshot) return morph(main, `<div class="loading" data-key="loading">${icon("run", "spin")}</div>`);
    drawRail(snapshot);
    morph(main, S.page === "profiles" ? profilesPage(snapshot) : testsPage(snapshot));
    if (top) main.scrollTop = 0;
}

function applySnapshot(next: Snapshot, force: boolean) {
    const serialized = JSON.stringify(next);
    const changed = serialized !== S.lastSnapshot;
    S.snapshot = next;
    S.lastSnapshot = serialized;
    if (!changed && !force) return;
    draw();
    drawMenu();
}

async function refresh(force = false) {
    // 正在进行的读取可能早于刚完成的操作，等它结束再读一次
    while (S.refreshing) {
        if (!force) return;
        await S.refreshing;
    }
    S.refreshing = (async () => {
        try {
            applySnapshot(await invoke<Snapshot>("snapshot"), force);
        } catch (error) {
            if (force) toast(`读取状态失败：${String(error)}`, true);
        } finally {
            S.refreshing = null;
        }
    })();
    await S.refreshing;
}

/** 执行一个后端操作，期间锁定界面。返回是否成功。界面本身能看出结果的操作不再提示 */
async function perform(action: string, command: string, args: Record<string, unknown>, done = "") {
    if (isBusy()) return false;
    S.action = action;
    draw();
    let problem: string | null = null;
    try {
        await invoke(command, args);
    } catch (error) {
        problem = String(error);
    }
    // 先读到新状态再解锁，避免闪回旧画面
    await refresh(true);
    S.action = null;
    draw();
    // 页面已经写明的错误不重复弹出
    if (problem && problem !== S.snapshot?.manager.error) toast(problem, true);
    else if (!problem && done) toast(done);
    return problem === null;
}

async function activateProfile(id: string) {
    await perform("activate", "activate", { id });
}

async function changeNode(node: string) {
    const id = S.snapshot?.current;
    if (id) await perform("node", "set_node", { id, node });
}

/** 切换和删除都会清掉整个运行环境，不只是列出的应用 */
function closingNote(apps: string[]): string {
    const names = [...new Set(apps)].map(esc).join("、");
    return `<p><strong>${names}</strong> 等正在运行的内容会全部关闭</p>`;
}

async function applyPick(kind: string, value: string) {
    closeDialog();
    if (kind === "profile") await activateProfile(value);
    else await changeNode(value);
}

function confirmPick(snapshot: Snapshot, kind: "profile" | "node", value: string) {
    const { apps } = snapshot.manager;
    const name = kind === "profile" ? (findProfile(snapshot, value)?.name ?? "") : value;
    openDialog(
        `${kind === "profile" ? "切换到" : "换到"}“${name}”？`,
        apps.length ? `<div class="dbody">${closingNote(apps)}</div>` : "",
        `${cancelButton}<button class="btn primary" autofocus data-action="apply-pick" data-kind="${kind}" data-id="${esc(value)}">${kind === "profile" ? "切换" : "换节点"}</button>`,
    );
}

function requestDelete(snapshot: Snapshot, id: string) {
    const profile = findProfile(snapshot, id);
    if (!profile) return;
    const { status, apps } = snapshot.manager;
    const used = id === snapshot.current && status === "running";
    openDialog(
        "删除档案",
        `<div class="dbody"><p>删除“${esc(profile.name)}”后无法恢复。</p>${used && apps.length ? closingNote(apps) : ""}</div>`,
        `<button type="button" class="btn" autofocus data-action="manage">取消</button><button class="btn danger" data-action="confirm-delete" data-id="${esc(id)}">删除档案</button>`,
    );
}

async function createProfile() {
    const setup = S.setup;
    if (!setup?.node || !setup.name.trim() || isBusy()) return;
    const running = S.snapshot?.manager.status === "running";
    const before = new Set(S.snapshot?.profiles.map(item => item.id));
    const { name, node } = setup;
    if (!(await perform("create", "create_profile", { name, node }))) return;
    S.setup = null;
    draw(true);
    const created = S.snapshot?.profiles.find(item => !before.has(item.id));
    if (running && created && S.snapshot) confirmPick(S.snapshot, "profile", created.id);
    else main.querySelector<HTMLElement>('[data-action="activate"]')?.focus();
}

async function refreshSubscription() {
    const work = perform("subscription", "refresh_subscription", {}, "订阅已更新");
    if (S.snapshot) openSubscription(S.snapshot);
    const ok = await work;
    if (!dialog.open || !S.snapshot) return;
    if (ok && !brokenSubscription(S.snapshot)) closeDialog();
    else openSubscription(S.snapshot);
}

async function changeSource(path: string) {
    if (!(await perform("source", "set_source", { path }))) return;
    if (S.setup) S.setup.node = null;
    closeDialog();
    draw();
}

async function deleteProfile(id: string) {
    closeDialog();
    if ((await perform("delete", "delete_profile", { id })) && S.snapshot?.profiles.length) openManage(S.snapshot);
}

let copyTimer: number | undefined;

async function copy(text: string) {
    try {
        await navigator.clipboard.writeText(text);
    } catch {
        return toast("复制失败", true);
    }
    S.copied = true;
    draw();
    clearTimeout(copyTimer);
    copyTimer = window.setTimeout(() => {
        S.copied = false;
        draw();
    }, 1500);
}

async function launchApp(id: string) {
    if (isBusy()) return;
    try {
        await invoke<number>("launch_app", { id });
        await refresh(true);
    } catch (error) {
        toast(String(error), true);
    }
}

async function runTests(ids: string[] | null) {
    if (isBusy()) return;
    S.action = ids === null ? "test:all" : `test:${ids[0]}`;
    draw();
    try {
        await invoke("run_tests", { ids });
    } catch (error) {
        toast(String(error), true);
    }
    S.action = null;
    await refresh(true);
}

function applyTestResult(result: TestResult) {
    const snapshot = S.snapshot;
    if (!snapshot) return;
    snapshot.results = snapshot.results
        .filter(item => item.id !== result.id)
        .concat(result)
        .sort((a, b) => a.id.localeCompare(b.id));
    S.lastSnapshot = JSON.stringify(snapshot);
    if (S.page === "tests") draw();
}

let menuClosedAt = -Infinity;

function bindEvents() {
    bindTips(tipEl);
    navProfiles.innerHTML = icon("layers");
    navTests.innerHTML = icon("shield");

    document.addEventListener("click", event => {
        const target = (event.target as HTMLElement | null)?.closest<HTMLElement>("[data-action]");
        if (!target) return;
        if (target instanceof HTMLButtonElement && target.disabled) return;
        const action = target.dataset.action;
        if (action === "nav") {
            const page = target.dataset.page === "tests" ? "tests" : "profiles";
            if (S.page !== page) {
                S.page = page;
                draw(true);
            }
            return;
        }
        const id = target.dataset.id ?? "";
        const snapshot = S.snapshot;
        if (!snapshot) return;
        if (action === "close-dialog") closeDialog();
        else if (action === "activate") void activateProfile(id);
        else if (action === "pick-profile" || action === "pick-node") {
            // 菜单打开时点按钮会先触发自动收起，这一次点击不再打开
            if (performance.now() - menuClosedAt > 250) openMenu(action === "pick-node" ? "node" : "profile", target);
        } else if (action === "pick") pick(snapshot, id);
        else if (action === "apply-pick") void applyPick(target.dataset.kind ?? "", id);
        else if (action === "new-profile") {
            closeDialog();
            S.setup = { name: "", node: null, query: "" };
            draw(true);
        } else if (action === "close-setup") {
            S.setup = null;
            draw(true);
        } else if (action === "setup-node" && S.setup) {
            S.setup.node = id;
            draw();
            // 鼠标选完直接填名字。键盘触发的点击 detail 为 0，焦点留在列表里
            if (event.detail && !S.setup.name.trim()) main.querySelector<HTMLElement>("#setup-name")?.focus();
        } else if (action === "manage") openManage(snapshot);
        else if (action === "rename") startRename(snapshot, id);
        else if (action === "delete") requestDelete(snapshot, id);
        else if (action === "confirm-delete") void deleteProfile(id);
        else if (action === "source") openSource(snapshot);
        else if (action === "reload") void perform("reload", "reload_config", {}, "已重新读取");
        else if (action === "copy") void copy(id);
        else if (action === "checks") openChecks(snapshot);
        else if (action === "subscription") openSubscription(snapshot);
        else if (action === "refresh-subscription") void refreshSubscription();
        else if (action === "launch") void launchApp(id);
        else if (action === "run-tests") void runTests(null);
        else if (action === "run-test" && id) void runTests([id]);
    });

    document.addEventListener("input", event => {
        const target = event.target;
        if (!(target instanceof HTMLInputElement)) return;
        if (target.id === "menu-query" && S.menu) {
            S.menu.query = target.value;
            S.menu.active = 0;
            drawMenu();
            showActive();
        } else if (target.id === "setup-query" && S.setup) {
            S.setup.query = target.value;
            draw();
        } else if (target.id === "setup-name" && S.setup) {
            S.setup.name = target.value;
            draw();
        }
    });

    document.addEventListener("submit", event => {
        event.preventDefault();
        const form = event.target as HTMLFormElement;
        const value = () => String(new FormData(form).get("value") ?? "");
        if (form.id === "setup") void createProfile();
        else if (form.id === "rename") void finishRename(value());
        else if (form.id === "source-form") void changeSource(value().trim());
    });

    document.addEventListener("keydown", event => {
        // 输入法选词时的回车和方向键不归界面处理
        if (event.isComposing) return;
        const { key, target } = event;
        const step = key === "ArrowDown" ? 1 : key === "ArrowUp" ? -1 : 0;
        if (S.menu) {
            if (step) moveActive(step);
            else if (key === "Enter") menuEl.querySelector<HTMLElement>("[data-active]")?.click();
            else if (key === "Tab") closeMenu();
            else return;
            event.preventDefault();
            return;
        }
        const option = target instanceof Element ? target.closest<HTMLElement>(".option") : null;
        if (option && step) {
            const next = step > 0 ? option.nextElementSibling : option.previousElementSibling;
            if (next instanceof HTMLElement) {
                next.click();
                next.focus();
            }
            event.preventDefault();
            return;
        }
        const typing = target instanceof HTMLInputElement && target.value !== "";
        if (key === "Escape" && S.setup && !dialog.open && !typing) {
            S.setup = null;
            draw(true);
        }
    });

    menuEl.addEventListener("pointermove", event => {
        const choice = event.target instanceof Element ? event.target.closest(".choice") : null;
        if (!S.menu || !choice) return;
        const index = Number(choice.id.slice("menu-".length));
        if (index === S.menu.active) return;
        S.menu.active = index;
        drawMenu();
    });
    menuEl.addEventListener("beforetoggle", event => {
        if ((event as ToggleEvent).newState !== "closed") return;
        menuClosedAt = performance.now();
        S.menu = null;
        queueMicrotask(draw);
    });
    window.addEventListener("resize", closeMenu);

    // 按下和松开都在弹窗外才关闭，避免选中文字时拖出去误关
    let outside = false;
    dialog.addEventListener("pointerdown", event => {
        outside = event.target === dialog;
    });
    dialog.addEventListener("click", event => {
        if (outside && event.target === dialog) closeDialog();
    });
    dialog.addEventListener("cancel", event => {
        if (!S.renaming) return;
        event.preventDefault();
        void finishRename(null);
    });
    dialog.addEventListener("close", () => {
        S.renaming = null;
    });
    dialog.addEventListener("focusout", event => {
        const input = event.target;
        if (input instanceof HTMLInputElement && input.form?.id === "rename") void finishRename(input.value);
    });

    // 网页自带的右键菜单只在输入框和选中文字上保留
    document.addEventListener("contextmenu", event => {
        if (!(event.target instanceof HTMLInputElement) && getSelection()?.isCollapsed) event.preventDefault();
    });

    void listen<TestResult>("test-result", event => {
        applyTestResult(event.payload);
    });
}

bindEvents();
draw();

/** 操作进行中读得更勤，状态变化能及时显示 */
async function poll(first = false) {
    await refresh(first);
    window.setTimeout(() => void poll(), S.action ? 250 : 800);
}
void poll(true);
