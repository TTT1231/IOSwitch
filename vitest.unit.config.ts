import type { Reporter } from "vitest/node";

import { configDefaults, defineConfig } from "vitest/config";

// Vitest 找到文件后，即使 -t 筛掉所有用例也可能返回成功。
const requireTestMatch: Reporter = {
    onTestRunEnd(modules, errors, reason) {
        if (reason !== "passed" || errors.length) return;
        if (modules.some(file => !file.children.allTests("passed").next().done)) return;

        console.error("按名称筛选后没有执行任何用例，请检查 -t 参数和用例的跳过条件。");
        process.exitCode = 1;
    },
};

// 在所属包的 cwd 执行；React 等应用可通过 mergeConfig 追加插件和环境。
export default defineConfig({
    plugins: [
        {
            name: "require-test-match",
            configureVitest({ vitest }) {
                const { testNamePattern, watch, reporters } = vitest.config;
                if (testNamePattern && !watch && !reporters.includes(requireTestMatch)) {
                    reporters.push(requireTestMatch);
                }
            },
        },
    ],
    test: {
        environment: "node",
        include: ["{src,test,tests}/**/*.{test,spec}.{ts,tsx,mts,cts}"],
        exclude: [
            ...configDefaults.exclude,
            "**/{contract,contracts,integration,e2e}/**",
            "**/*.{contract,integration,e2e}.{test,spec}.{ts,tsx,mts,cts}",
        ],
    },
});
