// 检查结果里的 hosts 文件一栏
import type { IpCheck } from "./types";
import { checkMark, esc, icon, PASSED } from "./ui";

/** 改写了几个域名，同一个写了几行的算一个 */
export const rewrittenDomains = (check: IpCheck) => new Set(check.hosts.mappings.map(row => row.domain)).size;

export function hostsSection(check: IpCheck): string {
    const { file, mappings, unreadable } = check.hosts;
    const count = rewrittenDomains(check);
    const [state, mark, text, tip] = unreadable
        ? ["failed", "bad", "读不了", `读不了 ${file}`]
        : count
          ? ["warn", "unsure", `改写了 ${count} 个域名`, "有改写"]
          : ["passed", "good", "没有改写", PASSED];
    const rows = mappings.map(
        ({ domain, ip, line }) => `<li data-key="${line} ${esc(domain)}" class="warn">
            <span class="domain">${esc(domain)}</span>
            <span class="address"><span class="ip">${esc(ip)}</span></span>
            <span class="where"><span class="place"><span class="text">第 ${line} 行</span></span></span>
        </li>`,
    );
    return `<section class="check-item" data-key="hosts" data-status="${state}">
        <div class="head"><span class="name">hosts 文件</span><span class="value">${text}</span>${checkMark(icon(mark), tip)}</div>
        ${
            count
                ? `<ul class="hosts websites">${rows.join("")}</ul>
        <p class="note">访问这些域名会连到上面的 IP，从 IOSwitch 打开的应用也一样。不是自己写的，就以管理员身份打开记事本，在 <span class="path">${esc(file)}</span> 里删掉这几行，再重新检查。</p>`
                : ""
        }
    </section>`;
}
