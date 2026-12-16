# 测试与类型检查

在仓库根目录运行，需要 Node 24 或更高版本。

| 命令                   | 检查内容                                                  |
| ---------------------- | --------------------------------------------------------- |
| `pnpm test`            | 仓库脚本和 lint 配置的测试，即 `scripts/*.test.ts`        |
| `pnpm typecheck`       | 仓库脚本和桌面端界面的类型                                |
| `pnpm lint`            | 全部 TypeScript 和 JavaScript，含类型感知规则             |
| `pnpm check:ci:static` | 复现 [CI](../.github/workflows/ci.yml) 的 lint 和类型检查 |
| `pnpm check:ci:unit`   | 复现 CI 的测试，与 `pnpm test` 相同                       |

桌面端在 Windows 上用 `pnpm test:rust` 做本机验收。真实线路和桌面界面的验收命令按[改了什么，跑什么](desktop/acceptance.md#改了什么跑什么)选择。CI 目前不跑这些命令。

- 只跑一个测试文件用 `node --test scripts/check-msg.test.ts`，按名称筛选再加 `--test-name-pattern=<用例>`。没匹配到文件或用例时也会返回成功，要看输出里的 `pass` 数量。
- `pnpm lint <文件或目录>` 只检查指定范围，加 `--fix` 可自动修复。
- [Git hooks](../lefthook.yml) 不运行测试。`pre-commit` 对暂存文件做快速 lint 和格式化，`pre-push` 运行 `pnpm typecheck`。
- 应用专属的 `.oxlintrc.json` 用 `extends` 继承根配置。
