import { invoke } from "@tauri-apps/api/core";

import { appName, kindLogo } from "./accounts";
import { browserLogo, browserName } from "./browsers";
import { downloads } from "./downloads";
import { lanRow } from "./lan";
import type { BrowserEntry, Platform, ShellId, ShellSettings, Snapshot, Window } from "./types";
import { closeDialog, esc, icon, openDialog, toast } from "./ui";

/** 刚选下、后端还没保存完的窗口，先显示出来 */
let pending: { shell: ShellId; window: Window; seq: number } | null = null;
let pendingSeq = 0;
/** 刚改下、后端还没保存完的开关，避免轮询快照把开关弹回去 */
const pendingSwitches = new Map<string, { on: boolean; seq: number }>();
let switchSeq = 0;
/** 改了“Claude防护”，正在等管理员确认 */
let confirming = false;
/** 正在保存或删除 ipapi.is 密钥 */
let savingKey = false;
/** 正在打开系统文件/文件夹选择框 */
let picking = false;
/** 设置页里正在更换 ipapi.is 密钥 */
let editingKey = false;

const switchChecked = (id: string, value: boolean | null) =>
    (pendingSwitches.get(id)?.on ?? Boolean(value)) ? "checked" : "";

/** 夹在中文里的名字，挨着英文的那一边留空格 */
const spaced = (name: string) =>
    `${/^[\x21-\x7e]/.test(name) ? " " : ""}${name}${/[\x21-\x7e]$/.test(name) ? " " : ""}`;

const windowName = (shell: ShellSettings, id: Window) => shell.windows.find(item => item.id === id)?.name ?? "其他";

/** 选过的窗口不见了，说明这次换成了哪个。没换时为空 */
export function windowChanged(shell: ShellSettings | undefined): string {
    if (!shell?.window_missing) return "";
    const [missing, used] = [shell.window_missing, windowName(shell, shell.window)].map(name => spaced(name).trimEnd());
    return `没有找到${missing}，已改用${used}`;
}

/** 路径后面跟一个“更改”，没有路径时是“选择”。`menu` 是点了弹出菜单，不直接选文件 */
const pathLine = (shell: ShellId, path: string, action: string, missing: string, menu = false) =>
    `<span class="cut ${path ? "" : "s-warn"}" data-tip="${esc(path)}" data-tip-cut>${esc(path || missing)}</span><button type="button" class="link" data-action="${action}" data-shell="${shell}" ${menu ? 'aria-haspopup="listbox"' : ""}>${path ? "更改" : "选择"}</button>`;

/** 一种终端一行：左边名字和程序位置，右边选窗口。选“其他”时下面展开终端程序和参数 */
function shellRow(shell: ShellSettings, menuOpen: boolean): string {
    const window = pending?.shell === shell.id ? pending.window : shell.window;
    const custom = window === "custom";
    return `<div class="shell" data-key="${shell.id}">
        <div class="shell-main" data-key="main">
            <div class="shell-text">
                <div class="shell-name">${esc(shell.name)}</div>
                <div class="shell-path">${pathLine(shell.id, shell.program, shell.versions.length ? "pick-program" : "settings-shell", "没有找到", shell.versions.length > 0)}</div>
                ${shell.window_missing && pending?.shell !== shell.id ? `<div class="shell-note s-warn" data-key="window">${esc(windowChanged(shell))}</div>` : ""}
            </div>
            <button class="chip select" data-action="pick-window" data-shell="${shell.id}" aria-haspopup="listbox" aria-expanded="${menuOpen}" aria-label="${esc(shell.name)}的窗口"><span class="grow">${windowName(shell, window)}</span>${icon("down")}</button>
        </div>
        <div class="fold ${custom ? "shown" : ""}" data-key="custom" ${custom ? "" : "inert"}><div>
            <div class="shell-extra">
                <div class="extra-row" data-key="terminal"><span class="label">终端程序</span><div class="shell-path">${pathLine(shell.id, shell.terminal, "settings-terminal", "还没有选择")}</div></div>
                <label class="extra-row" data-key="args"><span class="label">参数</span><input class="field" data-shell="${shell.id}" name="terminal-args" value="${esc(shell.terminal_args)}" placeholder="例如 -e {command}" autocomplete="off" spellcheck="false" /></label>
            </div>
        </div></div>
    </div>`;
}

/** ipapi.is 密钥：一行。没填时直接给填写框；填过显示后四位，可以更换、删除 */
function ipapiRow(snapshot: Snapshot): string {
    const tail = snapshot.ipapi_key_tail;
    const form = (cancel: boolean) => `<form class="key-form" id="ipapi-key-settings">
        <input class="field" name="key" placeholder="需要 ipapi.is 密钥" autocomplete="off" spellcheck="false" aria-label="ipapi.is 密钥" ${cancel ? "autofocus" : ""} />
        <button type="submit" class="btn primary">保存</button>
        ${cancel ? `<button type="button" class="link" data-action="key-cancel">取消</button>` : `<button type="button" class="link" data-action="ipapi-signup">免费申请</button>`}
    </form>`;
    const right =
        tail === null
            ? form(false)
            : editingKey
              ? form(true)
              : `<div class="key-actions">${tail ? `<span class="key-tail" data-tip="已填密钥的后四位">···${esc(tail)}</span>` : ""}<button type="button" class="link" data-action="key-change">更换</button><button type="button" class="link danger" data-action="key-clear">删除</button></div>`;
    return `<div class="key-pref" data-key="ipapi"><span class="key-name">ipapi.is 密钥</span>${right}</div>`;
}

function setIpapiKey(key: string | null) {
    if (savingKey) return;
    savingKey = true;
    const [command, args, done] =
        key === null
            ? (["clear_ipapi_key", {}, "已删除密钥"] as const)
            : (["set_ipapi_key", { key }, "已保存密钥"] as const);
    void commit(command, args, done, ok => {
        savingKey = false;
        if (ok) editingKey = false;
    });
}

/** Edge 和 Chrome 用哪个程序。自动找到的直接用，装了几个版本或装在别处时可以换 */
function browserRow({ id, name, program }: BrowserEntry): string {
    return `<div class="key-pref" data-key="${id}"><span class="key-name with-logo">${browserLogo(id)}${name}</span><div class="key-actions"><span class="place cut" data-tip="${esc(program)}" data-tip-cut>${esc(program || "未安装")}</span><button type="button" class="link" data-action="pick-program" data-shell="${id}" aria-haspopup="listbox">${program ? "更改" : "选择"}</button></div></div>`;
}

/** 正在搬浏览器数据，可能要一会儿 */
let moving = false;

function placeRow(snapshot: Snapshot): string {
    const right = moving
        ? `<span class="place" role="status">${icon("run", "spin")}正在移动</span>`
        : `<span class="place cut" data-tip="${esc(snapshot.browsers_dir)}" data-tip-cut>${esc(snapshot.browsers_dir)}</span><button type="button" class="link" data-action="place-change">更改</button>${snapshot.browsers_moved ? `<button type="button" class="link" data-action="place-reset">恢复默认</button>` : ""}`;
    return `<div class="key-pref" data-key="place"><span class="key-name">数据存放位置</span><div class="key-actions">${right}</div></div>`;
}

/** 还没确认的新位置，空着是默认位置 */
let place: string | null = null;

/** 开着的网页版和桌面应用要先关掉，问过再动 */
function askMove(next: string | null) {
    if (moving) return;
    const snapshot = host?.snapshot();
    const { web = [], desktop = [] } = snapshot?.manager ?? {};
    const accounts = snapshot?.profiles.flatMap(profile => profile.accounts) ?? [];
    const apps = accounts.filter(({ id }) => desktop.some(item => item.account === id));
    place = next;
    const open = [...web.map(item => browserName(item.browser)), ...apps.map(item => appName(item.kind))];
    if (!open.length) return movePlace();
    const names = [...new Set(open)].join("、");
    openDialog(
        "更改数据存放位置",
        `<div class="dbody"><p>正在运行的 <strong>${names}</strong> 会关闭</p></div>`,
        '<button type="button" class="btn" data-action="close-dialog">取消</button><button type="button" class="btn primary" autofocus data-action="place-move">更改</button>',
        "confirm",
    );
}

function movePlace() {
    if (moving) return;
    moving = true;
    host?.draw();
    void commit("set_browsers_dir", { dir: place }, "已更改数据存放位置", () => (moving = false));
}

/** 拦不拦从外面打开的桌面应用，哪个应用看图标 */
const guardRow = (kind: Platform, id: string, on: boolean) =>
    `<div class="row pref" data-key="${id}"><span class="with-logo">外部拦截<span class="app-logo" data-tip="${appName(kind)}">${kindLogo(kind)}</span></span><input type="checkbox" role="switch" class="switch" id="${id}" aria-label="外部拦截 ${appName(kind)}" ${switchChecked(id, on)} /></div>`;

/** `menuShell` 是窗口菜单正打开的那种终端 */
export function settingsPage(snapshot: Snapshot, menuShell: string | null): string {
    return `<div class="wrap enter" data-key="settings">
        <div class="row title"><h1 class="grow">设置</h1></div>
        <section class="card group" data-key="terminal">
            <div class="row group-head" data-key="head">${icon("term")}<h2>终端</h2></div>
            <div class="shells" data-key="shells">${snapshot.shells.map(shell => shellRow(shell, shell.id === menuShell)).join("")}</div>
        </section>
        <section class="card group" data-key="network">
            <div class="row group-head" data-key="head">${icon("network")}<h2>网络</h2></div>
            <div class="row pref" data-key="timezone"><span>时区跟随出口${snapshot.timezone_failed ? '<span class="pref-bad" role="status">没能改 Windows 的时区</span>' : ""}</span><input type="checkbox" role="switch" class="switch" id="follow-timezone" aria-label="时区跟随出口" ${switchChecked("follow-timezone", snapshot.follow_timezone)} /></div>
            <div class="row pref" data-key="system-language"><span>系统语言跟随出口${snapshot.system_language_failed ? '<span class="pref-bad" role="status">没能改 Windows 的语言</span>' : ""}</span><input type="checkbox" role="switch" class="switch" id="follow-system-language" aria-label="系统语言跟随出口" ${switchChecked("follow-system-language", snapshot.follow_system_language)} /></div>
            <div class="row pref" data-key="claude"><span>Claude防护</span><span class="key-actions">${confirming ? `<span class="place" role="status">${icon("run", "spin")}等待管理员确认</span>` : ""}<input type="checkbox" role="switch" class="switch" id="block-claude" aria-label="Claude防护" ${switchChecked("block-claude", snapshot.block_claude)} ${confirming ? "disabled" : ""} /></span></div>
            <div class="row pref" data-key="ipv6"><span>IPv6</span><span class="switch-lock" data-tip="为防止泄露，IPv6 已关闭"><input type="checkbox" role="switch" class="switch locked" aria-label="IPv6" aria-description="为防止泄露，IPv6 已关闭" disabled /></span></div>
            ${lanRow(snapshot)}
            ${ipapiRow(snapshot)}
        </section>
        ${downloads(snapshot.manager.status === "running")}
        <section class="card group" data-key="apps">
            <div class="row group-head" data-key="head">${icon("window")}<h2>应用</h2></div>
            ${guardRow("GPT", "guard-chatgpt", snapshot.guard_chatgpt)}
            ${guardRow("Claude", "guard-claude", snapshot.guard_claude)}
            ${guardRow("Gemini", "guard-antigravity", snapshot.guard_antigravity)}
        </section>
        <section class="card group" data-key="browser">
            <div class="row group-head" data-key="head">${icon("globe")}<h2>浏览器</h2></div>
            ${snapshot.browsers.map(browserRow).join("")}
            <div class="row pref" data-key="language"><span>语言跟随出口</span><input type="checkbox" role="switch" class="switch" id="follow-language" aria-label="语言跟随出口" ${switchChecked("follow-language", snapshot.follow_language)} /></div>
            <div class="row pref" data-key="trackers"><span>防广告跟踪</span><input type="checkbox" role="switch" class="switch" id="block-trackers" aria-label="防广告跟踪" ${switchChecked("block-trackers", snapshot.block_trackers)} /></div>
            <div class="row pref" data-key="webrtc"><span>WebRTC 防护</span><span class="switch-lock" data-tip="为防止泄露，WebRTC 防护已开启"><input type="checkbox" role="switch" class="switch locked" aria-label="WebRTC 防护" aria-description="为防止泄露，WebRTC 防护已开启" checked disabled /></span></div>
            ${placeRow(snapshot)}
        </section>
        <section class="card group" data-key="quit">
            <div class="row pref" data-key="confirm"><span>退出前确认</span><input type="checkbox" role="switch" class="switch" id="confirm-quit" aria-label="退出前确认" ${switchChecked("confirm-quit", snapshot.confirm_quit)} /></div>
        </section>
    </div>`;
}

/** 窗口菜单的选项：电脑上找到的窗口，最后可以自己选终端程序 */
export function windowChoices(snapshot: Snapshot, id: string) {
    const shell = snapshot.shells.find(item => item.id === id);
    if (!shell) return [];
    const current = pending?.shell === id ? pending.window : shell.window;
    return [...shell.windows, { id: "custom" as const, name: "其他" }].map(item => ({
        value: item.id,
        name: item.name,
        used: item.id === current,
        divided: item.id === "custom",
    }));
}

/** 程序菜单里的“选择文件”，不会和路径重复 */
const BROWSE = "browse";

const browse = (divided: boolean) => ({ value: BROWSE, name: "选择文件", used: false, note: undefined, divided });

const samePath = (one: string, other: string) => one.toLowerCase() === other.toLowerCase();

function browserChoices({ program, versions }: BrowserEntry) {
    // 同一个版本装了两份时，写出路径才分得清
    const twice = (name: string) => versions.filter(item => item.name === name).length > 1;
    const items = versions.map(item => ({
        value: item.program,
        name: item.name,
        used: samePath(item.program, program),
        note: twice(item.name) ? item.program : undefined,
        divided: false,
    }));
    return [...items, browse(items.length > 0)];
}

async function chooseBrowser(browser: BrowserEntry, value: string) {
    const program = value === BROWSE ? await pick("pick_program") : value;
    if (!program || samePath(program, browser.program)) return;
    const name = browser.versions.find(item => samePath(item.program, program))?.name ?? `选择的 ${browser.name}`;
    await commit("set_browser_program", { browser: browser.id, program }, `已换成 ${name}，下次打开网页版时生效`);
}

/** 电脑上找到的几个版本，最后可以自己选文件 */
export function programChoices(snapshot: Snapshot, id: string) {
    const browser = snapshot.browsers.find(item => item.id === id);
    if (browser) return browserChoices(browser);
    const shell = snapshot.shells.find(item => item.id === id);
    const items = (shell?.versions ?? []).map(({ name, program }) => ({
        value: program,
        name,
        used: samePath(program, shell?.program ?? ""),
        divided: false,
    }));
    return [...items, browse(true)];
}

type Patch = Partial<Record<"program" | "window" | "terminal" | "terminal_args", string>>;

interface Host {
    snapshot: () => Snapshot | null;
    draw: () => void;
    refresh: () => Promise<void>;
}

let host: Host | null = null;
let queue: Promise<void> = Promise.resolve();

/** 排着队调后端保存设置，避免连续点击互相覆盖，也不锁整页导致无关按钮闪烁 */
function commit(command: string, args: Record<string, unknown>, done: string, settle?: (ok: boolean) => void) {
    if (!host) return Promise.resolve();
    const run = async () => {
        let problem = "";
        try {
            await invoke(command, args);
        } catch (error) {
            problem = String(error);
        }
        await host?.refresh();
        settle?.(!problem);
        host?.draw();
        toast(problem || done, Boolean(problem));
    };
    queue = queue.then(run, run);
    return queue;
}

let finding = false;

/** 重新找电脑上装了哪些终端窗口。没找完不再找，免得连不上的网络盘越积越多 */
export async function findWindows() {
    if (finding) return;
    finding = true;
    try {
        await invoke("find_windows");
        await host?.refresh();
    } catch {
        // 没找成就照上次的列，下次进来再找
    } finally {
        finding = false;
    }
}

/** 保存某个终端的一部分设置 */
const save = (shell: ShellId, patch: Patch, done: string, seq?: number) =>
    commit("set_shell", { patch: { shell, ...patch } }, done, () => {
        if (seq !== undefined && pending?.seq === seq) pending = null;
    });

async function pick(command: "pick_program" | "pick_folder"): Promise<string | null> {
    if (picking) return null;
    picking = true;
    try {
        return await invoke<string | null>(command);
    } catch (error) {
        toast(String(error), true);
        return null;
    } finally {
        picking = false;
    }
}

/** 先选文件，取消就什么都不改 */
async function pickThen(shell: ShellId, patch: (path: string) => Patch, done: string) {
    const path = await pick("pick_program");
    if (path) await save(shell, patch(path), done);
}

const findShell = (id: string | undefined) => host?.snapshot()?.shells.find(shell => shell.id === id);

const changed = (shell: ShellSettings) => `已换成选择的${spaced(shell.name)}`;

/** 程序菜单里选了一项 */
export function chooseProgram(id: string, value: string) {
    const browser = host?.snapshot()?.browsers.find(item => item.id === id);
    if (browser) return void chooseBrowser(browser, value);
    const shell = findShell(id);
    if (!shell) return;
    if (value === BROWSE) return void pickThen(shell.id, program => ({ program }), changed(shell));
    const version = shell.versions.find(item => item.program === value);
    if (!version || samePath(value, shell.program)) return;
    void save(shell.id, { program: value }, `已换成 ${version.name}`);
}

/** 窗口菜单里选了一项 */
export function chooseWindow(id: string, value: string) {
    const shell = findShell(id);
    if (!shell) return;
    const custom = value === "custom";
    const item = shell.windows.find(window => window.id === value);
    const current = pending?.shell === shell.id ? pending.window : shell.window;
    // 自动换上的窗口点一下就定下来，以后不再提示
    if ((!custom && !item) || (value === current && !shell.window_missing)) return;
    const where = item?.name ?? "选择的终端程序";
    const done = `${spaced(shell.name).trimStart()}以后在${spaced(where)}里打开`;
    // 还没选终端程序时先选
    if (custom && !shell.terminal) {
        void pickThen(shell.id, terminal => ({ terminal, window: "custom" }), done);
        return;
    }
    const window = item?.id ?? "custom";
    const seq = ++pendingSeq;
    pending = { shell: shell.id, window, seq };
    host?.draw();
    void save(shell.id, { window }, done, seq);
}

/** 开关类设置：先按新位置显示，没存成功再回到原来的位置 */
function setSwitch(input: HTMLInputElement, command: string, done: string, more: Record<string, unknown> = {}) {
    const { id, checked: on } = input;
    const seq = ++switchSeq;
    pendingSwitches.set(id, { on, seq });
    host?.draw();
    void commit(command, { on, ...more }, done, ok => {
        if (id === "block-claude") confirming = false;
        if (pendingSwitches.get(id)?.seq === seq) pendingSwitches.delete(id);
        if (!ok && !pendingSwitches.has(id)) input.checked = !on;
    });
}

function setGuard(input: HTMLInputElement, kind: Platform) {
    const app = appName(kind);
    const done = input.checked ? `外面打开的 ${app} 会拦下` : `不再拦外面打开的 ${app}`;
    setSwitch(input, "set_guard_app", done, { kind });
}

export function bindSettings(next: Host) {
    host = next;
    document.addEventListener("click", event => {
        const target = (event.target as HTMLElement | null)?.closest<HTMLButtonElement>("button[data-action]");
        if (!target || target.disabled) return;
        const { action } = target.dataset;
        if (action === "key-change" || action === "key-cancel") {
            if (savingKey) return;
            editingKey = action === "key-change";
            host?.draw();
            if (editingKey) document.querySelector<HTMLInputElement>("#ipapi-key-settings input")?.focus();
            return;
        }
        if (action === "key-clear") return setIpapiKey(null);
        if (action === "place-change") return void (!moving && pick("pick_folder").then(dir => dir && askMove(dir)));
        if (action === "place-reset") return askMove(null);
        if (action === "place-move") {
            closeDialog();
            return movePlace();
        }
        const shell = findShell(target.dataset.shell);
        if (!shell) return;
        if (action === "settings-shell") void pickThen(shell.id, program => ({ program }), changed(shell));
        else if (action === "settings-terminal")
            void pickThen(shell.id, terminal => ({ terminal, window: "custom" }), "已换成选择的终端程序");
    });
    document.addEventListener("submit", event => {
        const form = event.target;
        if (!(form instanceof HTMLFormElement) || form.id !== "ipapi-key-settings") return;
        event.preventDefault();
        const key = String(new FormData(form).get("key") ?? "").trim();
        if (!key) {
            form.querySelector("input")?.focus();
            return toast("先填入密钥", true);
        }
        setIpapiKey(key);
    });
    // 改完参数，回车或移开焦点时保存
    document.addEventListener("change", event => {
        const input = event.target;
        if (!(input instanceof HTMLInputElement)) return;
        const on = input.checked;
        if (input.id === "confirm-quit")
            return setSwitch(input, "set_confirm_quit", on ? "退出前会先确认" : "退出时不再确认");
        if (input.id === "follow-timezone")
            return setSwitch(
                input,
                "set_follow_timezone",
                on ? "电脑和终端的时区会跟随出口" : "已换回原来的时区，开着的终端重新打开后生效",
            );
        if (input.id === "follow-system-language")
            return setSwitch(
                input,
                "set_follow_system_language",
                on
                    ? "Windows 的语言、格式和地区会跟随出口，新打开的程序生效"
                    : "已换回原来的语言、格式和地区，新打开的程序生效",
            );
        if (input.id === "follow-language")
            return setSwitch(
                input,
                "set_follow_language",
                on ? "语言会跟随出口，下次打开网页版和终端时生效" : "语言不再跟随出口，下次打开网页版和终端时生效",
            );
        if (input.id === "block-trackers")
            return setSwitch(
                input,
                "set_block_trackers",
                on ? "已打开防广告跟踪，刷新网页后生效" : "已关闭防广告跟踪，刷新网页后生效",
            );
        if (input.id === "guard-chatgpt") return setGuard(input, "GPT");
        if (input.id === "guard-antigravity") return setGuard(input, "Gemini");
        if (input.id === "guard-claude") return setGuard(input, "Claude");
        if (input.id === "block-claude") {
            if (confirming) return;
            confirming = true;
            return setSwitch(
                input,
                "set_block_claude",
                on ? "已打开Claude防护，重启日常浏览器后生效" : "已关闭Claude防护，重启日常浏览器后生效",
            );
        }
        if (input.name !== "terminal-args") return;
        const shell = findShell(input.dataset.shell);
        if (shell && input.value.trim() !== shell.terminal_args)
            void save(shell.id, { terminal_args: input.value }, "参数已保存");
    });
}
