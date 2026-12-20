# 测试策略

改完代码由 Agent 自己选测试、自己跑，结果如实报告。命令都在仓库根目录运行，需要 Node 24 或更高版本。

## 分几层

| 层         | 命令                          | 验什么                                                            | 在哪跑   |
| ---------- | ----------------------------- | ----------------------------------------------------------------- | -------- |
| 脚本测试   | `pnpm test`                   | 仓库脚本和提交规范；后端的报错在界面上是不是人话                  | 本机、CI |
| 静态检查   | `pnpm typecheck`、`pnpm lint` | 仓库脚本和桌面端界面                                              | 本机、CI |
| 本机自动化 | `pnpm test:rust`              | 桌面端后端、`ioswitch` 命令和共享模块。真实 Mihomo、真实 Shell，节点、订阅和出口服务在本机模拟，不连外网 | 本机、CI |
| 真实验收   | `pnpm test:e2e` 等            | 从 IOSwitch 打开的终端里发出真实的 Git、npm、curl 请求            | 只在本机 |
| 桌面界面   | `pnpm test:e2e:desktop`       | 真实的窗口、托盘、退出弹窗和界面操作，会短暂抢焦点                | 只在本机 |

`pnpm test:rust` 先构建本轮的 `ioswitch.exe`，受管终端和 `terminal_cli_` 用例都用它。不带测试名时完整运行：先分别 `cargo test` 共享模块 `crates/ioswitch-terminal` 和命令行 `apps/ioswitch-cli`，再跑桌面端；带测试名时只筛选桌面端，仍会先构建 `ioswitch.exe`。

越往下越接近真实使用，也越慢。前三层有 CI 兜底；后两层要用个人线路或真实桌面，不进 CI，只在本机显式运行。每条命令具体验什么、真实线路怎么准备，见[网络验收](desktop/acceptance.md)。

## 不进每次 PR 的用例

`pnpm test:rust` 和 CI 只跑全自动、不弹窗、不要授权的用例。要真窗口、要点 UAC、要改注册表或依赖本机服务的用例标了 `#[ignore]`，改到对应代码时在本机跑一次，运行要求写在用例的 ignore 原因和注释里：

| 改了什么                         | 跑什么                                         |
| -------------------------------- | ---------------------------------------------- |
| 终端的窗口、窗口助手、按键和中断 | `pnpm test:rust windows_terminal -- --ignored` |
| 核对对方权限                     | `pnpm test:rust elevation -- --ignored`        |
| Cmd 的启动脚本                   | `pnpm test:rust autorun -- --ignored`          |
| 管道的创建                       | `cargo test --manifest-path crates/ioswitch-terminal/Cargo.toml remote -- --ignored` |

## 改了什么，跑什么

按改动选，涉及多行就都跑。改了桌面端的 Rust 代码，提 PR 前先跑一次 `pnpm test:rust:fast`，约 1 分钟，再加上表里对应的行。

| 改了什么                                                     | 跑什么                                                          |
| ------------------------------------------------------------ | --------------------------------------------------------------- |
| 只改文档                                                     | 对照代码核对写的内容，检查相对链接和锚点                        |
| 界面的样式、布局和文字                                       | `pnpm typecheck`、`pnpm lint`，在浏览器里看效果，不跑桌面端测试 |
| 界面的交互：状态切换、菜单、弹窗                             | 同上，再在浏览器里把相关操作走一遍                              |
| 后端的报错，或 `errors.ts` 的转换规则                        | `pnpm test`，再核对界面上的提示文字和「换节点」按钮             |
| 打包配置、内置内核、图标、安装钩子                           | `pnpm -C apps/ioswitch-desktop bundle`，构建成功就行            |
| 内核启停、进程管理、档案、节点切换、代理环境                 | `pnpm test:e2e`                                                 |
| 终端的启动脚本、窗口设置、接管终端进程、本地管道             | `pnpm test:rust terminal_cli_`，再按上一节加对应的用例          |
| `ioswitch` 命令、共享模块、本地管道                          | `cargo test --manifest-path apps/ioswitch-cli/Cargo.toml`、`cargo test --manifest-path crates/ioswitch-terminal/Cargo.toml`、`pnpm test:rust terminal_cli_` |
| 安装时维护 PATH、查旧命令行是否占用                          | 命令行的 `cargo test`，再 `pnpm -C apps/ioswitch-desktop bundle`；不做安装和卸载验收 |
| 配置生成、线路规则                                           | `pnpm test:e2e`、`pnpm test:e2e:doh`                            |
| DNS                                                          | `pnpm test:e2e:smoke`、`pnpm test:e2e:doh`                      |
| 激活后的出口和 DNS 检查                                      | `pnpm test:rust ip_check`，有线路时加 `pnpm test:e2e:smoke`     |
| 订阅下载和更新                                               | `pnpm test:e2e:smoke`、`pnpm test:e2e:subscription`             |
| 订阅定时更新、睡眠恢复、运行中的检查                         | `pnpm test:rust line_`，两个各约 2 分钟的长用例                 |
| 中转、断线和恢复                                             | `pnpm test:e2e:smoke`、`pnpm test:e2e:failure`                  |
| 窗口、托盘、退出、单实例，界面上的导入、新建、激活和启动应用 | `pnpm test:e2e:desktop`                                         |
| 验收脚本本身，包括增删命令                                   | 用到它的命令；删掉的命令和入口，搜一遍还有没有引用              |

- 在浏览器里看界面：`pnpm -C apps/ioswitch-desktop dev` 起界面。页面的数据都来自 Tauri 后端，普通浏览器里只有加载动画。给 `window.__TAURI_INTERNALS__` 塞一个返回模拟快照的 `invoke`，快照结构见 [types.ts](../apps/ioswitch-desktop/src/types.ts) 的 `Snapshot`。页面每 0.8 秒取一次快照，塞进去就能显示。
- 界面验收按按钮和输入框的文字找控件。改了这些文字，同步改 [desktop.rs](../apps/ioswitch-desktop/src-tauri/tests/e2e/desktop.rs) 和 [ui.rs](../apps/ioswitch-desktop/src-tauri/tests/e2e/ui.rs)；只是同步文字，不用跑桌面验收。
- 跑了 `pnpm test:e2e` 就不用再单跑 `pnpm test:e2e:smoke`。
- 发布前把 `pnpm test:e2e`、`test:e2e:desktop`、`test:e2e:doh`、`test:e2e:subscription`、`test:e2e:failure` 各跑一遍，再跑上一节不进每次 PR 的用例，最后用 `pnpm -C apps/ioswitch-desktop bundle` 构建一次安装包。

## 什么时候跑

- 写代码时只跑相关的测试。`pnpm test:rust subscription` 只跑名字里带这个词的，几秒到二十几秒。
- 写完、提 PR 前，按上一节跑一次。
- 提 PR 后，CI 跑静态检查和脚本测试；改到 `src-tauri`、`apps/ioswitch-cli`、`crates/ioswitch-terminal`、Rust 测试和构建脚本、相关 `package.json`、锁文件或 CI 配置时，再在 Windows 上分别跑共享模块、命令行和桌面端的 Rust 测试，没改到显示跳过。Rust 测试以 CI 的结果为准，不用为了写 PR 在本机重跑全部。

## 结果怎么算

- 只有通过、失败、未执行三种。跳过、缺环境、没有证据都算未执行，不算通过。有失败时先报失败。
- 验收命令的退出码只代表实际执行了的检查：0 是通过，1 是失败，2 是未执行。冒烟和完整验收还要看最后的汇总：用模拟线路时，只能报“模拟业务回归通过”，真实网络验收仍是未执行。
- 按名字筛选时，要核对实际跑到的用例名和数量，不能只看退出码或通过数。`node --test` 没匹配到用例也返回成功，还会把文件本身算成 1 个通过。
- 没有档案不是未执行的理由：冒烟、完整和订阅验收没有线路时自动模拟。只有模拟不了的才算未执行，例如缺 Node、PowerShell 7 或内核文件。
- 失败后重跑成功，两次都要写明。
- 测的必须是要发布的行为。不要为了好跑，临时去掉退出确认框这类正式行为：那样验的不是要发布的版本，漏改回来还会让误点「退出」直接关掉所有终端。减少干扰的改动只放在 `desktop-e2e` 特性里。

## 写进 PR

- 真实验收在提交后运行。报告会记下提交编号和工作区有没有改动，有未提交的改动就说不清测的是哪一版。
- 模拟线路跑出的结果标着“模拟”，写进 PR 时照样注明。
