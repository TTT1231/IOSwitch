// Google 把出口认成哪里：标签和检查结果里的一栏
import logo from "./assets/google.svg";
import type { Field, GoogleVote, IpCheck } from "./types";
import { checkMark, englishName, esc, flag, icon, missing, PASSED, regionName } from "./ui";

/** 检查查到的出口地区，还没查到时为空 */
const home = (check: IpCheck) => check.items[0]?.hosts.find(host => host.ip === check.exit)?.country ?? null;

/** Google 认成的地区和节点不同 */
const differs = (check: IpCheck, code: string | null) => {
    const expected = home(check);
    return code !== null && expected !== null && code !== expected;
};

/** 和最终地区不同的 ASN 注册地，相同或还没查到时为空。有的只登记到欧洲或亚太，不是具体地区，不比 */
function otherRegistry(check: IpCheck): string | null {
    const { status, country } = check.google;
    const code = check.registration.asn_country.value;
    return code === null || status === "checking" || code === country || ["EU", "AP"].includes(code) ? null : code;
}

const votedRegions = (check: IpCheck) => [...new Set(check.google.votes.flatMap(vote => vote.country ?? []))];

/** 一句话说明结果，标签和检查结果里没通过的图标悬停时都用它 */
function summary(check: IpCheck): string {
    const { status, country, guessed, votes } = check.google;
    if (status === "checking") return "正在查 Google 认成哪里";
    if (status === "split") return `Google 认成的地区不一致：${votedRegions(check).map(regionName).join("、")}`;
    if (!country) return [...new Set(votes.flatMap(vote => vote.problem ?? []))].join("，") || "查不到 Google 认成哪里";
    const found = guessed
        ? `Google 页面都查不到，按 ASN 注册地推测为${regionName(country)}`
        : `Google 认成${regionName(country)}`;
    const registry = otherRegistry(check);
    return [
        differs(check, country) ? `节点在${regionName(home(check)!)}` : "",
        found,
        registry ? `ASN 注册在${regionName(registry)}` : "",
    ]
        .filter(Boolean)
        .join("，");
}

/** 「检查通过」旁边的标签：Google 图标加国旗。只是提醒，不影响检查结果 */
export function googleChip(check: IpCheck | null): string {
    if (!check) return "";
    const { status, country, guessed } = check.google;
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
    const tone =
        status === "unknown"
            ? "bad"
            : status === "split" || guessed || differs(check, country) || otherRegistry(check)
              ? "warn"
              : "";
    return `<button class="chip google enter ${tone}" data-key="google" data-action="google" data-tip="${tip}" aria-label="${tip}"><img src="${logo}" alt="" />${body}</button>`;
}

/** 线路断了时查不了，原因在悬停提示里 */
export const googleDownChip = (reason: string) =>
    `<span class="chip google bad" data-key="google" data-tip="${esc(reason)}"><img src="${logo}" alt="Google" />${icon("bad")}</span>`;

/** 和 Claude 那一栏同样的行：来源、标签、地区 */
function row(name: string, tag: string, { value: country, problem }: Field, warn: boolean): string {
    const state = problem ? "bad" : warn ? "warn" : "";
    const where = country
        ? `<span class="flag" aria-hidden="true">${flag(country)}</span><span class="text">${esc(englishName(country))}</span>`
        : problem
          ? missing(problem)
          : `<span class="text">正在查</span>`;
    return `<li data-key="${esc(name)}" class="${state}">
        <span class="domain">${esc(name)}</span>
        <span class="address">${tag ? `<span class="ip-version">${esc(tag)}</span>` : ""}</span>
        <span class="where"><span class="place">${where}</span></span>
    </li>`;
}

const voteRow = (check: IpCheck, { site, page, country, problem }: GoogleVote) =>
    row(site, page, { value: country, problem }, differs(check, country));

/** 出口的 ASN 注册地，和上面出口一栏是同一个结果。和页面得出的地区不同时标黄 */
function asnRow(check: IpCheck): string {
    const found = check.registration.asn_country;
    const asn = check.items[0]?.hosts.find(host => host.ip === check.exit)?.asn;
    return row("ASN 注册地", asn ? `AS${asn}` : "", found, otherRegistry(check) !== null);
}

/** 注册地和三个页面都有了结果。票数过半时地区已经定了，但还有行在查就不能打勾 */
const finished = (check: IpCheck) =>
    [
        check.registration.asn_country,
        ...check.google.votes.map(({ country, problem }) => ({ value: country, problem })),
    ].every(({ value, problem }) => value !== null || problem !== null);

/** 检查结果里的一栏：最终地区，下面是 ASN 注册地和每个页面的一票 */
export function googleSection(check: IpCheck): string {
    const { status, country, guessed, votes } = check.google;
    const done = status !== "checking" && finished(check);
    const found = country ? `${flag(country)} ${englishName(country)}` : "";
    const [state, mark, text] = !done
        ? ["checking", icon("run", "spin"), "正在查"]
        : status === "split"
          ? ["warn", icon("unsure"), "不一致"]
          : !country
            ? ["failed", icon("bad"), ""]
            : guessed
              ? ["warn", icon("unsure"), `${found}（按 ASN 注册地推测）`]
              : differs(check, country) || otherRegistry(check)
                ? ["warn", icon("unsure"), found]
                : ["passed", icon("good"), found];
    return `<section class="check-item" data-key="google" data-status="${state}">
        <div class="head"><span class="name">Google</span><span class="value">${esc(text)}</span>${checkMark(mark, !done ? "正在查" : state === "passed" ? PASSED : summary(check))}</div>
        <ul class="hosts websites">${asnRow(check)}${votes.map(vote => voteRow(check, vote)).join("")}</ul>
    </section>`;
}
