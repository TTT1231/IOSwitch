// 防护页：盾牌在中间，各项防护沿轨道绕着它转，没开的点一下就开启。
// 名字说的是帮用户做到了什么，不写技术名词
import { invoke } from "@tauri-apps/api/core";

import { kindLogo } from "./accounts";
import { environment } from "./environment";
import { askFence } from "./fence";
import type { Snapshot } from "./types";
import { icon, toast } from "./ui";

/** 线路通着，出口 IP 一直在核对 */
const connected = ({ manager }: Snapshot) =>
    manager.status === "running" && !manager.stalled && !manager.subscriptions.some(sub => sub.missing);

/** `idle` 是档案没在运行，没什么可防的，不算出问题。`warn` 是开着，但实际结果不一致 */
type State = "on" | "off" | "idle" | "warn";

const MARK: Record<State, [icon: string, label: string]> = {
    on: ["good", "已开启"],
    off: ["bad", "没有开启"],
    idle: ["idle", "未生效"],
    warn: ["warn", "不一致"],
};

/** 和 Claude 的标志一个做法：没有背景，一个图形一种颜色，浓淡相近 */
const GLYPHS = {
    fence: [
        "#1f9fc0",
        '<path d="M2.9 9.6a13.2 13.2 0 0 1 18.2 0M6.9 14a7.4 7.4 0 0 1 10.2 0"/><circle cx="12" cy="18.4" r="2.1" fill="currentColor" stroke="none"/>',
    ],
    webrtc: [
        "#7c63d8",
        '<g fill="currentColor" stroke="none"><rect x="2" y="6" width="13" height="12" rx="3.4"/><path d="M16.6 10.4 20 8.1c.9-.6 2 0 2 1v5.800c0 1-1.100 1.600-2 1l-3.400-2.300z"/></g>',
    ],
    privacy: [
        "#cf5a8c",
        '<path d="M8 10.500V8a4 4 0 0 1 8 0v2.500"/><path d="M7.500 10h9A2.500 2.500 0 0 1 19 12.500v6a2.500 2.500 0 0 1-2.500 2.500h-9A2.500 2.500 0 0 1 5 18.500v-6A2.500 2.500 0 0 1 7.500 10zM12 13.600a1.500 1.500 0 0 0-.8 2.770v1.130a.8.8 0 0 0 1.600 0v-1.130A1.500 1.500 0 0 0 12 13.600z" fill="currentColor" fill-rule="evenodd" stroke="none"/>',
    ],
    terminal: ["#465674", '<path d="m5 7 5 5-5 5M12.800 17.500H19"/>'],
    language: [
        "#a95cc4",
        '<g fill="currentColor" stroke="none"><circle cx="12" cy="7.4" r="4.9"/><path d="M12 14c5.300 0 9 2.500 9 5.700 0 1.300-.9 2.300-2.300 2.300H5.300C3.900 22 3 21 3 19.700 3 16.500 6.700 14 12 14z"/></g>',
    ],
    exit: [
        "#3f83dd",
        '<path d="M12 2.500a7.500 7.500 0 0 1 7.500 7.500c0 4.300-3.700 7.800-6.300 10.900a1.550 1.550 0 0 1-2.400 0C8.200 17.800 4.500 14.300 4.500 10A7.500 7.500 0 0 1 12 2.500zm0 4.600a2.900 2.900 0 1 0 0 5.800 2.900 2.900 0 0 0 0-5.800z" fill="currentColor" fill-rule="evenodd" stroke="none"/>',
    ],
    breaker: ["#dd9226", '<path d="M12 3.200v8M17.300 7a7.500 7.500 0 1 1-10.600 0"/>'],
} as const;

function glyph(key: keyof typeof GLYPHS): string {
    const [color, shape] = GLYPHS[key];
    return `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.8" stroke-linecap="round" stroke-linejoin="round" style="color: ${color}" aria-hidden="true">${shape}</svg>`;
}

interface Guard {
    key: string;
    state: State;
    name: string;
    picture: string;
    note?: string;
    tip?: string;
    fixable?: boolean;
}

function guards(snapshot: Snapshot): Guard[] {
    const stateOf = (on: boolean): State => (on ? "on" : "off");
    const fenced = stateOf(snapshot.fence);
    return [
        { key: "fence", state: fenced, name: "断网防护", picture: glyph("fence") },
        {
            key: "claude",
            state: stateOf(snapshot.block_claude === true),
            name: "Claude 防护",
            picture: kindLogo("Claude"),
        },
        { key: "webrtc", state: stateOf(snapshot.webrtc_guard), name: "语音视频防护", picture: glyph("webrtc") },
        // IPv6 是断网保护拦的
        { key: "ipv6", state: fenced, name: "隐私防护", picture: glyph("privacy") },
        // 受管终端绕不开节点，靠的也是断网保护
        { key: "terminal", state: fenced, name: "终端防护", picture: glyph("terminal") },
        // 语言、时区和出口地区实际一不一致
        { key: "language", ...environment(snapshot), name: "环境防护", picture: glyph("language") },
        {
            key: "exit",
            state: connected(snapshot) ? "on" : "idle",
            name: "IP 防护",
            picture: glyph("exit"),
        },
        // 档案运行时一直看着，出口变了、内核停了这类异常就关掉全部应用
        {
            key: "breaker",
            state: snapshot.manager.status === "running" ? "on" : "idle",
            name: "熔断防护",
            picture: glyph("breaker"),
        },
    ];
}

type Tone = "on" | "partial" | "off" | "rest";

/** 全部开启是绿盾打勾。断网保护没了是红盾，只差别的、有不一致的、档案出错是黄盾，档案没在运行是灰盾 */
function shield(tone: Tone, label: string, blank = false): string {
    const sign = tone === "on" ? '<path d="m68 120 23 23 44-49"/>' : '<path d="M100 74v50M100 151v.1"/>';
    const face = "M100 24 32 50v58c0 49 28 81 68 99 40-18 68-50 68-99V50z";
    return `<div class="shield" role="img" aria-label="${label}"><svg viewBox="0 0 200 232" aria-hidden="true">
        <defs>
            <linearGradient id="shield-rim" x1="0" y1="0" x2="1" y2="1"><stop class="rim-from" offset="0"/><stop class="rim-to" offset="1"/></linearGradient>
            <linearGradient id="shield-face" x1="0" y1="0" x2="0.35" y2="1"><stop class="face-from" offset="0"/><stop class="face-to" offset="1"/></linearGradient>
            <linearGradient id="shield-gloss" x1="0" y1="0" x2="0" y2="1"><stop stop-color="#fff" stop-opacity="0.5" offset="0"/><stop stop-color="#fff" stop-opacity="0" offset="1"/></linearGradient>
        </defs>
        <path d="M100 4 14 37v71c0 60 36 100 86 121 50-21 86-61 86-121V37z" fill="url(#shield-rim)"/>
        <path d="M100 13 23 43v65c0 55 32 91 77 111 45-20 77-56 77-111V43z" fill="#fff"/>
        <path d="${face}" fill="url(#shield-face)"/>
        <path class="shade" d="M100 24v183c40-18 68-50 68-99V50z"/>
        <path d="M100 24 32 50v52c44 10 92 2 136-26V50z" fill="url(#shield-gloss)"/>
        <path class="uncharged" d="${face}"/>
        ${blank ? "" : `<g class="sign">${sign}</g>`}
    </svg></div>`;
}

/** 正在等管理员确认的那项 */
let turning = "";

function moon({ key, state, name, picture, note = "点击开启", tip, fixable }: Guard): string {
    const body = `<span class="depth"><span class="disc">${picture}</span>
        <span class="guard-mark" role="img" aria-label="${MARK[state][1]}">${icon(MARK[state][0])}</span>
        <span class="guard-name">${name}</span>`;
    const hint = tip ? `data-tip="${tip}"` : "";
    if (state !== "off" && !fixable) {
        const reason = state === "warn" ? `<span class="guard-fix">${note}</span>` : "";
        return `<span class="upright"><span class="moon" ${hint}>${body}${reason}</span></span></span>`;
    }
    return `<span class="upright"><button type="button" class="moon" data-action="protect" data-id="${key}" ${hint} ${turning ? "disabled" : ""}>${body}<span class="guard-fix">${turning === key ? "等待确认" : note}</span></span></button></span>`;
}

interface Survey {
    items: Guard[];
    tone: Tone;
    missed: number;
    /** 都开着，但有不一致的 */
    warned: boolean;
    label: string;
}

function survey(snapshot: Snapshot): Survey {
    const items = guards(snapshot);
    const missed = items.filter(item => item.state === "off").length;
    const warned = items.find(item => item.state === "warn");
    if (!missed && warned)
        return { items, tone: "partial", missed, warned: true, label: `${warned.name}：${warned.note}` };
    const tone: Tone = !missed ? "on" : snapshot.fence ? "partial" : "off";
    return { items, tone, missed, warned: false, label: missed ? `${missed} 项防护没有开启` : "正在保护你" };
}

/** `starting` 时盾牌上先不打勾 */
function orbit({ items, tone, label }: Survey, starting: boolean): string {
    const around = items.map(
        (item, index) =>
            `<li class="guard ${item.state}" data-key="${item.key}" style="--from: ${index / items.length}; --order: ${index}">${moon(item)}</li>`,
    );
    // 像卫星绕着地球：两条倾斜的细轨道，各有一个光点
    const lane = '<i class="lane"><i class="turning"><i class="upright"><i class="satellite"></i></i></i></i>';
    return `<div class="orbit">
        ${lane}${lane}
        <div class="plane"><i class="glow"></i>${starting ? "" : '<i class="wave"></i>'}<i class="track"></i>
            <ul class="wheel">${around.join("")}</ul>
        </div>
        ${shield(tone, starting ? "正在开启保护" : label, starting || tone === "rest")}
    </div>`;
}

export function protectionPage(snapshot: Snapshot): string {
    const { status } = snapshot.manager;
    const items = survey(snapshot);
    if (!items.missed && status === "failed") Object.assign(items, { tone: "partial", label: "档案出错了" });
    if (!items.missed && status === "stopped") Object.assign(items, { tone: "rest", label: "档案没有运行" });
    return `<div class="sky guarded enter ${items.tone}" data-key="protection"><h1>防护</h1>${orbit(items, false)}</div>`;
}

/** 上面点亮到哪项，这里就滚到哪项，停在最后一项等启动完 */
function progress(items: Guard[]): string {
    const lines = items.flatMap(({ state, name }, index) => {
        const gap = /^[A-Za-z]/.test(name) ? " " : "";
        return state === "off" ? [] : `<span style="--order: ${index}">正在开启${gap}${name}</span>`;
    });
    return `<p class="rolling" role="status" aria-label="正在开启保护">${lines.join("")}</p>`;
}

/** 档案启动时占住档案页，启动完收成标题旁的小盾牌。`stage` 是启动完以后：先打上勾，再把各项收回来 */
export function launchShield(snapshot: Snapshot, stage: "" | "done" | "gather"): string {
    const seen = survey(snapshot);
    const { items, tone, label } = seen;
    const done = stage !== "";
    const words = done ? `<p class="settled" data-key="settled" role="status">${label}</p>` : progress(items);
    return `<div class="launch guarded enter ${tone} ${done ? "done" : ""} ${stage === "gather" ? stage : ""}" data-key="launch">${orbit(seen, !done)}${words}</div>`;
}

/** 标题旁的小盾牌，点开是防护页。档案没在运行、也没有要开启的，就不显示。
 * 切换时留在原位：断网保护一直有效，消失了会让人以为没人管 */
export function miniShield(snapshot: Snapshot, switching: boolean): string {
    const { tone, missed, warned, label: found } = survey(snapshot);
    if (!missed && !switching && snapshot.manager.status !== "running") return "";
    const label = switching && !missed ? "正在切换" : found;
    const words = missed ? `${missed} 项没开启` : switching ? label : warned ? "有不一致" : "保护中";
    return `<button type="button" class="mini-shield guarded ${tone}" data-key="shield" data-action="nav" data-page="protection" data-tip="${label}" aria-label="${label}">${shield(tone, label)}<span>${words}</span></button>`;
}

interface Host {
    snapshot: () => Snapshot | null;
    draw: () => void;
    refresh: () => Promise<void>;
}

/** 不靠断网保护的几项各自的开关，其余的都是装断网保护 */
function switches(key: string, snapshot: Snapshot): string[] {
    if (key === "claude" && snapshot.fence) return ["set_block_claude"];
    if (key === "webrtc") return ["set_webrtc_guard"];
    if (key !== "language") return [];
    return [
        ...(snapshot.follow_language ? [] : ["set_follow_language"]),
        ...(snapshot.follow_timezone && !snapshot.timezone_failed && snapshot.timezone_matches !== false
            ? []
            : ["set_follow_timezone"]),
        ...(snapshot.system_language_failed ? ["set_follow_system_language"] : []),
    ];
}

/** 开启点的那项。断网保护没装时先装它，Claude防护 会一起装上 */
async function turnOn(key: string, { snapshot, draw, refresh }: Host) {
    const now = snapshot();
    if (turning || !now) return;
    const fixing = key === "language" && environment(now).state === "warn";
    const done = () => toast(fixing ? "时区已重新跟随出口" : "已开启防护");
    const commands = switches(key, now);
    if (key !== "language" && !commands.length) return askFence(() => void refresh().then(done));
    turning = key;
    draw();
    let problem = "";
    try {
        for (const command of commands) await invoke(command, { on: true });
    } catch (error) {
        problem = String(error);
    }
    turning = "";
    await refresh();
    if (problem) toast(problem, true);
    else done();
}

export function bindProtection(host: Host) {
    document.addEventListener("click", event => {
        const button = (event.target as HTMLElement | null)?.closest<HTMLButtonElement>('[data-action="protect"]');
        if (button && !button.disabled) void turnOn(button.dataset.id ?? "", host);
    });
}
