/** 代理页，以及导入和编辑弹窗 */
import { invoke } from "@tauri-apps/api/core";

import { moveTo, zoomOf } from "./dom";
import { plainError } from "./errors";
import type { Proxy, Snapshot } from "./types";
import {
    closeDialog,
    dialog,
    errorLine,
    esc,
    formatAgo,
    formatDate,
    icon,
    liveTag,
    openDelete,
    openDialog,
    toast,
    usageLevel,
} from "./ui";

interface Host {
    snapshot: () => Snapshot | null;
    refresh: () => Promise<void>;
}

let host: Host;

/** 编辑弹窗。名称和间隔只记打开时的值，正在输入的内容留在输入框里 */
let editing: {
    id: string;
    name: string;
    auto: boolean;
    /** 开关现在的状态，决定是否显示间隔 */
    autoNow: boolean;
    minutes: string;
    /** 间隔输入框里最近一次有效的内容 */
    typed: string;
    error: string;
    confirming: boolean;
    fromMenu: boolean;
    busy: boolean;
} | null = null;

let importing: { error: string; busy: boolean; done: ((id: string) => void) | null } | null = null;

export const findProxy = (snapshot: Snapshot | null, id: string | null | undefined): Proxy | undefined =>
    snapshot?.proxies.find(proxy => proxy.id === id);

/** 测不通，或者线路断了 */
export const timeoutTag = '<span class="ms bad">超时</span>';

export function delayTag(proxy: Proxy, node: string): string {
    const delay = proxy.delays[node];
    if (delay === undefined) return '<span class="ms"></span>';
    if (delay === null) return '<span class="ms">…</span>';
    if (delay === 0) return timeoutTag;
    const level = delay < 250 ? "good" : delay < 400 ? "fair" : "slow";
    return `<span class="ms ${level}">${delay}</span>`;
}

/** 测试中不禁用按钮，否则键盘焦点会丢。后端会忽略重复的请求 */
export const testButton = (proxy: Proxy) =>
    `<button type="button" class="icon" data-key="test" data-action="test-proxy" data-id="${esc(proxy.id)}" data-tip="测试延迟" aria-label="测试延迟" aria-disabled="${proxy.testing}">${icon("sync", proxy.testing ? "spin" : "")}</button>`;

async function testProxy(id: string, node?: string) {
    try {
        await invoke("test_proxy", { id, node });
        await host.refresh();
    } catch (error) {
        toast(String(error), true);
    }
}

/** 第一次打开某个代理的节点列表时自动测一次。之前只测过档案正在用的节点也算没测过 */
export function testOnce(proxy: Proxy | undefined) {
    if (proxy && proxy.nodes.some(node => !(node.name in proxy.delays))) void testProxy(proxy.id);
}

/** 档案运行后只测正在用的节点，不用等全部测完才看到 */
export function testNode(proxy: Proxy, node: string) {
    if (!(node in proxy.delays) && proxy.nodes.some(item => item.name === node)) void testProxy(proxy.id, node);
}

const gigabytes = (bytes: number) => String(Number((bytes / 1024 ** 3).toFixed(1)));

/** `users` 是用它的档案名，正在运行的排第一 */
function card(proxy: Proxy, used: boolean, users: string[]): string {
    const problem = proxy.failure ? ["更新失败", proxy.failure.reason] : proxy.error ? ["读取失败", proxy.error] : null;
    const time = problem
        ? `<span class="s-warn" data-tip="${esc(plainError(problem[1]!))}">${problem[0]}</span>`
        : `<span>${esc(formatAgo(proxy.updated))}</span>`;
    const { usage } = proxy;
    const percent = usage ? Math.min(100, Math.round((usage.used / usage.total) * 100)) : 0;
    const traffic = usage
        ? `<span class="pair" data-key="usage"><span>${gigabytes(usage.used)} / ${gigabytes(usage.total)} GB</span>${usage.expire ? `<span>${formatDate(usage.expire * 1000)} 到期</span>` : ""}</span><span class="meter ${usageLevel(percent)}" data-key="meter"><i style="width:${percent}%"></i></span>`
        : "";
    const names = esc(users.join("、"));
    const people = users.length
        ? `<span class="used-by" data-key="used-by">${icon("layers")}<span class="cut" data-tip="${names}" data-tip-cut>${names}</span></span>`
        : "";
    const sync =
        proxy.kind === "url"
            ? `<button type="button" class="icon sync" data-action="update-proxy" data-id="${esc(proxy.id)}" data-tip="更新" aria-label="更新 ${esc(proxy.name)}" ${proxy.updating ? "disabled" : ""}>${icon("sync", proxy.updating ? "spin" : "")}</button>`
            : "";
    return `<article class="proxy ${proxy.kind} ${used ? "live" : ""}" data-key="${esc(proxy.id)}">
        <button type="button" class="face" data-action="edit-proxy" data-id="${esc(proxy.id)}">
            <span class="face-top">${icon("plane")}<span class="cut" data-tip="${esc(proxy.name)}" data-tip-cut>${esc(proxy.name)}</span>${used ? liveTag("使用中") : ""}</span>
            <span class="pair" data-key="from">${proxy.host ? `<span class="cut" data-key="host">${esc(proxy.host)}</span>` : ""}${time}</span>${traffic}${people}
        </button>${sync}
    </article>`;
}

export function proxiesPage(snapshot: Snapshot): string {
    const current = snapshot.profiles.find(profile => profile.id === snapshot.current);
    const add = `<button class="btn" data-action="import">${icon("plus")}导入</button>`;
    if (!snapshot.proxies.length) {
        return `<div class="wrap enter" data-key="proxies"><div class="row title"><h1 class="grow">代理</h1></div><div class="empty blank" data-key="blank"><div class="logo">${icon("plane")}</div><h2>还没有代理</h2><button class="btn primary" data-action="import">${icon("plus")}导入</button></div></div>`;
    }
    const profiles = [...snapshot.profiles].sort((a, b) => Number(b === current) - Number(a === current));
    const cards = snapshot.proxies.map(proxy =>
        card(
            proxy,
            proxy.id === current?.proxy,
            profiles.filter(profile => profile.proxy === proxy.id).map(profile => profile.name),
        ),
    );
    return `<div class="wrap enter" data-key="proxies"><div class="row title"><h1 class="grow">代理</h1>${add}</div><div class="proxies" data-key="list">${cards.join("")}</div></div>`;
}

// ===== 导入 =====
/** `done` 在导入成功后收到新代理的编号 */
export function openImport(done: ((id: string) => void) | null = null) {
    importing = { error: "", busy: false, done };
    drawImport();
}

function drawImport() {
    const snapshot = host.snapshot();
    if (!importing || !snapshot) return;
    const { busy, error } = importing;
    const rows = snapshot.importable.map(
        (item, index) =>
            `<label class="choice" data-key="${esc(item.uid)}"><input type="checkbox" name="uid" value="${esc(item.uid)}" ${index ? "" : "autofocus"} />${icon("plane")}<span class="grow cut">${esc(item.name)}</span></label>`,
    );
    const verge = rows.length
        ? `<p class="caption" data-key="verge">Clash Verge</p><div class="pick-list" data-key="list">${rows.join("")}</div><hr />`
        : "";
    openDialog(
        "导入代理",
        `<form class="dbody" id="import-form" novalidate>${verge}<div class="add" data-key="add"><input class="field grow" name="address" aria-label="订阅地址或文件路径" placeholder="订阅地址或文件路径" autocomplete="off" spellcheck="false" ${rows.length ? "" : "autofocus"} /><button type="button" class="btn" data-action="pick-file">选择文件</button></div>${errorLine(error)}</form>`,
        `<button class="btn primary" form="import-form" ${busy ? "disabled" : ""}>${busy ? icon("run", "spin") : ""}导入</button>`,
        "form",
    );
}

async function submitImport(form: HTMLFormElement) {
    const task = importing;
    if (!task || task.busy) return;
    const data = new FormData(form);
    const uids = data.getAll("uid").map(String);
    const address = String(data.get("address") ?? "").trim();
    const web = /^https?:\/\/[^\s/]+/i.test(address);
    if (address && !web && !/\.ya?ml"?$/i.test(address)) task.error = "请输入订阅地址或 YAML 文件路径";
    else if (!address && !uids.length) task.error = "请选择代理或输入地址";
    else task.error = "";
    if (task.error) return drawImport();
    task.busy = true;
    drawImport();
    let ids: string[] = [];
    try {
        ids = await invoke<string[]>("import_proxies", { uids, address });
    } catch (error) {
        task.error = String(error);
    }
    task.busy = false;
    await host.refresh();
    // 下载期间弹窗可能已经关掉
    const open = importing === task;
    if (task.error) return open ? drawImport() : toast(task.error, true);
    const names = ids.map(id => findProxy(host.snapshot(), id)?.name).filter(Boolean);
    toast(names.length === 1 ? `已导入 ${names[0]}` : `已导入 ${ids.length} 个代理`);
    if (!open) return;
    closeDialog();
    const last = ids.at(-1);
    if (!last) return;
    task.done?.(last);
    // 代理多时新卡片在最后，可能在屏幕外
    document.querySelector(`.proxy[data-key="${CSS.escape(last)}"]`)?.scrollIntoView({ block: "nearest" });
}

async function pickFile() {
    try {
        const path = await invoke<string | null>("pick_file");
        const input = dialog.querySelector<HTMLInputElement>("#import-form [name=address]");
        if (!path || !input || !importing) return;
        input.value = path;
        importing.error = "";
        drawImport();
        input.focus();
    } catch (error) {
        toast(String(error), true);
    }
}

// ===== 编辑 =====
function openEdit(proxy: Proxy, fromMenu = false) {
    editing = {
        id: proxy.id,
        name: proxy.name,
        auto: proxy.auto_update,
        autoNow: proxy.auto_update,
        minutes: String(proxy.interval_minutes),
        typed: String(proxy.interval_minutes),
        error: "",
        confirming: fromMenu,
        fromMenu,
        busy: false,
    };
    drawEdit();
    if (!fromMenu) testOnce(proxy);
}

function drawEdit() {
    const snapshot = host.snapshot();
    const proxy = findProxy(snapshot, editing?.id);
    if (!editing || !snapshot) return;
    if (!proxy) return closeDialog();
    if (editing.confirming) {
        const { busy } = editing;
        const off = busy ? "disabled" : "";
        return openDelete(
            ["删除代理", proxy.name],
            icon("plane"),
            "<p>删除后无法恢复</p>",
            `<button type="button" class="btn" autofocus data-action="cancel-delete-proxy" ${off}>取消</button><button type="button" class="btn danger" data-action="confirm-delete-proxy" ${off}>${busy ? icon("run", "spin") : ""}删除</button>`,
        );
    }
    const users = snapshot.profiles.filter(profile => profile.proxy === proxy.id);
    const people = users.length
        ? `<h3 id="users-label" data-key="users-label">${users.length} 个档案正在使用</h3><ul class="users" aria-labelledby="users-label">${users
              .map(
                  user =>
                      `<li data-key="${esc(user.id)}"><span class="tile">${icon("layers")}</span><span class="grow"><span class="cut" data-tip="${esc(user.name)}" data-tip-cut>${esc(user.name)}</span><small class="cut" data-tip="${esc(user.node)}" data-tip-cut>${esc(user.node)}</small></span>${user.id === snapshot.current ? liveTag("使用中") : ""}</li>`,
              )
              .join("")}</ul>`
        : "";
    const schedule =
        proxy.kind === "url"
            ? `<div class="set" data-key="set"><label>自动更新<input type="checkbox" role="switch" class="switch" id="proxy-auto" ${editing.auto ? "checked" : ""} /></label><label data-key="every" ${editing.autoNow ? "" : "hidden"}>更新间隔<span class="num"><input id="proxy-minutes" inputmode="numeric" autocomplete="off" value="${esc(editing.minutes)}" />分钟</span></label></div>`
            : "";
    const rows = proxy.nodes.map(
        node =>
            `<li data-key="${esc(node.name)}"><span class="grow cut" data-tip="${esc(node.name)}" data-tip-cut>${esc(node.name)}</span>${delayTag(proxy, node.name)}</li>`,
    );
    const remove = users.length ? "" : `<button type="button" class="remove" data-action="delete-proxy">删除</button>`;
    openDialog(
        "编辑代理",
        `<form class="dbody" id="proxy-form" novalidate><section class="about"><label class="name" for="proxy-name">名称</label><input class="field" id="proxy-name" maxlength="30" autocomplete="off" autofocus value="${esc(editing.name)}" />${people}${schedule}${errorLine(editing.error)}</section><section class="node-list"><div class="list-head"><h3>节点</h3>${testButton(proxy)}</div><ul class="rows" aria-label="节点">${rows.join("")}</ul></section></form>`,
        `${remove}<button class="btn primary" form="proxy-form" data-key="save" ${editing.busy ? "disabled" : ""}>保存</button>`,
        "form edit",
    );
}

const field = (id: string) => dialog.querySelector<HTMLInputElement>(`#${id}`);

async function submitEdit() {
    const task = editing;
    const proxy = findProxy(host.snapshot(), task?.id);
    if (!task || !proxy || task.busy) return;
    const name = field("proxy-name")?.value.trim() ?? "";
    const auto = field("proxy-auto")?.checked ?? proxy.auto_update;
    const minutes = Number(field("proxy-minutes")?.value || (auto ? 0 : proxy.interval_minutes));
    const fail = (text: string, id: string) => {
        task.error = text;
        drawEdit();
        field(id)?.focus();
    };
    if (!name) return fail("请输入名称", "proxy-name");
    if (proxy.kind === "url" && !(minutes > 0)) return fail("请输入更新间隔", "proxy-minutes");
    task.busy = true;
    drawEdit();
    let problem = "";
    try {
        await invoke("save_proxy", {
            id: task.id,
            name,
            autoUpdate: auto,
            intervalMinutes: proxy.kind === "url" ? minutes : proxy.interval_minutes,
        });
    } catch (error) {
        problem = String(error);
    }
    task.busy = false;
    await host.refresh();
    const open = editing === task;
    if (problem) return open ? fail(problem, "proxy-name") : toast(problem, true);
    if (open) closeDialog();
    toast(`已保存 ${name}`);
}

/** 先确认再删除。输入到一半的内容先记下，取消后还在 */
function confirmDelete() {
    if (!editing || editing.busy) return;
    editing.name = field("proxy-name")?.value ?? editing.name;
    editing.minutes = field("proxy-minutes")?.value || editing.minutes;
    editing.typed = editing.minutes;
    editing.auto = editing.autoNow;
    editing.error = "";
    editing.confirming = true;
    drawEdit();
}

function cancelDelete() {
    if (!editing || editing.busy) return;
    if (editing.fromMenu) return closeDialog();
    editing.confirming = false;
    drawEdit();
}

async function deleteProxy() {
    const task = editing;
    if (!task?.confirming || task.busy) return;
    const name = findProxy(host.snapshot(), task.id)?.name ?? "";
    task.busy = true;
    drawEdit();
    let problem = "";
    try {
        await invoke("delete_proxy", { id: task.id });
    } catch (error) {
        problem = String(error);
    }
    task.busy = false;
    const open = editing === task;
    if (!problem) {
        if (open) closeDialog();
        toast(`已删除 ${name}`);
    } else if (open) {
        // 回到编辑弹窗，原因写在里面
        task.error = problem;
        task.confirming = false;
    } else toast(problem, true);
    await host.refresh();
    drawEdit();
}

async function updateProxy(id: string) {
    const work = invoke("update_proxy", { id });
    // 先显示转圈，再等下载结束
    void host.refresh();
    let problem = "";
    try {
        await work;
    } catch (error) {
        problem = String(error);
    }
    await host.refresh();
    toast(problem || `已更新 ${findProxy(host.snapshot(), id)?.name ?? ""}`, Boolean(problem));
}

/** 快照更新后重画打开着的弹窗，正在输入的内容不变 */
export function drawProxyDialogs() {
    if (!dialog.open) return;
    drawImport();
    drawEdit();
}

function yamlLine(line: string) {
    const match = /^(\s*(?:- )?)([^:]+):(\s.*|$)/.exec(line);
    const prefix = match ? `${esc(match[1])}<span class="yaml-key">${esc(match[2])}</span>:` : "";
    const value = match ? match[3] : line;
    const kind = /^\s*\d+(?:\.\d+)?$/.test(value) ? "number" : "value";
    return `${prefix}<span class="yaml-${kind}">${esc(value)}</span>`;
}

/**
 * 按 YAML 的缩进生成可折叠的树。serde_yaml 的列表短横线和父键同列，所以短横线行的层级要再深一点。
 * 折叠状态按同级序号记，显示或隐藏敏感字段时行号会变，序号不变。
 */
function yamlTree(text: string, folded: Set<string>) {
    const lines = text.replace(/\n$/, "").split(/\r?\n/);
    const levels = lines.map(line => line.search(/\S/) * 2 + Number(/^\s*-(?: |$)/.test(line)));
    const stack = [{ level: -1, path: "", children: 0 }];
    const html: string[] = [];
    for (const [i, line] of lines.entries()) {
        while (stack.length > 1 && stack[stack.length - 1].level >= levels[i]) {
            stack.pop();
            html.push("</details>");
        }
        const parent = stack[stack.length - 1];
        const path = `${parent.path}/${parent.children++}`;
        const row = `<span class="gutter" data-line="${i + 1}"></span>${yamlLine(line)}`;
        if (levels[i + 1] > levels[i]) {
            stack.push({ level: levels[i], path, children: 0 });
            html.push(`<details data-path="${path}" ${folded.has(path) ? "" : "open"}><summary>${row}</summary>`);
        } else html.push(`<div>${row}</div>`);
    }
    return html.join("") + "</details>".repeat(stack.length - 1);
}

async function viewFile(proxy: Proxy) {
    openDialog("查看文件", '<div class="dbody yaml-loading">正在读取…</div>', "", "file-view");
    const loading = dialog.querySelector(".yaml-loading");
    try {
        const read = (reveal: boolean) => invoke<string>("proxy_file", { id: proxy.id, reveal });
        const masked = await read(false);
        if (!dialog.open || !loading?.isConnected) return;
        openDialog(
            "查看文件",
            `<div class="file-meta"><span class="cut grow">${esc(proxy.name)}</span><button type="button" class="mini"></button></div><div class="yaml" tabindex="0" aria-label="YAML 配置">${yamlTree(masked, new Set())}</div>`,
            "",
            "file-view",
        );
        const eye = dialog.querySelector<HTMLButtonElement>(".file-meta .mini")!;
        const yaml = dialog.querySelector<HTMLElement>(".yaml")!;
        let visible = false;
        function setVisible(show: boolean) {
            visible = show;
            eye.innerHTML = icon(show ? "eye" : "eyeOff");
            eye.dataset.tip = show ? "隐藏敏感字段" : "显示敏感字段";
            eye.setAttribute("aria-label", eye.dataset.tip);
            eye.setAttribute("aria-pressed", String(show));
        }
        setVisible(false);
        eye.onclick = async () => {
            eye.disabled = true;
            try {
                const lines = visible ? masked : await read(true);
                if (!dialog.open || !eye.isConnected) return;
                const folded = new Set(
                    Array.from(
                        yaml.querySelectorAll<HTMLDetailsElement>("details:not([open])"),
                        block => block.dataset.path!,
                    ),
                );
                const top = yaml.scrollTop;
                yaml.innerHTML = yamlTree(lines, folded);
                yaml.scrollTop = top;
                setVisible(!visible);
            } catch (error) {
                if (dialog.open && eye.isConnected) toast(plainError(String(error)), true);
            } finally {
                eye.disabled = false;
            }
        };
    } catch (error) {
        if (dialog.open && loading?.isConnected) loading.textContent = plainError(String(error));
    }
}

function bindCardMenu() {
    const menu = document.createElement("div");
    menu.popover = "auto";
    menu.className = "proxy-menu";
    menu.setAttribute("role", "menu");
    document.body.append(menu);
    document.addEventListener("contextmenu", event => {
        const card = event.target instanceof Element ? event.target.closest<HTMLElement>("article.proxy") : null;
        const snapshot = host.snapshot();
        const proxy = findProxy(snapshot, card?.dataset.key);
        if (!card || !snapshot || !proxy || dialog.open) return;
        event.preventDefault();
        const used = snapshot.profiles.some(profile => profile.proxy === proxy.id);
        menu.innerHTML = `<button role="menuitem">${icon("file")}查看文件</button>${used ? "" : `<button role="menuitem" class="delete">${icon("trash")}删除</button>`}`;
        menu.onclick = click => {
            const button = click.target instanceof Element && click.target.closest("button");
            if (!button) return;
            menu.hidePopover();
            const current = host.snapshot();
            const selected = findProxy(current, proxy.id);
            if (!current || !selected) return;
            if (!button.classList.contains("delete")) void viewFile(selected);
            else if (!current.profiles.some(profile => profile.proxy === selected.id)) openEdit(selected, true);
        };
        menu.showPopover();
        const zoom = zoomOf(menu);
        const right = innerWidth - menu.offsetWidth * zoom - 6;
        const bottom = innerHeight - menu.offsetHeight * zoom - 6;
        moveTo(menu, Math.max(6, Math.min(event.clientX, right)), Math.max(6, Math.min(event.clientY, bottom)));
        menu.querySelector("button")?.focus({ preventScroll: true });
    });
    menu.addEventListener("keydown", event => {
        if (event.key === "Tab") return menu.hidePopover();
        if (event.key !== "ArrowDown" && event.key !== "ArrowUp") return;
        event.preventDefault();
        const buttons = menu.querySelectorAll("button");
        buttons[document.activeElement === buttons[0] ? buttons.length - 1 : 0].focus();
    });
    window.addEventListener("resize", () => menu.hidePopover());
}

export function bindProxies(target: Host) {
    host = target;
    bindCardMenu();
    document.addEventListener("click", event => {
        const button = event.target instanceof Element ? event.target.closest<HTMLElement>("[data-action]") : null;
        if (!button || (button instanceof HTMLButtonElement && button.disabled)) return;
        const id = button.dataset.id ?? "";
        const proxy = findProxy(host.snapshot(), id);
        const { action } = button.dataset;
        if (action === "import") openImport();
        else if (action === "pick-file") void pickFile();
        else if (action === "edit-proxy" && proxy) openEdit(proxy);
        else if (action === "update-proxy") void updateProxy(id);
        else if (action === "test-proxy" && !proxy?.testing) void testProxy(id);
        else if (action === "delete-proxy") confirmDelete();
        else if (action === "cancel-delete-proxy") cancelDelete();
        else if (action === "confirm-delete-proxy") void deleteProxy();
    });
    dialog.addEventListener("submit", event => {
        const form = event.target;
        if (!(form instanceof HTMLFormElement)) return;
        if (form.id === "import-form") void submitImport(form);
        else if (form.id === "proxy-form") void submitEdit();
    });
    dialog.addEventListener("input", event => {
        const input = event.target;
        if (!(input instanceof HTMLInputElement)) return;
        // 间隔只留大于 0 的整数，最多 6 位
        if (input.id === "proxy-minutes" && editing) {
            if (/^([1-9]\d{0,5})?$/.test(input.value)) editing.typed = input.value;
            else input.value = editing.typed;
        }
        if (importing?.error) {
            importing.error = "";
            drawImport();
        }
        if (!editing) return;
        if (input.id === "proxy-auto") editing.autoNow = input.checked;
        else if (!editing.error) return;
        editing.error = "";
        drawEdit();
    });
    dialog.addEventListener("focusout", event => {
        const input = event.target;
        if (input instanceof HTMLInputElement && input.id === "proxy-minutes" && !input.value && editing)
            input.value = editing.typed = editing.minutes;
    });
    dialog.addEventListener("close", () => {
        if (!dialog.open && dialog.classList.contains("file-view")) dialog.replaceChildren();
        editing = null;
        importing = null;
    });
}
