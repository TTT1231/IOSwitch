// 检查结果里的登记信息和 Google 地图
import type { Field, IpCheck } from "./types";
import { dialog, englishName, esc, flag, icon, missing, regionName } from "./ui";

/** 是 IPv4 还是 IPv6，从写法就能看出来，不用联网查 */
export const ipVersion = (ip: string) => (ip.includes(":") ? "IPv6" : "IPv4");

/** 认出门牌时放大到街区，否则让 Google 按城市或国家的范围显示 */
const mapUrl = ({ query, exact }: { query: string; exact: boolean }) =>
    `https://www.google.com/maps?q=${encodeURIComponent(query)}${exact ? "&z=15" : ""}&hl=zh-CN&output=embed`;

/** 还在查和查不到时也占一行，结果出来时不会跳动 */
function row(name: string, { value, problem }: Field, show: (value: string) => string): string {
    const body =
        value !== null
            ? show(value)
            : problem !== null
              ? `<span class="qvalue">${missing(problem)}</span>`
              : `<span class="qvalue muted">${icon("run", "spin")}正在查</span>`;
    return `<div class="qrow"><span class="qname">${name}</span>${body}</div>`;
}

/** 出口一栏里的登记信息，分三处放：IP 状态在 IP 下面，注册地在 ASN 下面，登记地址和地图在最后 */
export function registrationRows(check: IpCheck): { status: string; asn: string; address: string } {
    const { status, address, map: spot, asn_country: country } = check.registration;
    const map =
        address.value === null
            ? ""
            : `<div class="map" data-key="map">
            <span class="map-wait">${icon("run", "spin")}</span>
            ${spot ? `<iframe src="${esc(mapUrl(spot))}" title="登记地址的地图" sandbox="allow-scripts allow-same-origin allow-popups allow-popups-to-escape-sandbox" referrerpolicy="no-referrer"></iframe>` : ""}
        </div>`;
    return {
        status: row(
            "IP 状态",
            status,
            text => `<span class="qvalue"><span class="ip-status">${esc(text)}</span></span>`,
        ),
        asn: row(
            "ASN 注册地",
            country,
            code =>
                `<span class="qvalue"><span class="ip-place" data-tip="ASN 注册在${esc(regionName(code))}"><span class="flag" aria-hidden="true">${flag(code)}</span>${esc(englishName(code))}</span></span>`,
        ),
        address: row("登记地址", address, text => `<span class="qvalue address">${esc(text)}</span>`) + map,
    };
}

/** 滚动检查结果时先不让地图接滚轮，停下来再放开，免得滚到一半被地图截住 */
let scrolled: number | undefined;
dialog.addEventListener(
    "scroll",
    () => {
        dialog.toggleAttribute("data-scrolling", true);
        clearTimeout(scrolled);
        scrolled = window.setTimeout(() => dialog.removeAttribute("data-scrolling"), 300);
    },
    { capture: true, passive: true },
);
