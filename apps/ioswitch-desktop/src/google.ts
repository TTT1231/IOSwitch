import logo from "./assets/google.svg";
import type { GoogleVote, IpCheck } from "./types";
import { checkMark, englishName, esc, flag, icon, missing, PASSED, regionName } from "./ui";

/** 检查查到的出口地区，还没查到时为空 */
const home = (check: IpCheck) => check.items[0]?.hosts.find(host => host.ip === check.exit)?.country ?? null;

/** Google 认成的地区和节点不同 */
const differs = (check: IpCheck, code: string | null) => {
    const expected = home(check);
    return code !== null && expected !== null && code !== expected;
};

const votedRegions = (check: IpCheck) => [...new Set(check.google.votes.flatMap(vote => vote.country ?? []))];

/** 一句话说明结果，标签和检查结果里没通过的图标悬停时都用它 */
function summary(check: IpCheck): string {
    const { status, country, votes } = check.google;
    if (status === "checking") return "正在查 Google 认成哪里";
    if (status === "split") return `Google 认成的地区不一致：${votedRegions(check).map(regionName).join("、")}`;
    if (!country) return [...new Set(votes.flatMap(vote => vote.problem ?? []))].join("，") || "查不到 Google 认成哪里";
    const found = `Google 认成${regionName(country)}`;
    return differs(check, country) ? `节点在${regionName(home(check)!)}，${found}` : found;
}

/** 「检查通过」旁边的标签：Google 图标加国旗。只是提醒，不影响检查结果 */
export function googleChip(check: IpCheck | null): string {
    if (!check) return "";
    const { status, country } = check.google;
    const tip = esc(summary(check));
    const flags = (codes: string[]) => `<span class="flag" aria-hidden="true">${codes.map(flag).join(" ")}</span>`;
    const body =
        status === "checking"
            ? icon("run", "spin")
            : status === "split"
              ? flags(votedRegions(check))
              : country
                ? flags([country])
                : icon("bad");
    const tone = status === "unknown" ? "bad" : status === "split" || differs(check, country) ? "warn" : "";
    return `<button class="chip google enter ${tone}" data-key="google" data-action="google" data-tip="${tip}" aria-label="${tip}"><img src="${logo}" alt="" />${body}</button>`;
}

/** 线路断了时查不了，原因在悬停提示里 */
export const googleDownChip = (reason: string) =>
    `<span class="chip google bad" data-key="google" data-tip="${esc(reason)}"><img src="${logo}" alt="Google" />${icon("bad")}</span>`;

/** 和 Claude 那一栏同样的行：域名、哪一页、地区 */
function voteRow(check: IpCheck, vote: GoogleVote): string {
    const { site, page, country, problem } = vote;
    const state = problem ? "bad" : differs(check, country) ? "warn" : "";
    const where = country
        ? `<span class="flag" aria-hidden="true">${flag(country)}</span><span class="text">${esc(englishName(country))}</span>`
        : problem
          ? missing(problem)
          : `<span class="text">正在查</span>`;
    return `<li data-key="${esc(site)}" class="${state}">
        <span class="domain">${esc(site)}</span>
        <span class="address"><span class="ip-version">${esc(page)}</span></span>
        <span class="where"><span class="place">${where}</span></span>
    </li>`;
}

/** 检查结果里的一栏：投票结果，下面是每个页面的一票 */
export function googleSection(check: IpCheck): string {
    const { status, country, votes } = check.google;
    const found = country ? `${flag(country)} ${englishName(country)}` : "";
    const [state, mark, text] =
        status === "checking"
            ? ["checking", icon("run", "spin"), "正在查"]
            : status === "split"
              ? ["warn", icon("unsure"), "不一致"]
              : !country
                ? ["failed", icon("bad"), ""]
                : differs(check, country)
                  ? ["warn", icon("unsure"), found]
                  : ["passed", icon("good"), found];
    return `<section class="check-item" data-key="google" data-status="${state}">
        <div class="head"><span class="name">Google</span><span class="value">${esc(text)}</span>${checkMark(mark, state === "passed" ? PASSED : summary(check))}</div>
        <ul class="hosts websites">${votes.map(vote => voteRow(check, vote)).join("")}</ul>
    </section>`;
}
