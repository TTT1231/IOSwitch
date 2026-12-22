// 注入每个页面，只在嵌入的 Google 地图里生效。嵌入的地图要按住 Ctrl 才能用滚轮缩放，
// 不按时外面的列表会跟着滚，还盖上一层提示。这里把普通滚轮当成 Ctrl + 滚轮交给地图。
// Google 改了处理方式时，只是退回要按 Ctrl
(() => {
    if (window === window.top || location.hostname !== "www.google.com" || !location.pathname.startsWith("/maps"))
        return;
    window.addEventListener(
        "wheel",
        event => {
            // 自己转发的不再处理
            if (!event.isTrusted) return;
            event.preventDefault();
            if (event.ctrlKey) return;
            event.stopImmediatePropagation();
            const { deltaX, deltaY, deltaMode, clientX, clientY, screenX, screenY } = event;
            event.target.dispatchEvent(
                new WheelEvent("wheel", {
                    deltaX,
                    deltaY,
                    deltaMode,
                    clientX,
                    clientY,
                    screenX,
                    screenY,
                    ctrlKey: true,
                    bubbles: true,
                    cancelable: true,
                    composed: true,
                    view: window,
                }),
            );
        },
        { capture: true, passive: false },
    );
})();
