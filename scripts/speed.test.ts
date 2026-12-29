import assert from "node:assert/strict";
import { test } from "node:test";

import { addTraffic, formatSpeed, resetSpeed, speedMeter } from "../apps/ioswitch-desktop/src/speed.ts";

const KB = 1024;
const shown = () =>
    speedMeter()
        .replace(/<\/(b|span)>/g, " ")
        .replace(/<[^>]*>/g, "")
        .trim();
/** 每秒读一次，依次读到这些累计下载量 */
const read = (...downs: number[]) => {
    resetSpeed();
    for (const [i, down] of downs.entries()) addTraffic({ up: 0, down }, i * 1000);
};

test("网速最多三位数字，单位自动换", () => {
    const cases: [number, string][] = [
        [20, "0 KB/s"],
        [300, "0.3 KB/s"],
        [9.96 * KB, "10 KB/s"],
        [999 * KB, "999 KB/s"],
        [999.6 * KB, "1.0 MB/s"],
        [12.4 * KB * KB, "12 MB/s"],
    ];
    for (const [bytes, text] of cases) assert.equal(formatSpeed(bytes), text);
});

test("第一次读到的是累计，不当成网速", () => {
    read(9000 * KB);
    assert.equal(shown(), "");
    addTraffic({ up: 40 * KB, down: 9200 * KB }, 2000);
    assert.equal(shown(), "正在传输 100 KB/s 20 KB/s");
});

test("停顿一两秒还算在传，三秒没有数据才是空闲", () => {
    read(0, 30 * KB, 30 * KB, 30 * KB);
    assert.equal(shown(), "正在传输 10 KB/s 0 KB/s");
    read(0, 30 * KB, 30 * KB, 30 * KB, 30 * KB);
    assert.equal(shown(), "网络空闲");
});

test("换过内核或隔了很久时从头算", () => {
    read(100 * KB, 200 * KB, 10);
    assert.equal(shown(), "");
    read(100 * KB, 200 * KB);
    addTraffic({ up: 0, down: 900 * KB }, 60_000);
    assert.equal(shown(), "");
});
