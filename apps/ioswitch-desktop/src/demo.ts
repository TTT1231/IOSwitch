import type { AccountInit } from "./accounts";

const after = (minutes: number) => Date.now() + minutes * 60_000;

/** 开发时用来看界面的账号，覆盖各种档位和用量。不会进入正式版 */
export const DEMO_ACCOUNTS: AccountInit[] = [
    {
        kind: "GPT",
        name: "Codex 1",
        email: "codex@example.com",
        plan: "Plus",
        ticket: 0,
        hours: [59, after(110)],
        week: [82, after(8928)],
        running: true,
    },
    { kind: "GPT", name: "test", email: "test@example.com" },
    {
        kind: "GPT",
        name: "Codex 2",
        email: "codex2@example.com",
        plan: "Pro 10x",
        hours: [100, after(42)],
        week: [37, after(5328)],
    },
    {
        kind: "GPT",
        name: "Codex 3",
        email: "codex3@example.com",
        plan: "Pro 20x",
        hours: [80, after(215)],
        week: [79, after(4031)],
    },
    {
        kind: "GPT",
        name: "Codex 4",
        email: "codex4@example.com",
        plan: "Pro 50x",
        hours: [93, after(60)],
        week: [8, after(7343)],
    },
    {
        kind: "Claude",
        name: "Claude 1",
        email: "claude1@example.com",
        plan: "Pro",
        hours: [36, after(163)],
        week: [41, after(2304)],
        running: true,
    },
    {
        kind: "Claude",
        name: "Claude 2",
        email: "claude2@example.com",
        plan: "Max",
        hours: [91, after(9)],
        week: [100, after(6336)],
    },
    {
        kind: "Claude",
        name: "Claude 3",
        email: "claude3@example.com",
        plan: "Ultra",
        hours: [6, after(280)],
        week: [11, after(8496)],
    },
];
