import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

import { accountMenu, accountsSection, bindAccounts, pickAccountMenu } from "./accounts";
import { bindTips, morph, placeMenu } from "./dom";
import { needsNode, plainError } from "./errors";
import {
    bindProxies,
    delayTag,
    drawProxyDialogs,
    findProxy,
    openImport,
    proxiesPage,
    testButton,
    testNode,
    testOnce,
} from "./proxies";
import { bindSettings, chooseWindow, settingsPage, windowChoices } from "./settings";
import type { CheckItem, IpCheck, Profile, Snapshot, Subscription } from "./types";
import { closeDialog, dialog, esc, icon, iconButton, openDialog, toast } from "./ui";

const PAGES = ["profiles", "proxies", "settings"] as const;

type Page = (typeof PAGES)[number];

/** 就地展开的列表：档案、代理、某个代理的节点、新建档案时选代理、终端、账号的更多操作，以及设置里终端的窗口 */
type MenuKind = "profile" | "proxy" | "node" | "setup-proxy" | "terminal" | "account" | "window";

interface UiState {
    snapshot: Snapshot | null;
    page: Page;
    action: string | null;
    /** 新建档案页，关闭时为 null */
    setup: { name: string; proxy: string | null; node: string | null } | null;
    /** `owner` 是节点列表所属的代理，或更多操作所属的账号 */
    menu: { kind: MenuKind; owner: string; active: number } | null;
    /** 管理档案里正在改名的一项 */
    renaming: string | null;
    /** 正在打开终端 */
    opening: boolean;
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
    opening: false,
    refreshing: null,
    lastSnapshot: "",
};

const main = document.querySelector<HTMLElement>("#main")!;
const menuEl = document.querySelector<HTMLElement>("#menu")!;
const tipEl = document.querySelector<HTMLElement>("#tip")!;
const navs = PAGES.map(page => document.querySelector<HTMLButtonElement>(`#nav-${page}`)!);

function isBusy(snapshot = S.snapshot): boolean {
    return S.action !== null || Boolean(snapshot?.resuming);
}

function drawRail() {
    for (const nav of navs) {
        if (nav.dataset.page === S.page) nav.setAttribute("aria-current", "page");
        else nav.removeAttribute("aria-current");
    }
}

function findProfile(snapshot: Snapshot, id: string | null): Profile | undefined {
    return snapshot.profiles.find(profile => profile.id === id);
}

/** 当前线路的订阅有问题时返回它，正常时不显示任何提示 */
function brokenSubscription(snapshot: Snapshot): Subscription | undefined {
    const { subscriptions } = snapshot.manager;
    return subscriptions.find(sub => sub.missing) ?? subscriptions.find(sub => sub.failure);
}

function chipsRow(snapshot: Snapshot, profile: Profile): string {
    const off = isBusy(snapshot) ? "disabled" : "";
    const proxy = findProxy(snapshot, profile.proxy);
    const lost = proxy && !proxy.error && !proxy.nodes.some(node => node.name === profile.node);
    const open = (...kinds: MenuKind[]) => Boolean(S.menu && kinds.includes(S.menu.kind));
    const name = esc(proxy?.name ?? "");
    const sub = brokenSubscription(snapshot);
    const chips = [
        `<div class="line" data-key="line"><button class="chip" id="chip-proxy" data-action="pick-proxy" aria-haspopup="listbox" aria-expanded="${open("proxy")}" ${off}>${icon("route")}<span class="muted">代理</span><b class="cut" data-tip="${name}" data-tip-cut>${name}</b>${icon("down")}</button><button class="chip" id="chip-node" data-action="pick-node" aria-haspopup="listbox" aria-expanded="${open("node")}" ${off}><span class="muted">节点</span><b class="cut" data-tip="${esc(profile.node)}" data-tip-cut>${esc(profile.node)}</b>${proxy && !sub?.missing && profile.node in proxy.delays ? delayTag(proxy, profile.node) : ""}${icon("down")}</button></div>`,
    ];
    if (sub?.failure && !sub.missing) {
        const busy = S.action === "subscription";
        chips.push(
            `<button class="chip enter warn" data-key="sub" data-action="refresh-subscription" data-tip="${esc(plainError(sub.failure.reason))}，点击重试" ${off}>${icon("sync", busy ? "spin" : "")}订阅更新失败</button>`,
        );
    } else if (lost && !sub) {
        chips.push(`<span class="chip enter warn" data-key="lost">${icon("fail")}代理里没有这个节点了</span>`);
    }
    if (staysListed(snapshot, profile)) {
        const moving = isMoving(snapshot);
        // 检查结果是失效前的，断网时不再成立
        if (moving)
            chips.push(
                `<span class="chip enter" data-key="moving" role="status">${icon("run", "spin")}${S.action ? "正在切换" : "正在启动"}</span>`,
            );
        else if (!sub?.missing) chips.push(checkChip(snapshot.manager.ip_check));
        chips.push(
            `<button class="chip enter" data-key="terminal" data-action="pick-terminal" aria-haspopup="listbox" aria-expanded="${open("terminal")}" ${off || (S.opening ? "disabled" : "")}>${S.opening ? icon("run", "spin") : icon("term")}终端${icon("down")}</button>`,
        );
    }
    return `<div class="row chips">${chips.join("")}</div>`;
}

const isOffline = (snapshot: Snapshot) => snapshot.manager.subscriptions.some(sub => sub.missing);

/** 节点没了就等于断网。直接写在页面上，旁边就能换，不用先点开再看。平时收起，出现和消失都展开收拢 */
function offlineCard(snapshot: Snapshot, profile: Profile): string {
    const shown = isOffline(snapshot);
    // 没了的也可能是线路里的中转，这时不能说成是所选节点
    const kept = findProxy(snapshot, profile.proxy)?.nodes.some(node => node.name === profile.node);
    const off = isBusy(snapshot) ? "disabled" : "";
    const busy = S.action === "subscription";
    return `<div class="fold ${shown ? "shown" : ""}" data-key="offline" ${shown ? "" : "inert"}><div><section class="card offline" ${shown ? 'role="alert"' : ""}>
        <div class="logo">${icon("offline")}</div>
        <div class="grow"><h2>网络已断开</h2><p>${kept ? "当前线路" : `${esc(profile.node)} `}已不可用</p></div>
        <button type="button" class="icon" data-key="retry" data-action="refresh-subscription" data-tip="重新检查" aria-label="重新检查" ${off}>${icon("sync", busy ? "spin" : "")}</button>
        <button class="btn primary" data-key="change" data-action="change-node" aria-haspopup="listbox" ${off}>换节点</button>
    </section></div></div>`;
}

/** 正在关闭或启动运行环境。改名、新建等操作不影响当前页面 */
function isMoving(snapshot: Snapshot): boolean {
    return snapshot.resuming || snapshot.manager.status === "starting" || ["activate", "node"].includes(S.action ?? "");
}

/** 切换前显示的是不是账号列表，刚打开软件时还不知道 */
let listed: boolean | null = null;

/** 切换档案和节点时账号列表留在原位。第一次激活和失败后重试仍显示启动卡片 */
function staysListed(snapshot: Snapshot, profile: Profile): boolean {
    if (isMoving(snapshot)) return listed ?? profile.activated;
    listed = snapshot.manager.status === "running";
    return listed;
}

function readySection(snapshot: Snapshot, profile: Profile): string {
    const { manager } = snapshot;
    const busy = isMoving(snapshot);
    const failed = manager.status === "failed" && !busy;
    const lost = failed && needsNode(manager.error);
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
        ${lost ? `<button class="btn" data-key="retry" data-action="activate" data-id="${esc(profile.id)}">重试</button><button class="btn primary" data-key="change" data-action="change-node" aria-haspopup="listbox">换节点</button>` : `<button class="btn primary" data-key="start" data-action="activate" data-id="${esc(profile.id)}" ${busy ? "disabled" : ""}>${busy ? icon("run", "spin") : failed || profile.activated ? "重试" : "激活"}</button>`}
    </section>${failed ? `<div class="error ready-error enter" data-key="error">${icon("fail")}<span ${manager.error ? `data-tip="${esc(manager.error)}"` : ""}>${esc(plainError(manager.error ?? "档案启动失败"))}</span></div>` : ""}`;
}

function profilesPage(snapshot: Snapshot): string {
    if (S.setup) return setupPage(snapshot, S.setup);
    const busy = isBusy(snapshot);
    const profile = findProfile(snapshot, snapshot.current);
    const label = profile?.name ?? "选择档案";
    const tools = `<button class="btn picker" data-key="picker" data-action="pick-profile" aria-haspopup="listbox" aria-expanded="${S.menu?.kind === "profile"}" ${busy || !snapshot.profiles.length ? "disabled" : ""}>${icon("layers")}<span class="name grow cut">${esc(label)}</span>${icon("down")}</button>
        ${iconButton("plus", "新建档案", "new-profile", "", busy)}
        ${iconButton("sliders", "管理档案", "manage", "", busy)}`;
    const head = `<div class="row title">
        <h1 class="grow">档案</h1>
        ${snapshot.profiles.length ? tools : ""}
    </div>`;
    const problems = snapshot.core_available
        ? ""
        : `<div class="error">${icon("fail")}<span data-tip="${esc(snapshot.core_file)}">缺少运行文件，请重新安装 IOSwitch</span></div>`;
    if (!profile) {
        const any = snapshot.profiles.length > 0;
        return `<div class="wrap enter" data-key="profiles">${head}${problems}<div class="empty blank" data-key="blank"><div class="logo">${icon("layers")}</div><h2>${any ? "没有使用中的档案" : "还没有档案"}</h2><button class="btn primary" data-action="${any ? "pick-profile" : "new-profile"}">${any ? "选择档案" : `${icon("plus")}新建档案`}</button></div></div>`;
    }
    const body = staysListed(snapshot, profile)
        ? offlineCard(snapshot, profile) +
          accountsSection(profile.id, {
              menu: S.menu?.kind === "account" ? S.menu.owner : undefined,
              offline: isOffline(snapshot),
              waiting: isMoving(snapshot),
          })
        : readySection(snapshot, profile);
    return `<div class="wrap enter" data-key="profiles">${head}${problems}${chipsRow(snapshot, profile)}${body}</div>`;
}

function setupPage(snapshot: Snapshot, setup: NonNullable<UiState["setup"]>): string {
    const busy = isBusy(snapshot);
    const proxy = findProxy(snapshot, setup.proxy);
    const nodes = proxy?.nodes ?? [];
    // 整个列表只占一个 Tab 停留点，方向键在里面移动
    const stop = nodes.some(node => node.name === setup.node) ? setup.node : nodes[0]?.name;
    const rows = nodes.map(
        node =>
            `<button type="button" class="option" role="radio" data-key="${esc(node.name)}" data-action="setup-node" data-id="${esc(node.name)}" aria-checked="${node.name === setup.node}" tabindex="${node.name === stop ? 0 : -1}"><span class="cut grow" data-tip="${esc(node.name)}" data-tip-cut>${esc(node.name)}</span>${proxy ? delayTag(proxy, node.name) : ""}${icon("check")}</button>`,
    );
    const list = proxy
        ? `<div class="list-head" data-key="head"><h2>节点</h2>${testButton(proxy)}</div><div id="setup-list" role="radiogroup" aria-label="节点">${rows.join("") || '<div class="empty">没有节点</div>'}</div>`
        : "";
    return `<form class="wrap enter" id="setup">
        <div class="row title">${iconButton("back", "返回", "close-setup")}<h1>新建档案</h1></div>
        <div class="entry" data-key="name"><label for="setup-name">名称</label><input class="field" id="setup-name" maxlength="30" autocomplete="off" value="${esc(setup.name)}" /></div>
        <div class="entry" data-key="proxy"><span id="setup-proxy-label">代理配置</span><button type="button" class="field" id="setup-proxy" data-action="pick-setup-proxy" aria-haspopup="listbox" aria-expanded="${S.menu?.kind === "setup-proxy"}" aria-labelledby="setup-proxy-label setup-proxy-name">${icon(proxy?.kind ?? "route")}<span class="grow cut" id="setup-proxy-name">${esc(proxy?.name ?? "选择代理")}</span>${icon("down")}</button></div>
        ${list}
        <div class="row setup-foot"><button class="btn primary" ${busy || !setup.node || !setup.name.trim() ? "disabled" : ""}>创建</button></div>
    </form>`;
}

function openSetup(snapshot: Snapshot) {
    const proxy = findProfile(snapshot, snapshot.current)?.proxy ?? snapshot.proxies[0]?.id ?? null;
    S.setup = { name: "", proxy, node: null };
    draw(true);
    main.querySelector<HTMLElement>("#setup-name")?.focus();
    testOnce(findProxy(snapshot, proxy));
}

function chooseSetupProxy(id: string) {
    if (!S.setup) return;
    if (S.setup.proxy !== id) {
        S.setup.proxy = id;
        S.setup.node = null;
    }
    draw();
    main.querySelector<HTMLElement>("#setup-proxy")?.focus();
    testOnce(findProxy(S.snapshot, id));
}

// ===== 就地展开的列表 =====
interface MenuItem {
    value: string;
    name: string;
    used: boolean;
    icon?: string;
    note?: string;
    /** 延迟 */
    tail?: string;
}

/** 选代理列表里的“导入代理”，不会和编号重复 */
const IMPORT = "import";

const TERMINALS = [
    { value: "powershell", name: "PowerShell" },
    { value: "cmd", name: "Cmd" },
    { value: "git-bash", name: "Git Bash" },
];

const lineLabel = (snapshot: Snapshot, profile: Profile) =>
    [findProxy(snapshot, profile.proxy)?.name, profile.node].filter(Boolean).join(" · ");

function menuItems(snapshot: Snapshot, menu: NonNullable<UiState["menu"]>): MenuItem[] {
    const current = findProfile(snapshot, snapshot.current);
    if (menu.kind === "profile") {
        return snapshot.profiles.map(item => ({
            value: item.id,
            name: item.name,
            note: lineLabel(snapshot, item),
            used: item.id === snapshot.current,
        }));
    }
    if (menu.kind === "node") {
        const proxy = findProxy(snapshot, menu.owner);
        if (!proxy) return [];
        return proxy.nodes.map(item => ({
            value: item.name,
            name: item.name,
            tail: delayTag(proxy, item.name),
            used: proxy.id === current?.proxy && item.name === current.node,
        }));
    }
    if (menu.kind === "terminal") return TERMINALS.map(item => ({ ...item, icon: "term", used: false }));
    if (menu.kind === "account") return current ? accountMenu(current.id, menu.owner) : [];
    if (menu.kind === "window") return windowChoices(snapshot, menu.owner);
    const chosen = menu.kind === "proxy" ? current?.proxy : S.setup?.proxy;
    const items: MenuItem[] = snapshot.proxies.map(item => ({
        value: item.id,
        name: item.name,
        icon: item.kind,
        used: item.id === chosen,
    }));
    if (menu.kind === "setup-proxy") items.push({ value: IMPORT, name: "导入代理", icon: "plus", used: false });
    return items;
}

function openMenu(kind: MenuKind, anchor: HTMLElement, owner = "") {
    const { snapshot } = S;
    if (!snapshot) return;
    S.menu = { kind, owner, active: 0 };
    S.menu.active = Math.max(
        0,
        menuItems(snapshot, S.menu).findIndex(item => item.used),
    );
    menuEl.innerHTML = "";
    menuEl.style.width = kind === "setup-proxy" ? `${anchor.offsetWidth}px` : "";
    menuEl.dataset.kind = kind;
    drawMenu();
    menuEl.showPopover();
    placeMenu(menuEl, anchor);
    menuEl.querySelector<HTMLElement>("#menu-list")?.focus();
    showActive("center");
    draw();
    if (kind === "node") testOnce(findProxy(snapshot, owner));
}

/** 节点列表总是挂在节点胶囊下面。换代理时接着弹出，选好节点才生效 */
function openNodes(proxy: string) {
    const anchor = main.querySelector<HTMLElement>("#chip-node");
    if (anchor) openMenu("node", anchor, proxy);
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
    const items = menuItems(snapshot, menu);
    menu.active = Math.max(0, Math.min(menu.active, items.length - 1));
    const rows = items.map(
        (item, index) =>
            `${item.value === IMPORT && index ? "<hr />" : ""}<button class="choice" role="option" tabindex="-1" id="menu-${index}" data-action="pick" data-id="${esc(item.value)}" aria-selected="${item.used}" ${index === menu.active ? "data-active" : ""}>${item.icon ? icon(item.icon) : ""}<span class="name cut grow">${esc(item.name)}</span>${item.note ? `<small class="cut">${esc(item.note)}</small>` : ""}${item.tail ?? ""}${icon("check", "tick")}</button>`,
    );
    const proxy = menu.kind === "node" ? findProxy(snapshot, menu.owner) : undefined;
    const head = proxy
        ? `<div class="menu-head" data-key="head"><b class="grow cut">${esc(proxy.name)}</b>${testButton(proxy)}</div>`
        : "";
    morph(
        menuEl,
        `${head}<div id="menu-list" role="listbox" tabindex="-1" aria-activedescendant="menu-${menu.active}">${rows.join("") || '<div class="empty">没有节点</div>'}</div>`,
    );
}

function moveActive(step: number) {
    const { menu, snapshot } = S;
    if (!menu || !snapshot) return;
    const total = menuItems(snapshot, menu).length;
    if (total) menu.active = (menu.active + step + total) % total;
    drawMenu();
    showActive();
}

/** 点一下就生效。有应用在运行时先确认 */
function pick(snapshot: Snapshot, value: string) {
    const { menu } = S;
    if (!menu) return;
    const { kind, owner } = menu;
    const used = menuItems(snapshot, menu).some(item => item.used && item.value === value);
    closeMenu();
    if (kind === "setup-proxy") return value === IMPORT ? openImport(chooseSetupProxy) : chooseSetupProxy(value);
    if (kind === "terminal") return void openTerminal(value);
    if (kind === "window") return chooseWindow(owner, value);
    if (kind === "account") {
        pickAccountMenu(snapshot.current ?? "", owner, value);
        return draw();
    }
    if (used) return;
    if (kind === "proxy") openNodes(value);
    // 换节点会断开正在用的连接，总是先确认
    else if (kind === "node" || snapshot.manager.apps.length) confirmPick(snapshot, kind, value, owner);
    else void applyPick(kind, value, owner);
}

function openManage(snapshot: Snapshot) {
    const rows = snapshot.profiles.map(item =>
        item.id === S.renaming
            ? `<form class="choice" id="rename">${icon("layers")}<input class="field" name="value" maxlength="30" value="${esc(item.name)}" aria-label="档案名" autocomplete="off" /></form>`
            : `<div class="choice" data-key="${esc(item.id)}">${icon("layers")}<span class="grow"><span class="name cut">${esc(item.name)}</span><small class="cut">${esc(lineLabel(snapshot, item))}</small></span>${iconButton("edit", "重命名", "rename", item.id)}${iconButton("trash", "删除", "delete", item.id)}</div>`,
    );
    openDialog(
        "管理档案",
        `<div class="choices">${rows.join("") || '<div class="empty">还没有档案</div>'}</div>`,
        `<button class="btn primary" data-action="new-profile">${icon("plus")}新建档案</button>`,
        "wide",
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
        await perform("rename", "rename_profile", { id, name }, `已改名为“${name}”`);
    }
    if (dialog.open && dialog.getAttribute("aria-label") === "管理档案") openManage(S.snapshot);
}

const cancelButton = '<button type="button" class="btn" data-action="close-dialog">取消</button>';

const regionNames = new Intl.DisplayNames(["zh-CN"], { type: "region", style: "short" });

/** 国家或地区代码换成中文名，认不出的照原样 */
function regionName(code: string): string {
    try {
        return regionNames.of(code) ?? code;
    } catch {
        return code;
    }
}

/** 英文名后面接中文时空一格 */
const spaced = (name: string) => (/[A-Za-z]$/.test(name) ? `${name} ` : name);

/** 激活后自动检查。没通过时胶囊上直接写是哪一项，点开看全部 */
function checkChip(check: IpCheck | null): string {
    if (!check) return "";
    if (check.status === "checking")
        return `<span class="chip enter" data-key="checks" role="status">${icon("run", "spin")}正在检查</span>`;
    if (check.status === "passed")
        return `<button class="chip enter" data-key="checks" data-action="checks"><span class="s-pass">${icon("shield")}</span>检查通过</button>`;
    const failed = check.items.find(item => item.status === "failed");
    if (failed)
        return `<button class="chip enter bad" data-key="checks" data-action="checks">${icon("fail")}${esc(spaced(failed.name))}地区不支持</button>`;
    const problem = check.items.find(item => item.problem)?.problem ?? "";
    return `<button class="chip enter warn" data-key="checks" data-action="checks" data-tip="${esc(problem)}">${icon("alert")}检查未完成</button>`;
}

/** 例如“203.0.113.7 · 日本”“香港、日本 · 5 个”“日本，检测网站限流了” */
function checkValue(item: CheckItem): string {
    const regions = item.regions.map(regionName).join("、");
    const count = item.name === "DNS" && item.ips.length ? `${item.ips.length} 个` : "";
    const head = item.name === "出口" ? item.ips[0] : "";
    const text = [head, regions, count].filter(Boolean).join(" · ");
    if (item.status !== "unexecuted" || !item.problem) return text;
    return text ? `${text}，${item.problem}` : item.problem;
}

const MARKS: Record<string, string> = { passed: "check", failed: "fail", unexecuted: "alert" };

function openChecks(snapshot: Snapshot) {
    const check = snapshot.manager.ip_check;
    if (!check || check.status === "checking") return;
    const rows = check.items.map(item => {
        // 出口已经写在值里，其余的地址放在悬停提示里
        const tip = item.name === "出口" ? "" : item.ips.join("、");
        return `<li data-status="${item.status}"><span class="name">${esc(item.name)}</span><span class="value" ${tip ? `data-tip="${esc(tip)}"` : ""}>${esc(checkValue(item))}</span><span class="mark">${icon(MARKS[item.status] ?? "")}</span></li>`;
    });
    openDialog(
        "检查结果",
        `<div class="dbody"><ul class="checks">${rows.join("")}</ul></div>`,
        `<button type="button" class="btn" data-action="recheck">${icon("sync")}重新检查</button>`,
    );
}

/** 重新检查不影响应用。胶囊马上变成“正在检查”，查完自己换成结果 */
async function recheck() {
    closeDialog();
    try {
        await invoke("recheck");
    } catch (error) {
        toast(String(error), true);
    }
    await refresh(true);
}

function draw(top = false) {
    const { snapshot } = S;
    if (!snapshot) return morph(main, `<div class="loading" data-key="loading">${icon("run", "spin")}</div>`);
    drawRail();
    const pages = {
        profiles: profilesPage,
        proxies: proxiesPage,
        settings: (shot: Snapshot) => settingsPage(shot, S.menu?.kind === "window" ? S.menu.owner : null),
    };
    morph(main, pages[S.page](snapshot));
    if (top) main.scrollTop = 0;
}

/** 最近一次自动测的节点。失败时不反复重试，打开节点列表可以再测 */
let tested = "";

/** 档案运行后只测正在用的节点，节点旁边很快就有延迟可看 */
function testCurrent(snapshot: Snapshot) {
    if (snapshot.manager.status !== "running" || isMoving(snapshot)) return;
    const profile = findProfile(snapshot, snapshot.current);
    const proxy = findProxy(snapshot, profile?.proxy);
    if (!profile || !proxy || proxy.updating) return;
    const key = `${proxy.id}/${profile.node}`;
    if (key === tested) return;
    tested = key;
    testNode(proxy, profile.node);
}

function applySnapshot(next: Snapshot, force: boolean) {
    const serialized = JSON.stringify(next);
    const changed = serialized !== S.lastSnapshot;
    S.snapshot = next;
    S.lastSnapshot = serialized;
    testCurrent(next);
    if (!changed && !force) return;
    draw();
    drawMenu();
    drawProxyDialogs();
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
            if (force) toast(String(error), true);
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
    const { snapshot } = S;
    const name = snapshot ? findProfile(snapshot, id)?.name : "";
    const done = snapshot?.current === id ? `“${name}”已启动` : `已切换到“${name}”`;
    await perform("activate", "activate", { id }, done);
}

async function changeLine(proxy: string, node: string) {
    const id = S.snapshot?.current;
    if (id) await perform("node", "set_line", { id, proxy, node }, `已换到“${node}”`);
}

/** 切换和删除都会清掉整个运行环境，不只是列出的应用 */
function closingNote(apps: string[]): string {
    const names = [...new Set(apps)].map(esc).join("、");
    return `<p><strong>${names}</strong> 等正在运行的内容会全部关闭</p>`;
}

async function applyPick(kind: string, value: string, proxy = "") {
    closeDialog();
    if (kind === "profile") await activateProfile(value);
    else await changeLine(proxy, value);
}

function confirmPick(snapshot: Snapshot, kind: "profile" | "node", value: string, proxy = "") {
    const { apps } = snapshot.manager;
    const name = kind === "profile" ? (findProfile(snapshot, value)?.name ?? "") : value;
    const timeout = kind === "node" && findProxy(snapshot, proxy)?.delays[value] === 0;
    const notes = `${timeout ? '<p class="s-warn">这个节点测试超时，换过去可能连不上</p>' : ""}${apps.length ? closingNote(apps) : ""}`;
    openDialog(
        `${kind === "profile" ? "切换到" : "换到"}“${name}”？`,
        notes ? `<div class="dbody">${notes}</div>` : "",
        `${cancelButton}<button class="btn primary" autofocus data-action="apply-pick" data-kind="${kind}" data-proxy="${esc(proxy)}" data-id="${esc(value)}">${kind === "profile" ? "切换" : "换节点"}</button>`,
    );
}

/** 托盘点了“退出”，和其他弹窗一样在窗口里确认 */
function askQuit(apps: string[]) {
    openDialog(
        "退出 IOSwitch？",
        `<div class="dbody">${apps.length ? closingNote(apps) : ""}<label class="check"><input type="checkbox" id="quit-quiet" />不再提醒</label></div>`,
        `<button type="button" class="btn" autofocus data-action="close-dialog">取消</button><button type="button" class="btn primary" data-action="quit">退出</button>`,
    );
}

async function quit(button: HTMLElement) {
    const remember = dialog.querySelector<HTMLInputElement>("#quit-quiet")?.checked ?? false;
    dialog.querySelectorAll("button").forEach(item => (item.disabled = true));
    button.innerHTML = `${icon("run", "spin")}正在退出`;
    try {
        await invoke("quit", { remember });
    } catch (error) {
        closeDialog();
        toast(String(error), true);
    }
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
    if (!setup?.proxy || !setup.node || !setup.name.trim() || isBusy()) return;
    const running = S.snapshot?.manager.status === "running";
    const before = new Set(S.snapshot?.profiles.map(item => item.id));
    const { name, proxy, node } = setup;
    if (!(await perform("create", "create_profile", { name, proxy, node }))) return;
    S.setup = null;
    draw(true);
    const created = S.snapshot?.profiles.find(item => !before.has(item.id));
    if (running && created && S.snapshot) confirmPick(S.snapshot, "profile", created.id);
    else main.querySelector<HTMLElement>('[data-action="activate"]')?.focus();
    // 弹窗打开后再提示，否则会被遮住
    toast(`已创建“${created?.name ?? name.trim()}”`);
}

async function refreshSubscription() {
    const ok = await perform("subscription", "refresh_subscription", {});
    if (!ok) return;
    if (S.snapshot?.manager.subscriptions.some(sub => sub.missing)) toast("线路还是连不上，请换一个节点", true);
    else toast("已更新，线路可以用了");
}

async function deleteProfile(id: string) {
    closeDialog();
    const name = S.snapshot ? findProfile(S.snapshot, id)?.name : "";
    if (!(await perform("delete", "delete_profile", { id }))) return;
    if (S.snapshot?.profiles.length) openManage(S.snapshot);
    toast(`已删除“${name}”`);
}

async function openTerminal(id: string) {
    if (isBusy() || S.opening) return;
    S.opening = true;
    draw();
    let problem = "";
    try {
        await invoke<number>("launch_app", { id });
    } catch (error) {
        problem = String(error);
    }
    await refresh(true);
    S.opening = false;
    draw();
    toast(problem || "已打开终端", Boolean(problem));
}

let menuClosedAt = -Infinity;

function bindEvents() {
    bindTips(tipEl);
    const icons: Record<Page, string> = { profiles: "layers", proxies: "route", settings: "gear" };
    PAGES.forEach((page, index) => (navs[index]!.innerHTML = icon(icons[page])));
    bindAccounts(() => S.snapshot?.current, draw);
    bindProxies({ snapshot: () => S.snapshot, refresh: () => refresh(true) });
    bindSettings({ snapshot: () => S.snapshot, draw, refresh: () => refresh(true) });

    document.addEventListener("click", event => {
        const target = (event.target as HTMLElement | null)?.closest<HTMLElement>("[data-action]");
        if (!target) return;
        if (target instanceof HTMLButtonElement && target.disabled) return;
        const action = target.dataset.action;
        if (action === "nav") {
            const page = PAGES.find(name => name === target.dataset.page);
            if (page && S.page !== page) {
                S.page = page;
                draw(true);
            }
            return;
        }
        // 退出不需要快照，刚打开还没读到时也能退
        if (action === "quit") return void quit(target);
        const id = target.dataset.id ?? "";
        const snapshot = S.snapshot;
        if (!snapshot) return;
        if (action === "close-dialog") closeDialog();
        else if (action === "activate") void activateProfile(id);
        else if (action?.startsWith("pick-") && target.hasAttribute("aria-haspopup")) {
            // 菜单打开时点按钮会先触发自动收起，这一次点击不再打开
            if (performance.now() - menuClosedAt <= 250) return;
            if (action === "pick-profile") openMenu("profile", target);
            else if (action === "pick-proxy") openMenu("proxy", target);
            else if (action === "pick-setup-proxy") openMenu("setup-proxy", target);
            else if (action === "pick-terminal") openMenu("terminal", target);
            else if (action === "pick-window") openMenu("window", target, target.dataset.shell);
            else if (action === "pick-account") openMenu("account", target, id);
            else openNodes(findProfile(snapshot, snapshot.current)?.proxy ?? "");
        } else if (action === "pick") pick(snapshot, id);
        else if (action === "apply-pick") void applyPick(target.dataset.kind ?? "", id, target.dataset.proxy);
        else if (action === "new-profile") {
            closeDialog();
            openSetup(snapshot);
        } else if (action === "close-setup") {
            S.setup = null;
            draw(true);
        } else if (action === "setup-node" && S.setup) {
            S.setup.node = id;
            draw();
        } else if (action === "manage") openManage(snapshot);
        else if (action === "rename") startRename(snapshot, id);
        else if (action === "delete") requestDelete(snapshot, id);
        else if (action === "confirm-delete") void deleteProfile(id);
        else if (action === "checks") openChecks(snapshot);
        else if (action === "recheck") void recheck();
        else if (action === "refresh-subscription") void refreshSubscription();
        else if (action === "change-node") {
            // 再点一次是收起
            if (performance.now() - menuClosedAt > 250)
                openMenu("node", target, findProfile(snapshot, snapshot.current)?.proxy);
        }
    });

    document.addEventListener("input", event => {
        const target = event.target;
        if (target instanceof HTMLInputElement && target.id === "setup-name" && S.setup) {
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
    });

    document.addEventListener("keydown", event => {
        // 输入法选词时的回车和方向键不归界面处理
        if (event.isComposing) return;
        const { key, target } = event;
        const step = key === "ArrowDown" ? 1 : key === "ArrowUp" ? -1 : 0;
        if (S.menu) {
            if (step) moveActive(step);
            else if (key === "Enter" && document.activeElement?.id === "menu-list")
                menuEl.querySelector<HTMLElement>("[data-active]")?.click();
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
}

bindEvents();
draw();
void listen<string[]>("ask-quit", event => askQuit(event.payload));

/** 操作进行中读得更勤，状态变化能及时显示 */
async function poll(first = false) {
    await refresh(first);
    // 测延迟时逐个出结果，也读得勤一些
    const lively = S.action || S.snapshot?.proxies.some(proxy => proxy.testing || proxy.updating);
    window.setTimeout(() => void poll(), lively ? 250 : 800);
}
void poll(true);
// “几分钟前”随时间变化
window.setInterval(() => draw(), 60_000);
