import type { Quota } from "./types.ts";

// Windows 的时区可能跟着出口变，三个平台的恢复时间统一按北京时间显示。
const beijing = {
    timeZone: "Asia/Shanghai",
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
    hourCycle: "h23",
} as const;
const short = new Intl.DateTimeFormat("zh-CN", beijing);
const full = new Intl.DateTimeFormat("zh-CN", { ...beijing, year: "numeric" });

export const resetDay = (ms: number) => short.format(ms);
export function resetTip(ms: number, source?: Quota["reset_source"], week?: Quota["week_check"]): string {
    const when = `北京时间 ${full.format(ms)} 恢复`;
    if (week) {
        const checked = `${when} · 联网查询于 ${short.format(week.online_at)}`;
        const local = week.local_reset === null ? "" : short.format(week.local_reset);
        return local && local !== short.format(ms) ? `${checked} · 本机记录的恢复时间为 ${local}` : checked;
    }
    if (!source) return when;
    const record =
        "online" in source ? `联网查询于 ${short.format(source.online)}` : `本机记录于 ${short.format(source.local)}`;
    return `${when} · ${record}`;
}

export interface Tokens {
    fresh: number;
    cached: number;
    output: number;
}

export const total = (sum: Tokens) => sum.fresh + sum.cached + sum.output;

const count = (n: number) => n.toLocaleString("zh-CN");
export const tokenTip = (sum: Tokens) =>
    `共 ${count(total(sum))} Token，新输入 ${count(sum.fresh)}，缓存读取 ${count(sum.cached)}，输出 ${count(sum.output)}`;
