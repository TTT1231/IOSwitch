import assert from "node:assert/strict";
import { test } from "node:test";

import { resetDay, resetTip, tokenTip, total } from "../apps/ioswitch-desktop/src/account-metrics.ts";

test("周额度和悬停时间都按北京时间，跨日和跨年也保留分钟", () => {
    const reset = Date.parse("2027-01-05T21:24:00-08:00");
    assert.equal(resetDay(reset), "01/06 13:24");
    assert.equal(resetTip(reset), "北京时间 2027/01/06 13:24 恢复");
    const at = Date.parse("2026-12-31T04:00:00Z");
    assert.equal(resetTip(reset, { local: at }), "北京时间 2027/01/06 13:24 恢复 · 本机记录于 12/31 12:00");
    assert.equal(resetTip(reset, { online: at }), "北京时间 2027/01/06 13:24 恢复 · 联网查询于 12/31 12:00");
    assert.equal(resetDay(Date.parse("2026-12-31T16:07:00Z")), "01/01 00:07");
});

test("切到北美时区再切回，周额度仍显示同一北京时间，两个相差 17 分钟的重置时间不会混淆", () => {
    const original = process.env.TZ;
    const reset = Date.parse("2027-01-06T05:24:00Z");
    const later = Date.parse("2027-01-05T21:41:00-08:00");
    try {
        for (const [zone, hour] of [
            ["America/Los_Angeles", 21],
            ["America/Toronto", 0],
            ["Asia/Shanghai", 13],
        ] as const) {
            process.env.TZ = zone;
            assert.equal(new Date(reset).getHours(), hour);
            assert.equal(resetDay(reset), "01/06 13:24");
            assert.equal(resetDay(later), "01/06 13:41");
            assert.equal(resetTip(reset), "北京时间 2027/01/06 13:24 恢复");
        }
    } finally {
        if (original === undefined) delete process.env.TZ;
        else process.env.TZ = original;
    }
});

test("周恢复时间有差异时同时列出两份，秒数不同但同一分钟只显示一次", () => {
    const at = Date.parse("2026-12-31T04:00:00Z");
    const reset = Date.parse("2027-01-06T05:24:00Z");
    const tip = (local_reset: number | null) => resetTip(reset, { local: at + 60_000 }, { online_at: at, local_reset });
    const online = "北京时间 2027/01/06 13:24 恢复 · 联网查询于 12/31 12:00";
    assert.equal(tip(reset + 17 * 60_000), online + " · 本机记录的恢复时间为 01/06 13:41");
    assert.equal(tip(reset + 1_000), online);
    assert.equal(tip(null), online);
});

test("总用量包含缓存读取，三项明细和总数相符", () => {
    const sum = { fresh: 450_000, cached: 9_500_000, output: 50_000 };
    assert.equal(total(sum), 10_000_000);
    assert.equal(tokenTip(sum), "共 10,000,000 Token，新输入 450,000，缓存读取 9,500,000，输出 50,000");
    assert.equal(total({ fresh: 0, cached: 600, output: 0 }), 600);
    assert.equal(total({ fresh: 400, cached: 600, output: 80 }), 1080);
});
