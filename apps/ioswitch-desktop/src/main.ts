import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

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
    error: string | null;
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
    source: string;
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
    apps: AppEntry[];
    running_tests: boolean;
}

interface UiState {
    snapshot: Snapshot | null;
    page: "profiles" | "tests";
    action: string | null;
    sourceDraft: string | null;
    nodeFilter: string;
    confirmNode: string | null;
    refreshing: boolean;
    lastSnapshot: string;
}

const S: UiState = {
    snapshot: null,
    page: "profiles",
    action: null,
    sourceDraft: null,
    nodeFilter: "",
    confirmNode: null,
    refreshing: false,
    lastSnapshot: "",
};

const ICONS: Record<string, string> = {
    layers: '<path d="m12 3 9 5-9 5-9-5zM3 12.5l9 5 9-5M3 17l9 5 9-5"/>',
    shield: '<path d="M12 3 4.5 6v5.5c0 4.6 3.1 7.9 7.5 9.5 4.4-1.6 7.5-4.9 7.5-9.5V6z"/>',
    route: '<circle cx="5.5" cy="18.5" r="2.5"/><circle cx="18.5" cy="5.5" r="2.5"/><path d="M8 18.5h8a3.2 3.2 0 0 0 0-6.5H8a3.2 3.2 0 0 1 0-6.5h8"/>',
    term: '<rect x="3" y="4" width="18" height="16" rx="2"/><path d="m7 9 3 3-3 3M13 15h4"/>',
    sync: '<path d="M20 11a8 8 0 0 0-14.5-3.5L4 9M4 4v5h5M4 13a8 8 0 0 0 14.5 3.5L20 15M20 20v-5h-5"/>',
    play: '<path d="M7 4.5v15l12-7.5z" fill="currentColor"/>',
    stop: '<rect x="6" y="6" width="12" height="12" rx="1" fill="currentColor"/>',
    check: '<path d="m5 12.5 4.5 4.5L19 7.5"/>',
    x: '<path d="m6 6 12 12M18 6 6 18"/>',
    fail: '<circle cx="12" cy="12" r="9"/><path d="m9 9 6 6M15 9l-6 6"/>',
    pass: '<circle cx="12" cy="12" r="9"/><path d="m8 12.5 2.8 2.8L16 9.5"/>',
    run: '<path d="M12 3a9 9 0 1 0 9 9"/>',
    dash: '<path d="M5 12h14"/>',
    globe: '<circle cx="12" cy="12" r="9"/><path d="M3 12h18M12 3c5 5 5 13 0 18M12 3c-5 5-5 13 0 18"/>',
    code: '<path d="m8 8-4 4 4 4M16 8l4 4-4 4M14 4l-4 16"/>',
};

const main = document.querySelector<HTMLElement>("#main")!;
const dialog = document.querySelector<HTMLDialogElement>("#dialog")!;
const toastEl = document.querySelector<HTMLElement>("#toast")!;
const kernelEl = document.querySelector<HTMLElement>("#kernel")!;
const navProfiles = document.querySelector<HTMLButtonElement>("#nav-profiles")!;
const navTests = document.querySelector<HTMLButtonElement>("#nav-tests")!;

const icon = (name: string, cls = "") =>
    `<svg class="i ${cls}" viewBox="0 0 24 24" aria-hidden="true">${ICONS[name] ?? ""}</svg>`;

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
    return S.action !== null || Boolean(snapshot?.running_tests);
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
    if (toastEl.matches(":popover-open")) toastEl.hidePopover();
    toastEl.showPopover();
    clearTimeout(toastTimer);
    toastTimer = window.setTimeout(() => toastEl.hidePopover(), 4000);
}

function openDialog(title: string, body: string, footer: string) {
    dialog.innerHTML = `<div class="dhead"><h2>${esc(title)}</h2><button class="icon" data-action="close-dialog" aria-label="关闭">${icon("x")}</button></div><div class="dbody">${body}</div><div class="dfoot">${footer}</div>`;
    if (!dialog.open) dialog.showModal();
}

function closeDialog() {
    if (dialog.open) dialog.close();
}

function renderMain(html: string, preserveScroll: boolean) {
    const active = document.activeElement;
    const activeId = active instanceof HTMLElement && main.contains(active) ? active.id : "";
    const selection =
        active instanceof HTMLInputElement && active.selectionStart !== null
            ? [active.selectionStart, active.selectionEnd ?? active.selectionStart]
            : null;
    const scrollTop = main.scrollTop;
    main.innerHTML = html;
    if (activeId) {
        const element = document.getElementById(activeId);
        if (element instanceof HTMLInputElement) {
            element.focus();
            if (selection) element.setSelectionRange(selection[0], selection[1]);
        } else {
            element?.focus();
        }
    }
    main.scrollTop = preserveScroll ? scrollTop : 0;
}

function drawRail(snapshot: Snapshot) {
    const meta = statusMeta(snapshot.manager.status);
    const endpoint = snapshot.manager.endpoint;
    kernelEl.setAttribute(
        "aria-label",
        endpoint ? `内核${meta.label}，127.0.0.1:${endpoint.proxy_port}` : `内核${meta.label}`,
    );
    kernelEl.innerHTML =
        snapshot.manager.status === "starting" ? icon("run", "spin") : `<i class="dot ${meta.dot}"></i>`;
    if (S.page === "profiles") navProfiles.setAttribute("aria-current", "page");
    else navProfiles.removeAttribute("aria-current");
    if (S.page === "tests") navTests.setAttribute("aria-current", "page");
    else navTests.removeAttribute("aria-current");
}

function currentPanel(snapshot: Snapshot, busy: boolean): string {
    const manager = snapshot.manager;
    const status = manager.status;
    const parts: string[] = [];
    if (status === "running" && manager.profile) {
        const endpoint = manager.endpoint;
        parts.push(
            `<div class="row" style="gap:10px;flex-wrap:wrap"><h2 class="profile-name cut grow">${esc(manager.profile)}</h2><span class="tag ok">运行中</span></div>`,
        );
        const chips: string[] = [];
        if (endpoint) {
            chips.push(
                `<span class="chip">${icon("route")}代理 127.0.0.1:${endpoint.proxy_port}</span>`,
                `<span class="chip">${icon("shield")}控制 127.0.0.1:${endpoint.controller_port}</span>`,
                `<span class="chip">${icon("term")}内核 PID ${endpoint.core_pid}</span>`,
            );
        }
        if (manager.exit_ip) {
            chips.push(`<span class="chip">${icon("globe")}出口 IP ${esc(manager.exit_ip)}</span>`);
        }
        if (chips.length) parts.push(`<div class="meta-grid">${chips.join("")}</div>`);
        if (manager.checks.length) {
            parts.push(
                `<ul class="checks">${manager.checks
                    .map(
                        check =>
                            `<li><span class="name">${esc(check.name)}</span><span class="value">${esc(check.value)}</span></li>`,
                    )
                    .join("")}</ul>`,
            );
        }
    } else if (status === "starting") {
        parts.push(
            `<h2 class="profile-name cut">${esc(manager.profile ?? "")}</h2>`,
            `<p class="note">${icon("run", "spin")} 正在启动内核并核对出口，全部通过后才会启动应用。</p>`,
        );
    } else if (status === "failed") {
        parts.push(
            `<h2 class="profile-name cut">${esc(manager.profile ?? "档案")}</h2>`,
            `<div class="error">${icon("fail")}<span>${esc(manager.error ?? "档案启动失败")}</span></div>`,
            `<p class="note">内核没有运行，受管应用不会启动。修正后可以重试激活。</p>`,
        );
    } else {
        parts.push(
            `<div class="empty">还没有激活的档案<br /><span class="small">选择一个节点后点“激活”。</span></div>`,
        );
    }
    if (snapshot.last_switch) {
        const last = snapshot.last_switch;
        parts.push(
            `<p class="note">上次切换：${esc(last.from)} → ${esc(last.to)}；旧内核 PID ${last.old_core_pid}，旧端口 ${last.old_proxy_port} / ${last.old_controller_port}。</p>`,
        );
    }
    parts.push(
        `<p class="note">内核日志（不含密钥，位于运行目录之外）</p><code class="path">${esc(snapshot.log_file)}</code>`,
    );
    return `<div class="panel"><div class="panel-head"><h2>当前档案</h2>${
        status === "running"
            ? `<button class="btn small" data-action="stop" ${busy ? "disabled" : ""}>${icon(S.action === "stop" ? "run" : "stop", S.action === "stop" ? "spin" : "")}${S.action === "stop" ? "正在停止" : "停止"}</button>`
            : ""
    }</div>${parts.join("")}</div>`;
}

function appIcon(id: string): string {
    if (id === "powershell") return "term";
    if (id === "codex") return "code";
    return "globe";
}

function profilesPage(snapshot: Snapshot): string {
    const manager = snapshot.manager;
    const status = manager.status;
    const busy = isBusy(snapshot);
    const locked = busy || status === "running" || status === "starting";
    const meta = statusMeta(status);
    const sourceValue = S.sourceDraft ?? snapshot.source;
    const filter = S.nodeFilter.trim().toLowerCase();
    const nodes = snapshot.nodes.filter(node =>
        `${node.name} ${node.kind} ${node.relay ?? ""}`.toLowerCase().includes(filter),
    );
    const rows = nodes
        .map(node => {
            const current = manager.profile === node.name;
            const isRunning = current && status === "running";
            const isFailed = current && status === "failed";
            const active = manager.profile !== null && status === "running";
            const label = isRunning ? "重新激活" : isFailed ? "重试" : active ? "切换" : "激活";
            const activating = S.action === `activate:${node.name}`;
            const disabled = busy || status === "starting";
            const exit = snapshot.saved_exits[node.name];
            const metaLine = [node.kind, node.relay ? `中转：${node.relay}` : "", exit ? `已记录出口 ${exit}` : ""]
                .filter(Boolean)
                .join(" · ");
            return `<div class="node-row ${current ? "current" : ""}">
                <div class="node-icon">${icon("route")}</div>
                <div class="grow">
                    <div class="node-name" title="${esc(node.name)}">${esc(node.name)}</div>
                    <div class="node-meta">${esc(metaLine)}</div>
                </div>
                <div class="node-side">
                    ${isRunning ? '<span class="tag ok">使用中</span>' : isFailed ? '<span class="tag bad">失败</span>' : current ? '<span class="tag">上次选择</span>' : ""}
                    <button class="btn small ${isRunning ? "" : "primary"}" data-action="activate" data-node="${esc(node.name)}" ${disabled ? "disabled" : ""}>${activating ? `${icon("run", "spin")}正在启动` : esc(label)}</button>
                </div>
            </div>`;
        })
        .join("");
    const appButtons = snapshot.apps
        .map(app => {
            const disabled = status !== "running" || busy || !app.available;
            const title = app.available ? `启动 ${app.name}` : (app.reason ?? "不可用");
            const sub = app.available
                ? status === "running"
                    ? "在当前档案中启动"
                    : "激活档案后可启动"
                : (app.reason ?? "不可用");
            return `<button class="btn app-btn" data-action="launch" data-id="${app.id}" title="${esc(title)}" ${disabled ? "disabled" : ""}>${icon(appIcon(app.id))}<span class="app-text"><span>${esc(app.name)}</span><small>${esc(sub)}</small></span></button>`;
        })
        .join("");
    const runningApps = manager.apps.length
        ? `<div class="running-apps"><span class="muted small">运行中：</span>${manager.apps
              .map(name => `<span class="chip"><i class="dot"></i>${esc(name)}</span>`)
              .join("")}</div>`
        : `<div class="running-apps"><span class="muted small">没有运行中的应用</span></div>`;
    return `<div class="wrap">
        <div class="top">
            <div class="grow">
                <h1>档案</h1>
                <p class="muted small">同一时间只运行一个档案。切换会先停止旧档案的应用和内核，全部通过后才会启动新档案。</p>
            </div>
            <span class="status-pill"><i class="dot ${meta.dot}"></i>${meta.label}</span>
        </div>
        <div class="panel">
            <div class="panel-head">
                <h2>配置来源</h2>
                <button class="btn small" data-action="reload" ${locked ? "disabled" : ""}>${icon(S.action === "reload" ? "run" : "sync", S.action === "reload" ? "spin" : "")}重新读取</button>
            </div>
            <form class="source-form" data-form="source">
                <input id="source-input" class="field" type="text" value="${esc(sourceValue)}" placeholder="桌面 setting.yaml 路径" aria-label="配置文件路径" ${locked ? "disabled" : ""} />
                <button class="btn small" type="submit" ${locked ? "disabled" : ""}>读取</button>
            </form>
            <p class="note">候选节点 ${snapshot.nodes.length} 个。订阅缓存目录：<code>${esc(snapshot.clash_dir)}</code>。留空路径会恢复桌面的 setting.yaml。</p>
            ${snapshot.config_error ? `<div class="error">${icon("fail")}<span>${esc(snapshot.config_error)}</span></div>` : ""}
            ${!snapshot.core_available ? `<div class="error">${icon("fail")}<span>没有找到内置内核：${esc(snapshot.core_file)}</span></div>` : ""}
        </div>
        ${currentPanel(snapshot, busy)}
        <div class="panel">
            <div class="panel-head">
                <h2>节点</h2>
                <span class="tag">${nodes.length} 个候选</span>
            </div>
            <div class="node-tools">
                <input id="node-filter" class="field" type="search" placeholder="搜索节点、类型或中转" aria-label="搜索节点" value="${esc(S.nodeFilter)}" />
            </div>
            ${
                rows
                    ? `<div class="node-list">${rows}</div>`
                    : `<div class="empty">${snapshot.config_error ? "配置来源不可用，无法列出节点。" : filter ? "没有找到匹配的节点。" : "配置里没有节点。"}</div>`
            }
        </div>
        <div class="panel">
            <div class="panel-head">
                <h2>启动应用</h2>
                ${manager.apps.length ? `<span class="tag ok">运行中 ${manager.apps.length}</span>` : ""}
            </div>
            <div class="apps-grid">${appButtons}</div>
            ${runningApps}
            <p class="note">应用和派生子进程继承当前档案的代理环境。切换或停止档案时会一并结束这些进程。</p>
        </div>
    </div>`;
}

function testsPage(snapshot: Snapshot): string {
    const manager = snapshot.manager;
    const status = manager.status;
    const active = status === "running";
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
                    ${result.route ? `<div class="route"><span class="route-label">内核日志线路</span><pre>${esc(result.route)}</pre></div>` : ""}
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
        `<span class="chip">${icon("layers")}档案 ${esc(manager.profile ?? "未激活")}</span>`,
        `<span class="chip">${icon("globe")}出口 IP ${esc(manager.exit_ip ?? "—")}</span>`,
    ];
    if (manager.endpoint) {
        contextChips.push(`<span class="chip">${icon("route")}代理 127.0.0.1:${manager.endpoint.proxy_port}</span>`);
    }
    return `<div class="wrap">
        <div class="top">
            <div class="grow">
                <h1>测试</h1>
                <p class="muted small">真实环境验收 B01 到 B12。用例固定在应用中，不接受任意命令，运行时使用当前档案的代理环境。</p>
            </div>
            <button class="btn primary" data-action="run-tests" ${!active || busy ? "disabled" : ""}>${S.action === "test:all" ? `${icon("run", "spin")}正在运行` : `${icon("play")}运行全部`}</button>
        </div>
        ${
            !active
                ? `<div class="warnbox">${icon("shield")}<span>${status === "starting" ? "档案正在启动，开始后可以运行测试。" : "没有激活的档案，依赖内核的用例会显示“未执行”。"}</span></div>`
                : ""
        }
        ${manager.status === "failed" && manager.error ? `<div class="error">${icon("fail")}<span>${esc(manager.error)}</span></div>` : ""}
        <div class="panel soft">
            <div class="meta-grid">${contextChips.join("")}</div>
            <p class="note">内核日志：<code>${esc(snapshot.log_file)}</code></p>
            ${snapshot.running_tests ? `<p class="note">${icon("run", "spin")} 正在运行测试…</p>` : ""}
        </div>
        <div class="summary">
            <span class="chip">${icon("pass")}通过 <b>${passed}</b></span>
            <span class="chip">${icon("fail")}失败 <b>${failed}</b></span>
            <span class="chip">${icon("dash")}未执行 <b>${unexecuted}</b></span>
        </div>
        <div class="test-list">${cards}</div>
        <p class="page-footnote">未激活档案时所有用例记为未执行。切换档案、更换节点或内核异常后，旧结果会清空。真实出口 IP 只在本页显示，不写入仓库。</p>
    </div>`;
}

function draw(preserveScroll = true) {
    const snapshot = S.snapshot;
    if (!snapshot) {
        renderMain(`<div class="wrap"><div class="empty">正在读取后端状态…</div></div>`, false);
        return;
    }
    drawRail(snapshot);
    renderMain(S.page === "profiles" ? profilesPage(snapshot) : testsPage(snapshot), preserveScroll);
}

function applySnapshot(next: Snapshot, force: boolean) {
    if (!S.snapshot || S.snapshot.source !== next.source) {
        S.sourceDraft = next.source;
    }
    const serialized = JSON.stringify(next);
    const changed = serialized !== S.lastSnapshot;
    S.snapshot = next;
    S.lastSnapshot = serialized;
    if (changed || force) draw();
}

async function refresh(force = false) {
    if (S.refreshing) return;
    S.refreshing = true;
    try {
        const next = await invoke<Snapshot>("snapshot");
        applySnapshot(next, force);
    } catch (error) {
        if (force) toast(`读取状态失败：${String(error)}`, true);
    } finally {
        S.refreshing = false;
    }
}

async function activateNode(node: string) {
    S.action = `activate:${node}`;
    draw();
    try {
        await invoke("activate", { node });
        toast(`已激活“${node}”`);
    } catch (error) {
        toast(String(error), true);
    } finally {
        S.action = null;
        await refresh(true);
    }
}

function requestActivate(node: string) {
    const snapshot = S.snapshot;
    if (!snapshot || isBusy(snapshot)) return;
    const current = snapshot.manager.profile;
    if (snapshot.manager.status === "running" && current) {
        S.confirmNode = node;
        const apps = snapshot.manager.apps;
        const appText = apps.length
            ? `和正在运行的应用：<strong>${apps.map(esc).join("、")}</strong>`
            : "和正在运行的应用";
        const body =
            current === node
                ? `<p>会先停止当前档案${appText}，然后重新启动内核并核对出口。</p>`
                : `<p>会先停止当前档案“${esc(current)}”${appText}，再启动“${esc(node)}”。旧内核和旧端口确认清理后才会进入新档案。</p>`;
        openDialog(
            current === node ? "重新激活档案" : "切换档案",
            body,
            `<button class="btn" data-action="close-dialog">取消</button><button class="btn primary" data-action="confirm-switch">${current === node ? "重新激活" : "切换"}</button>`,
        );
        return;
    }
    void activateNode(node);
}

async function stopProfile() {
    S.action = "stop";
    draw();
    try {
        await invoke("stop_profile");
        toast("已停止档案");
    } catch (error) {
        toast(String(error), true);
    } finally {
        S.action = null;
        await refresh(true);
    }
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

async function reloadConfig() {
    if (isBusy()) return;
    S.action = "reload";
    draw();
    try {
        await invoke("reload_config");
        toast("已重新读取配置来源");
    } catch (error) {
        toast(String(error), true);
    } finally {
        S.action = null;
        await refresh(true);
    }
}

async function setSource(path: string) {
    if (isBusy()) return;
    S.action = "source";
    draw();
    try {
        await invoke("set_source", { path });
        S.sourceDraft = null;
        toast("已读取配置来源");
    } catch (error) {
        toast(String(error), true);
    } finally {
        S.action = null;
        await refresh(true);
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
    } finally {
        S.action = null;
        await refresh(true);
    }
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

function bindEvents() {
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
                draw(false);
            }
        } else if (action === "activate") {
            const node = target.dataset.node;
            if (node) requestActivate(node);
        } else if (action === "confirm-switch") {
            const node = S.confirmNode;
            S.confirmNode = null;
            closeDialog();
            if (node) void activateNode(node);
        } else if (action === "close-dialog") {
            closeDialog();
        } else if (action === "stop") {
            void stopProfile();
        } else if (action === "launch") {
            const id = target.dataset.id;
            if (id) void launchApp(id);
        } else if (action === "reload") {
            void reloadConfig();
        } else if (action === "run-tests") {
            void runTests(null);
        } else if (action === "run-test") {
            const id = target.dataset.id;
            if (id) void runTests([id]);
        }
    });

    document.addEventListener("input", event => {
        const target = event.target;
        if (!(target instanceof HTMLInputElement)) return;
        if (target.id === "source-input") {
            S.sourceDraft = target.value;
        } else if (target.id === "node-filter") {
            S.nodeFilter = target.value;
            draw();
        }
    });

    document.addEventListener("submit", event => {
        const form = event.target;
        if (!(form instanceof HTMLFormElement) || form.dataset.form !== "source") return;
        event.preventDefault();
        const input = form.querySelector<HTMLInputElement>("#source-input");
        void setSource(input?.value ?? "");
    });

    dialog.addEventListener("close", () => {
        S.confirmNode = null;
    });

    void listen<TestResult>("test-result", event => {
        applyTestResult(event.payload);
    });
}

bindEvents();
draw();
void refresh(true);
window.setInterval(() => void refresh(), 800);
