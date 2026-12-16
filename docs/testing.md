# 测试与类型检查

在仓库根目录运行。单包用 `-C` 指定包目录（如 `packages/request`），缺少脚本时会报错。测试文件路径相对包目录。

| 范围                                   | 测试                                       | 类型检查                              |
| -------------------------------------- | ------------------------------------------ | ------------------------------------- |
| 单包                                   | `pnpm -C <包目录> test [文件] [-t <用例>]` | `pnpm -C <包目录> typecheck`          |
| 受影响的项目                           | `pnpm test`                                | `pnpm typecheck`                      |
| 仓库脚本                               | `pnpm test:scripts`                        | `pnpm typecheck:scripts`              |
| 复现 [CI](../.github/workflows/ci.yml) | `pnpm check:ci:unit`                       | `pnpm check:ci:static`（含全量 lint） |

桌面端在 Windows 上用 `pnpm test:rust` 做本机验收。真实线路和桌面界面的验收命令按[改了什么，跑什么](desktop/acceptance.md#改了什么跑什么)选择。CI 目前不跑这些命令。

## 检查范围

- 单个应用改动后，运行该应用的相关测试和类型检查。修改共享包或跨项目时，直接运行 `pnpm test` 和 `pnpm typecheck`。
- [分支检查](../scripts/run-affected.ts) 包含工作区改动和未跟踪文件。加 `--dry` 预览任务，`--base <ref>` 指定本地已有的比较基线。
- 用 `-t` 筛选时，未匹配或全部跳过会报错。加 `--reporter=verbose` 可核对实际执行的用例。
- `pnpm lint <文件或目录>` 包含类型感知规则，加 `--fix` 可自动修复。
- [Git hooks](../lefthook.yml) 不运行测试。`pre-commit` 对暂存文件做快速 lint 和格式化，`pre-push` 运行 `pnpm typecheck`。

## 新增应用或共享包

- 在包内声明实际使用的 workspace 依赖（含共享配置），让 [Turbo](../turbo.json) 能找到使用方。
- TypeScript 项目提供 `typecheck`。有快速单测或组件测试时再提供 `test`，参考 [request](../packages/request/package.json)。
- 单测放在包内 `src/`、`test/` 或 `tests/`，命名如 `foo.test.ts`、`foo.spec.tsx`。[共用配置](../vitest.unit.config.ts) 排除契约、集成和 e2e 测试。
- 包级 `turbo.json` 继承根配置后，用 `["$TURBO_EXTENDS$", "$TURBO_ROOT$/<路径>"]` 为 `tasks.test.inputs` 追加包外文件。
- 项目专属的 `.oxlintrc.json` 用 `extends` 继承根配置。
