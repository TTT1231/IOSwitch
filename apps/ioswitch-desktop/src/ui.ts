import { morph } from "./dom";
import { plainError } from "./errors";

const ICONS: Record<string, string> = {
    download: '<path d="M12 3v12m-5-5 5 5 5-5M3.5 15v3a2 2 0 0 0 2 2h13a2 2 0 0 0 2-2v-3"/>',
    layers: '<path d="m12 3 9 5-9 5-9-5zM3 12.5l9 5 9-5M3 17l9 5 9-5"/>',
    plane: '<path d="M21 3 10.5 13.5M21 3l-6.5 18-4-7.5L3 9.5z"/>',
    // 检查结果：实心圆，形状和颜色都不同，不用看字也分得清
    good: '<circle cx="12" cy="12" r="10" fill="currentColor" stroke="none"/><path d="m7.5 12.5 3 3 6-6.5" stroke="#fff" stroke-width="2.2"/>',
    bad: '<circle cx="12" cy="12" r="10" fill="currentColor" stroke="none"/><path d="m8.5 8.5 7 7M15.5 8.5l-7 7" stroke="#fff" stroke-width="2.2"/>',
    unsure: '<circle cx="12" cy="12" r="10" fill="currentColor" stroke="none"/><path d="M12 7v6M12 16.6h.01" stroke="#fff" stroke-width="2.4"/>',
    shield: '<path d="M12 3 4.5 6v5.5c0 4.6 3.1 7.9 7.5 9.5 4.4-1.6 7.5-4.9 7.5-9.5V6z"/><path d="m8.7 12 2.4 2.4 4.4-4.8"/>',
    // 没在运行，不好也不坏
    idle: '<circle cx="12" cy="12" r="9"/><path d="M8 12h8"/>',
    file: '<path d="M6 3h8l4 4v14H6zM14 3v4h4"/>',
    term: '<rect x="3" y="4" width="18" height="16" rx="2"/><path d="m7 9 3 3-3 3M13 15h4"/>',
    clock: '<circle cx="12" cy="12" r="9"/><path d="M12 7v5l3.2 2"/>',
    sync: '<path d="M20 11a8 8 0 0 0-14.5-3.5L4 9M4 4v5h5M4 13a8 8 0 0 0 14.5 3.5L20 15M20 20v-5h-5"/>',
    play: '<path d="M7 4.5v15l12-7.5z" fill="currentColor"/>',
    check: '<path d="m5 12.5 4.5 4.5L19 7.5"/>',
    x: '<path d="m6 6 12 12M18 6 6 18"/>',
    fail: '<circle cx="12" cy="12" r="9"/><path d="m9 9 6 6M15 9l-6 6"/>',
    alert: '<path d="M12 4 2.8 19.5h18.4zM12 10v4.5M12 17.2h.01"/>',
    run: '<path d="M12 3a9 9 0 1 0 9 9"/>',
    // 服务商：一个节点连着两个
    network:
        '<rect x="9" y="3" width="6" height="5" rx="1"/><rect x="3" y="16" width="6" height="5" rx="1"/><rect x="15" y="16" width="6" height="5" rx="1"/><path d="M12 8v4M6 16v-4h12v4"/>',
    eye: '<path d="M2.5 12S6 5.5 12 5.5 21.5 12 21.5 12 18 18.5 12 18.5 2.5 12 2.5 12z"/><circle cx="12" cy="12" r="3"/>',
    eyeOff: '<path d="M10.6 5.6A9.6 9.6 0 0 1 12 5.5C18 5.5 21.5 12 21.5 12a17 17 0 0 1-2.6 3.4M6.6 6.6C3.9 8.3 2.5 12 2.5 12S6 18.5 12 18.5c1.9 0 3.5-.6 4.9-1.5M9.9 9.9a3 3 0 0 0 4.2 4.2M3 3l18 18"/>',
    clipboard:
        '<rect x="8" y="3" width="8" height="4" rx="1"/><path d="M16 5h2a1 1 0 0 1 1 1v14a1 1 0 0 1-1 1H6a1 1 0 0 1-1-1V6a1 1 0 0 1 1-1h2"/>',
    globe: '<circle cx="12" cy="12" r="9"/><path d="M3 12h18M12 3c5 5 5 13 0 18M12 3c-5 5-5 13 0 18"/>',
    down: '<path d="m7 10 5 5 5-5"/>',
    plus: '<path d="M12 5v14M5 12h14"/>',
    back: '<path d="m14.5 6-6 6 6 6"/>',
    offline:
        '<path d="M4 4l16 16M8.5 16.4a5 5 0 0 1 7 0M5 12.9a10 10 0 0 1 4.2-2.5M14.6 10.3A10 10 0 0 1 19 12.9M2 9.2a15 15 0 0 1 4.6-3M10.5 5.1A15 15 0 0 1 22 9.2M12 20h.01"/>',
    edit: '<path d="M4 20h4L19.5 8.5a2.8 2.8 0 0 0-4-4L4 16zM13.5 6.5l4 4"/>',
    ticket: '<path d="M3 7h18v3a2 2 0 0 0 0 4v3H3v-3a2 2 0 0 0 0-4zM14 7v2M14 11v2M14 15v2"/>',
    more: '<path d="M5 12h.01M12 12h.01M19 12h.01" stroke-width="3"/>',
    // 用量页：底线上三根高低不同的柱子
    bars: '<path d="M3.5 20.5h17M6.5 16v-4.5M12 16V4M17.5 16V8"/>',
    user: '<circle cx="12" cy="8" r="4"/><path d="M4.5 20c.8-3.600 3.800-5.500 7.500-5.500s6.700 1.900 7.500 5.500"/>',
    window: '<rect x="3" y="4.5" width="18" height="15" rx="2.5"/><path d="M3 9.5h18"/>',
    stop: '<rect x="6" y="6" width="12" height="12" rx="1" fill="currentColor"/>',
    trash: '<path d="M4 7h16M9 7V4h6v3M6 7l1 13h10l1-13"/>',
    gear: '<circle cx="12" cy="12" r="3"/><path d="M19.4 15a1.7 1.7 0 0 0 .3 1.8l.1.1a2 2 0 1 1-2.8 2.8l-.1-.1a1.7 1.7 0 0 0-1.8-.3 1.7 1.7 0 0 0-1 1.5V21a2 2 0 1 1-4 0v-.1a1.7 1.7 0 0 0-1.1-1.5 1.7 1.7 0 0 0-1.8.3l-.1.1a2 2 0 1 1-2.8-2.8l.1-.1a1.7 1.7 0 0 0 .3-1.8 1.7 1.7 0 0 0-1.5-1H3a2 2 0 1 1 0-4h.1a1.7 1.7 0 0 0 1.5-1.1 1.7 1.7 0 0 0-.3-1.8l-.1-.1a2 2 0 1 1 2.8-2.8l.1.1a1.7 1.7 0 0 0 1.8.3H9a1.7 1.7 0 0 0 1-1.5V3a2 2 0 1 1 4 0v.1a1.7 1.7 0 0 0 1 1.5 1.7 1.7 0 0 0 1.8-.3l.1-.1a2 2 0 1 1 2.8 2.8l-.1.1a1.7 1.7 0 0 0-.3 1.8V9a1.7 1.7 0 0 0 1.5 1H21a2 2 0 1 1 0 4h-.1a1.7 1.7 0 0 0-1.5 1z"/>',
};

export const dialog = document.querySelector<HTMLDialogElement>("#dialog")!;
const toastEl = document.querySelector<HTMLElement>("#toast")!;

export const esc = (value: unknown) =>
    String(value).replace(
        /[&<>"']/g,
        char => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[char]!,
    );

export const icon = (name: string, cls = "") =>
    `<svg class="i ${cls}" viewBox="0 0 24 24" aria-hidden="true">${ICONS[name] ?? ""}</svg>`;

const chineseNames = new Intl.DisplayNames(["zh-CN"], { type: "region", style: "short" });

/** 国家或地区代码换成中文名，用在说明文字里 */
export const regionName = (code: string) => chineseNames.of(code) ?? code;

/** 检查结果只用三种颜色：绿色正常，黄色是查到了但不一致、能照常用，红色是查不到或不支持。
 *  查不到的只放一个红色的叉，不写字，停上去看原因。放在按钮里时不单独接收焦点 */
export const missing = (reason: string, focusable = true) =>
    `<span class="missing" role="img" ${focusable ? 'tabindex="0"' : ""} data-tip="${esc(reason)}" aria-label="${esc(reason)}">${icon("bad")}</span>`;

/** 绿色图标的说明，每一栏都一样 */
export const PASSED = "已通过";

/** 检查结果每一栏右边的状态图标，停上去说明结果 */
export const checkMark = (body: string, tip: string) =>
    `<span class="mark" role="img" data-tip="${esc(tip)}" aria-label="${esc(tip)}">${body}</span>`;

/** 国家代码换成国旗字符，由内置的国旗字体显示 */
export const flag = (code: string) =>
    /^[A-Z]{2}$/.test(code) ? String.fromCodePoint(...[...code].map(c => 0x1f1a5 + c.charCodeAt(0))) : "";

const englishNames = new Intl.DisplayNames(["en"], { type: "region", style: "short" });

/** 国家或地区代码换成英文名，和检测网站的写法一致，认不出的照原样 */
export function englishName(code: string): string {
    try {
        // 浏览器给的是 “Hong Kong SAR” 这类全称，去掉看不懂的 SAR 后缀
        return (englishNames.of(code) ?? code).replace(/ SAR( China)?$/, "");
    } catch {
        return code;
    }
}

export const iconButton = (name: string, label: string, action: string, id = "", off = false) =>
    `<button type="button" class="icon" data-tip="${esc(label)}" aria-label="${esc(label)}" data-action="${action}" data-id="${esc(id)}" ${off ? "disabled" : ""}>${icon(name)}</button>`;

/** 弹窗里的报错，写在输入框下面 */
export const errorLine = (text: string) =>
    `<div class="error" role="alert" ${text ? "" : "hidden"}>${icon("fail")}<span>${esc(plainError(text))}</span></div>`;

let toastTimer: number | undefined;

export function toast(text: string, bad = false) {
    toastEl.textContent = bad ? plainError(text) : text;
    toastEl.classList.toggle("bad", bad);
    if (!toastEl.matches(":popover-open")) toastEl.showPopover();
    clearTimeout(toastTimer);
    // 说了几件事的要多留一会儿才看得完
    toastTimer = window.setTimeout(() => toastEl.hidePopover(), bad || text.length > 30 ? 6000 : 2400);
}

/** `heading` 是标题要排版时的内容，默认就是 `title` */
export function openDialog(title: string, body: string, footer = "", cls = "", heading = esc(title)) {
    // 同一个弹窗只更新内容，换成另一个时整体替换，让默认焦点重新生效
    const same = dialog.open && dialog.getAttribute("aria-label") === title;
    // 确认弹窗的标题只占一行，放不下时停上去看全部
    const tip = cls === "confirm" ? `class="cut" data-tip="${esc(title)}" data-tip-cut` : "";
    const html = `<div class="dhead"><h2 ${tip}>${heading}</h2>${iconButton("x", "关闭", "close-dialog")}</div>${body}${footer ? `<div class="dfoot">${footer}</div>` : ""}`;
    if (same) return morph(dialog, html);
    dialog.className = cls;
    dialog.setAttribute("aria-label", title);
    dialog.innerHTML = html;
    if (!dialog.open) dialog.showModal();
    dialog.querySelector<HTMLElement>("[autofocus]")?.focus();
}

/** 删除前的确认。`picture` 是要删的那个的图标，不用读字就知道删的是什么。
 *  标题只占一行，放不下时省略名字，前后的字都留着 */
export function openDelete(
    [before, name, after = ""]: [before: string, name: string, after?: string],
    picture: string,
    body: string,
    footer: string,
) {
    const title = [before, name, after].filter(Boolean).join(" ");
    const heading = `<span class="logo" aria-hidden="true">${picture}</span><span class="naming"><span>${before}</span><span class="cut" data-tip="${esc(name)}" data-tip-cut>${esc(name)}</span>${after ? `<span>${after}</span>` : ""}</span>`;
    openDialog(title, `<div class="dbody">${body}</div>`, footer, "confirm delete", heading);
}

export function closeDialog() {
    if (dialog.open) dialog.close();
}

const two = (value: number) => String(value).padStart(2, "0");

export function formatDate(ms: number): string {
    const at = new Date(ms);
    return `${at.getFullYear()}-${two(at.getMonth() + 1)}-${two(at.getDate())}`;
}

/** 一天内显示过去多久，更早的显示日期 */
export function formatAgo(ms: number | null): string {
    if (ms === null) return "";
    const minutes = Math.floor((Date.now() - ms) / 60_000);
    if (minutes < 1) return "刚刚";
    if (minutes < 60) return `${minutes} 分钟前`;
    if (minutes < 1440) return `${Math.floor(minutes / 60)} 小时前`;
    return formatDate(ms);
}

/** 超过 1 小时没更新的写过去多久，不然会当成现在的 */
export function formatStale(ms: number | null): string {
    const hours = ms === null ? 0 : Math.floor((Date.now() - ms) / 3_600_000);
    if (hours < 1) return "";
    return hours < 24 ? `${hours} 小时前` : `${Math.floor(hours / 24)} 天前`;
}

/** 正在运行、正在使用的统一标签 */
export const liveTag = (text: string) => `<span class="tag on enter" data-key="on"><i class="dot"></i>${text}</span>`;

/** 用到 80% 变黄提醒留意，90% 变橙，用完变红 */
export function usageLevel(used: number): string {
    if (used >= 100) return "full";
    if (used >= 90) return "low";
    return used >= 80 ? "high" : "";
}

const clock = (at: Date) => `${two(at.getHours())}:${two(at.getMinutes())}`;

/** 还有多久恢复，例如 1小时50分 */
export function formatReset(ms: number): string {
    const left = Math.ceil((ms - Date.now()) / 60_000);
    if (left <= 0) return "";
    const hours = Math.floor(left / 60);
    const rest = left % 60;
    return `${hours ? `${hours}小时` : ""}${rest || !hours ? `${rest}分` : ""}`;
}

export function formatDay(ms: number): string {
    const at = new Date(ms);
    return `${two(at.getMonth() + 1)}/${two(at.getDate())} ${clock(at)}`;
}
