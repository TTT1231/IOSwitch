import { defineConfig } from "vite";

// 端口须与 src-tauri/tauri.conf.json 的 build.devUrl 一致
export default defineConfig({
    // 保留 Rust 编译输出，避免被 Vite 清屏
    clearScreen: false,
    server: {
        port: 1420,
        strictPort: true,
        // Rust 侧改动由 tauri dev 负责重编，Vite 不必监听
        watch: { ignored: ["**/src-tauri/**"] },
    },
    envPrefix: ["VITE_", "TAURI_ENV_"],
    build: {
        // Windows 上由 WebView2（Chromium）渲染
        target: "chrome120",
        // 主窗口，和右下角的弹窗
        rolldownOptions: { input: ["index.html", "notice.html"] },
    },
});
