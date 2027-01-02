import assert from "node:assert/strict";
import { test } from "node:test";

import { environment } from "../apps/ioswitch-desktop/src/environment.ts";
import type { Snapshot } from "../apps/ioswitch-desktop/src/types.ts";

const web = (result: string, open = true) => ({ open, check: { language: { result } } });

function state(changes: Record<string, unknown> = {}, webs: unknown[] = [], status = "running") {
    const snapshot = {
        manager: { status, web: webs },
        follow_language: true,
        follow_timezone: true,
        timezone_failed: false,
        timezone_matches: true,
        system_language_failed: false,
        ...changes,
    };
    const found = environment(snapshot as unknown as Snapshot);
    return [found.state, found.note, found.fixable && "能点"].filter(Boolean).join(" ");
}

test("开关关着，时区或系统语言没改成，算没有开启", () => {
    assert.equal(state({ follow_language: false }), "off");
    assert.equal(state({ follow_timezone: false, timezone_matches: null }), "off");
    assert.equal(state({ timezone_failed: true, timezone_matches: false }), "off");
    assert.equal(state({ system_language_failed: true }), "off");
});

test("实际结果不一致时不算已开启，只有时区能点一下改好", () => {
    assert.equal(state({ timezone_matches: false }), "warn 时区不一致 能点");
    assert.equal(state({}, [web("same"), web("different")]), "warn 语言不一致");
    assert.equal(state({ timezone_matches: null }, [web("different")]), "warn 语言不一致");
});

test("没有不一致才算已开启，还没打开的网页版不算", () => {
    assert.equal(state(), "on");
    assert.equal(state({}, [web("same"), web("unknown"), { open: true, check: null }]), "on");
    assert.equal(state({}, [web("different", false)]), "on");
});

test("档案没在运行、不知道出口的时区时未生效", () => {
    assert.equal(state({ timezone_matches: null }, [], "stopped"), "idle");
    assert.equal(state({ timezone_matches: null }), "idle");
});
