import { expect, it } from "vitest";

import { bindMethods, merge } from "./index";

it("merge 合并嵌套配置，忽略 undefined 并保留原始配置", () => {
    const defaults = { headers: { accept: "application/json", version: "1" }, timeout: 1000 };
    const overrides = { headers: { version: "2" }, timeout: undefined };

    const result = merge<Record<string, unknown>>(defaults, overrides);

    expect(result).toEqual({ headers: { accept: "application/json", version: "2" }, timeout: 1000 });
    expect(defaults.headers.version).toBe("1");
});

it("bindMethods 让单独传递的回调使用原实例", () => {
    class Counter {
        count = 0;
        increment() {
            this.count++;
        }
    }
    const counter = new Counter();
    bindMethods(counter);

    const { increment } = counter;
    increment();
    expect(counter.count).toBe(1);
});
