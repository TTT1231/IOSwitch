// 账号列表：添加、换浏览器、打开网页版和桌面应用
import { invoke } from "@tauri-apps/api/core";

import { browserLogo, browserName, browserPicker, defaultBrowser } from "./browsers";
import { type Switched, switchedText } from "./cli";
import { offerFence } from "./fence";
import type { BrowserId, ManagerState, Platform, Profile, Quota, SavedAccount, Snapshot, WebState } from "./types";
import {
    closeDialog,
    dialog,
    errorLine,
    esc,
    formatAgo,
    formatDay,
    formatReset,
    formatStale,
    icon,
    iconButton,
    openDelete,
    openDialog,
    toast,
    usageLevel,
} from "./ui";

type Kind = Platform;

export const KINDS: readonly Kind[] = ["GPT", "Claude", "Gemini"];

/** 三角打开的桌面应用 */
const APPS: Record<Kind, string> = { GPT: "ChatGPT", Claude: "Claude", Gemini: "Antigravity" };
export const appName = (kind: Kind) => APPS[kind];

/** 终端里用默认 CLI 账号的命令 */
const COMMANDS: Record<Kind, string> = { GPT: "codex", Claude: "claude", Gemini: "agy" };
/** VS Code 里的插件也跟着它，Gemini 没有插件 */
const cliTip = (kind: Kind) =>
    `终端里的 ${COMMANDS[kind]} ${kind === "Gemini" ? "" : "和 VS Code 里的插件都"}用这个账号，点击更换`;
const cliOf = (profile: Profile | undefined, kind: Kind) =>
    (profile && { GPT: profile.cli, Claude: profile.claude_cli, Gemini: profile.gemini_cli }[kind]) ?? null;

/** Codex 和 Claude Code 给的套餐代号对应的名字。企业和教育版有好几种代号，按开头认 */
const PLANS: [code: string, name: string][] = [
    ["free", "Free"],
    ["go", "Go"],
    ["plus", "Plus"],
    ["prolite", "Pro Lite"],
    ["promax", "Pro Max"],
    ["pro", "Pro"],
    ["max", "Max"],
    ["team", "Team"],
    ["business", "Business"],
    ["self_serve_business", "Business"],
    ["ent", "Enterprise"],
    ["edu", "Edu"],
];
/** Google 给的，和上面的一样按开头认 */
const GEMINI_PLANS: [code: string, name: string][] = [
    ["free", "Free"],
    ["g1-plus", "Plus"],
    ["g1-pro", "Pro"],
    ["g1-ultra", "Ultra"],
];
const planName = (kind: Kind, code: string | null) =>
    (kind === "Gemini" ? GEMINI_PLANS : PLANS).find(([start]) => code?.startsWith(start))?.[1] ?? "";

/** 字体和底色跟随各家官网，高低由文字说明，不另外配色 */
const planBadge = (kind: Kind, plan: string) =>
    `<span class="plan ${plan === "Free" ? "free" : ""}" data-key="plan" data-kind="${kind}">${plan}</span>`;

interface Account extends SavedAccount {
    signedIn: boolean;
    /** 联网查过才有 */
    email: string | null;
    /** 不知道时为空 */
    plan: string;
    ticket?: number;
    /** 每段时间已用的百分比和恢复时间，没用过时没有恢复时间，还不知道时 `used` 为空 */
    windows: { minutes: number; used: number | null; reset: number | null }[];
    quota?: Quota;
}

const LOGO: Record<Kind, string> = {
    GPT: '<svg viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><path d="M22.2819 9.8211a5.9847 5.9847 0 0 0-.5157-4.9108 6.0462 6.0462 0 0 0-6.5098-2.9A6.0651 6.0651 0 0 0 4.9807 4.1818a5.9847 5.9847 0 0 0-3.9977 2.9 6.0462 6.0462 0 0 0 .7427 7.0966 5.98 5.98 0 0 0 .511 4.9107 6.051 6.051 0 0 0 6.5146 2.9001A5.9847 5.9847 0 0 0 13.2599 24a6.0557 6.0557 0 0 0 5.7718-4.2058 5.9894 5.9894 0 0 0 3.9977-2.9001 6.0557 6.0557 0 0 0-.7475-7.0729zm-9.022 12.6081a4.4755 4.4755 0 0 1-2.8764-1.0408l.1419-.0804 4.7783-2.7582a.7948.7948 0 0 0 .3927-.6813v-6.7369l2.02 1.1686a.071.071 0 0 1 .038.052v5.5826a4.504 4.504 0 0 1-4.4945 4.4944zm-9.6607-4.1254a4.4708 4.4708 0 0 1-.5346-3.0137l.142.0852 4.783 2.7582a.7712.7712 0 0 0 .7806 0l5.8428-3.3685v2.3324a.0804.0804 0 0 1-.0332.0615L9.74 19.9502a4.4992 4.4992 0 0 1-6.1408-1.6464zM2.3408 7.8956a4.485 4.485 0 0 1 2.3655-1.9728V11.6a.7664.7664 0 0 0 .3879.6765l5.8144 3.3543-2.0201 1.1685a.0757.0757 0 0 1-.071 0l-4.8303-2.7865A4.504 4.504 0 0 1 2.3408 7.872zm16.5963 3.8558L13.1038 8.364 15.1192 7.2a.0757.0757 0 0 1 .071 0l4.8303 2.7913a4.4944 4.4944 0 0 1-.6765 8.1042v-5.6772a.79.79 0 0 0-.407-.667zm2.0107-3.0231l-.142-.0852-4.7735-2.7818a.7759.7759 0 0 0-.7854 0L9.409 9.2297V6.8974a.0662.0662 0 0 1 .0284-.0615l4.8303-2.7866a4.4992 4.4992 0 0 1 6.6802 4.66zM8.3065 12.863l-2.02-1.1638a.0804.0804 0 0 1-.038-.0567V6.0742a4.4992 4.4992 0 0 1 7.3757-3.4537l-.142.0805L8.704 5.459a.7948.7948 0 0 0-.3927.6813zm1.0976-2.3654l2.602-1.4998 2.6069 1.4998v2.9994l-2.5974 1.4997-2.6067-1.4997Z"/></svg>',
    Claude: '<svg viewBox="0 0 24 24" fill="#d97757" aria-hidden="true"><path d="m4.7144 15.9555 4.7174-2.6471.079-.2307-.079-.1275h-.2307l-.7893-.0486-2.6956-.0729-2.3375-.0971-2.2646-.1214-.5707-.1215-.5343-.7042.0546-.3522.4797-.3218.686.0608 1.5179.1032 2.2767.1578 1.6514.0972 2.4468.255h.3886l.0546-.1579-.1336-.0971-.1032-.0972L6.973 9.8356l-2.55-1.6879-1.3356-.9714-.7225-.4918-.3643-.4614-.1578-1.0078.6557-.7225.8803.0607.2246.0607.8925.686 1.9064 1.4754 2.4893 1.8336.3643.3035.1457-.1032.0182-.0728-.164-.2733-1.3539-2.4467-1.445-2.4893-.6435-1.032-.17-.6194c-.0607-.255-.1032-.4674-.1032-.7285L6.287.1335 6.6997 0l.9957.1336.419.3642.6192 1.4147 1.0018 2.2282 1.5543 3.0296.4553.8985.2429.8318.091.255h.1579v-.1457l.1275-1.706.2368-2.0947.2307-2.6957.0789-.7589.3764-.9107.7468-.4918.5828.2793.4797.686-.0668.4433-.2853 1.8517-.5586 2.9021-.3643 1.9429h.2125l.2429-.2429.9835-1.3053 1.6514-2.0643.7286-.8196.85-.9046.5464-.4311h1.0321l.759 1.1293-.34 1.1657-1.0625 1.3478-.8804 1.1414-1.2628 1.7-.7893 1.36.0729.1093.1882-.0183 2.8535-.607 1.5421-.2794 1.8396-.3157.8318.3886.091.3946-.3278.8075-1.967.4857-2.3072.4614-3.4364.8136-.0425.0304.0486.0607 1.5482.1457.6618.0364h1.621l3.0175.2247.7892.522.4736.6376-.079.4857-1.2142.6193-1.6393-.3886-3.825-.9107-1.3113-.3279h-.1822v.1093l1.0929 1.0686 2.0035 1.8092 2.5075 2.3314.1275.5768-.3218.4554-.34-.0486-2.2039-1.6575-.85-.7468-1.9246-1.621h-.1275v.17l.4432.6496 2.3436 3.5214.1214 1.0807-.17.3521-.6071.2125-.6679-.1214-1.3721-1.9246L14.38 17.959l-1.1414-1.9428-.1397.079-.674 7.2552-.3156.3703-.7286.2793-.6071-.4614-.3218-.7468.3218-1.4753.3886-1.9246.3157-1.53.2853-1.9004.17-.6314-.0121-.0425-.1397.0182-1.4328 1.9672-2.1796 2.9446-1.7243 1.8456-.4128.164-.7164-.3704.0667-.6618.4008-.5889 2.386-3.0357 1.4389-1.882.929-1.0868-.0062-.1579h-.0546l-6.3385 4.1164-1.1293.1457-.4857-.4554.0608-.7467.2307-.2429 1.9064-1.3114Z"/></svg>',
    Gemini: `<svg viewBox="0 0 24 24" aria-hidden="true"><defs><linearGradient gradientUnits="userSpaceOnUse" id="gemini-green" x1="7" x2="11" y1="15.5" y2="12"><stop stop-color="#08B962"/><stop offset="1" stop-color="#08B962" stop-opacity="0"/></linearGradient><linearGradient gradientUnits="userSpaceOnUse" id="gemini-red" x1="8" x2="11.5" y1="5.5" y2="11"><stop stop-color="#F94543"/><stop offset="1" stop-color="#F94543" stop-opacity="0"/></linearGradient><linearGradient gradientUnits="userSpaceOnUse" id="gemini-yellow" x1="3.5" x2="17.5" y1="13.5" y2="12"><stop stop-color="#FABC12"/><stop offset=".46" stop-color="#FABC12" stop-opacity="0"/></linearGradient></defs>${["#3186FF", "url(#gemini-green)", "url(#gemini-red)", "url(#gemini-yellow)"].map(fill => `<path fill="${fill}" d="M20.616 10.835a14.147 14.147 0 01-4.45-3.001 14.111 14.111 0 01-3.678-6.452.503.503 0 00-.975 0 14.134 14.134 0 01-3.679 6.452 14.155 14.155 0 01-4.45 3.001c-.65.28-1.318.505-2.002.678a.502.502 0 000 .975c.684.172 1.35.397 2.002.677a14.147 14.147 0 014.45 3.001 14.112 14.112 0 013.679 6.453.502.502 0 00.975 0c.172-.685.397-1.351.677-2.003a14.145 14.145 0 013.001-4.45 14.113 14.113 0 016.453-3.678.503.503 0 000-.975 13.245 13.245 0 01-2.003-.678z"/>`).join("")}</svg>`,
};

export const kindLogo = (kind: Platform) => LOGO[kind];

/** 切换账号类型，页面和选账号的弹窗共用 */
export function kindTabs(current: Kind, action: string): string {
    const tabs = KINDS.map(
        kind =>
            `<button data-key="${kind}" data-action="${action}" data-id="${kind}" aria-pressed="${kind === current}">${LOGO[kind]}${kind}</button>`,
    );
    return `<div class="tabs" style="--at: ${KINDS.indexOf(current)}" role="group" aria-label="账号类型">${tabs.join("")}</div>`;
}

const WEEK = 7 * 24 * 60;
const windowName = (minutes: number) =>
    minutes === WEEK ? "1周" : minutes % 1440 ? `${Math.round(minutes / 60)}小时` : `${minutes / 1440}天`;

/** 登录失效时后端给的原因，直接写在卡片上 */
const SIGN_IN = "需要重新登录";

/** 刚点了启动或停止桌面应用，还没做完 */
const switching = new Map<string, "start" | "stop">();
/** 刚停好。停止按钮原地变回启动，连点停止的最后几下会把它又打开，先等一会儿才能点 */
const resting = new Set<string>();
const REST = 800;
/** 刚点了回到桌面应用的窗口，还没出来 */
const returning = new Set<string>();
/** 刚点了打开网页版，快照里还没有 */
const opening = new Set<string>();
let tab: Kind = "GPT";
/** 最近一次切换是不是往右，决定列表从哪边滑入 */
let forward = false;
let masked = false;

/** 报错里提到的另一个账号 */
const hideName = (text: string) => (masked ? text.replace(/和「.+?」登录/, "和「****」登录") : text);

const accountsOf = (profile: Profile | undefined): Account[] =>
    (profile?.accounts ?? []).map(saved => {
        const quota = host?.snapshot()?.quotas[saved.id];
        const signedIn = quota?.signed_in === true;
        const known = (quota?.windows ?? []).map(item => {
            // 过了恢复时间，在查到新的之前就是没用过。不知道恢复时间的，最晚过了这么久也恢复了
            const end = item.reset ?? (quota?.at ?? Date.now()) + item.minutes * 60_000;
            return end <= Date.now() ? { ...item, used: 0, reset: null } : item;
        });
        const unknown = [300, WEEK].map(minutes => ({ minutes, used: null, reset: null }));
        return {
            ...saved,
            signedIn,
            email: quota?.email ?? null,
            plan: signedIn ? planName(saved.kind, quota.plan) : "",
            windows: known.length ? known : unknown,
            quota,
        };
    });

/** 额度是什么时候的，没查到时写明原因 */
function quotaNote({ kind, quota, signedIn }: Account): string {
    if (!quota || !signedIn) return "";
    if (quota.checking) return "正在查额度";
    if (quota.at === null && quota.problem) return quota.problem;
    const none = {
        GPT: "还没有额度，用过一次就有了",
        Claude: "还没有额度，打开 Claude 桌面应用后会自己更新",
        Gemini: "还没查过额度",
    }[kind];
    const at = quota.at === null ? none : `额度更新于 ${formatAgo(quota.at)}`;
    return quota.problem ? `${quota.problem} · ${at}` : at;
}

/** 正在显示账号时定时调用，打开 IOSwitch 后每个账号只会真的查一次 */
export function checkQuotas() {
    const snapshot = host?.snapshot();
    if (snapshot?.manager.status !== "running") return;
    if (Object.values(snapshot.quotas).some(item => item.signed_in)) void invoke("check_quotas").catch(() => {});
}

/** 刚点了刷新额度，快照里还没有 */
const refreshing = new Set<string>();

async function refreshQuota(account: Account) {
    if (refreshing.has(account.id)) return;
    refreshing.add(account.id);
    host?.draw();
    let problem = "";
    try {
        await invoke("refresh_quota", { id: account.id });
    } catch (error) {
        problem = String(error);
    }
    await host?.refresh();
    refreshing.delete(account.id);
    host?.draw();
    // 没授权的 Claude 由桌面应用隔几分钟更新，点了只是重新看一遍
    const at =
        account.kind === "Claude" && account.email === null ? host?.snapshot()?.quotas[account.id]?.at : undefined;
    const done =
        at === undefined ? "的额度已更新" : at === null ? "还没有额度，稍等再看" : `的额度更新于 ${formatAgo(at)}`;
    toast(problem || `${account.name} ${done}`, Boolean(problem));
}

/** 请用户在网页上授权 Claude Code，正在等的时候再点就是取消 */
async function linkClaude(account: Account) {
    let problem = "";
    let linked = false;
    try {
        const asked = invoke<boolean>("link_claude", { id: account.id });
        window.setTimeout(() => void host?.refresh(), 100);
        linked = await asked;
    } catch (error) {
        problem = String(error);
    }
    await host?.refresh();
    if (problem || linked) toast(problem || `${account.name} 已授权`, Boolean(problem));
}

const findAccount = (profile: Profile | undefined, id: string) => accountsOf(profile).find(item => item.id === id);

const sameKind = (profile: Profile, account: Account) =>
    accountsOf(profile).filter(item => item.id !== account.id && item.kind === account.kind);

/** 启动桌面应用，已经打开时回到原来的窗口。停止时等它自己退出 */
async function runDesktop(account: Account, stop: boolean) {
    if (switching.has(account.id) || (!stop && returning.has(account.id))) return;
    const back = !stop && isRunning(account.id);
    if (back) returning.add(account.id);
    else switching.set(account.id, stop ? "stop" : "start");
    host?.draw();
    let problem = "";
    try {
        await invoke(stop ? "close_desktop" : "open_desktop", { id: account.id });
    } catch (error) {
        problem = String(error);
    }
    await host?.refresh();
    if (back) returning.delete(account.id);
    else switching.delete(account.id);
    if (stop && !problem) {
        resting.add(account.id);
        window.setTimeout(() => {
            resting.delete(account.id);
            host?.draw();
        }, REST);
        toast(`已停止 ${masked ? "****" : account.name} 的 ${appName(account.kind)}`);
    }
    host?.draw();
    if (problem && !offerFence(problem, () => void runDesktop(account, stop))) toast(hideName(problem), true);
}

/** 后台核对通过才会出现窗口。已经打开时只唤起原来的窗口 */
async function openWeb(account: Account) {
    if (opening.has(account.id)) return;
    opening.add(account.id);
    host?.draw();
    let problem = "";
    let wrote = false;
    try {
        wrote = await invoke<boolean>("open_web", { id: account.id });
    } catch (error) {
        problem = String(error);
    }
    await host?.refresh();
    opening.delete(account.id);
    host?.draw();
    if (!offerFence(problem, () => void openWeb(account))) opened(problem, wrote);
}

/** `wrote` 是第一次给 Chrome 写了系统策略。日常用的 Chrome 也会显示那句话，要说明是怎么来的 */
function opened(problem: string, wrote: boolean) {
    if (problem) toast(problem, true);
    else if (wrote) toast("已开启 WebRTC 防护，Chrome 会显示「由贵单位管理」");
}

/** 自动打开时没通过的，逐个提示一次 */
let failureSeen = 0;

export function reportFailures(snapshot: Snapshot) {
    const fresh = snapshot.web_failures.filter(item => item.seq > failureSeen);
    if (!fresh.length) return;
    failureSeen = Math.max(...fresh.map(item => item.seq));
    const accounts = snapshot.profiles.flatMap(profile => profile.accounts);
    const lines = fresh.map(item => {
        const account = accounts.find(found => found.id === item.account);
        const app = account ? ` ${appName(account.kind)} ` : "应用";
        const what = {
            web: "没有重新打开",
            desktop: `的${app}没有打开`,
            link: "的网页没有打开",
            home: "不能直接打开用户目录",
            unguarded: `的${app}已关闭`,
            same: `的${app}已关闭`,
        }[item.what];
        return `${account ? `${account.kind} · ${masked ? "****" : account.name}` : "账号"} ${what}，${hideName(item.message)}`;
    });
    toast(lines.join("；"), true);
}

/** 正在问用哪个账号打开的网页。关掉弹窗就不打开了 */
let asking: NonNullable<Snapshot["link"]> | null = null;
let linkSeen = 0;

/** 弹窗里选中的平台，和页面上的分开，不带着后面的列表一起切换 */
let linkTab: Kind = "GPT";
let linkForward = false;

/** 终端里打开的网页每次都问用哪个账号，先停在对应的平台。正开着别的弹窗时，等它关掉再问 */
export function askLink(snapshot: Snapshot | null) {
    const link = snapshot?.link;
    if (!link || link.seq <= linkSeen || (dialog.open && !asking)) return;
    linkSeen = link.seq;
    asking = link;
    const all = accountsOf(currentProfile());
    const has = (kind: Kind) => all.some(item => item.kind === kind);
    // 认不出平台时停在有账号的那一类，优先页面上正看着的
    linkTab = link.kind ?? [tab, ...KINDS].find(has) ?? tab;
    drawLink();
}

function drawLink() {
    if (!asking) return;
    const all = accountsOf(currentProfile());
    // 默认 CLI 账号排第一，多半是在给它登录
    const cli = cliOf(currentProfile(), linkTab);
    const list = all.filter(item => item.kind === linkTab).sort((a, b) => Number(b.id === cli) - Number(a.id === cli));
    // 焦点放在列表上，不放在第一个账号上：弹窗是自己冒出来的，正在打字的人按回车会误开
    // 按最多的一类留出高度，切换时弹窗不跳动
    const rows = Math.min(5, Math.max(...KINDS.map(kind => all.filter(item => item.kind === kind).length)));
    const choice = (item: Account) =>
        `<button class="choice" data-key="${item.id}" data-action="account-link" data-id="${item.id}"><span class="logo">${LOGO[item.kind]}</span><span class="grow cut">${esc(masked ? "****" : item.name)}</span><span class="in-browser" role="img" aria-label="${browserName(item.browser)}" data-tip="${browserName(item.browser)}">${browserLogo(item.browser)}</span></button>`;
    const empty = `<div class="empty" data-key="empty"><p>还没有 ${linkTab} 账号</p><button class="btn" data-action="account-add" data-id="${linkTab}">${icon("plus")}添加 ${linkTab} 账号</button></div>`;
    openDialog(
        // 终端里只是打开浏览器，没有网址
        asking.host ? `打开 ${asking.host}` : "打开浏览器",
        `<div class="dbody">${kindTabs(linkTab, "account-link-tab")}</div>
        <div class="choices link-choices slide" tabindex="-1" autofocus style="--rows: ${rows}" data-key="${linkTab}" data-from="${linkForward ? "right" : "left"}">${list.map(choice).join("") || empty}</div>`,
        "",
        "",
        // 放不下时先省略域名后面的。域名自己就太长时省略它的前面，结尾才看得出是谁的网站
        asking.host
            ? `<span class="site"><span>打开&nbsp;</span><span class="tail" data-tip="${esc(asking.host)}" data-tip-cut><bdi>${esc(asking.host)}</bdi></span><bdi class="path">${esc(asking.path)}</bdi></span>`
            : undefined,
    );
}

/** 从外面打开的桌面应用已经拦下，说一声 */
let outsideSeen = 0;

export function reportOutside({ outside }: Snapshot) {
    if (outside === null || outside.seq <= outsideSeen) return;
    outsideSeen = outside.seq;
    toast(`已拦下外面打开的 ${appName(outside.kind)}，请从这里打开`, true);
}

async function openLink(link: NonNullable<Snapshot["link"]>, id: string) {
    asking = null;
    closeDialog();
    opening.add(id);
    host?.draw();
    let problem = "";
    let wrote = false;
    try {
        wrote = await invoke<boolean>("choose_link", { seq: link.seq, account: id });
    } catch (error) {
        problem = String(error);
    }
    await host?.refresh();
    opening.delete(id);
    host?.draw();
    opened(problem, wrote);
}

/** 窗口可能收在托盘里，点它回到窗口 */
function runningTag(id: string, name: string, app: string): string {
    const busy = returning.has(id);
    return `<button class="tag on enter" data-key="on" data-action="account-show" data-id="${id}" data-tip="查看 ${app}" aria-label="运行中，查看 ${esc(name)} 的 ${app}" ${busy ? 'aria-busy="true" disabled' : ""}>${busy ? icon("run", "spin") : '<i class="dot"></i>'}运行中</button>`;
}

/** `desktop` 是它的桌面应用，没打开时为空。断网时不能启动，只能停止或回到原来的窗口 */
function card(
    account: Account,
    web: WebState | undefined,
    desktop: { open: boolean } | undefined,
    menuOpen: boolean,
    cli: boolean,
    offline: boolean,
): string {
    const { id, name } = account;
    // 停止要等几秒，主程序先退出时快照里已经没有它了，仍然算正在停止
    const stopping = switching.get(id) === "stop";
    const running = desktop?.open === true && !stopping;
    // 换线路后自动重新打开时，没有点按钮也在转
    const moving = switching.has(id) || desktop?.open === false;
    const browser = browserName(account.browser);
    const busy = opening.has(id) || web?.open === false;
    const shown = web?.open === true && !busy;
    // 长的用完了，短的还有也用不了
    const spent = Math.max(0, ...account.windows.filter(item => (item.used ?? 0) >= 100).map(item => item.minutes));
    const meter = ({ minutes, used, reset }: Account["windows"][number]) => {
        const label = windowName(minutes);
        // 显示还剩多少，条越短剩得越少。写已用的话，快用完时条是满的，会看成还有很多
        const left = used === null ? null : Math.max(0, 100 - used);
        const level = minutes < spent ? "idle" : usageLevel(used ?? 0);
        const text = left === null ? "—" : left === 0 ? "已用完" : `剩 ${left}%`;
        const until = reset === null ? "" : (minutes < 1440 ? formatReset : formatDay)(reset);
        return `<span class="muted">${label}</span><span class="meter ${level}" role="img" aria-label="${label} ${left === null ? "还不知道" : text}"><i style="width:${left ?? 0}%"></i></span><span class="left ${level}">${text}</span><span class="until muted" ${reset === null ? "" : `data-tip="${formatDay(reset)} 恢复"`}>${until ? `${icon("clock")}${until}` : ""}</span>`;
    };
    const note = quotaNote(account);
    const checking = refreshing.has(id) || account.quota?.checking === true;
    const expired = account.quota?.problem === SIGN_IN;
    const who = account.signedIn ? (account.email ?? "已登录") : "未登录";
    const email = masked && account.email !== null ? "****@****" : esc(who);
    const link = account.quota?.linking === true ? "取消授权" : account.quota?.linkable === true ? "显示恢复时间" : "";
    const online = host?.snapshot()?.manager.status === "running";
    const app = appName(account.kind);
    const act = running || stopping ? "停止" : "启动";
    const button = (action: string, label: string, tip: string, mark: string, busy: boolean, off = false, on = false) =>
        `<button class="btn open ${on ? "on" : ""}" data-key="${action}" data-action="${action}" data-id="${id}" data-tip="${tip}" aria-label="${esc(label)}" ${busy ? 'aria-busy="true"' : ""} ${busy || off ? "disabled" : ""}>${busy ? icon("run", "spin") : icon(mark)}</button>`;
    return `<article class="card account ${running && !offline ? "live" : ""}" data-key="${id}">
        <div class="logo">${LOGO[account.kind]}</div>
        <div class="who">
            <div class="row"><h2 class="cut" data-tip="${esc(name)}" data-tip-cut>${esc(name)}</h2>${account.plan ? planBadge(account.kind, account.plan) : ""}${cli ? `<button class="tag cli" data-key="cli" data-action="pick-cli" data-id="${account.kind}" data-tip="${cliTip(account.kind)}" aria-label="终端用的是这个账号，点击更换" aria-haspopup="listbox"><i>&gt;_</i>${COMMANDS[account.kind]}</button>` : ""}${account.ticket === undefined ? "" : `<span class="tag" data-key="ticket">${icon("ticket")}${account.ticket}</span>`}${running ? (offline ? '<span class="tag bad enter" data-key="lost">已断网</span>' : runningTag(id, name, app)) : ""}</div>
            <div class="small muted cut">${expired ? `<span class="s-warn" data-key="expired">${SIGN_IN}</span>` : email}${link ? ` · <button class="link" data-key="link" data-action="account-link-claude" data-id="${id}" data-tip="${link === "取消授权" ? "正在等你在网页上点同意" : "在网页上授权一次，还能看到邮箱和套餐"}" ${online ? "" : "disabled"}>${link}</button>` : ""}</div>
        </div>
        ${
            account.signedIn
                ? `<div class="quota" data-key="quota">
            <div class="usage" ${note ? `data-tip="${esc(note)}"` : ""}>${account.windows.map(meter).join("")}</div>
            <div class="renew"><button class="icon" data-key="refresh" data-action="account-quota" data-id="${id}" data-tip="${checking ? "正在刷新" : "刷新额度"}" aria-label="刷新 ${esc(name)} 的额度" ${checking ? 'aria-busy="true"' : ""} ${checking || host?.snapshot()?.manager.status !== "running" ? "disabled" : ""}>${icon("sync", checking ? "spin" : "")}</button><span class="muted">${formatStale(account.quota?.at ?? null)}</span></div>
        </div>`
                : ""
        }
        <div class="acts">
            ${button("account-run", `${act} ${name} 的 ${app}`, moving ? `正在${act}` : `${act} ${app}`, running ? "stop" : "play", moving, (offline && !running) || resting.has(id))}
            ${button("account-web", `${shown ? "查看" : "打开"} ${name} 网页版`, busy ? "正在打开" : `${shown ? "查看" : "打开"}网页版 · ${browser}`, "globe", busy, offline && !shown, shown)}
            <button class="icon" data-action="pick-account" data-id="${id}" data-tip="更多" aria-label="${esc(name)} 更多操作" aria-haspopup="listbox" aria-expanded="${menuOpen}">${icon("more")}</button>
        </div>
    </article>`;
}

/** 换默认账号的列表 */
export function cliMenu(profile: Profile, kind: string) {
    const all = accountsOf(profile).filter(item => item.kind === kind);
    return all.map(item => ({
        value: item.id,
        name: item.name,
        note: item.email === null ? (item.signedIn ? "已登录" : "未登录") : masked ? "****@****" : item.email,
        used: item.id === cliOf(profile, item.kind),
    }));
}

export function pickCliMenu(profile: Profile | undefined, id: string) {
    const account = findAccount(profile, id);
    if (profile && account) void setCli(profile, account);
}

interface SectionState {
    /** 正展开“更多”的账号 */
    menu: string | undefined;
    offline: boolean;
    /** 正在切换档案或节点，列表留在原位，暂时不能操作 */
    waiting: boolean;
}

export function accountsSection(
    profile: Profile,
    { web, desktop }: Pick<ManagerState, "web" | "desktop">,
    { menu, offline, waiting }: SectionState,
): string {
    const all = accountsOf(profile);
    const list = all.filter(item => item.kind === tab);
    const cards = list.map(item =>
        card(
            item,
            web.find(found => found.account === item.id),
            desktop.find(found => found.account === item.id),
            item.id === menu,
            item.id === cliOf(profile, item.kind),
            offline,
        ),
    );
    return `<section class="accounts enter ${waiting ? "waiting" : ""}" data-key="accounts" ${waiting ? "inert" : ""}>
        <div class="row bar">
            ${kindTabs(tab, "account-tab")}
            <span class="grow"></span>
            ${iconButton(masked ? "eyeOff" : "eye", masked ? "显示邮箱" : "隐藏邮箱", "account-mask")}
            <button class="btn primary" data-action="account-add">${icon("plus")}账号</button>
        </div>
        <div class="slide" data-key="${tab}" data-from="${forward ? "right" : "left"}">${cards.join("") || `<div class="empty" data-key="empty">还没有 ${tab} 账号</div>`}</div>
    </section>`;
}

const isRunning = (id: string) =>
    host?.snapshot()?.manager.desktop.some(item => item.account === id && item.open) ?? false;

/** “更多”里的操作 */
export function accountMenu(profile: Profile, id: string) {
    const account = findAccount(profile, id);
    if (!account) return [];
    return [
        ...(isRunning(id) && !switching.has(id)
            ? [{ value: "show", name: `查看 ${appName(account.kind)}`, icon: "window", used: false }]
            : []),
        { value: "browser", name: "浏览器设置", icon: "gear", note: browserName(account.browser), used: false },
        ...(id !== cliOf(profile, account.kind)
            ? [{ value: "cli", name: "设为终端默认账号", icon: "term", used: false }]
            : []),
        { value: "remove", name: "删除", icon: "trash", used: false, divided: true },
    ];
}

export function pickAccountMenu(profile: Profile | undefined, id: string, value: string) {
    const account = findAccount(profile, id);
    if (!account || !profile) return;
    if (value === "show") return void runDesktop(account, false);
    if (value === "browser") return void openBrowser(account);
    if (value === "cli") return void setCli(profile, account);
    if (value !== "remove") return;
    openDelete(
        ["删除", account.name, "账号"],
        LOGO[account.kind],
        `<p>${account.kind === "GPT" ? "对话和新建的项目" : "对话"}将无法恢复</p>`,
        `<button type="button" class="btn" autofocus data-action="close-dialog">取消</button><button class="btn danger" data-action="account-remove" data-id="${id}">删除</button>`,
    );
}

/** 删的是默认 CLI 账号时由谁接替，不然终端里的命令就用不了。登录过的优先 */
function heirOf(profile: Profile, account: Account): Account | undefined {
    if (account.id !== cliOf(profile, account.kind)) return undefined;
    const others = sameKind(profile, account);
    return others.find(item => item.signedIn) ?? others[0];
}

async function setCli(profile: Profile, account: Account) {
    if (saving) return;
    let switched: Switched = { using: [], sign_in: null };
    const problem = await call("set_cli_account", { profile: profile.id, id: account.id }, (result: Switched) => {
        switched = result;
    });
    toast(problem || switchedText(account.name, switched), Boolean(problem));
}

/** 弹窗里正在选的浏览器。`used` 是这个账号用过的，换到没用过的要重新登录 */
let chosen: BrowserId = "edge";
let editing: { account: Account; used: BrowserId[] } | null = null;
/** 正在保存，弹窗里的按钮不能再点 */
let saving = false;

async function openBrowser(account: Account) {
    let used: BrowserId[] = [];
    try {
        used = await invoke<BrowserId[]>("used_browsers", { id: account.id });
    } catch (error) {
        return toast(String(error), true);
    }
    chosen = account.browser;
    editing = { account, used };
    drawBrowser();
}

function drawBrowser() {
    const snapshot = host?.snapshot();
    if (!snapshot || !editing) return;
    const { account, used } = editing;
    const changed = chosen !== account.browser;
    const running = snapshot.manager.web.some(web => web.account === account.id);
    const notes = [
        changed && running ? `会关闭正在运行的 ${browserName(account.browser)}` : "",
        // 一次都没打开过的账号，在哪个浏览器里都要登录，不用提醒
        changed && used.length && !used.includes(chosen) ? `${browserName(chosen)} 里需要重新登录` : "",
    ].filter(Boolean);
    openDialog(
        "浏览器设置",
        `<form id="account-browser" novalidate><div class="dbody">
            ${browserPicker(snapshot, chosen)}
            <p class="browser-note" data-key="note">${notes.join("，")}</p>
        </div><div class="dfoot"><button type="button" class="btn" data-action="close-dialog">取消</button><button class="btn primary" ${changed && !saving ? "" : "disabled"}>${saving ? icon("run", "spin") : ""}保存</button></div></form>`,
        "",
        "form",
    );
}

function openAdd(error = "") {
    const snapshot = host?.snapshot();
    if (!snapshot) return;
    const none = snapshot.browsers.every(item => !item.available);
    openDialog(
        `添加 ${tab} 账号`,
        `<form id="account-form" novalidate><div class="dbody">
            <div class="entry"><label for="account-name">名称</label><input class="field" id="account-name" name="name" maxlength="30" autocomplete="off" autofocus /></div>
            <div class="entry browser-entry"><span>浏览器</span><div>${browserPicker(snapshot, chosen)}</div></div>${errorLine(error)}
        </div><div class="dfoot"><button class="btn primary" ${none || saving ? "disabled" : ""}>添加</button></div></form>`,
        "",
        "form",
    );
}

interface Host {
    snapshot: () => Snapshot | null;
    draw: () => void;
    refresh: () => Promise<void>;
}

let host: Host | null = null;

const currentProfile = () => {
    const snapshot = host?.snapshot();
    return snapshot?.profiles.find(profile => profile.id === snapshot.current);
};

/** 保存后读回新的快照，返回报错，成功时为空 */
async function call<T>(command: string, args: Record<string, unknown>, done?: (result: T) => void): Promise<string> {
    saving = true;
    let problem = "";
    try {
        const result = await invoke<T>(command, args);
        done?.(result);
    } catch (error) {
        problem = String(error);
    }
    await host?.refresh();
    saving = false;
    host?.draw();
    return problem;
}

async function add(profile: Profile, name: string) {
    if (saving) return;
    if (!name) return openAdd("请输入名称");
    const kind = tab;
    // 每一类分开显示，各自不重名就行。大小写不同也算重名
    const taken = profile.accounts.some(item => item.kind === kind && item.name.toLowerCase() === name.toLowerCase());
    if (taken) return openAdd("已经有这个名称了，换一个");
    const before = new Set(profile.accounts.map(item => item.id));
    const problem = await call("add_account", { profile: profile.id, kind, name, browser: chosen });
    if (problem) return openAdd(problem);
    const created = currentProfile()?.accounts.find(item => !before.has(item.id));
    if (asking && created) void openLink(asking, created.id);
    else closeDialog();
    toast(`已添加 ${name}`);
    // 账号多时新卡片在最后，可能在屏幕外
    if (created) document.querySelector(`.account[data-key="${created.id}"]`)?.scrollIntoView({ block: "nearest" });
}

async function saveBrowser(profile: Profile) {
    if (!editing || saving || chosen === editing.account.browser) return;
    const { id, name } = editing.account;
    const request = call("set_account_browser", { profile: profile.id, id, browser: chosen });
    // 正在运行时要先等它关闭
    drawBrowser();
    const problem = await request;
    if (problem) {
        drawBrowser();
        return toast(problem, true);
    }
    closeDialog();
    toast(`以后用 ${browserName(chosen)} 打开 ${name}`);
}

async function remove(profile: Profile, account: Account, button: HTMLElement) {
    if (saving) return;
    const heir = heirOf(profile, account);
    button.innerHTML = `${icon("run", "spin")}正在删除`;
    document.querySelectorAll<HTMLButtonElement>("#dialog button").forEach(item => (item.disabled = true));
    const problem = await call("remove_account", { profile: profile.id, id: account.id, heir: heir?.id ?? null });
    closeDialog();
    toast(problem || `已删除 ${account.name}${heir ? `，终端默认账号换成 ${heir.name}` : ""}`, Boolean(problem));
}

export const isMasked = () => masked;

export function bindAccounts(next: Host) {
    host = next;
    document.addEventListener("click", event => {
        const button = event.target instanceof Element ? event.target.closest<HTMLElement>("[data-action]") : null;
        const action = button?.dataset.action;
        const profile = currentProfile();
        if (!button || !action?.startsWith("account-") || !profile) return;
        const id = button.dataset.id ?? "";
        const account = findAccount(profile, id);
        if (action === "account-tab") {
            const target = KINDS.find(kind => kind === id) ?? tab;
            if (target !== tab) forward = KINDS.indexOf(target) > KINDS.indexOf(tab);
            tab = target;
        } else if (action === "account-link-tab") {
            const target = KINDS.find(kind => kind === id) ?? linkTab;
            if (target !== linkTab) linkForward = KINDS.indexOf(target) > KINDS.indexOf(linkTab);
            linkTab = target;
            drawLink();
        } else if (action === "account-mask") masked = !masked;
        else if (action === "account-add") {
            const snapshot = next.snapshot();
            if (snapshot) chosen = defaultBrowser(snapshot);
            tab = KINDS.find(kind => kind === id) ?? tab;
            openAdd();
        } else if (action === "account-link" && asking) void openLink(asking, id);
        else if (action === "account-quota" && account) void refreshQuota(account);
        else if (action === "account-link-claude" && account) void linkClaude(account);
        else if (action === "account-web" && account) void openWeb(account);
        else if (action === "account-run" && account) void runDesktop(account, isRunning(id));
        else if (action === "account-show" && account) void runDesktop(account, false);
        else if (action === "account-remove" && account) void remove(profile, account, button);
        next.draw();
    });
    dialog.addEventListener("close", () => {
        // 这个事件会晚到，弹窗可能已经在问下一个网页，不能把它当成关掉了
        if (dialog.open) return;
        if (asking) void invoke("dismiss_link", { seq: asking.seq });
        asking = null;
        askLink(next.snapshot());
    });
    document.addEventListener("input", event => {
        if (event.target instanceof HTMLInputElement && event.target.id === "account-name") openAdd();
    });
    document.addEventListener("change", event => {
        const input = event.target;
        if (!(input instanceof HTMLInputElement)) return;
        if (input.name !== "browser") return;
        chosen = input.value === "chrome" ? "chrome" : "edge";
        if (input.form?.id === "account-browser") drawBrowser();
    });
    document.addEventListener("submit", event => {
        const form = event.target;
        const profile = currentProfile();
        if (!(form instanceof HTMLFormElement) || !profile) return;
        if (form.id === "account-form") void add(profile, String(new FormData(form).get("name")).trim());
        else if (form.id === "account-browser") void saveBrowser(profile);
    });
}
