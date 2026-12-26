// 用量页：总 Token、缓存命中率、输出速度，模型占比和一年的活跃度。数字来自本机的对话记录
import { invoke } from "@tauri-apps/api/core";

import type { Snapshot } from "./types";
import { esc, icon } from "./ui";

interface Row {
    /** 从 1970 年 1 月 1 日起的第几天 */
    day: number;
    /** 只有今天的分小时 */
    hour: number;
    model: string;
    /** 不算缓存的输入 */
    fresh: number;
    cached: number;
    output: number;
    /** 模型回复用的毫秒数 */
    took: number;
}

interface Report {
    today: number;
    hour: number;
    accounts: Record<string, { rows: Row[]; days: [day: number, total: number][] }>;
}

type Sum = Pick<Row, "fresh" | "cached" | "output" | "took">;

const RANGES = [1, 7, 30, 90] as const;
const WEEKS = 53;
const DAY = 24 * 60 * 60 * 1000;
/** 超过几个模型就把用得少的合成「其他」 */
const MODELS = 5;

let report: Report | null = null;
let range: (typeof RANGES)[number] = 30;
/** 空的是全部账号 */
let who = "";
/** 活跃度里点选的那天，没点过时是今天 */
let picked: number | null = null;

export function shortTokens(count: number): string {
    // 先看四舍五入后够不够进位，免得显示 1000.0K
    if (count >= 999_950) return `${(count / 1e6).toFixed(2)}M`;
    return count >= 1000 ? `${(count / 1000).toFixed(1)}K` : String(count);
}

const total = (sum: Sum) => sum.fresh + sum.output;
const add = (rows: Sum[]): Sum => ({
    fresh: rows.reduce((sum, row) => sum + row.fresh, 0),
    cached: rows.reduce((sum, row) => sum + row.cached, 0),
    output: rows.reduce((sum, row) => sum + row.output, 0),
    took: rows.reduce((sum, row) => sum + row.took, 0),
});

const dateOf = (day: number) => new Date(day * DAY);
const shortDate = (day: number) => `${dateOf(day).getUTCMonth() + 1}/${dateOf(day).getUTCDate()}`;

interface Card {
    key: string;
    name: string;
    value: (sum: Sum) => number | null;
    show: (value: number) => string;
    /** 比例和速度看的是起伏，不从 0 画 */
    rate: boolean;
}

const CARDS: Card[] = [
    { key: "total", name: "总 Token", value: total, show: shortTokens, rate: false },
    {
        key: "cache",
        name: "缓存命中率",
        value: sum => (sum.fresh + sum.cached ? (sum.cached / (sum.fresh + sum.cached)) * 100 : null),
        show: value => `${value.toFixed(1)}%`,
        rate: true,
    },
    {
        key: "speed",
        name: "输出速度",
        value: sum => (sum.took ? sum.output / (sum.took / 1000) : null),
        show: value => `${value.toFixed(1)} Token/秒`,
        rate: true,
    },
];

interface Point {
    /** 横向的位置，0 到 100 */
    x: number;
    y: number;
    text: string;
}

/** 每段时间一个点，没有数的时间跳过 */
function pointsOf(card: Card, slots: { label: string; sum: Sum }[]): Point[] {
    const known = slots.flatMap(({ label, sum }, at) => {
        const value = card.value(sum);
        return value === null ? [] : [{ at, label, value }];
    });
    const values = known.map(item => item.value);
    const high = Math.max(...values);
    const low = Math.min(...values);
    const from = card.rate ? low - (high - low) * 0.6 - 0.1 : 0;
    return known.map(({ at, label, value }) => ({
        x: slots.length > 1 ? (at / (slots.length - 1)) * 100 : 50,
        y: 38 - ((value - from) / (high - from || 1)) * 32,
        text: `${label} · ${card.show(value)}`,
    }));
}

function cardHtml(card: Card, slots: { label: string; sum: Sum }[], sum: Sum): string {
    const points = pointsOf(card, slots);
    const value = card.value(sum);
    // 只有一个点时画成一小段，不然什么都看不见
    const drawn =
        points.length === 1
            ? [
                  { ...points[0]!, x: 0 },
                  { ...points[0]!, x: 100 },
              ]
            : points;
    const line = drawn.map(({ x, y }) => `${x.toFixed(2)},${y.toFixed(2)}`).join(" ");
    const area = line && `${drawn[0]!.x.toFixed(2)},44 ${line} ${drawn.at(-1)!.x.toFixed(2)},44`;
    // 每个点占一条竖的感应区，鼠标不用正好停在线上
    const spots = points.map(({ x, text }, at) => {
        const left = at ? (points[at - 1]!.x + x) / 2 : 0;
        const right = at < points.length - 1 ? (points[at + 1]!.x + x) / 2 : 100;
        const inside = right > left ? ((x - left) / (right - left)) * 100 : 50;
        return `<i data-key="${at}" data-text="${esc(text)}" style="left:${left.toFixed(2)}%;width:${(right - left).toFixed(2)}%;--x:${inside.toFixed(1)}%"></i>`;
    });
    return `<article class="card stat" data-key="${card.key}">
        <div class="stat-head"><span>${card.name}</span><span class="stat-at" data-key="at"></span></div>
        <div class="stat-value">${value === null ? "—" : card.show(value)}</div>
        <div class="stat-line"><svg viewBox="0 0 100 44" preserveAspectRatio="none" aria-hidden="true"><polygon points="${area}"/><polyline points="${line}"/></svg>${spots.join("")}</div>
    </article>`;
}

/** 颜色跟着模型走，换时间和账号都不变：按一直以来用得多少排，超过几个的都算其他 */
function namedModels(all: Row[]): string[] {
    const sums = new Map<string, number>();
    for (const row of all) sums.set(row.model, (sums.get(row.model) ?? 0) + total(row));
    const names = [...sums].filter(([, sum]) => sum > 0);
    names.sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0]));
    return names.slice(0, names.length > MODELS ? MODELS - 1 : MODELS).map(([name]) => name);
}

function modelsHtml(rows: Row[], named: string[]): string {
    const whole = total(add(rows));
    if (!whole) return "";
    const kinds = named.map((name, at) => ({
        name: name || "未知模型",
        color: `m${at + 1}`,
        rows: rows.filter(row => row.model === name),
    }));
    kinds.push({ name: "其他", color: "m0", rows: rows.filter(row => !named.includes(row.model)) });
    const shown = kinds.map(kind => ({ ...kind, sum: total(add(kind.rows)) })).filter(kind => kind.sum);
    shown.sort((a, b) => Number(a.color === "m0") - Number(b.color === "m0") || b.sum - a.sum);
    const bar = shown.map(
        kind =>
            `<b class="${kind.color}" data-key="${kind.color}" style="flex-grow:${(kind.sum / whole).toFixed(4)}"></b>`,
    );
    const list = shown.map(
        kind =>
            `<li data-key="${kind.color}"><b class="${kind.color}"></b><span class="cut">${esc(kind.name)}</span><strong>${shortTokens(kind.sum)}</strong><span class="muted">${((kind.sum / whole) * 100).toFixed(1)}%</span></li>`,
    );
    return `<section class="card share" data-key="share"><h2>模型占比</h2><div class="share-bar" aria-hidden="true">${bar.join("")}</div><ul>${list.join("")}</ul></section>`;
}

function heatHtml(days: Map<number, number>, today: number): string {
    // 一列一周，从周日开始。1970 年 1 月 1 日是周四
    const weekday = (day: number) => (day + 4) % 7;
    const first = today - weekday(today) - (WEEKS - 1) * 7;
    const top = Math.max(...days.values(), 1);
    const chosen = picked !== null && picked >= first && picked <= today ? picked : today;
    const say = (day: number) => {
        const sum = days.get(day) ?? 0;
        const at = dateOf(day);
        return `${at.getUTCMonth() + 1}月${at.getUTCDate()}日 · ${sum ? `${shortTokens(sum)} Token` : "没有使用"}`;
    };
    const cells = [];
    const months = [];
    for (let day = first; day <= today; day++) {
        const sum = days.get(day) ?? 0;
        const column = Math.floor((day - first) / 7) + 2;
        const level = sum ? Math.min(4, Math.ceil((sum / top) * 4)) : 0;
        if (dateOf(day).getUTCDate() === 1 && column < WEEKS)
            months.push(`<span style="grid-column:${column}/span 3">${dateOf(day).getUTCMonth() + 1}月</span>`);
        cells.push(
            `<i class="l${level}" data-key="${day}" data-action="usage-day" data-id="${day}" data-text="${say(day)}" ${day === chosen ? "data-on" : ""} style="grid-area:${weekday(day) + 2}/${column}"></i>`,
        );
    }
    const names = ["周一", "周三", "周五"].map((name, at) => `<span style="grid-area:${at * 2 + 3}/1">${name}</span>`);
    return `<section class="card heat" data-key="heat">
        <div class="row"><h2>活跃度</h2><span class="muted" data-key="day" data-default="${say(chosen)}">${say(chosen)}</span><span class="grow"></span><span class="heat-key" aria-hidden="true">少${[0, 1, 2, 3, 4].map(level => `<b class="l${level}"></b>`).join("")}多</span></div>
        <div class="heat-grid" role="img" aria-label="最近一年每天的总 Token，颜色越深用得越多。${say(chosen)}">${months.join("")}${names.join("")}${cells.join("")}</div>
    </section>`;
}

/** 全部 GPT 账号，不同档案里重名的带上档案名 */
export function usageAccounts(snapshot: Snapshot): { value: string; name: string }[] {
    const all = snapshot.profiles.flatMap(profile =>
        profile.accounts
            .filter(item => item.kind === "GPT")
            .map(item => ({ value: item.id, name: item.name, profile: profile.name })),
    );
    return all.map(({ value, name, profile }) => ({
        value,
        name: all.filter(item => item.name === name).length > 1 ? `${name} · ${profile}` : name,
    }));
}

export const usageChoices = (snapshot: Snapshot) =>
    [{ value: "", name: "全部账号" }, ...usageAccounts(snapshot)].map(item => ({
        ...item,
        icon: "user",
        used: item.value === who,
    }));

export function usagePage(snapshot: Snapshot, menuOpen: boolean): string {
    const accounts = usageAccounts(snapshot);
    // 选中的账号可能刚删掉
    if (who && !accounts.some(item => item.value === who)) who = "";
    const wrap = (body: string, tools = "") =>
        `<div class="wrap enter" data-key="usage"><div class="row title"><h1 class="grow">用量</h1>${tools}</div>${body}</div>`;
    if (!report) return wrap(`<div class="loading" data-key="loading">${icon("run", "spin")}</div>`);
    const { today, hour } = report;
    const books = Object.values(report.accounts);
    if (!books.some(book => book.days.length))
        return wrap('<div class="empty" data-key="empty">还没有用量，用 GPT 账号的 ChatGPT 或 codex 聊过就有了</div>');

    const chosen = who ? [report.accounts[who] ?? { rows: [], days: [] }] : books;
    const rows = chosen.flatMap(book => book.rows).filter(row => row.day > today - range);
    const slots =
        range === 1
            ? Array.from({ length: hour + 1 }, (_, at) => ({
                  label: `${at}:00`,
                  sum: add(rows.filter(row => row.hour === at)),
              }))
            : Array.from({ length: range }, (_, at) => {
                  const day = today - range + 1 + at;
                  return { label: shortDate(day), sum: add(rows.filter(row => row.day === day)) };
              });
    const sum = add(rows);
    const days = new Map<number, number>();
    for (const [day, count] of chosen.flatMap(book => book.days)) days.set(day, (days.get(day) ?? 0) + count);

    const name = accounts.find(item => item.value === who)?.name ?? "全部账号";
    const picker =
        accounts.length > 1
            ? `<button class="chip" data-key="who" data-action="pick-usage" aria-haspopup="listbox" aria-expanded="${menuOpen}" aria-label="账号 ${esc(name)}">${icon("user")}<span class="cut">${esc(name)}</span>${icon("down")}</button>`
            : "";
    const tabs = RANGES.map(
        item =>
            `<button data-key="${item}" data-action="usage-range" data-id="${item}" aria-pressed="${item === range}">${item === 1 ? "今天" : `${item} 天`}</button>`,
    );
    return wrap(
        `<div class="row bar"><div class="tabs ranges" style="--at: ${RANGES.indexOf(range)}" role="group" aria-label="时间范围">${tabs.join("")}</div><span class="grow"></span>${picker}</div>
        <div class="stats">${CARDS.map(card => cardHtml(card, slots, sum)).join("")}</div>
        ${modelsHtml(rows, namedModels(books.flatMap(book => book.rows)))}
        ${heatHtml(days, today)}`,
    );
}

interface Host {
    draw: () => void;
}

let host: Host | null = null;

export async function refreshUsage() {
    try {
        report = await invoke<Report>("usage");
    } catch {
        // 下次再读，先留着原来的
        return;
    }
    host?.draw();
}

export function showUsageOf(account: string) {
    who = account;
    host?.draw();
}

/** 鼠标停在哪个点、哪一天，就在标题旁边写出来，离开后恢复 */
function hover(event: PointerEvent) {
    const spot = event.target instanceof Element ? event.target.closest<HTMLElement>("[data-text]") : null;
    for (const label of document.querySelectorAll<HTMLElement>(".stat-at, .heat [data-default]")) {
        const inside = spot && label.closest(".card") === spot.closest(".card");
        const text = inside ? spot.dataset.text! : (label.dataset.default ?? "");
        if (label.textContent !== text) label.textContent = text;
    }
}

export function bindUsage(next: Host) {
    host = next;
    document.addEventListener("pointerover", hover);
    document.documentElement.addEventListener("pointerleave", hover);
    document.addEventListener("click", event => {
        const target = event.target instanceof Element ? event.target.closest<HTMLElement>("[data-action]") : null;
        if (!target) return;
        if (target.dataset.action === "usage-range")
            range = RANGES.find(item => String(item) === target.dataset.id) ?? range;
        else if (target.dataset.action === "usage-day") picked = Number(target.dataset.id);
        else return;
        host?.draw();
    });
}
