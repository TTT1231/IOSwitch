/** 同级元素靠标签加 id 或 data-key 对应，会增减的元素需要写 data-key */
const keyOf = (node: Node) =>
    node instanceof Element ? `${node.localName}#${node.id || node.getAttribute("data-key") || ""}` : node.nodeName;

/** 只改动有变化的部分，焦点、滚动位置、输入内容和过渡动画都保留 */
export function morph(target: Element, html: string) {
    const template = document.createElement("template");
    template.innerHTML = html;
    syncChildren(target, template.content);
}

function syncChildren(old: Node, next: Node) {
    let at = old.firstChild;
    for (const want of Array.from(next.childNodes)) {
        const key = keyOf(want);
        let found = at;
        while (found && keyOf(found) !== key) found = found.nextSibling;
        if (!found) {
            old.insertBefore(want, at);
            continue;
        }
        if (found === at) at = at.nextSibling;
        else old.insertBefore(found, at);
        syncNode(found, want);
    }
    while (at) {
        const gone = at;
        at = at.nextSibling;
        gone.remove();
    }
}

function syncNode(old: Node, next: Node) {
    if (old.isEqualNode(next)) return;
    if (!(old instanceof Element) || !(next instanceof Element)) {
        old.nodeValue = next.nodeValue;
        return;
    }
    for (const { name } of Array.from(old.attributes)) {
        if (next.hasAttribute(name)) continue;
        old.removeAttribute(name);
        if (name === "checked" && old instanceof HTMLInputElement) old.checked = false;
    }
    for (const { name, value } of Array.from(next.attributes)) {
        if (old.getAttribute(name) === value) continue;
        old.setAttribute(name, value);
        if (name === "value" && old instanceof HTMLInputElement && old !== document.activeElement) old.value = value;
        if (name === "checked" && old instanceof HTMLInputElement) old.checked = true;
    }
    syncChildren(old, next);
}

/** 停留片刻才出现的提示，连续移动时立即跟随。data-tip-cut 只在文字被截断时显示 */
export function bindTips(tip: HTMLElement) {
    let timer: number | undefined;
    let owner: Element | null = null;
    let hiddenAt = 0;

    const hide = () => {
        clearTimeout(timer);
        owner = null;
        if (!tip.matches(":popover-open")) return;
        tip.hidePopover();
        hiddenAt = performance.now();
    };
    const show = (target: HTMLElement) => {
        const text = target.dataset.tip;
        if (!text || !target.isConnected) return;
        if (target.hasAttribute("data-tip-cut") && target.scrollWidth <= target.clientWidth) return;
        tip.textContent = text;
        tip.showPopover();
        const from = target.getBoundingClientRect();
        const size = tip.getBoundingClientRect();
        const aside = target.dataset.tipSide === "right";
        const left = aside ? from.right + 8 : from.left + (from.width - size.width) / 2;
        const below = from.bottom + 6;
        const top = aside
            ? from.top + (from.height - size.height) / 2
            : below + size.height > innerHeight
              ? from.top - size.height - 6
              : below;
        moveTo(tip, Math.max(8, Math.min(left, innerWidth - size.width - 8)), top);
    };
    const enter = (target: HTMLElement | null) => {
        if (target === owner) return;
        hide();
        if (!target) return;
        owner = target;
        // 结果图标不写字，说明都在提示里，出现得快一些
        const wait = target.matches(".missing, .mark") ? 100 : 500;
        timer = window.setTimeout(() => show(target), performance.now() - hiddenAt < 300 ? 0 : wait);
    };
    const tipOf = (event: Event) =>
        event.target instanceof Element ? event.target.closest<HTMLElement>("[data-tip]") : null;

    document.addEventListener("pointerover", event => enter(tipOf(event)));
    document.addEventListener("focusin", event => {
        const target = tipOf(event);
        if (target?.matches(":focus-visible")) enter(target);
    });
    document.addEventListener("focusout", hide);
    document.addEventListener("pointerdown", hide);
    document.addEventListener("keydown", hide);
    document.addEventListener("scroll", hide, true);
    document.documentElement.addEventListener("pointerleave", hide);
}

/** 英文、数字和半角符号算 1，中文和别的都算 2，和显示的宽度差不多。后端 app.rs 里的算法要一样 */
const widthOf = (text: string) => [...text].reduce((sum, char) => sum + (char <= "\x7f" ? 1 : 2), 0);

/** 带 data-limit 的输入框最多多宽，超出的打不进去。maxlength 把中文也算 1 个，不能用 */
export function bindLimits() {
    const clip = (input: HTMLInputElement) => {
        const limit = Number(input.dataset.limit);
        if (widthOf(input.value) <= limit) return false;
        const caret = input.selectionStart ?? input.value.length;
        // 去掉光标前面刚输入的，后面原有的不动
        const before = [...input.value.slice(0, caret)];
        const after = input.value.slice(caret);
        while (before.length && widthOf(before.join("") + after) > limit) before.pop();
        const kept = before.join("");
        input.value = kept + after;
        input.setSelectionRange(kept.length, kept.length);
        return true;
    };
    const limited = (event: Event) =>
        event.target instanceof HTMLInputElement && event.target.dataset.limit ? event.target : null;
    // 要赶在别处读取输入内容之前。拼音还没选好字时不算
    document.addEventListener(
        "input",
        event => {
            const input = limited(event);
            if (input && !(event as InputEvent).isComposing) clip(input);
        },
        true,
    );
    document.addEventListener("compositionend", event => {
        const input = limited(event);
        if (input && clip(input)) input.dispatchEvent(new Event("input", { bubbles: true }));
    });
}

/** 大窗口里弹出层放大了多少，见 styles.css 的 --zoom */
export const zoomOf = (element: HTMLElement) => Number(getComputedStyle(element).zoom) || 1;

/** 按窗口里的位置摆放弹出层。写进样式的数值会跟着放大，先除回去 */
export function moveTo(element: HTMLElement, left: number, top: number) {
    const zoom = zoomOf(element);
    element.style.left = `${left / zoom}px`;
    element.style.top = `${top / zoom}px`;
}

/** 把弹出层放到按钮下方；下面放不下且上面更宽敞时向上翻开，再放不下才收缩高度 */
export function placeMenu(menu: HTMLElement, anchor: HTMLElement) {
    const from = anchor.getBoundingClientRect();
    const zoom = zoomOf(menu);
    const gap = 6;
    const pad = 12;
    const below = innerHeight - from.bottom - gap - pad;
    const above = from.top - gap - pad;
    menu.style.maxHeight = "420px";
    const natural = menu.offsetHeight * zoom;
    const up = below < natural && above > below;
    menu.style.maxHeight = `${Math.max(0, Math.min(420, (up ? above : below) / zoom))}px`;
    const height = menu.offsetHeight * zoom;
    const top = up ? Math.max(pad, from.top - gap - height) : from.bottom + gap;
    const width = menu.offsetWidth * zoom;
    // 按钮在右半边时与它右对齐
    const right = from.left + from.width / 2 > innerWidth / 2;
    const left = right ? from.right - width : from.left;
    moveTo(menu, Math.max(8, Math.min(left, innerWidth - width - 8)), top);
    menu.style.transformOrigin = `${up ? "bottom" : "top"} ${right ? "right" : "left"}`;
}
