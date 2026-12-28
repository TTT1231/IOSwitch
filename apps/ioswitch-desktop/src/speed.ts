// 标题旁边的实时网速：有数据在传时写多快，没有时写「网络空闲」

/** 内核启动以来一共传了多少，按字节 */
export interface Traffic {
    up: number;
    down: number;
}

/** 每秒读一次 */
export const SPEED_EVERY = 1000;
/** 按最近三秒平均。只看一秒的话数字乱跳，AI 停顿一下就会变成空闲 */
const KEPT = 4;
/** 每秒不到这么多字节的不算在传，例如连接的保活 */
const QUIET = 100;

let reads: (Traffic & { at: number })[] = [];

export function resetSpeed() {
    reads = [];
}

/** `at` 是读到的时间，毫秒 */
export function addTraffic(total: Traffic, at: number) {
    const last = reads.at(-1);
    // 换过内核，或者窗口缩到托盘一阵没读，和之前的接不上
    if (last && (total.down < last.down || total.up < last.up || at - last.at > SPEED_EVERY * 4)) resetSpeed();
    reads = [...reads, { ...total, at }].slice(-KEPT);
}

/** 数字最多三位，变化时不会把旁边的内容挤开 */
export function formatSpeed(bytes: number): string {
    let value = bytes / 1024;
    let unit = "KB/s";
    // 四舍五入后会变成四位数的也换成 MB
    if (value >= 999.5) {
        value /= 1024;
        unit = "MB/s";
    }
    const text = value.toFixed(value < 9.95 ? 1 : 0);
    return `${text === "0.0" ? "0" : text} ${unit}`;
}

const arrow = (label: string, path: string) =>
    `<svg class="i" viewBox="0 0 24 24" role="img" aria-label="${label}"><path d="${path}"/></svg>`;

/** 读到两次才知道多快，之前不显示 */
export function speedMeter(): string {
    const first = reads[0];
    const last = reads.at(-1);
    if (!first || !last || last.at <= first.at) return "";
    const seconds = (last.at - first.at) / 1000;
    const down = (last.down - first.down) / seconds;
    const up = (last.up - first.up) / seconds;
    if (down + up < QUIET)
        return `<div class="speed enter" data-key="speed"><i class="dot"></i><span>网络空闲</span></div>`;
    return `<div class="speed live enter" data-key="speed"><i class="dot"></i><span>正在传输</span><b>${arrow("下载", "M12 5v14M6 13l6 6 6-6")}${formatSpeed(down)}</b><b>${arrow("上传", "M12 19V5M6 11l6-6 6 6")}${formatSpeed(up)}</b></div>`;
}
