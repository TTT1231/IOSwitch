import { DEMO_ACCOUNTS } from "./demo";
import {
    closeDialog,
    errorLine,
    esc,
    formatDay,
    formatReset,
    icon,
    liveTag,
    openDialog,
    toast,
    usageLevel,
} from "./ui";

const KINDS = ["GPT", "Claude", "Gemini"] as const;

type Kind = (typeof KINDS)[number];

/** 订阅档位。Pro 后面的倍数是用量 */
type Plan = "Free" | "Plus" | "Pro" | "Pro 10x" | "Pro 20x" | "Pro 50x" | "Max" | "Ultra";

/** 字体和底色跟随各家官网，高低由文字说明，不另外配色 */
const planBadge = (kind: Kind, plan: Plan) =>
    `<span class="plan ${plan === "Free" ? "free" : ""}" data-key="plan" data-kind="${kind}">${plan}</span>`;

type Usage = [used: number, reset: number | null];

interface Account {
    id: string;
    kind: Kind;
    name: string;
    /** 登录后才有 */
    email: string | null;
    plan: Plan;
    ticket?: number;
    /** 已用百分比和恢复时间，没用过时没有恢复时间 */
    hours: Usage;
    week: Usage;
    running: boolean;
    /** 正在启动或停止、正在打开网页版 */
    moving: boolean;
    opening: boolean;
}

export type AccountInit = Pick<Account, "kind" | "name"> & Partial<Account>;

const LOGO: Record<Kind, string> = {
    GPT: '<svg viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><path d="M22.2819 9.8211a5.9847 5.9847 0 0 0-.5157-4.9108 6.0462 6.0462 0 0 0-6.5098-2.9A6.0651 6.0651 0 0 0 4.9807 4.1818a5.9847 5.9847 0 0 0-3.9977 2.9 6.0462 6.0462 0 0 0 .7427 7.0966 5.98 5.98 0 0 0 .511 4.9107 6.051 6.051 0 0 0 6.5146 2.9001A5.9847 5.9847 0 0 0 13.2599 24a6.0557 6.0557 0 0 0 5.7718-4.2058 5.9894 5.9894 0 0 0 3.9977-2.9001 6.0557 6.0557 0 0 0-.7475-7.0729zm-9.022 12.6081a4.4755 4.4755 0 0 1-2.8764-1.0408l.1419-.0804 4.7783-2.7582a.7948.7948 0 0 0 .3927-.6813v-6.7369l2.02 1.1686a.071.071 0 0 1 .038.052v5.5826a4.504 4.504 0 0 1-4.4945 4.4944zm-9.6607-4.1254a4.4708 4.4708 0 0 1-.5346-3.0137l.142.0852 4.783 2.7582a.7712.7712 0 0 0 .7806 0l5.8428-3.3685v2.3324a.0804.0804 0 0 1-.0332.0615L9.74 19.9502a4.4992 4.4992 0 0 1-6.1408-1.6464zM2.3408 7.8956a4.485 4.485 0 0 1 2.3655-1.9728V11.6a.7664.7664 0 0 0 .3879.6765l5.8144 3.3543-2.0201 1.1685a.0757.0757 0 0 1-.071 0l-4.8303-2.7865A4.504 4.504 0 0 1 2.3408 7.872zm16.5963 3.8558L13.1038 8.364 15.1192 7.2a.0757.0757 0 0 1 .071 0l4.8303 2.7913a4.4944 4.4944 0 0 1-.6765 8.1042v-5.6772a.79.79 0 0 0-.407-.667zm2.0107-3.0231l-.142-.0852-4.7735-2.7818a.7759.7759 0 0 0-.7854 0L9.409 9.2297V6.8974a.0662.0662 0 0 1 .0284-.0615l4.8303-2.7866a4.4992 4.4992 0 0 1 6.6802 4.66zM8.3065 12.863l-2.02-1.1638a.0804.0804 0 0 1-.038-.0567V6.0742a4.4992 4.4992 0 0 1 7.3757-3.4537l-.142.0805L8.704 5.459a.7948.7948 0 0 0-.3927.6813zm1.0976-2.3654l2.602-1.4998 2.6069 1.4998v2.9994l-2.5974 1.4997-2.6067-1.4997Z"/></svg>',
    Claude: '<svg viewBox="0 0 24 24" fill="#d97757" aria-hidden="true"><path d="m4.7144 15.9555 4.7174-2.6471.079-.2307-.079-.1275h-.2307l-.7893-.0486-2.6956-.0729-2.3375-.0971-2.2646-.1214-.5707-.1215-.5343-.7042.0546-.3522.4797-.3218.686.0608 1.5179.1032 2.2767.1578 1.6514.0972 2.4468.255h.3886l.0546-.1579-.1336-.0971-.1032-.0972L6.973 9.8356l-2.55-1.6879-1.3356-.9714-.7225-.4918-.3643-.4614-.1578-1.0078.6557-.7225.8803.0607.2246.0607.8925.686 1.9064 1.4754 2.4893 1.8336.3643.3035.1457-.1032.0182-.0728-.164-.2733-1.3539-2.4467-1.445-2.4893-.6435-1.032-.17-.6194c-.0607-.255-.1032-.4674-.1032-.7285L6.287.1335 6.6997 0l.9957.1336.419.3642.6192 1.4147 1.0018 2.2282 1.5543 3.0296.4553.8985.2429.8318.091.255h.1579v-.1457l.1275-1.706.2368-2.0947.2307-2.6957.0789-.7589.3764-.9107.7468-.4918.5828.2793.4797.686-.0668.4433-.2853 1.8517-.5586 2.9021-.3643 1.9429h.2125l.2429-.2429.9835-1.3053 1.6514-2.0643.7286-.8196.85-.9046.5464-.4311h1.0321l.759 1.1293-.34 1.1657-1.0625 1.3478-.8804 1.1414-1.2628 1.7-.7893 1.36.0729.1093.1882-.0183 2.8535-.607 1.5421-.2794 1.8396-.3157.8318.3886.091.3946-.3278.8075-1.967.4857-2.3072.4614-3.4364.8136-.0425.0304.0486.0607 1.5482.1457.6618.0364h1.621l3.0175.2247.7892.522.4736.6376-.079.4857-1.2142.6193-1.6393-.3886-3.825-.9107-1.3113-.3279h-.1822v.1093l1.0929 1.0686 2.0035 1.8092 2.5075 2.3314.1275.5768-.3218.4554-.34-.0486-2.2039-1.6575-.85-.7468-1.9246-1.621h-.1275v.17l.4432.6496 2.3436 3.5214.1214 1.0807-.17.3521-.6071.2125-.6679-.1214-1.3721-1.9246L14.38 17.959l-1.1414-1.9428-.1397.079-.674 7.2552-.3156.3703-.7286.2793-.6071-.4614-.3218-.7468.3218-1.4753.3886-1.9246.3157-1.53.2853-1.9004.17-.6314-.0121-.0425-.1397.0182-1.4328 1.9672-2.1796 2.9446-1.7243 1.8456-.4128.164-.7164-.3704.0667-.6618.4008-.5889 2.386-3.0357 1.4389-1.882.929-1.0868-.0062-.1579h-.0546l-6.3385 4.1164-1.1293.1457-.4857-.4554.0608-.7467.2307-.2429 1.9064-1.3114Z"/></svg>',
    Gemini: `<svg viewBox="0 0 24 24" aria-hidden="true"><defs><linearGradient gradientUnits="userSpaceOnUse" id="gemini-green" x1="7" x2="11" y1="15.5" y2="12"><stop stop-color="#08B962"/><stop offset="1" stop-color="#08B962" stop-opacity="0"/></linearGradient><linearGradient gradientUnits="userSpaceOnUse" id="gemini-red" x1="8" x2="11.5" y1="5.5" y2="11"><stop stop-color="#F94543"/><stop offset="1" stop-color="#F94543" stop-opacity="0"/></linearGradient><linearGradient gradientUnits="userSpaceOnUse" id="gemini-yellow" x1="3.5" x2="17.5" y1="13.5" y2="12"><stop stop-color="#FABC12"/><stop offset=".46" stop-color="#FABC12" stop-opacity="0"/></linearGradient></defs>${["#3186FF", "url(#gemini-green)", "url(#gemini-red)", "url(#gemini-yellow)"].map(fill => `<path fill="${fill}" d="M20.616 10.835a14.147 14.147 0 01-4.45-3.001 14.111 14.111 0 01-3.678-6.452.503.503 0 00-.975 0 14.134 14.134 0 01-3.679 6.452 14.155 14.155 0 01-4.45 3.001c-.65.28-1.318.505-2.002.678a.502.502 0 000 .975c.684.172 1.35.397 2.002.677a14.147 14.147 0 014.45 3.001 14.112 14.112 0 013.679 6.453.502.502 0 00.975 0c.172-.685.397-1.351.677-2.003a14.145 14.145 0 013.001-4.45 14.113 14.113 0 016.453-3.678.503.503 0 000-.975 13.245 13.245 0 01-2.003-.678z"/>`).join("")}</svg>`,
};

const UNUSED: Usage = [0, null];

// 后端还没有账号，先按档案放在内存里，重开后清空
const accounts = new Map<string, Account[]>();
let nextId = 1;
let tab: Kind = "GPT";
/** 最近一次切换是不是往右，决定列表从哪边滑入 */
let forward = false;
let masked = false;

const create = (init: AccountInit): Account => ({
    id: String(nextId++),
    email: null,
    plan: "Free",
    hours: UNUSED,
    week: UNUSED,
    running: false,
    moving: false,
    opening: false,
    ...init,
});

function accountsOf(profile: string): Account[] {
    let list = accounts.get(profile);
    if (!list) {
        list = import.meta.env.DEV ? DEMO_ACCOUNTS.map(create) : [];
        accounts.set(profile, list);
    }
    return list;
}

/** 后端还没接上，先用固定时长代替真实的等待 */
const wait = () => new Promise(resolve => window.setTimeout(resolve, 1800));

const findAccount = (profile: string, id: string) => accountsOf(profile).find(item => item.id === id);

/** 一个档案里，每一类账号只能运行一个 */
const sameKind = (profile: string, account: Account) =>
    accountsOf(profile).filter(item => item !== account && item.kind === account.kind);

async function toggle(profile: string, account: Account, draw: () => void) {
    const others = sameKind(profile, account);
    if (account.moving || others.some(item => item.moving)) return;
    const previous = account.running ? undefined : others.find(item => item.running);
    account.moving = true;
    if (previous) {
        previous.moving = true;
        draw();
        await wait();
        previous.running = previous.moving = false;
    }
    draw();
    await wait();
    account.moving = false;
    // 正式版不能显示成已启动，实际上什么都没运行
    if (import.meta.env.DEV) account.running = !account.running;
    else toast("暂未支持");
    draw();
}

/** 同类账号已有一个在运行时，先说明它会被关闭 */
function requestRun(profile: string, account: Account, draw: () => void) {
    const previous = account.running ? undefined : sameKind(profile, account).find(item => item.running);
    if (!previous) return void toggle(profile, account, draw);
    openDialog(
        `启动“${account.name}”？`,
        `<div class="dbody"><p>正在运行的 <strong>${esc(previous.name)}</strong> 会关闭</p></div>`,
        `<button type="button" class="btn" data-action="close-dialog">取消</button><button class="btn primary" autofocus data-action="account-switch" data-id="${account.id}">启动</button>`,
    );
}

async function openWeb(account: Account, draw: () => void) {
    if (account.opening) return;
    account.opening = true;
    draw();
    await wait();
    account.opening = false;
    draw();
    toast("暂未支持");
}

/** `locked` 表示同类的另一个账号正在启动或停止。断网时不能启动，只能停止 */
function card(account: Account, menuOpen: boolean, locked: boolean, offline: boolean): string {
    const { id, name, running, moving, opening } = account;
    const meter = (label: string, [used, reset]: Usage, format: (ms: number) => string) => {
        const [level, note] = usageLevel(used);
        return `<span class="muted">${label}</span><span class="meter ${level}" role="img" aria-label="${label} ${used}%${note}"><i style="width:${Math.min(used, 100)}%"></i></span><span class="used ${level}">${used}%</span><span class="muted">${reset === null ? "" : format(reset)}</span>`;
    };
    const act = running ? "停止" : "启动";
    const button = (action: string, label: string, tip: string, mark: string, busy: boolean, off = false) =>
        `<button class="btn open" data-key="${action}" data-action="${action}" data-id="${id}" data-tip="${tip}" aria-label="${esc(label)}" ${busy ? 'aria-busy="true"' : ""} ${busy || off ? "disabled" : ""}>${busy ? icon("run", "spin") : icon(mark)}</button>`;
    return `<article class="card account ${running && !offline ? "live" : ""}" data-key="${id}">
        <div class="logo">${LOGO[account.kind]}</div>
        <div class="who">
            <div class="row"><h2 class="cut" data-tip="${esc(name)}" data-tip-cut>${esc(name)}</h2>${planBadge(account.kind, account.plan)}${account.ticket === undefined ? "" : `<span class="tag" data-key="ticket">${icon("ticket")}${account.ticket}</span>`}${running ? (offline ? '<span class="tag bad enter" data-key="lost">已断网</span>' : liveTag("运行中")) : ""}</div>
            <div class="small muted cut">${account.email === null ? "未登录" : masked ? "****@****" : esc(account.email)}</div>
        </div>
        <div class="usage">${meter("5小时", account.hours, formatReset)}${meter("1周", account.week, formatDay)}</div>
        <div class="acts">
            ${button("account-run", `${act} ${name}`, moving ? `正在${act}` : act, running ? "stop" : "play", moving, locked || (offline && !running))}
            ${button("account-web", `打开 ${name} 网页版`, opening ? "正在打开" : "打开网页版", "globe", opening)}
            <button class="icon" data-action="pick-account" data-id="${id}" data-tip="更多" aria-label="${esc(name)} 更多操作" aria-haspopup="listbox" aria-expanded="${menuOpen}">${icon("more")}</button>
        </div>
    </article>`;
}

interface SectionState {
    /** 正展开“更多”的账号 */
    menu: string | undefined;
    offline: boolean;
    /** 正在切换档案或节点，列表留在原位，暂时不能操作 */
    waiting: boolean;
}

export function accountsSection(profile: string, { menu, offline, waiting }: SectionState): string {
    const all = accountsOf(profile);
    const list = all.filter(item => item.kind === tab);
    const tabs = KINDS.map(
        kind =>
            `<button data-key="${kind}" data-action="account-tab" data-id="${kind}" aria-pressed="${kind === tab}">${LOGO[kind]}${kind}</button>`,
    );
    const busy = (item: Account) => list.some(other => other !== item && other.moving);
    const cards = list.map(item => card(item, item.id === menu, busy(item), offline));
    return `<section class="accounts enter ${waiting ? "waiting" : ""}" data-key="accounts" ${waiting ? "inert" : ""}>
        <div class="row bar">
            <div class="tabs" style="--at: ${KINDS.indexOf(tab)}" role="group" aria-label="账号类型">${tabs.join("")}</div>
            <span class="grow"></span>
            <label class="row">信息保护<input type="checkbox" role="switch" class="switch" data-action="account-mask" ${masked ? "checked" : ""} /></label>
            <button class="btn primary" data-action="account-add">${icon("plus")}账号</button>
        </div>
        <div class="slide" data-key="${tab}" data-from="${forward ? "right" : "left"}">${cards.join("") || `<div class="empty" data-key="empty">还没有 ${tab} 账号</div>`}</div>
    </section>`;
}

/** “更多”里的操作 */
export function accountMenu(profile: string, id: string) {
    return findAccount(profile, id) ? [{ value: "remove", name: "删除", icon: "trash", used: false }] : [];
}

export function pickAccountMenu(profile: string, id: string, value: string) {
    const account = findAccount(profile, id);
    if (!account || value !== "remove") return;
    openDialog(
        "删除账号",
        `<div class="dbody"><p>删除“${esc(account.name)}”后无法恢复。</p></div>`,
        `<button type="button" class="btn" autofocus data-action="close-dialog">取消</button><button class="btn danger" data-action="account-remove" data-id="${id}">删除账号</button>`,
    );
}

function openAdd(error = "") {
    openDialog(
        `添加 ${tab} 账号`,
        `<form id="account-form" novalidate><div class="dbody">
            <div class="entry"><label for="account-name">名称</label><input class="field" id="account-name" name="name" maxlength="30" autocomplete="off" autofocus /></div>${errorLine(error)}
        </div><div class="dfoot"><button class="btn primary">添加</button></div></form>`,
        "",
        "form",
    );
}

/** `profile` 返回当前档案的编号 */
export function bindAccounts(profile: () => string | null | undefined, draw: () => void) {
    document.addEventListener("click", event => {
        const button = event.target instanceof Element ? event.target.closest<HTMLElement>("[data-action]") : null;
        const action = button?.dataset.action;
        const current = profile();
        if (!button || !action?.startsWith("account-") || !current) return;
        const id = button.dataset.id ?? "";
        const account = findAccount(current, id);
        if (action === "account-tab") {
            const next = KINDS.find(kind => kind === id) ?? tab;
            if (next !== tab) forward = KINDS.indexOf(next) > KINDS.indexOf(tab);
            tab = next;
        } else if (action === "account-mask") masked = !masked;
        else if (action === "account-add") openAdd();
        else if (action === "account-web" && account) void openWeb(account, draw);
        else if (action === "account-run" && account) requestRun(current, account, draw);
        else if (action === "account-switch" && account) {
            closeDialog();
            void toggle(current, account, draw);
        } else if (action === "account-remove" && account) {
            accounts.set(
                current,
                accountsOf(current).filter(item => item !== account),
            );
            closeDialog();
            toast(`已删除“${account.name}”`);
        }
        draw();
    });
    document.addEventListener("input", event => {
        if (event.target instanceof HTMLInputElement && event.target.id === "account-name") openAdd();
    });
    document.addEventListener("submit", event => {
        const form = event.target;
        const current = profile();
        if (!(form instanceof HTMLFormElement) || form.id !== "account-form" || !current) return;
        const data = new FormData(form);
        const name = String(data.get("name")).trim();
        if (!name) return openAdd("请输入名称");
        const list = accountsOf(current);
        // 每一类分开显示，各自不重名就行。大小写不同也算重名
        const taken = list.some(item => item.kind === tab && item.name.toLowerCase() === name.toLowerCase());
        if (taken) return openAdd(`已经有叫“${name}”的 ${tab} 账号了，换个名字`);
        const account = create({ kind: tab, name });
        list.push(account);
        closeDialog();
        draw();
        toast(`已添加“${name}”`);
        // 账号多时新卡片在最后，可能在屏幕外
        document.querySelector(`.account[data-key="${account.id}"]`)?.scrollIntoView({ block: "nearest" });
    });
}
