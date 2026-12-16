import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

import { bindTips, morph, placeMenu } from "./dom";
import {
    bindProxies,
    delayTag,
    drawProxyDialogs,
    findProxy,
    openImport,
    proxiesPage,
    testButton,
    testOnce,
} from "./proxies";
import type { Profile, Snapshot, Status, Subscription, TestResult, Verdict } from "./types";
import { closeDialog, dialog, esc, icon, iconButton, openDialog, toast } from "./ui";

const PAGES = ["profiles", "proxies", "tests"] as const;

type Page = (typeof PAGES)[number];

/** 就地展开的列表：档案、代理、某个代理的节点，以及新建档案时选代理 */
type MenuKind = "profile" | "proxy" | "node" | "setup-proxy";

interface UiState {
    snapshot: Snapshot | null;
    page: Page;
    action: string | null;
    /** 新建档案页，关闭时为 null */
    setup: { name: string; proxy: string | null; node: string | null } | null;
    /** `proxy` 是节点列表所属的代理 */
    menu: { kind: MenuKind; proxy: string; active: number } | null;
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

const main = document.querySelector<HTMLElement>("#main")!;
const menuEl = document.querySelector<HTMLElement>("#menu")!;
const tipEl = document.querySelector<HTMLElement>("#tip")!;
const kernelEl = document.querySelector<HTMLElement>("#kernel")!;
const navs = PAGES.map(page => document.querySelector<HTMLButtonElement>(`#nav-${page}`)!);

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

function drawRail(snapshot: Snapshot) {
    const offline = snapshot.manager.subscriptions.some(sub => sub.missing);
    const meta = offline ? { label: "网络已断开", dot: "bad" } : statusMeta(snapshot.manager.status);
    const endpoint = snapshot.manager.endpoint;
    const label = endpoint ? `${meta.label}，127.0.0.1:${endpoint.proxy_port}` : meta.label;
    kernelEl.setAttribute("aria-label", label);
    kernelEl.dataset.tip = label;
    morph(kernelEl, snapshot.manager.status === "starting" ? icon("run", "spin") : `<i class="dot ${meta.dot}"></i>`);
    for (const nav of navs) {
        if (nav.dataset.page === S.page) nav.setAttribute("aria-current", "page");
        else nav.removeAttribute("aria-current");
    }
}

function findProfile(snapshot: Snapshot, id: string | null): Profile | undefined {
    return snapshot.profiles.find(profile => profile.id === id);
}

function appIcon(id: string): string {
    if (id === "powershell") return "term";
    if (id === "codex") return "code";
    return "globe";
}

/** 当前线路的订阅有问题时返回它，正常时不显示任何提示 */
function brokenSubscription(snapshot: Snapshot): Subscription | undefined {
    const { subscriptions } = snapshot.manager;
    return subscriptions.find(sub => sub.missing) ?? subscriptions.find(sub => sub.failure);
}

function chipsRow(snapshot: Snapshot, profile: Profile): string {
    const { manager } = snapshot;
    const off = isBusy(snapshot) ? "disabled" : "";
    const proxy = findProxy(snapshot, profile.proxy);
    const lost = proxy && !proxy.error && !proxy.nodes.some(node => node.name === profile.node);
    const open = (...kinds: MenuKind[]) => Boolean(S.menu && kinds.includes(S.menu.kind));
    const name = esc(proxy?.name ?? "");
    const sub = brokenSubscription(snapshot);
    const chips = [
        `<div class="line" data-key="line"><button class="chip" id="chip-proxy" data-action="pick-proxy" aria-haspopup="listbox" aria-expanded="${open("proxy")}" ${off}>${icon("route")}<span class="muted">代理</span><b class="cut" data-tip="${name}" data-tip-cut>${name}</b>${icon("down")}</button><button class="chip" id="chip-node" data-action="pick-node" aria-haspopup="listbox" aria-expanded="${open("node")}" ${off}><span class="muted">节点</span><b class="cut" data-tip="${esc(profile.node)}" data-tip-cut>${esc(profile.node)}</b>${icon("down")}</button></div>`,
    ];
    if (sub?.failure && !sub.missing) {
        const busy = S.action === "subscription";
        chips.push(
            `<button class="chip enter warn" data-key="sub" data-action="refresh-subscription" data-tip="${esc(sub.failure.reason)}，点击重试" ${off}>${icon("sync", busy ? "spin" : "")}订阅更新失败</button>`,
        );
    } else if (lost && !sub) {
        chips.push(`<span class="chip enter warn" data-key="lost">${icon("fail")}节点不存在</span>`);
    }
    // 出口和检查结果都是失效前的，断网时不再成立
    if (manager.status === "running" && !sub?.missing) {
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

/** 节点没了就等于断网。直接写在页面上，旁边就能换，不用先点开再看 */
function offlineCard(snapshot: Snapshot, profile: Profile): string {
    if (!snapshot.manager.subscriptions.some(sub => sub.missing)) return "";
    // 没了的也可能是线路里的中转，这时不能说成是所选节点
    const kept = findProxy(snapshot, profile.proxy)?.nodes.some(node => node.name === profile.node);
    const off = isBusy(snapshot) ? "disabled" : "";
    const busy = S.action === "subscription";
    return `<section class="card offline enter" data-key="offline" role="alert">
        <div class="logo">${icon("offline")}</div>
        <div class="grow"><h2>网络已断开</h2><p>${kept ? "当前线路" : `${esc(profile.node)} `}已不可用</p></div>
        <button type="button" class="icon" data-key="retry" data-action="refresh-subscription" data-tip="重新检查" aria-label="重新检查" ${off}>${icon("sync", busy ? "spin" : "")}</button>
        <button class="btn primary" data-key="change" data-action="change-node" aria-haspopup="listbox" ${off}>换节点</button>
    </section>`;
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
    const problems = snapshot.core_available
        ? ""
        : `<div class="error">${icon("fail")}<span>没有找到内置内核：${esc(snapshot.core_file)}</span></div>`;
    if (!profile) {
        const any = snapshot.profiles.length > 0;
        return `<div class="wrap enter" data-key="profiles">${head}${problems}<div class="empty blank" data-key="blank"><div class="logo">${icon("layers")}</div><h2>${any ? "没有使用中的档案" : "还没有档案"}</h2><button class="btn primary" data-action="${any ? "pick-profile" : "new-profile"}">${any ? "选择档案" : `${icon("plus")}新建档案`}</button></div></div>`;
    }
    const body =
        running && !isMoving(snapshot)
            ? offlineCard(snapshot, profile) + appsSection(snapshot)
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
            `<button type="button" class="option" role="radio" data-key="${esc(node.name)}" data-action="setup-node" data-id="${esc(node.name)}" aria-checked="${node.name === setup.node}" tabindex="${node.name === stop ? 0 : -1}"><span class="cut grow" data-tip="${esc(node.name)}" data-tip-cut>${esc(node.name)}</span><small>${esc(node.kind)}</small>${proxy ? delayTag(proxy, node.name) : ""}${icon("check")}</button>`,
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
        const proxy = findProxy(snapshot, menu.proxy);
        if (!proxy) return [];
        return proxy.nodes.map(item => ({
            value: item.name,
            name: item.name,
            note: item.kind,
            tail: delayTag(proxy, item.name),
            used: proxy.id === current?.proxy && item.name === current.node,
        }));
    }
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

function openMenu(kind: MenuKind, anchor: HTMLElement, proxy = "") {
    const { snapshot } = S;
    if (!snapshot) return;
    S.menu = { kind, proxy, active: 0 };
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
    if (kind === "node") testOnce(findProxy(snapshot, proxy));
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
    const proxy = menu.kind === "node" ? findProxy(snapshot, menu.proxy) : undefined;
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
    const { kind, proxy } = menu;
    const used = menuItems(snapshot, menu).some(item => item.used && item.value === value);
    closeMenu();
    if (kind === "setup-proxy") return value === IMPORT ? openImport(chooseSetupProxy) : chooseSetupProxy(value);
    if (used) return;
    if (kind === "proxy") openNodes(value);
    else if (snapshot.manager.apps.length) confirmPick(snapshot, kind, value, proxy);
    else void applyPick(kind, value, proxy);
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
        await perform("rename", "rename_profile", { id, name });
    }
    if (dialog.open && dialog.getAttribute("aria-label") === "管理档案") openManage(S.snapshot);
}

const cancelButton = '<button type="button" class="btn" data-action="close-dialog">取消</button>';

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
    return `<div class="wrap tests" data-key="tests">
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
    const pages = { profiles: profilesPage, proxies: proxiesPage, tests: testsPage };
    morph(main, pages[S.page](snapshot));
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

async function changeLine(proxy: string, node: string) {
    const id = S.snapshot?.current;
    if (id) await perform("node", "set_line", { id, proxy, node });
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
    openDialog(
        `${kind === "profile" ? "切换到" : "换到"}“${name}”？`,
        apps.length ? `<div class="dbody">${closingNote(apps)}</div>` : "",
        `${cancelButton}<button class="btn primary" autofocus data-action="apply-pick" data-kind="${kind}" data-proxy="${esc(proxy)}" data-id="${esc(value)}">${kind === "profile" ? "切换" : "换节点"}</button>`,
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
}

/** 成功后提示自己消失，只有仍不可用时才说一声 */
async function refreshSubscription() {
    const ok = await perform("subscription", "refresh_subscription", {});
    if (ok && S.snapshot?.manager.subscriptions.some(sub => sub.missing)) toast("仍不可用", true);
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
    const icons: Record<Page, string> = { profiles: "layers", proxies: "route", tests: "shield" };
    PAGES.forEach((page, index) => (navs[index]!.innerHTML = icon(icons[page])));
    bindProxies({ snapshot: () => S.snapshot, refresh: () => refresh(true) });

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
        else if (action === "copy") void copy(id);
        else if (action === "checks") openChecks(snapshot);
        else if (action === "refresh-subscription") void refreshSubscription();
        else if (action === "change-node") {
            // 再点一次是收起
            if (performance.now() - menuClosedAt > 250)
                openMenu("node", target, findProfile(snapshot, snapshot.current)?.proxy);
        } else if (action === "launch") void launchApp(id);
        else if (action === "run-tests") void runTests(null);
        else if (action === "run-test" && id) void runTests([id]);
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

    void listen<TestResult>("test-result", event => {
        applyTestResult(event.payload);
    });
}

bindEvents();
draw();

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
