// 环境防护的状态：看语言和时区实际是不是和出口一致，不只看开关
import type { Snapshot } from "./types.ts";

export interface Environment {
    state: "on" | "off" | "idle" | "warn";
    /** 哪里不一致 */
    note?: string;
    /** 鼠标停留时的说明 */
    tip?: string;
    /** 点一下就能改好 */
    fixable?: boolean;
}

export function environment(snapshot: Snapshot): Environment {
    const { manager, follow_language, follow_timezone, timezone_failed, timezone_matches, system_language_failed } =
        snapshot;
    // Windows 的语言由用户选，只看有没有改失败
    if (!follow_language || !follow_timezone || timezone_failed || system_language_failed) return { state: "off" };
    if (manager.status !== "running") return { state: "idle" };
    if (timezone_matches === false)
        return {
            state: "warn",
            note: "时区不一致",
            tip: "Windows 的时区和出口不一致，点击重新跟随",
            fixable: true,
        };
    // 网页版核对的时区不看：它是打开时的结果，之后改好了也不更新；几个地区共用一个 Windows 时区时名字也会不同
    if (manager.web.some(web => web.open && web.check?.language.result === "different"))
        return {
            state: "warn",
            note: "语言不一致",
            tip: "网页版的语言和出口不一致，在浏览器设置里改好首选语言，再重新打开网页版",
        };
    if (timezone_matches === null) return { state: "idle", tip: "还不知道出口的时区" };
    return { state: "on" };
}
