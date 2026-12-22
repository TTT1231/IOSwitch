import { invoke } from "@tauri-apps/api/core";

import type { ShellId, ShellSettings, Snapshot, Window } from "./types";
import { esc, icon, toast } from "./ui";

const WINDOWS: { id: Window; name: string }[] = [
    { id: "windows-terminal", name: "Windows Terminal" },
    { id: "console", name: "控制台窗口" },
    { id: "custom", name: "其他" },
];

/** 刚选下、后端还没保存完的窗口，先显示出来 */
let pending: { shell: ShellId; window: Window } | null = null;
let saving = false;
/** 设置页里正在更换 ipapi.is 密钥 */
let editingKey = false;

/** 中文里夹的英文名两边留空格 */
const spaced = (name: string) => (/^[\x20-\x7e]+$/.test(name) ? ` ${name} ` : name);

const windowName = (id: Window) => WINDOWS.find(item => item.id === id)?.name ?? "";

/** 路径后面跟一个“更改”，没有路径时是“选择” */
const pathLine = (shell: ShellId, path: string, action: string, missing: string) =>
    `<span class="cut ${path ? "" : "s-warn"}" data-tip="${esc(path)}" data-tip-cut>${esc(path || missing)}</span><button type="button" class="link" data-action="${action}" data-shell="${shell}" ${saving ? "disabled" : ""}>${path ? "更改" : "选择"}</button>`;

/** 一种终端一行：左边名字和程序位置，右边选窗口。选“其他”时下面展开终端程序和参数 */
function shellRow(shell: ShellSettings, menuOpen: boolean): string {
    const window = pending?.shell === shell.id ? pending.window : shell.window;
    const custom = window === "custom";
    return `<div class="shell" data-key="${shell.id}">
        <div class="shell-main" data-key="main">
            <div class="shell-text">
                <div class="shell-name">${esc(shell.name)}</div>
                <div class="shell-path">${pathLine(shell.id, shell.program, "settings-shell", "没有找到")}</div>
            </div>
            <button class="chip select" data-action="pick-window" data-shell="${shell.id}" aria-haspopup="listbox" aria-expanded="${menuOpen}" aria-label="${esc(shell.name)}的窗口" ${saving ? "disabled" : ""}><span class="grow">${windowName(window)}</span>${icon("down")}</button>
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
    const off = saving ? "disabled" : "";
    const form = (cancel: boolean) => `<form class="key-form" id="ipapi-key-settings">
        <input class="field" name="key" placeholder="需要 ipapi.is 密钥" autocomplete="off" spellcheck="false" aria-label="ipapi.is 密钥" ${cancel ? "autofocus" : ""} />
        <button type="submit" class="btn primary" ${off}>保存</button>
        ${cancel ? `<button type="button" class="link" data-action="key-cancel" ${off}>取消</button>` : `<button type="button" class="link" data-action="ipapi-signup">免费申请</button>`}
    </form>`;
    const right =
        tail === null
            ? form(false)
            : editingKey
              ? form(true)
              : `<div class="key-actions">${tail ? `<span class="key-tail" data-tip="已填密钥的后四位">···${esc(tail)}</span>` : ""}<button type="button" class="link" data-action="key-change" ${off}>更换</button><button type="button" class="link danger" data-action="key-clear" ${off}>删除</button></div>`;
    return `<div class="key-pref" data-key="ipapi"><span class="key-name">ipapi.is 密钥</span>${right}</div>`;
}

function setIpapiKey(key: string | null) {
    if (saving) return;
    const [command, args, done] =
        key === null
            ? (["clear_ipapi_key", {}, "已删除密钥"] as const)
            : (["set_ipapi_key", { key }, "已保存密钥"] as const);
    void commit(command, args, done, ok => {
        if (ok) editingKey = false;
    });
}

/** `menuShell` 是窗口菜单正打开的那种终端 */
export function settingsPage(snapshot: Snapshot, menuShell: string | null): string {
    return `<div class="wrap enter" data-key="settings">
        <div class="row title"><h1 class="grow">设置</h1></div>
        <section class="card group" data-key="terminal">
            <div class="row group-head" data-key="head">${icon("term")}<h2>终端</h2></div>
            <div class="shells" data-key="shells">${snapshot.shells.map(shell => shellRow(shell, shell.id === menuShell)).join("")}</div>
        </section>
        <section class="card group" data-key="check">
            <div class="row group-head" data-key="head">${icon("shield")}<h2>出口检查</h2></div>
            ${ipapiRow(snapshot)}
        </section>
        <section class="card group" data-key="browser">
            <div class="row group-head" data-key="head">${icon("globe")}<h2>浏览器</h2></div>
            <label class="row pref" data-key="webrtc">WebRTC 防护<input type="checkbox" role="switch" class="switch" id="webrtc-guard" ${snapshot.webrtc_guard ? "checked" : ""} ${saving ? "disabled" : ""} /></label>
        </section>
        <section class="card group" data-key="quit">
            <label class="row pref" data-key="confirm">退出前确认<input type="checkbox" role="switch" class="switch" id="confirm-quit" ${snapshot.confirm_quit ? "checked" : ""} ${saving ? "disabled" : ""} /></label>
        </section>
    </div>`;
}

/** 窗口菜单的选项。没装 Windows Terminal 时照样列出，选了会提示去安装 */
export function windowChoices(snapshot: Snapshot, id: string) {
    const shell = snapshot.shells.find(item => item.id === id);
    const current = pending?.shell === id ? pending.window : shell?.window;
    return WINDOWS.map(item => ({
        value: item.id,
        name: item.name,
        used: item.id === current,
        note: item.id === "windows-terminal" && shell && !shell.windows_terminal ? "未安装" : undefined,
    }));
}

type Patch = Partial<Record<"program" | "window" | "terminal" | "terminal_args", string>>;

interface Host {
    snapshot: () => Snapshot | null;
    draw: () => void;
    refresh: () => Promise<void>;
}

let host: Host | null = null;

/** 调后端保存设置，期间锁住设置页。`settle` 在重画前收尾 */
async function commit(command: string, args: Record<string, unknown>, done: string, settle?: (ok: boolean) => void) {
    if (!host) return;
    saving = true;
    host.draw();
    let problem = "";
    try {
        await invoke(command, args);
    } catch (error) {
        problem = String(error);
    }
    await host.refresh();
    saving = false;
    settle?.(!problem);
    host.draw();
    toast(problem || done, Boolean(problem));
}

/** 保存某个终端的一部分设置 */
const save = (shell: ShellId, patch: Patch, done: string) =>
    commit("set_shell", { patch: { shell, ...patch } }, done, () => (pending = null));

async function pickProgram(): Promise<string | null> {
    try {
        return await invoke<string | null>("pick_program");
    } catch (error) {
        toast(String(error), true);
        return null;
    }
}

/** 先选文件，取消就什么都不改 */
async function pickThen(shell: ShellId, patch: (path: string) => Patch, done: string) {
    const path = await pickProgram();
    if (path) await save(shell, patch(path), done);
}

const findShell = (id: string | undefined) => host?.snapshot()?.shells.find(shell => shell.id === id);

/** 窗口菜单里选了一项 */
export function chooseWindow(id: string, value: string) {
    const shell = findShell(id);
    const item = WINDOWS.find(window => window.id === value);
    if (!shell || !item || saving || item.id === shell.window) return;
    const where = item.id === "custom" ? "选择的终端程序" : item.name;
    const done = `${spaced(shell.name).trimStart()}以后在${spaced(where)}里打开`;
    // 还没选终端程序时先选
    if (item.id === "custom" && !shell.terminal) {
        void pickThen(shell.id, terminal => ({ terminal, window: "custom" }), done);
        return;
    }
    pending = { shell: shell.id, window: item.id };
    void save(shell.id, { window: item.id }, done);
}

/** 开关类设置：没存成功就回到原来的位置 */
function setSwitch(input: HTMLInputElement, command: string, done: string) {
    const on = input.checked;
    void commit(command, { on }, done, ok => {
        if (!ok) input.checked = !on;
    });
}

export function bindSettings(next: Host) {
    host = next;
    document.addEventListener("click", event => {
        const target = (event.target as HTMLElement | null)?.closest<HTMLButtonElement>("button[data-action]");
        if (!target || target.disabled || saving) return;
        const { action } = target.dataset;
        if (action === "key-change" || action === "key-cancel") {
            editingKey = action === "key-change";
            host?.draw();
            if (editingKey) document.querySelector<HTMLInputElement>("#ipapi-key-settings input")?.focus();
            return;
        }
        if (action === "key-clear") return setIpapiKey(null);
        const shell = findShell(target.dataset.shell);
        if (!shell) return;
        if (action === "settings-shell")
            void pickThen(shell.id, program => ({ program }), `已换成选择的${spaced(shell.name)}`);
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
        if (input.id === "webrtc-guard")
            return setSwitch(
                input,
                "set_webrtc_guard",
                on ? "WebRTC 防护已开启，下次打开网页版时生效" : "WebRTC 防护已关闭，下次打开网页版时生效",
            );
        if (input.name !== "terminal-args") return;
        const shell = findShell(input.dataset.shell);
        if (shell && input.value.trim() !== shell.terminal_args)
            void save(shell.id, { terminal_args: input.value }, "参数已保存");
    });
}
