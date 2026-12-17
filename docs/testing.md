# 测试与类型检查

在仓库根目录运行，需要 Node 24 或更高版本。

| 命令                   | 检查内容                                                        |
| ---------------------- | --------------------------------------------------------------- |
| `pnpm test`            | 仓库脚本、lint 配置和界面报错文案的测试，即 `scripts/*.test.ts` |
| `pnpm typecheck`       | 仓库脚本和桌面端界面的类型                                      |
| `pnpm lint`            | 全部 TypeScript 和 JavaScript，含类型感知规则                   |
| `pnpm check:ci:static` | 复现 [CI](../.github/workflows/ci.yml) 的 lint 和类型检查       |
| `pnpm check:ci:unit`   | 复现 CI 的脚本测试，与 `pnpm test` 相同                         |
| `pnpm test:rust:fast`  | 桌面端 Rust 测试，跳过两个长用例，约 1 分钟                     |
| `pnpm test:rust`       | 桌面端全部 Rust 测试，约 2 分半                                 |

## 什么时候跑

| 时机             | 跑什么                                                                       | 在哪跑 |
| ---------------- | ---------------------------------------------------------------------------- | ------ |
| 写代码时         | `pnpm test:rust <测试名里的词>`，几秒到二十几秒                              | 本机   |
| 提 PR 前         | 改了桌面端 Rust 代码跑一次 `pnpm test:rust:fast`                             | 本机   |
| 提 PR 前，按改动 | [改了什么，跑什么](desktop/acceptance.md#改了什么跑什么)里的 `test:e2e` 命令 | 本机   |
| 提 PR 后         | lint、类型检查、脚本测试，改了桌面端 Rust 代码再跑全部 Rust 测试             | CI     |

- 改了订阅定时更新、睡眠恢复或运行中的检查，提 PR 前把两个长用例也跑了：`pnpm test:rust line_`。
- CI 按 [ci.yml](../.github/workflows/ci.yml) 里 `changes` 列出的路径判断要不要跑 Rust 测试，没改到就显示跳过。
- 真实线路要用个人的节点和订阅，不放进 CI。

## 其他说明

- 后端新增的报错如果带内部用语，[errors.test.ts](../scripts/errors.test.ts) 会失败，在 [errors.ts](../apps/ioswitch-desktop/src/errors.ts) 里加上看得懂的说法。
- 只跑一个测试文件用 `node --test scripts/check-msg.test.ts`，按名称筛选再加 `--test-name-pattern=<用例>`。没匹配到文件或用例时也会返回成功，要看输出里的 `pass` 数量。
- `pnpm lint <文件或目录>` 只检查指定范围，加 `--fix` 可自动修复。
- [Git hooks](../lefthook.yml) 不运行测试。`pre-commit` 对暂存文件做快速 lint 和格式化，`pre-push` 运行 `pnpm typecheck`。
- 应用专属的 `.oxlintrc.json` 用 `extends` 继承根配置。
