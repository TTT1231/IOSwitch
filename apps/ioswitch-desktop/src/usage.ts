// 用量页：每个账号用了多少，一种颜色一个账号，曲线和模型里也用它。数字来自本机的对话记录
import { invoke } from "@tauri-apps/api/core";

import { type Tokens, tokenTip, total } from "./account-metrics";
import { KINDS, kindTabs } from "./accounts";
import { moveTo } from "./dom";
import type { Snapshot } from "./types";
import { esc, icon } from "./ui";

interface Sum extends Tokens {
    /** 合格样本的速度分布，每项是 [0.1 Token/秒, 次数] */
    speeds: [number, number][];
}

interface Row extends Sum {
    /** 从 1970 年 1 月 1 日起的第几天 */
    day: number;
    /** 只有今天的分小时 */
    hour: number;
    model: string;
}

interface Report {
    profile: string | null;
    today: number;
    hour: number;
    /** days 是最近一年每天的 */
    accounts: Record<string, { rows: Row[]; days: (Sum & { day: number })[] }>;
}

const RANGES = [1, 7, 30, 90] as const;
const WEEKS = 53;
const DAY = 24 * 60 * 60 * 1000;
/** 超过几个模型就把用得少的合成「其他」 */
const MODELS = 5;
/** 有几种账号颜色，再多的账号都用灰色 */
const COLORS = 8;

let report: Report | null = null;
let range: (typeof RANGES)[number] = 30;
/** 看哪个应用的 */
let kind: (typeof KINDS)[number] = "GPT";
/** 只看哪个账号，空的是全部 */
let who = "";

interface Person {
    id: string;
    name: string;
    color: string;
    /** 选的这段时间里的 */
    rows: Row[];
    /** 最近一年每天的 */
    days: Map<number, Sum>;
}

/** 小卡片里的一行 */
interface Fact {
    color?: string;
    name: string;
    value: string;
}

/** 鼠标能停的地方和小卡片里的内容。同一天在曲线和活跃度里用同一个名字，会一起标出来 */
const spots = new Map<string, { title: string; facts: () => Fact[] }>();
let hot = "";
const spot = (key: string) => `data-spot="${key}" ${key === hot ? "data-on" : ""}`;

function shortTokens(count: number): string {
    // 先看四舍五入后够不够进位，免得显示 1000.0K
    if (count >= 999_950) return `${(count / 1e6).toFixed(2)}M`;
    return count >= 1000 ? `${(count / 1000).toFixed(1)}K` : String(count);
}

const add = (rows: Sum[]): Sum => ({
    fresh: rows.reduce((sum, row) => sum + row.fresh, 0),
    cached: rows.reduce((sum, row) => sum + row.cached, 0),
    output: rows.reduce((sum, row) => sum + row.output, 0),
    speeds: rows.flatMap(row => row.speeds),
});

const dateOf = (day: number) => new Date(day * DAY);
const shortDate = (day: number) => `${dateOf(day).getUTCMonth() + 1}/${dateOf(day).getUTCDate()}`;
const longDate = (day: number) =>
    `${dateOf(day).getUTCMonth() + 1}月${dateOf(day).getUTCDate()}日 周${"日一二三四五六"[dateOf(day).getUTCDay()]}`;

/** 坐标轴上的字，整数不带小数 */
function tickText(value: number): string {
    const [size, unit] = value >= 1e6 ? [1e6, "M"] : value >= 1000 ? [1000, "K"] : [1, ""];
    return `${Number((value / size).toFixed(2))}${unit}`;
}

const cacheText = (sum: Sum) =>
    sum.fresh + sum.cached ? `${((sum.cached / (sum.fresh + sum.cached)) * 100).toFixed(1)}%` : "—";

/** 合格样本输出速度的中位数（Token/秒），没有样本时为空 */
function medianSpeed(speeds: [number, number][]): number | null {
    const count = speeds.reduce((sum, [, n]) => sum + n, 0);
    if (!count) return null;
    const sorted = [...speeds].sort((a, b) => a[0] - b[0]);
    const pick = (target: number) => {
        let seen = 0;
        for (const [value, n] of sorted) {
            seen += n;
            if (seen > target) return value;
        }
        return sorted.at(-1)![0];
    };
    const mid = Math.floor(count / 2);
    const tenth = count % 2 ? pick(mid) : (pick(mid - 1) + pick(mid)) / 2;
    return tenth / 10;
}

const speedText = (sum: Sum) => {
    const speed = medianSpeed(sum.speeds);
    return speed === null ? "—" : speed.toFixed(1);
};
/** 占多少，用了一点点的不写成 0.0% */
const partText = (part: number) => (part < 0.001 ? "&lt;0.1%" : `${(part * 100).toFixed(1)}%`);

/** 长条里一个账号的那一段，没用过的不占地方 */
const barHtml = (id: string, color: string, part: number) =>
    part ? `<i class="${color}" data-key="${id}" style="width:${(part * 100).toFixed(2)}%"></i>` : "";

/** 看全部时写每个账号用了多少，只看一个账号时写它的明细 */
function factsOf(people: Person[], sumOf: (person: Person) => Sum): Fact[] {
    const sums = people.map(person => ({ person, sum: sumOf(person) })).filter(item => total(item.sum));
    const whole = add(sums.map(item => item.sum));
    if (!sums.length) return [];
    if (people.length === 1) {
        const speed = speedText(whole);
        return [
            { name: "Token", value: shortTokens(total(whole)) },
            { name: "新输入", value: shortTokens(whole.fresh) },
            { name: "缓存读取", value: shortTokens(whole.cached) },
            { name: "输出", value: shortTokens(whole.output) },
            { name: "缓存命中", value: cacheText(whole) },
            { name: "输出速度", value: speed === "—" ? "—" : `${speed} Token/秒` },
        ];
    }
    sums.sort((a, b) => total(b.sum) - total(a.sum));
    const facts: Fact[] = sums.map(({ person, sum }) => ({
        color: person.color,
        name: person.name,
        value: shortTokens(total(sum)),
    }));
    return facts.length > 1 ? [...facts, { name: "总计", value: shortTokens(total(whole)) }] : facts;
}

const sumHtml = (sum: Sum) =>
    `<span class="person-sum"><strong ${total(sum) ? `data-tip="${tokenTip(sum)}"` : ""}>${shortTokens(total(sum))}</strong>${total(sum) ? "Token" : "没有使用"}</span>`;

/** 每个账号一张卡片，点了只看它，再点一次看全部。只有一个账号时不用选，数字写在曲线上面 */
function peopleHtml(people: Person[]): string {
    if (people.length < 2) return "";
    const sums = people.map(person => ({ ...person, sum: add(person.rows) }));
    const all = add(sums.map(item => item.sum));
    const partOf = (sum: Sum) => (total(all) ? total(sum) / total(all) : 0);
    const card = (id: string, color: string, name: string, sum: Sum, bar: string, part: string) =>
        `<button class="person ${color}" data-key="${id || "all"}" data-action="usage-account" data-id="${id === who ? "" : id}" ${spot(`u${id}`)} aria-pressed="${id === who}">
            <span class="person-name">${id ? "<b></b>" : ""}<span class="cut grow" data-tip="${esc(name)}" data-tip-cut>${esc(name)}</span>${part}</span>
            ${sumHtml(sum)}
            <span class="part">${bar}</span>
        </button>`;
    const cards = sums.map(({ id, name, color, sum }) => {
        const part = partOf(sum);
        return card(id, color, name, sum, barHtml(id, color, part), part ? `<small>占 ${partText(part)}</small>` : "");
    });
    const bar = sums.map(({ id, color, sum }) => barHtml(id, color, partOf(sum)));
    return `<div class="people" data-key="people" role="group" aria-label="看哪个账号">${card("", "", "全部账号", all, bar.join(""), "")}${cards.join("")}</div>`;
}

interface Slot {
    /** 小卡片用的名字，见 spots */
    key: string;
    /** 横轴上的字 */
    label: string;
    title: string;
    has: (row: Row) => boolean;
}

/** 坐标轴从 0 到最大值，每隔多少一条线，都取整 */
function ticksTo(most: number): number[] {
    const rough = Math.max(most, 4) / 4;
    const ten = 10 ** Math.floor(Math.log10(rough));
    const step = [1, 2, 2.5, 5, 10].map(times => times * ten).find(size => size >= rough * 0.999)!;
    return Array.from({ length: Math.ceil(most / step - 1e-6) + 1 || 1 }, (_, at) => at * step);
}

/** 过每个点的平滑曲线，两点之间不会冲过头，没用的日子不会画到 0 以下 */
function curveOf(points: { x: number; y: number }[]): string {
    const slopes = points.slice(1).map((next, at) => (next.y - points[at]!.y) / (next.x - points[at]!.x));
    const tilt = points.map((_, at) => {
        const [before, after] = [slopes[at - 1], slopes[at]];
        if (before === undefined || after === undefined) return before ?? after ?? 0;
        return before * after > 0 ? (2 * before * after) / (before + after) : 0;
    });
    const at = (x: number, y: number) => `${x.toFixed(2)} ${y.toFixed(2)}`;
    return points
        .map((point, i) => {
            const last = points[i - 1];
            if (!last) return `M${at(point.x, point.y)}`;
            const third = (point.x - last.x) / 3;
            return `C${at(last.x + third, last.y + tilt[i - 1]! * third)} ${at(point.x - third, point.y - tilt[i]! * third)} ${at(point.x, point.y)}`;
        })
        .join("");
}

/** 一个账号一条线。wide 是横轴一共几格，今天还没过完时比 slots 多 */
function chartHtml(people: Person[], slots: Slot[], wide: number, alone: boolean): string {
    const lines = people
        .map(person => ({ ...person, sums: slots.map(slot => add(person.rows.filter(slot.has))) }))
        .filter(line => line.sums.some(total));
    for (const [at, { key, title }] of slots.entries())
        spots.set(key, {
            title,
            facts: () => factsOf(people, person => lines.find(line => line.id === person.id)?.sums[at] ?? add([])),
        });
    const sum = add(people.flatMap(person => person.rows));
    const speed = speedText(sum);
    const rates = total(sum)
        ? `<span data-tip="输入里有多少是从缓存读的，越高越省">缓存命中率 <b>${cacheText(sum)}</b></span><span data-tip="输出不少于 64 Token 且耗时不少于 0.5 秒的请求中，每秒写出 Token 数的中位数">输出速度 <b>${speed}</b>${speed === "—" ? "" : " Token/秒"}</span>`
        : "";
    const [person] = people;
    const lead =
        alone && person
            ? `<div class="person-name ${person.color}"><b></b><span class="cut">${esc(person.name)}</span><small>${range === 1 ? "今天" : `最近 ${range} 天`}</small></div>${sumHtml(sum)}`
            : "";
    const heading = `${lead}<div class="trend-head"><h2 class="grow">${range === 1 ? "每小时用量" : "每天用量"}</h2>${rates}</div>`;
    if (!lines.length)
        return `<section class="card trend" data-key="trend">${heading}<div class="unused-plot enter" data-key="unused">${range === 1 ? "今天" : `最近 ${range} 天`}还没有使用</div></section>`;

    const spikes = lines.flatMap(({ sums }) => sums.map((sum, at) => ({ at, value: total(sum) })));
    const top = spikes.reduce((best, item) => (item.value > best.value ? item : best));
    const ticks = ticksTo(top.value);
    const high = ticks.at(-1)!;
    const xOf = (at: number) => (at / (wide - 1)) * 100;
    const yOf = (value: number) => 100 - (value / high) * 100;
    const curves = lines.map(({ id, color, sums }) => {
        const line = curveOf(sums.map((sum, at) => ({ x: xOf(at), y: yOf(total(sum)) })));
        // 几条线叠在一起时不涂底色，免得看不清
        const area = lines.length === 1 ? `${line}L${xOf(sums.length - 1).toFixed(2)} 100L0 100Z` : "";
        return `<g class="${color}" data-key="${id}">${area ? `<path class="area" data-key="area" d="${area}"/>` : ""}<path class="line" data-key="line" ${spot(`u${id}`)} d="${line}"/></g>`;
    });
    const marks = ticks.map(
        tick => `<div class="tick" style="top:${yOf(tick).toFixed(2)}%"><span>${tickText(tick)}</span></div>`,
    );
    // 从最后一格往前数着写，最近的那天总有字
    const gap = { 1: 4, 7: 1, 30: 5, 90: 15 }[range];
    const names = Array.from({ length: wide }, (_, at) => at)
        .filter(at => (range === 1 ? at : wide - 1 - at) % gap === 0)
        .map(
            at =>
                `<span class="date" style="left:${xOf(at).toFixed(2)}%">${range === 1 ? `${at}:00` : slots[at]!.label}</span>`,
        );
    // 最高的那天直接写出来，不用一个个去找
    const side = xOf(top.at) > 94 ? "end" : xOf(top.at) < 6 ? "start" : "";
    const peak = `<span class="peak ${side}" style="left:${xOf(top.at).toFixed(2)}%;top:${yOf(top.value).toFixed(2)}%">${slots[top.at]!.label} · ${shortTokens(top.value)}</span>`;
    // 每格占一条竖的感应区，鼠标不用正好停在线上
    const half = 50 / (wide - 1);
    const strips = slots.map(({ key, label }, at) => {
        const dots = lines
            .map(({ color, sums }) => ({ color, value: total(sums[at]!) }))
            .filter(({ value }) => value || lines.length === 1)
            .map(({ color, value }) => `<b class="${color}" style="--y:${(yOf(value) / 100).toFixed(4)}"></b>`);
        return `<i data-key="${key}" ${spot(key)} data-label="${label}" style="left:${(xOf(at) - half).toFixed(2)}%;width:${(half * 2).toFixed(2)}%">${dots.join("")}</i>`;
    });
    return `<section class="card trend" data-key="trend">${heading}<div class="plot" data-key="plot" role="img" aria-label="每个账号的用量曲线">${marks.join("")}${names.join("")}<svg class="curve enter ${lines.length === 1 ? lines[0]!.color : ""}" data-key="${range}-${who}" viewBox="0 0 100 100" preserveAspectRatio="none" aria-hidden="true"><defs><linearGradient id="fade" x1="0" y1="0" x2="0" y2="1"><stop offset="0"/><stop offset="1"/></linearGradient></defs>${curves.join("")}</svg>${peak}${strips.join("")}</div></section>`;
}

/** 每个模型一行，长条里的颜色是哪个账号用的 */
function modelsHtml(people: Person[]): string {
    const sums = new Map<string, number>();
    for (const row of people.flatMap(person => person.rows))
        sums.set(row.model, (sums.get(row.model) ?? 0) + total(row));
    const models = [...sums].filter(([, sum]) => sum).sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0]));
    if (!models.length) return "";
    const whole = models.reduce((all, [, sum]) => all + sum, 0);
    const named = models.slice(0, models.length > MODELS ? MODELS - 1 : MODELS).map(([name]) => name);
    const kinds = named.map(model => ({
        name: model || "未知模型",
        has: (row: Row) => row.model === model,
    }));
    if (models.length > named.length) kinds.push({ name: "其他", has: row => !named.includes(row.model) });
    const lines = kinds.map(({ name, has }, at) => {
        const sumOf = (person: Person) => add(person.rows.filter(has));
        const parts = people.map(person => ({ ...person, sum: total(sumOf(person)) }));
        const sum = parts.reduce((all, part) => all + part.sum, 0);
        spots.set(`m${at}`, { title: name, facts: () => factsOf(people, sumOf) });
        const bar = parts.map(part => barHtml(part.id, part.color, part.sum / whole));
        return `<li data-key="${at}" ${spot(`m${at}`)}><span class="cut">${esc(name)}</span><span class="part">${bar.join("")}</span><strong>${shortTokens(sum)}</strong><span class="muted">${partText(sum / whole)}</span></li>`;
    });
    return `<section class="card models" data-key="models"><h2>模型</h2><ul>${lines.join("")}</ul></section>`;
}

function heatHtml(people: Person[], today: number): string {
    // 一列一周，从周日开始。1970 年 1 月 1 日是周四
    const weekday = (day: number) => (day + 4) % 7;
    const first = today - weekday(today) - (WEEKS - 1) * 7;
    // 按多少天比它少来分深浅。照最多的一天分的话，偶尔用得特别多就把别的天都压成一样浅
    const days = Array.from({ length: today - first + 1 }, (_, at) =>
        people.reduce((sum, person) => sum + total(person.days.get(first + at) ?? add([])), 0),
    );
    const sorted = days.filter(Boolean);
    sorted.sort((a, b) => a - b);
    const levelOf = (sum: number) =>
        sum ? Math.min(4, 1 + Math.floor((sorted.filter(other => other < sum).length / sorted.length) * 4)) : 0;
    const cells = [];
    const months = [];
    for (let day = first; day <= today; day++) {
        const sum = days[day - first]!;
        const column = Math.floor((day - first) / 7) + 2;
        if (dateOf(day).getUTCDate() === 1 && column < WEEKS) {
            const at = dateOf(day);
            const next = Date.UTC(at.getUTCFullYear(), at.getUTCMonth() + 1) / DAY;
            spots.set(`m${day}`, {
                title: `${at.getUTCFullYear()}年${at.getUTCMonth() + 1}月`,
                facts: () =>
                    factsOf(people, person =>
                        add([...person.days].filter(([key]) => key >= day && key < next).map(([, sum]) => sum)),
                    ),
            });
            months.push(
                `<span class="month" ${spot(`m${day}`)} style="grid-column:${column}/span 3">${at.getUTCMonth() + 1}月</span>`,
            );
        }
        spots.set(`d${day}`, {
            title: longDate(day),
            facts: () => factsOf(people, person => person.days.get(day) ?? add([])),
        });
        cells.push(
            `<i class="l${levelOf(sum)}" data-key="${day}" ${spot(`d${day}`)} style="grid-area:${weekday(day) + 2}/${column}"></i>`,
        );
    }
    const names = ["周一", "周三", "周五"].map((name, at) => `<span style="grid-area:${at * 2 + 3}/1">${name}</span>`);
    return `<section class="card heat ${people.length === 1 ? people[0]!.color : ""}" data-key="heat">
        <div class="row"><h2>活跃度</h2><span class="muted">最近一年</span><span class="grow"></span><span class="heat-key" aria-hidden="true">少${[0, 1, 2, 3, 4].map(level => `<b class="l${level}"></b>`).join("")}多</span></div>
        <div class="heat-grid" role="img" aria-label="最近一年每天的总 Token，颜色越深用得越多，用了 ${sorted.length} 天">${months.join("")}${names.join("")}${cells.join("")}</div>
    </section>`;
}

const activeProfile = (snapshot: Snapshot) =>
    snapshot.manager.status === "running" ? snapshot.profiles.find(p => p.id === snapshot.current) : undefined;

let scope = "";
let request = 0;
let factsTip: HTMLElement | undefined;

export function syncUsage(snapshot: Snapshot, visible: boolean) {
    const profile = activeProfile(snapshot);
    const next = profile ? [profile.id, ...profile.accounts.map(a => a.id)].join(":") : "";
    if (next === scope) return;
    scope = next;
    request++;
    report = null;
    who = "";
    hot = "";
    spots.clear();
    if (factsTip?.matches(":popover-open")) factsTip.hidePopover();
    factsTip?.replaceChildren();
    if (visible && profile) void refreshUsage();
}

export function usagePage(snapshot: Snapshot): string {
    const profile = activeProfile(snapshot);
    if (!profile)
        return '<div class="wrap enter" data-key="usage"><h1>用量</h1><div class="empty" data-key="empty">激活档案后可查看用量</div></div>';
    const accounts = profile.accounts
        .filter(item => item.kind === kind)
        .map(item => ({ value: item.id, name: item.name }));
    // 选中的账号可能刚删掉
    if (who && !accounts.some(item => item.value === who)) who = "";
    const tabs = RANGES.map(
        item =>
            `<button data-key="${item}" data-action="usage-range" data-id="${item}" aria-pressed="${item === range}">${item === 1 ? "今天" : `${item} 天`}</button>`,
    );
    const wrap = (body: string) =>
        `<div class="wrap enter" data-key="usage"><div class="row title"><h1>用量</h1></div><div class="row usage-bar">${kindTabs(kind, "usage-kind")}<span class="grow"></span><div class="tabs ranges" style="--at: ${RANGES.indexOf(range)}" role="group" aria-label="时间范围">${tabs.join("")}</div></div>${body}</div>`;
    if (!report || report.profile !== profile.id)
        return wrap(`<div class="loading" data-key="loading">${icon("run", "spin")}</div>`);
    const { today, hour, accounts: books } = report;
    // 颜色按账号的先后分，换时间也不变。一直没用过的不占颜色
    const known = accounts.filter(({ value }) => books[value]?.days.length).map(item => item.value);
    if (!known.length) {
        const tools = {
            GPT: "ChatGPT 或 codex ",
            Claude: "Claude Code 或桌面应用的 Code 页",
            Gemini: "Antigravity 或 agy ",
        }[kind];
        return wrap(`<div class="empty" data-key="empty">还没有用量，用 ${kind} 账号的 ${tools}聊过就有了</div>`);
    }

    const people = accounts.map(({ value, name }): Person => {
        const at = known.indexOf(value) + 1;
        return {
            id: value,
            name,
            color: `c${at > COLORS ? 0 : at}`,
            rows: (books[value]?.rows ?? []).filter(row => row.day > today - range),
            days: new Map((books[value]?.days ?? []).map(item => [item.day, item])),
        };
    });
    const chosen = who ? people.filter(person => person.id === who) : people;
    const slots: Slot[] =
        range === 1
            ? Array.from({ length: hour + 1 }, (_, at) => ({
                  key: `h${at}`,
                  label: `${at}:00`,
                  title: `今天 ${at}:00–${at + 1}:00`,
                  has: row => row.hour === at,
              }))
            : Array.from({ length: range }, (_, at) => {
                  const day = today - range + 1 + at;
                  return { key: `d${day}`, label: shortDate(day), title: longDate(day), has: row => row.day === day };
              });
    spots.clear();
    // 曲线和活跃度里同一天的内容一样，后画的盖掉先画的
    return wrap(
        [
            peopleHtml(people),
            chartHtml(chosen, slots, range === 1 ? 24 : range, people.length === 1),
            modelsHtml(chosen),
            heatHtml(chosen, today),
        ].join(""),
    );
}

interface Host {
    draw: () => void;
}

let host: Host | null = null;

export async function refreshUsage() {
    if (!scope) return;
    const current = ++request;
    try {
        const next = await invoke<Report>("usage");
        if (current !== request) return;
        report = next;
    } catch {
        // 下次再读，先留着原来的
        return;
    }
    host?.draw();
}

/** 鼠标停在哪，就在旁边弹出那一天或那个模型里每个账号的数字 */
function hover(tip: HTMLElement, target: HTMLElement | null) {
    const key = target?.dataset.spot ?? "";
    const found = spots.get(key);
    if (key !== hot) {
        hot = key;
        for (const item of document.querySelectorAll<HTMLElement>("[data-spot]"))
            item.toggleAttribute("data-on", item.dataset.spot === key);
    }
    if (!target || !found) {
        if (tip.matches(":popover-open")) tip.hidePopover();
        return;
    }
    const facts = found.facts();
    const lines = facts.map(
        ({ color, name, value }) =>
            `<span>${color ? `<i class="${color}"></i>` : ""}<span class="cut">${esc(name)}</span></span><b>${value}</b>`,
    );
    tip.innerHTML = `<p>${esc(found.title)}</p>${lines.length ? `<div>${lines.join("")}</div>` : "没有使用"}`;
    if (!tip.matches(":popover-open")) tip.showPopover();
    // 曲线上挨着最高的那个点，模型挨着长条，别的挨着自己。右边放不下就放左边
    const dots = [...target.querySelectorAll("b, .part")].map(item => item.getBoundingClientRect());
    dots.sort((a, b) => a.top - b.top);
    const from = dots[0] ?? target.getBoundingClientRect();
    const size = tip.getBoundingClientRect();
    // 模型的数字就在右边，放下面才不会挡住，下面放不下就放上面。月份下面是格子，放上面
    const month = target.matches(".month");
    if (month || target.closest(".models")) {
        const below = from.bottom + 14;
        const above = from.top - size.height - 14;
        const top = month || below + size.height > innerHeight - 8 ? above : below;
        return moveTo(tip, Math.min(from.left, innerWidth - size.width - 8), Math.max(8, top));
    }
    const right = from.right + 14;
    const left = right + size.width > innerWidth - 8 ? from.left - size.width - 14 : right;
    // 曲线上不挡住下面的日期
    const floor = target.closest(".plot")?.getBoundingClientRect().bottom ?? innerHeight;
    const top = Math.min(from.top + 8, Math.min(floor, innerHeight - 4) - size.height - 4);
    moveTo(tip, Math.max(8, left), Math.max(8, top));
}

export function bindUsage(tip: HTMLElement, next: Host) {
    host = next;
    factsTip = tip;
    const hide = () => hover(tip, null);
    document.addEventListener("pointerover", event =>
        hover(tip, event.target instanceof Element ? event.target.closest<HTMLElement>("[data-spot]") : null),
    );
    document.documentElement.addEventListener("pointerleave", hide);
    document.addEventListener("scroll", hide, true);
    document.addEventListener("click", event => {
        const target = event.target instanceof Element ? event.target.closest<HTMLElement>("[data-action]") : null;
        if (!target) return;
        if (target.dataset.action === "usage-range")
            range = RANGES.find(item => String(item) === target.dataset.id) ?? range;
        else if (target.dataset.action === "usage-kind") kind = KINDS.find(item => item === target.dataset.id) ?? kind;
        else if (target.dataset.action === "usage-account") who = target.dataset.id ?? "";
        else return;
        hide();
        host?.draw();
    });
}
