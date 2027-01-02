// 档案页：激活、换节点、切档、终端菜单
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

import {
    accountMenu,
    accountsSection,
    askLink,
    bindAccounts,
    cliMenu,
    isMasked,
    pickAccountMenu,
    pickCliMenu,
    reportFailures,
    reportOutside,
} from "./accounts";
import { bindEnvironment, environmentSection } from "./browsers";
import { bindLimits, bindTips, morph, placeMenu } from "./dom";
import { bindDownloads, checkApps } from "./downloads";
import { needsNode, plainError } from "./errors";
import { offerAtStart, offerFence } from "./fence";
import { googleChip, googleDownChip, googleSection } from "./google";
import { hostsSection, rewrittenDomains } from "./hosts";
import { askLan, bindLan } from "./lan";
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
    timeoutTag,
} from "./proxies";
import { bindProtection, launchShield, miniShield, protectionPage } from "./protection";
import { ipVersion, registrationRows } from "./registration";
import {
    bindSettings,
    chooseProgram,
    chooseWindow,
    programChoices,
    settingsPage,
    findWindows,
    windowChanged,
    windowChoices,
} from "./settings";
import { addTraffic, resetSpeed, SPEED_EVERY, speedMeter, type Traffic } from "./speed";
import type { CheckHost, CheckItem, IpCheck, Profile, Snapshot, Subscription } from "./types";
import {
    checkMark,
    closeDialog,
    dialog,
    englishName,
    esc,
    flag,
    icon,
    iconButton,
    liveTag,
    missing,
    openDelete,
    openDialog,
    PASSED,
    regionName,
    toast,
} from "./ui";
import { bindUsage, refreshUsage, syncUsage, usagePage } from "./usage";

const PAGES = ["profiles", "proxies", "usage", "protection", "settings"] as const;

type Page = (typeof PAGES)[number];

/** 档案名最多 20 个英文或 10 个中文，和后端的一样 */
const NAME_LIMIT = 20;

/** 就地展开的列表：档案、代理、某个代理的节点、新建档案时选代理、终端、账号的更多操作，以及设置里终端的窗口 */
type MenuKind = "profile" | "proxy" | "node" | "setup-proxy" | "terminal" | "account" | "cli" | "window" | "program";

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
    /** 正在保存 ipapi.is 密钥 */
    savingKey: boolean;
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
    savingKey: false,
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

/** 线路断了时说明原因，和下面卡片的标题一样。正常时为空 */
function lineProblem(snapshot: Snapshot): string {
    if (isOffline(snapshot)) return "网络已断开";
    const { stalled } = snapshot.manager;
    return stalled === "exit" ? "节点连接失败" : stalled ? "节点连不上" : "";
}

function chipsRow(snapshot: Snapshot, profile: Profile): string {
    const off = isBusy(snapshot) ? "disabled" : "";
    const proxy = findProxy(snapshot, profile.proxy);
    const lost = proxy && !proxy.error && !proxy.nodes.some(node => node.name === profile.node);
    const open = (...kinds: MenuKind[]) => Boolean(S.menu && kinds.includes(S.menu.kind));
    const name = esc(proxy?.name ?? "");
    const sub = brokenSubscription(snapshot);
    // 断网或连不上时，延迟和检查结果都是之前的，不再成立。都留在原位换成红色，不会突然少几个
    const down = lineProblem(snapshot);
    const chips = [
        `<div class="line" data-key="line"><button class="chip" id="chip-proxy" data-action="pick-proxy" aria-haspopup="listbox" aria-expanded="${open("proxy")}" aria-label="代理 ${name}" ${off}>${icon("plane")}<b class="cut" data-tip="${name}" data-tip-cut>${name || "选择代理"}</b>${icon("down")}</button><button class="chip" id="chip-node" data-action="pick-node" aria-haspopup="listbox" aria-expanded="${open("node")}" ${off}><span class="muted">节点</span><b class="cut" data-tip="${esc(profile.node)}" data-tip-cut>${esc(profile.node)}</b>${proxy && profile.node in proxy.delays ? (down ? timeoutTag : delayTag(proxy, profile.node)) : ""}${icon("down")}</button></div>`,
    ];
    // 下面的卡片已经在说线路的问题时，不再另外提示
    if (sub?.failure && !down) {
        const busy = S.action === "subscription";
        chips.push(
            `<button class="chip enter warn" data-key="sub" data-action="refresh-subscription" data-tip="${esc(plainError(sub.failure.reason))}，点击重试" ${off}>${icon("sync", busy ? "spin" : "")}订阅更新失败</button>`,
        );
    } else if (lost && !sub) {
        chips.push(`<span class="chip enter warn" data-key="lost">${icon("fail")}代理里没有这个节点了</span>`);
    }
    if (staysListed(snapshot)) {
        const moving = isMoving(snapshot);
        if (moving)
            chips.push(
                `<span class="chip enter" data-key="moving" role="status">${icon("run", "spin")}${S.action ? "正在切换" : "正在启动"}</span>`,
            );
        else if (down)
            chips.push(
                `<span class="chip bad" data-key="checks" data-tip="${down}">${icon("bad")}检查失败</span>`,
                googleDownChip(down),
            );
        else chips.push(checkChip(snapshot.manager.ip_check), googleChip(snapshot.manager.ip_check));
    }
    return `<div class="row chips">${chips.join("")}</div>`;
}

const isOffline = (snapshot: Snapshot) => snapshot.manager.subscriptions.some(sub => sub.missing);

/** 节点没了或线路一直连不上时，直接在页面上提示，旁边就能换节点。出现和消失都有展开收拢动画 */
function offlineCard(snapshot: Snapshot): string {
    const missing = isOffline(snapshot);
    const stalled = missing ? null : snapshot.manager.stalled;
    const shown = missing || stalled !== null;
    const off = isBusy(snapshot) ? "disabled" : "";
    const busy = S.action === "subscription";
    // 提前更新订阅也失败了，重试比换节点更直接
    const failure = stalled === "node" && snapshot.manager.subscriptions.some(sub => sub.failure);
    // 收拢动画期间已经没有问题了，标题先留着
    const text = `<h2>${lineProblem(snapshot) || "节点连不上"}</h2>${failure ? "<p>订阅更新失败</p>" : ""}`;
    const retry = missing ? "重新检查" : failure ? "重试" : "";
    return `<div class="fold ${shown ? "shown" : ""}" data-key="offline" ${shown ? "" : "inert"}><div><section class="card offline" ${shown ? 'role="alert"' : ""}>
        <div class="logo">${icon("offline")}</div>
        <div class="grow">${text}</div>
        ${retry ? `<button type="button" class="btn" data-key="retry" data-action="refresh-subscription" ${off}>${busy ? icon("run", "spin") : retry}</button>` : ""}
        <button class="btn primary" data-key="change" data-action="change-node" aria-haspopup="listbox" ${off}>换节点</button>
    </section></div></div>`;
}

/** 线路断了时下面的卡片已经在说，不再显示一排 0 */
const hasSpeed = (snapshot: Snapshot) =>
    snapshot.manager.status === "running" && !isMoving(snapshot) && !isLaunching(snapshot) && !lineProblem(snapshot);

/** 正在关闭或启动运行环境。改名、新建等操作不影响当前页面 */
function isMoving(snapshot: Snapshot): boolean {
    return snapshot.resuming || snapshot.manager.status === "starting" || ["activate", "node"].includes(S.action ?? "");
}

/** 切换前显示的是不是账号列表，刚打开软件时还没有 */
let listed = false;

/** 切换档案和节点时账号列表留在原位。刚打开软件、第一次激活和失败后重试时显示盾牌 */
function staysListed(snapshot: Snapshot): boolean {
    if (isMoving(snapshot)) return listed;
    listed = snapshot.manager.status === "running";
    return listed;
}

/** 刚启动完，盾牌打上勾，把各项收回来，再缩到标题旁边 */
let settling: "" | "done" | "gather" = "";

/** 正在启动，还没有账号列表可看 */
const isLaunching = (snapshot: Snapshot) =>
    settling !== "" || (!staysListed(snapshot) && isMoving(snapshot) && snapshot.manager.status !== "running");

function readySection(snapshot: Snapshot, profile: Profile): string {
    const { manager } = snapshot;
    const busy = isMoving(snapshot);
    const failed = manager.status === "failed" && !busy;
    const lost = failed && needsNode(manager.error);
    const text = busy
        ? manager.status === "running"
            ? "正在关闭"
            : "正在启动"
        : profile.activated
          ? "未运行"
          : "未激活";
    // 旁边的按钮已经说明了怎么办，原因里就不再重复
    const status = failed
        ? `<p class="reason" ${manager.error ? `data-tip="${esc(manager.error)}"` : ""}>${esc(withoutNextStep(plainError(manager.error ?? "档案启动失败")))}</p>`
        : `<p class="muted">${text}</p>`;
    return `<section class="ready enter" data-key="ready">
        <div class="logo">${icon("layers")}</div>
        <div class="grow"><h2>${esc(profile.name)}</h2>${status}</div>
        ${lost ? `<button class="btn" data-key="retry" data-action="activate" data-id="${esc(profile.id)}">重试</button><button class="btn primary" data-key="change" data-action="change-node" aria-haspopup="listbox">换节点</button>` : `<button class="btn primary" data-key="start" data-action="activate" data-id="${esc(profile.id)}" ${busy ? "disabled" : ""}>${busy ? icon("run", "spin") : failed || profile.activated ? "重试" : "激活"}</button>`}
    </section>`;
}

/** 去掉报错里“已停止使用”“请重试”这类后半句，页面上的状态和按钮已经说明了 */
function withoutNextStep(text: string): string {
    return text
        .replace(/，(可以重试或换一个节点|请换一个节点|换一个或稍后重试|请重试)$/, "")
        .replace(/，(已停止使用|没有启动|暂时不能用)$/, "");
}

function profilesPage(snapshot: Snapshot): string {
    if (S.setup) return setupPage(snapshot, S.setup);
    const busy = isBusy(snapshot);
    const profile = findProfile(snapshot, snapshot.current);
    const label = profile?.name ?? "选择档案";
    const terminal =
        profile && staysListed(snapshot)
            ? `<button class="btn terminal enter" data-key="terminal" data-action="pick-terminal" aria-haspopup="listbox" aria-expanded="${S.menu?.kind === "terminal"}" ${busy || S.opening ? "disabled" : ""}>${S.opening ? icon("run", "spin") : icon("term")}终端${icon("down")}</button>`
            : "";
    const tools = `<button class="btn picker" data-key="picker" data-action="pick-profile" aria-haspopup="listbox" aria-expanded="${S.menu?.kind === "profile"}" ${busy || !snapshot.profiles.length ? "disabled" : ""}>${icon("layers")}<span class="name grow cut">${esc(label)}</span>${icon("down")}</button>${terminal}`;
    const head = `<div class="row title">
        <div class="row grow"><h1>档案</h1>${profile && !isLaunching(snapshot) ? miniShield(snapshot, isMoving(snapshot)) : ""}${profile && hasSpeed(snapshot) ? speedMeter() : ""}</div>
        ${snapshot.profiles.length && !(profile && isLaunching(snapshot)) ? tools : ""}
    </div>`;
    const problems = snapshot.core_available
        ? ""
        : `<div class="error">${icon("fail")}<span data-tip="${esc(snapshot.core_file)}">缺少运行文件，请重新安装 IOSwitch</span></div>`;
    if (!profile) {
        const any = snapshot.profiles.length > 0;
        return `<div class="wrap enter" data-key="profiles">${head}${problems}<div class="empty blank" data-key="blank"><div class="logo">${icon("layers")}</div><h2>${any ? "没有使用中的档案" : "还没有档案"}</h2><button class="btn primary" data-action="${any ? "pick-profile" : "new-profile"}">${any ? "选择档案" : `${icon("plus")}新建档案`}</button></div></div>`;
    }
    // 代理、节点这些启动时点不了，先不显示
    if (isLaunching(snapshot))
        return `<div class="wrap enter" data-key="profiles">${head}${problems}${launchShield(snapshot, settling)}</div>`;
    const body = staysListed(snapshot)
        ? offlineCard(snapshot) +
          accountsSection(profile, snapshot.manager, {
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
        <div class="entry" data-key="name"><label for="setup-name">名称</label><input class="field" id="setup-name" data-limit="${NAME_LIMIT}" autocomplete="off" value="${esc(setup.name)}" /></div>
        <div class="entry" data-key="proxy"><span id="setup-proxy-label">代理配置</span><button type="button" class="field" id="setup-proxy" data-action="pick-setup-proxy" aria-haspopup="listbox" aria-expanded="${S.menu?.kind === "setup-proxy"}" aria-labelledby="setup-proxy-label setup-proxy-name">${icon("plane")}<span class="grow cut" id="setup-proxy-name">${esc(proxy?.name ?? "选择代理")}</span>${icon("down")}</button></div>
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
    /** 上面有一条分隔线 */
    divided?: boolean;
}

/** 选代理列表里的“导入代理”，和档案列表最下面的“管理档案”，不会和编号重复 */
const IMPORT = "import";
const MANAGE = "manage";

const TERMINALS = [
    { value: "powershell", name: "PowerShell" },
    { value: "cmd", name: "Cmd" },
    { value: "git-bash", name: "Bash" },
];

const lineLabel = (snapshot: Snapshot, profile: Profile) =>
    [findProxy(snapshot, profile.proxy)?.name, profile.node].filter(Boolean).join(" · ");

function menuItems(snapshot: Snapshot, menu: NonNullable<UiState["menu"]>): MenuItem[] {
    const current = findProfile(snapshot, snapshot.current);
    if (menu.kind === "profile") {
        return [
            ...snapshot.profiles.map(item => ({
                value: item.id,
                name: item.name,
                note: lineLabel(snapshot, item),
                used: item.id === snapshot.current,
            })),
            { value: MANAGE, name: "管理档案", used: false, divided: true },
        ];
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
    if (menu.kind === "account") return current ? accountMenu(current, menu.owner) : [];
    if (menu.kind === "cli") return current ? cliMenu(current, menu.owner) : [];
    if (menu.kind === "window") return windowChoices(snapshot, menu.owner);
    if (menu.kind === "program") return programChoices(snapshot, menu.owner);
    const chosen = menu.kind === "proxy" ? current?.proxy : S.setup?.proxy;
    const items: MenuItem[] = snapshot.proxies.map(item => ({
        value: item.id,
        name: item.name,
        icon: "plane",
        used: item.id === chosen,
    }));
    if (menu.kind === "setup-proxy")
        items.push({ value: IMPORT, name: "导入代理", icon: "plus", used: false, divided: items.length > 0 });
    return items;
}

function openMenu(kind: MenuKind, anchor: HTMLElement, owner = "") {
    const { snapshot } = S;
    if (!snapshot) return;
    menuAnchor = anchor;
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
            `${item.divided ? "<hr />" : ""}<button class="choice" role="option" tabindex="-1" id="menu-${index}" data-action="pick" data-id="${esc(item.value)}" aria-selected="${item.used}" ${index === menu.active ? "data-active" : ""}>${item.icon ? icon(item.icon) : ""}<span class="name cut grow">${esc(item.name)}</span>${item.note ? `<small class="cut">${esc(item.note)}</small>` : ""}${item.tail ?? ""}${icon("check", "tick")}</button>`,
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
    if (kind === "profile" && value === MANAGE) return openManage(snapshot);
    if (kind === "terminal") return void openTerminal(value);
    if (kind === "window") return chooseWindow(owner, value);
    if (kind === "program") return chooseProgram(owner, value);
    if (kind === "account") {
        pickAccountMenu(findProfile(snapshot, snapshot.current), owner, value);
        return draw();
    }
    if (used) return;
    if (kind === "cli") return pickCliMenu(findProfile(snapshot, snapshot.current), value);
    if (kind === "proxy") openNodes(value);
    // 换节点会断开正在用的连接，总是先确认
    else if (kind === "node" || snapshot.manager.apps.length) confirmPick(snapshot, kind, value, owner);
    else void applyPick(kind, value, owner);
}

function openManage(snapshot: Snapshot) {
    const rows = snapshot.profiles.map(item =>
        item.id === S.renaming
            ? `<form class="choice" id="rename">${icon("layers")}<input class="field" name="value" data-limit="${NAME_LIMIT}" value="${esc(item.name)}" aria-label="档案名" autocomplete="off" /></form>`
            : `<div class="choice" data-key="${esc(item.id)}">${icon("layers")}<span class="grow"><span class="name cut">${esc(item.name)}</span><small class="cut">${esc(lineLabel(snapshot, item))}</small></span>${item.id === snapshot.current ? liveTag("使用中") : ""}${iconButton("edit", "重命名", "rename", item.id)}${iconButton("trash", "删除", "delete", item.id)}</div>`,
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
        await perform("rename", "rename_profile", { id, name }, `已改名为 ${name}`);
    }
    if (dialog.open && dialog.getAttribute("aria-label") === "管理档案") openManage(S.snapshot);
}

const cancelButton = '<button type="button" class="btn" data-action="close-dialog">取消</button>';

/** 英文名后面接中文时空一格 */
const spaced = (name: string) => (/[A-Za-z]$/.test(name) ? `${name} ` : name);

/** 激活后自动检查。查到不支持的马上写是哪一项，不等其余的查完；点开看全部 */
function checkChip(check: IpCheck | null): string {
    if (!check) return "";
    const failed = check.items.find(item => item.status === "failed");
    if (failed)
        return `<button class="chip enter bad" data-key="checks" data-action="checks">${icon("bad")}${esc(spaced(failed.name))}地区不支持</button>`;
    if (check.status === "checking")
        return `<button class="chip enter" data-key="checks" data-action="checks">${icon("run", "spin")}正在检查</button>`;
    // 联网查不到可能就是它引起的，先说它
    const rewritten = rewrittenDomains(check);
    if (rewritten)
        return `<button class="chip enter warn" data-key="checks" data-action="checks">${icon("unsure")}hosts 改写了 ${rewritten} 个域名</button>`;
    if (check.status === "passed")
        return `<button class="chip enter" data-key="checks" data-action="checks"><span class="s-pass">${icon("good")}</span>检查通过</button>`;
    const problem = check.items.find(item => item.problem)?.problem ?? "";
    return `<button class="chip enter bad" data-key="checks" data-action="checks" data-tip="${esc(problem)}">${icon("bad")}检查失败</button>`;
}

/** 查不到时不写字，右边的图标停上去有原因。DNS 写地区和台数，例如“🇭🇰 Hong Kong · 28 个”。出口、Claude 的地区写在下面的行里 */
function checkValue(item: CheckItem): string {
    if (item.status === "unexecuted") return "";
    const regions =
        item.name === "DNS" ? item.regions.map(code => `${flag(code)} ${englishName(code)}`.trim()).join("、") : "";
    const count = item.name === "DNS" && item.hosts.length ? `${item.hosts.length} 个` : "";
    const text = [regions, count].filter(Boolean).join(" · ");
    return text || (item.status === "checking" ? "正在查" : "");
}

/** 查不到和不支持都是红色 */
const MARKS: Record<string, string> = { passed: "good", failed: "bad", unexecuted: "bad" };

/** 国旗加英文的“国家, 城市”，和检测网站的写法一致，例如“🇭🇰 Hong Kong, Hong Kong” */
function hostPlace(host: CheckHost, checking: boolean): string {
    if (!host.country) return checking ? `<span class="text">正在查</span>` : missing("查不到地区");
    const name = [englishName(host.country), host.place].filter(Boolean).join(", ");
    return `<span class="flag" aria-hidden="true">${flag(host.country)}</span><span class="text">${esc(name)}</span>`;
}

const isWebsite = (item: CheckItem) => item.name === "Claude";

const CLAUDE_SITES = ["claude.ai", "claude.com", "api.anthropic.com"];

/** Claude 查不到的域名也占一行，只说这个域名的原因 */
const missingSites = (item: CheckItem) =>
    CLAUDE_SITES.filter(site => item.problem?.includes(site)).map(
        site =>
            `<li data-key="${site}" class="bad"><span class="domain">${site}</span><span class="address"></span><span class="where"><span class="place">${missing(item.problem?.split("，").find(reason => reason.includes(site)) ?? "")}</span></span></li>`,
    );

/** 出口 IP 打码：截图、录屏时点小眼睛藏起后两段 */
let ipHidden = false;
const masked = (ip: string) =>
    ip.includes(":") ? `${ip.split(":").slice(0, 2).join(":")}:*:*` : `${ip.split(".").slice(0, 2).join(".")}.*.*`;
const showIp = (ip: string, check: IpCheck) => (ipHidden && ip === check.exit ? masked(ip) : ip);

/** 和 IPPure 网页的刻度一致：六段等宽，分界是 0、15、25、40、50、70、100 */
const SCALE = [0, 15, 25, 40, 50, 70, 100];
const BANDS = [
    { color: "#166534", name: "极度纯净" },
    { color: "#22c55e", name: "纯净" },
    { color: "#84cc16", name: "中性" },
    { color: "#eab308", name: "轻度风险" },
    { color: "#f97316", name: "中度风险" },
    { color: "#dc2626", name: "极度风险" },
];

/** 出口一栏：IP（可以打码、复制）、ASN，以及 IPPure 的来源、属性和系数刻度 */
function exitPanel(check: IpCheck): string {
    const quality = check.quality;
    const host = check.items[0]?.hosts.find(h => h.ip === (quality?.ip ?? check.exit));
    const exitCountry = check.items[0]?.hosts.find(h => h.ip === check.exit)?.country ?? check.items[0]?.regions[0];
    const ipRow = `<div class="qrow"><span class="qname">IP</span><span class="qvalue ip-row">
        <span class="ip-strong">${esc(showIp(check.exit, check))}</span>
        <span class="ip-version">${ipVersion(check.exit)}</span>
        <button type="button" class="mini" data-action="toggle-ip" data-tip="${ipHidden ? "显示完整 IP" : "隐藏后两段"}" aria-label="${ipHidden ? "显示完整 IP" : "隐藏后两段"}" aria-pressed="${ipHidden}">${icon(ipHidden ? "eyeOff" : "eye")}</button>
        <button type="button" class="mini" data-action="copy-ip" data-tip="复制 IP" aria-label="复制 IP">${icon("clipboard")}</button>
        ${exitCountry ? `<span class="ip-place"><span class="flag" aria-hidden="true">${flag(exitCountry)}</span>${esc(englishName(exitCountry))}</span>` : ""}
    </span></div>`;
    const asn =
        host?.asn || host?.isp
            ? `<div class="qrow"><span class="qname">ASN</span><span class="qvalue">${host.asn ? `<span class="asn-code">AS${host.asn}</span>` : ""}${host.isp ? `<span class="asn-name">${esc(host.isp)}</span>` : ""}</span></div>`
            : "";
    const registration = registrationRows(check);
    if (!quality) {
        // IPPure 还在查，或者查不到
        const state = check.quality_problem
            ? `<span class="qvalue">${missing(check.quality_problem)}</span>`
            : `<span class="qvalue muted">${icon("run", "spin")}正在查</span>`;
        return `<div class="quality" data-key="quality">${ipRow}${registration.status}${asn}${registration.asn}<div class="qrow"><span class="qname">IPPure</span>${state}</div>${securityRows(check)}${registration.address}</div>`;
    }
    const score = Math.min(100, Math.max(0, quality.score));
    const band = Math.max(0, SCALE.findIndex((end, i) => i > 0 && score <= end) - 1);
    const at = ((band + (score - SCALE[band]) / (SCALE[band + 1] - SCALE[band])) / BANDS.length) * 100;
    const { color, name } = BANDS[band];
    const pill = (good: boolean, text: string) => `<span class="pill ${good ? "good" : "risk"}">${text}</span>`;
    const other = quality.ip === check.exit ? "" : `<p class="note">下面是 IPPure 对 ${esc(quality.ip)} 的评估</p>`;
    return `<div class="quality" data-key="quality">
        ${ipRow}
        ${registration.status}
        ${other}
        ${asn}
        ${registration.asn}
        <div class="qrow"><span class="qname">IP 来源</span>${pill(!quality.broadcast, quality.broadcast ? "广播 IP" : "原生 IP")}</div>
        <div class="qrow"><span class="qname">IP 属性</span>${pill(quality.residential, quality.residential ? "住宅 IP" : "机房 IP")}</div>
        <div class="qrow score"><span class="qname">IPPure 系数</span>
            <div class="scale" role="img" aria-label="IPPure 系数 ${score}%，${name}">
                <span class="marker" style="--at: ${at}%; --band: ${color}">${score}% ${name}</span>
                <span class="pointer" style="--at: ${at}%; --band: ${color}"></span>
                <div class="bands">${BANDS.map((b, i) => {
                    const tip = `${SCALE[i]}–${SCALE[i + 1]} · ${b.name}${i === band ? `，当前 ${score}%` : ""}`;
                    return `<span class="${i === band ? "current" : ""}" style="background: ${b.color}" data-tip="${tip}"></span>`;
                }).join("")}</div>
                <div class="ticks">${SCALE.map((n, i) => `<span style="--at: ${(i / BANDS.length) * 100}%">${n}</span>`).join("")}</div>
            </div>
        </div>
        ${securityRows(check)}
        ${registration.address}
    </div>`;
}

/** ipapi.is 的组织滥用评分等级，从低到高 */
const ABUSE_LEVELS: Record<string, { name: string; tone: "good" | "warn" | "risk" }> = {
    "very low": { name: "很低", tone: "good" },
    low: { name: "低", tone: "good" },
    elevated: { name: "偏高", tone: "warn" },
    high: { name: "高", tone: "risk" },
    "very high": { name: "很高", tone: "risk" },
};

/** ipapi.is 的安全检测：五项风险标记、恶意情报命中和组织滥用评分。
 *  恶意情报只在有滥用记录时才返回，组织评分没有时也不显示 */
function securityRows(check: IpCheck): string {
    const flagsName = `<span class="qname">风险标记</span>`;
    const { security, security_problem: problem, security_key: keyState } = check;
    if (!security) {
        // 没填或密钥无效：行名已经说明查什么，这里只放填写框，不弹窗
        if (keyState)
            return `<div class="qrow">${flagsName}<form class="key-form" id="ipapi-key">
                <input class="field" name="key" placeholder="${keyState === "invalid" ? "密钥无效，重新填" : "需要 ipapi.is 密钥"}" autocomplete="off" spellcheck="false" aria-label="ipapi.is 密钥" ${keyState === "invalid" ? 'aria-invalid="true"' : ""} />
                <button type="submit" class="btn primary" ${S.savingKey ? "disabled" : ""}>${S.savingKey ? icon("run", "spin") : ""}保存</button>
                <button type="button" class="link" data-action="ipapi-signup">免费申请</button>
            </form></div>`;
        // 查不到时两行照常留着；重试只重查 ipapi.is，别的结果不动
        if (problem)
            return [
                `<div class="qrow">${flagsName}<span class="qvalue failed">${missing(problem)}<button type="button" class="link" data-action="security-retry">重试</button></span></div>`,
                `<div class="qrow"><span class="qname">组织滥用评分</span><span class="qvalue">${missing(problem)}</span></div>`,
            ].join("");
        return `<div class="qrow">${flagsName}<span class="qvalue muted">${icon("run", "spin")}正在查</span></div>`;
    }
    const flagChip = (on: boolean, name: string, tip: string) =>
        `<span class="risk-flag ${on ? "on" : ""}" data-tip="${esc(tip)}">${icon(on ? "fail" : "check")}${esc(name)}</span>`;
    const vpnTip = security.vpn
        ? `检测到 VPN${security.vpn_service ? `：${security.vpn_service}` : ""}`
        : "未检测到 VPN";
    const flags = [
        flagChip(security.vpn, security.vpn && security.vpn_service ? `VPN · ${security.vpn_service}` : "VPN", vpnTip),
        flagChip(security.proxy, "代理", security.proxy ? "检测到代理" : "未检测到代理"),
        flagChip(security.tor, "Tor", security.tor ? "是 Tor 出口节点" : "不是 Tor 出口节点"),
        flagChip(security.crawler, "爬虫", security.crawler ? "被识别为爬虫或机器人" : "未识别为爬虫或机器人"),
        flagChip(security.abuser, "滥用", security.abuser ? "有滥用记录" : "没有滥用记录"),
    ].join("");
    const rows = [`<div class="qrow">${flagsName}<span class="qvalue flags">${flags}</span></div>`];
    if (security.abuse_hits !== null) {
        const hits = security.abuse_hits;
        rows.push(
            `<div class="qrow"><span class="qname">恶意情报</span><span class="qvalue"><span class="pill ${hits ? "risk" : "good"}">命中 ${hits} 个</span></span></div>`,
        );
    }
    const company = security.company_abuse?.match(/^\s*([\d.]+)\s*\((.+)\)\s*$/);
    if (company) {
        const level = ABUSE_LEVELS[company[2].trim().toLowerCase()];
        rows.push(
            `<div class="qrow"><span class="qname">组织滥用评分</span><span class="qvalue"><span class="pill ${level?.tone ?? "warn"}">${esc(level?.name ?? company[2])}</span></span></div>`,
        );
    }
    return rows.join("");
}

/** 网站按域名分行，DNS 按地址分行。 */
function hostRow(host: CheckHost, check: IpCheck, item: CheckItem, mixed: boolean): string {
    const checking = item.status === "checking";
    const website = isWebsite(item);
    const state = (host.supported === false && (website || mixed)) || (!host.country && !checking) ? "bad" : "";
    const asn = host.asn
        ? `<span class="asn" data-tip="网络编号（ASN），同一家运营商的编号相同">AS${host.asn}</span>`
        : "";
    const owner = host.isp || asn ? `${host.isp ? `<span class="text">${esc(host.isp)}</span>` : ""}${asn}` : "";
    const ip = `<span class="ip">${esc(showIp(host.ip, check))}</span>`;
    const where = `<span class="where"><span class="place">${hostPlace(host, checking)}</span>${owner ? `<span class="owner">${icon("network")}${owner}</span>` : ""}</span>`;
    if (website) {
        return host.seen_by
            .map(
                domain => `<li data-key="${esc(domain)}" class="${state}">
            <span class="domain">${esc(domain)}</span>
            <span class="address"><span class="ip-version">${ipVersion(host.ip)}</span>${ip}</span>
            ${where}
        </li>`,
            )
            .join("");
    }
    const tags = host.seen_by.map(name => `<span class="src">${esc(name)}</span>`).join("");
    return `<li data-key="${esc(host.ip)}" class="${state}">${ip}${where}<span class="seen">${tags}</span></li>`;
}

/** 状态图标的说明：已通过、哪里不支持，或查不到的原因 */
function checkSummary(item: CheckItem): string {
    if (item.status === "checking") return "正在查";
    if (item.status === "passed") return PASSED;
    if (item.status === "unexecuted") return item.problem ?? "没有查到";
    const codes = item.hosts.flatMap(host => (host.supported === false && host.country ? host.country : []));
    return `Claude 不支持${[...new Set(codes)].map(regionName).join("、") || "这个地区"}`;
}

function checkSection(check: IpCheck, item: CheckItem): string {
    const mark = item.status === "checking" ? icon("run", "spin") : icon(MARKS[item.status] ?? "");
    const title = isWebsite(item) ? `${item.name} 出口 IP` : item.name;
    // DNS 服务器多，加一行表头
    const columns =
        item.name === "DNS" && item.hosts.length
            ? '<li class="columns" data-key="columns"><span>IP</span><span>位置和网络服务商</span><span>检测网站</span></li>'
            : "";
    const mixed = item.hosts.some(host => host.supported === true) && item.hosts.some(host => host.supported === false);
    // 出口的地址、ASN 和评估都在下面的出口一栏里
    const hosts =
        item.name === "出口"
            ? ""
            : columns +
              item.hosts.map(host => hostRow(host, check, item, mixed)).join("") +
              (isWebsite(item) ? missingSites(item).join("") : "");
    return `<section class="check-item" data-key="${esc(item.name)}" data-status="${item.status === "unexecuted" ? "failed" : item.status}">
        <div class="head"><span class="name">${esc(title)}</span><span class="value">${esc(checkValue(item))}</span>${checkMark(mark, checkSummary(item))}</div>
        ${hosts ? `<ul class="hosts${isWebsite(item) ? " websites" : ""}">${hosts}</ul>` : ""}
        ${item.name === "出口" ? exitPanel(check) : ""}
    </section>`;
}

const CHECKS_TITLE = "检查结果";

/** 检查中也能打开，查完一项显示一项 */
function openChecks(snapshot: Snapshot) {
    const check = snapshot.manager.ip_check;
    if (!check) return;
    const checking = check.status === "checking";
    // DNS 服务器多，放最后
    const [exit, claude, ...rest] = check.items.map(item => checkSection(check, item));
    const sections = [exit, claude, googleSection(check), ...rest];
    // 改写了要用户去处理，放在最前面
    if (rewrittenDomains(check)) sections.unshift(hostsSection(check));
    else sections.push(hostsSection(check));
    openDialog(
        CHECKS_TITLE,
        `<div class="dbody check-list">${sections.join("")}${environmentSection(snapshot, ip => showIp(ip, check), isMasked())}</div>`,
        `<button type="button" class="btn" data-action="recheck" ${checking ? "disabled" : ""}>${icon("sync", checking ? "spin" : "")}${checking ? "正在检查" : "重新检查"}</button>`,
        "check-dialog",
    );
}

/** 快照更新后重画打开着的检查结果；档案停了就关掉 */
function drawChecks(snapshot: Snapshot) {
    if (!dialog.open || dialog.getAttribute("aria-label") !== CHECKS_TITLE) return;
    if (snapshot.manager.ip_check) openChecks(snapshot);
    else closeDialog();
}

/** 保存后后端马上用新密钥重新检查，结果照常一项一项出来 */
async function saveIpapiKey(form: HTMLFormElement) {
    const key = String(new FormData(form).get("key") ?? "").trim();
    if (!key) {
        form.querySelector("input")?.focus();
        return toast("先填入密钥", true);
    }
    if (S.savingKey) return;
    S.savingKey = true;
    if (S.snapshot) openChecks(S.snapshot);
    try {
        await invoke("set_ipapi_key", { key });
        toast("已保存，正在查");
    } catch (error) {
        toast(String(error), true);
    }
    S.savingKey = false;
    await refresh(true);
}

/** 调后端命令，出错时提示 */
async function attempt(command: string) {
    try {
        await invoke(command);
    } catch (error) {
        toast(String(error), true);
    }
}

/** 复制的总是完整 IP，打码只管显示 */
async function copyIp(snapshot: Snapshot) {
    const ip = snapshot.manager.ip_check?.exit;
    if (!ip) return;
    try {
        await navigator.clipboard.writeText(ip);
    } catch {
        // 没有剪贴板权限时退回老办法：选中一个临时文本框再复制
        const area = document.createElement("textarea");
        area.value = ip;
        area.style.position = "fixed";
        area.style.opacity = "0";
        dialog.append(area);
        area.select();
        const copied = document.execCommand("copy");
        area.remove();
        if (!copied) return toast("没能复制，请手动选中 IP 复制", true);
    }
    toast("已复制 IP");
}

/** 重新检查全部，或只重查风险标记，不影响应用。打开着的结果马上变成正在查 */
async function recheck(command: "recheck" | "recheck_security") {
    await attempt(command);
    await refresh(true);
}

const calm = window.matchMedia("(prefers-reduced-motion: reduce)");

/** 大盾牌还在页面上 */
const launchShown = () => S.page === "profiles" && main.querySelector(".launch") !== null;

function draw(top = false) {
    const { snapshot } = S;
    if (!settling && snapshot && launchShown() && !isMoving(snapshot) && snapshot.manager.status === "running") {
        settling = "done";
        setTimeout(gather, 850);
    }
    paint(top);
}

function gather() {
    settling = "gather";
    paint(false);
    setTimeout(land, 260);
}

/** 大盾牌缩到标题旁边 */
function land() {
    const shown = launchShown();
    settling = "";
    if (shown && !calm.matches && !document.hidden) document.startViewTransition(() => paint(false));
    else paint(false);
}

function paint(top: boolean) {
    const { snapshot } = S;
    if (!snapshot) return morph(main, `<div class="loading" data-key="loading">${icon("run", "spin")}</div>`);
    drawRail();
    const pages = {
        profiles: profilesPage,
        proxies: proxiesPage,
        usage: usagePage,
        protection: protectionPage,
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

let wasRunning = false;

function applySnapshot(next: Snapshot, force: boolean) {
    const serialized = JSON.stringify(next);
    const changed = serialized !== S.lastSnapshot;
    const running = next.manager.status === "running";
    S.snapshot = next;
    S.lastSnapshot = serialized;
    testCurrent(next);
    if (S.page === "settings" && running && !wasRunning) void checkApps(true);
    wasRunning = running;
    if (!changed && !force) return;
    syncUsage(next, S.page === "usage");
    draw();
    drawMenu();
    drawProxyDialogs();
    drawChecks(next);
    reportFailures(next);
    askLink(next);
    askLan(next);
    reportOutside(next);
    offerAtStart(next.block_claude === null, () => void refresh(true).then(() => toast("已安装断网保护")));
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
    const done = snapshot?.current === id ? `已启动 ${name}` : `已切换到 ${name}`;
    await perform("activate", "activate", { id }, done);
}

async function changeLine(proxy: string, node: string) {
    const id = S.snapshot?.current;
    if (id) await perform("node", "set_line", { id, proxy, node }, `已换到 ${node}`);
}

/** 切换和删除都会清掉整个运行环境，不只是列出的应用 */
function closingNote(apps: string[]): string {
    const names = [...new Set(apps)].map(esc).join("、");
    return `<p>正在运行的 <strong>${names}</strong> 会关闭</p>`;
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
        `${kind === "profile" ? "切换到档案" : "换到节点"} ${name}`,
        notes ? `<div class="dbody">${notes}</div>` : "",
        `${cancelButton}<button class="btn primary" autofocus data-action="apply-pick" data-kind="${kind}" data-proxy="${esc(proxy)}" data-id="${esc(value)}">${kind === "profile" ? "切换" : "换节点"}</button>`,
        "confirm",
    );
}

/** 托盘点了“退出”，和其他弹窗一样在窗口里确认 */
function askQuit(apps: string[]) {
    openDialog(
        "退出 IOSwitch",
        `<div class="dbody">${apps.length ? closingNote(apps) : ""}<label class="check"><input type="checkbox" id="quit-quiet" />不再提醒</label></div>`,
        `<button type="button" class="btn" autofocus data-action="close-dialog">取消</button><button type="button" class="btn primary" data-action="quit">退出</button>`,
        "confirm",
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
    const count = profile.accounts.length;
    openDelete(
        ["删除档案", profile.name],
        icon("layers"),
        `<p>${count ? `里面的 ${count} 个账号也会删除，` : "删除后"}无法恢复</p>${used && apps.length ? closingNote(apps) : ""}`,
        `<button type="button" class="btn" autofocus data-action="manage">取消</button><button class="btn danger" data-action="confirm-delete" data-id="${esc(id)}">删除</button>`,
    );
}

/** 防止误点，确认了才创建 */
function askCreate() {
    const { setup } = S;
    if (!setup?.proxy || !setup.node || !setup.name.trim() || isBusy()) return;
    openDialog(
        `创建档案 ${setup.name.trim()}`,
        "",
        `${cancelButton}<button type="button" class="btn primary" autofocus data-action="confirm-create">确认创建</button>`,
        "confirm",
    );
}

/** 只创建，不切过去。有档案在运行时，用户自己从顶部切换 */
async function createProfile() {
    const { setup } = S;
    closeDialog();
    if (!setup?.proxy || !setup.node || isBusy()) return;
    const before = new Set(S.snapshot?.profiles.map(item => item.id));
    const { name, proxy, node } = setup;
    if (!(await perform("create", "create_profile", { name, proxy, node }))) return;
    S.setup = null;
    draw(true);
    const created = S.snapshot?.profiles.find(item => !before.has(item.id));
    toast(`已创建 ${created?.name ?? name.trim()}`);
    main.querySelector<HTMLElement>('[data-action="activate"]')?.focus();
}

async function refreshSubscription() {
    const ok = await perform("subscription", "refresh_subscription", {});
    if (!ok) return;
    const manager = S.snapshot?.manager;
    if (manager?.subscriptions.some(sub => sub.missing)) toast("线路还是连不上，请换一个节点", true);
    // 连不上的提示等下次查到出口才消失，这时还不能说线路好了
    else if (manager?.stalled) toast("订阅已更新");
    else toast("已更新，线路可以用了");
}

async function deleteProfile(id: string) {
    closeDialog();
    const name = S.snapshot ? findProfile(S.snapshot, id)?.name : "";
    if (!(await perform("delete", "delete_profile", { id }))) return;
    if (S.snapshot?.profiles.length) openManage(S.snapshot);
    toast(`已删除 ${name}`);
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
    if (offerFence(problem, () => void openTerminal(id))) return;
    const changed = windowChanged(S.snapshot?.shells.find(shell => shell.id === id));
    toast(problem || changed || "已打开终端", Boolean(problem));
}

function goTo(page: Page) {
    if (S.page === page) return;
    S.page = page;
    draw(true);
    if (page === "settings") {
        void findWindows();
        void checkApps(S.snapshot?.manager.status === "running");
    }
    if (page === "usage") void refreshUsage();
}

/** 点了右下角的弹窗。开着的对话框和新建档案会挡住要看的内容，先收起来 */
function arrive(page: Page) {
    closeMenu();
    closeDialog();
    S.setup = null;
    if (S.page === page) draw(true);
    else goTo(page);
}

let menuAnchor: HTMLElement | null = null;
let closedAnchor: HTMLElement | null = null;
let menuClosedAt = -Infinity;
/** 菜单打开时再点同一个按钮会先自动收起，这一次点击不再重新打开；点别的按钮照常打开 */
const justClosed = (target: HTMLElement) => target === closedAnchor && performance.now() - menuClosedAt <= 250;

function bindEvents() {
    // 焦点框只给键盘操作看。用鼠标点开弹窗时，默认按钮不该带一圈框
    document.addEventListener("pointerdown", () => (document.documentElement.dataset.pointer = ""), true);
    // 截图这类快捷键不算，只有用键盘移动时才显示
    document.addEventListener(
        "keydown",
        event => {
            if (/^(Tab|Arrow)/.test(event.key)) delete document.documentElement.dataset.pointer;
        },
        true,
    );
    bindTips(tipEl);
    bindLimits();
    const icons: Record<Page, string> = {
        profiles: "layers",
        proxies: "plane",
        usage: "bars",
        protection: "shield",
        settings: "gear",
    };
    PAGES.forEach((page, index) => (navs[index]!.innerHTML = icon(icons[page])));
    bindAccounts({ snapshot: () => S.snapshot, draw, refresh: () => refresh(true) });
    bindEnvironment(() => S.snapshot && drawChecks(S.snapshot));
    bindUsage(document.querySelector<HTMLElement>("#facts")!, { draw });
    bindProxies({ snapshot: () => S.snapshot, refresh: () => refresh(true) });
    bindProtection({ snapshot: () => S.snapshot, draw, refresh: () => refresh(true) });
    bindDownloads(draw, () => S.snapshot?.manager.status === "running");
    bindSettings({ snapshot: () => S.snapshot, draw, refresh: () => refresh(true) });
    bindLan({ snapshot: () => S.snapshot, draw, refresh: () => refresh(true) });

    document.addEventListener("click", event => {
        const target = (event.target as HTMLElement | null)?.closest<HTMLElement>("[data-action]");
        if (!target) return;
        if (target instanceof HTMLButtonElement && target.disabled) return;
        const action = target.dataset.action;
        if (action === "nav") {
            const page = PAGES.find(name => name === target.dataset.page);
            if (page) goTo(page);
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
            if (justClosed(target)) return;
            if (action === "pick-profile") openMenu("profile", target);
            else if (action === "pick-proxy") openMenu("proxy", target);
            else if (action === "pick-setup-proxy") openMenu("setup-proxy", target);
            else if (action === "pick-terminal") openMenu("terminal", target);
            else if (action === "pick-window") openMenu("window", target, target.dataset.shell);
            else if (action === "pick-program") openMenu("program", target, target.dataset.shell);
            else if (action === "pick-account") openMenu("account", target, id);
            else if (action === "pick-cli") openMenu("cli", target, id);
            else openNodes(findProfile(snapshot, snapshot.current)?.proxy ?? "");
        } else if (action === "pick") pick(snapshot, id);
        else if (action === "confirm-create") void createProfile();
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
        else if (action === "google") {
            openChecks(snapshot);
            dialog.querySelector('[data-key="google"]')?.scrollIntoView();
        } else if (action === "recheck") void recheck("recheck");
        else if (action === "ipapi-signup") void attempt("open_ipapi_signup");
        else if (action === "security-retry") void recheck("recheck_security");
        else if (action === "toggle-ip") {
            ipHidden = !ipHidden;
            openChecks(snapshot);
        } else if (action === "copy-ip") void copyIp(snapshot);
        else if (action === "refresh-subscription") void refreshSubscription();
        else if (action === "change-node") {
            // 再点一次是收起
            if (!justClosed(target)) openMenu("node", target, findProfile(snapshot, snapshot.current)?.proxy);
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
        if (form.id === "setup") askCreate();
        else if (form.id === "rename") void finishRename(value());
        else if (form.id === "ipapi-key") void saveIpapiKey(form);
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
        closedAnchor = menuAnchor;
        menuAnchor = null;
        S.menu = null;
        queueMicrotask(draw);
    });
    window.addEventListener("resize", closeMenu);
    main.addEventListener("scroll", closeMenu);
    // 设置页开着，切出去装完终端再回来
    window.addEventListener("focus", () => S.page === "settings" && void findWindows());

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
void listen("refresh", () => void refresh(true));
void listen<Page>("go", event => arrive(event.payload));

/** 操作进行中读得更勤，状态变化能及时显示 */
async function poll(first = false) {
    await refresh(first);
    // 测延迟时逐个出结果，也读得勤一些
    const lively =
        S.action ||
        S.snapshot?.manager.web.some(web => !web.open) ||
        S.snapshot?.manager.desktop.some(item => !item.open) ||
        S.snapshot?.proxies.some(proxy => proxy.testing || proxy.updating);
    window.setTimeout(() => void poll(), lively ? 250 : 800);
}
void poll(true);

let measuring = false;
/** 看别的页面时也接着读，回来就有得看。缩到托盘后不读 */
async function measureSpeed() {
    if (document.hidden || measuring) return;
    if (!S.snapshot || !hasSpeed(S.snapshot)) return resetSpeed();
    measuring = true;
    try {
        addTraffic(await invoke<Traffic>("traffic"), performance.now());
    } catch {
        // 内核刚停，下一次快照就会收起来
        resetSpeed();
    } finally {
        measuring = false;
    }
    if (S.page === "profiles") draw();
}
window.setInterval(() => void measureSpeed(), SPEED_EVERY);
// “几分钟前”随时间变化
window.setInterval(() => draw(), 60_000);
window.setInterval(() => {
    if (!document.hidden && S.page === "usage") void refreshUsage();
}, 5_000);
