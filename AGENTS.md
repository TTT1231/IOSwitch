# ioswitch

Windows 桌面端 IOSwitch 和命令行 `ioswitch`。每个档案起一个 Mihomo 内核，给从 IOSwitch 打开的受管终端设好代理，里面的程序按代理设置联网时走档案选定的节点。不改系统网络，其他程序照常联网。

## 项目目录

```text
apps/ioswitch-desktop/               桌面端，Tauri
├── src/                             界面
│   ├── main.ts                      档案页：激活、换节点、切档、终端菜单
│   ├── proxies.ts                   代理页：导入、编辑、更新
│   ├── settings.ts                  设置页：终端程序和窗口
│   ├── accounts.ts                  账号列表，后端还没接
│   ├── errors.ts                    后端报错转成人话
│   └── demo.ts                      开发时看界面用的演示账号
└── src-tauri/
    ├── src/
    │   ├── app.rs                   档案、代理和出口记录，前端调用的命令
    │   ├── proxies.rs               代理的导入、改名、更新、定时和测延迟
    │   ├── tray.rs                  托盘、单实例和退出确认
    │   ├── ipc.rs                   给 ioswitch 命令的本地管道：状态、连接、打开受管终端
    │   └── network/                 内核和受管应用
    │       ├── mod.rs               激活、监视、清理、启动应用，运行编号和实例登记
    │       ├── terminal.rs          受管终端的启动保护：助手报到、作业、脚本复核、最终确认
    │       ├── config.rs            生成运行配置和线路
    │       ├── base.yaml            规则和 DNS 模板
    │       ├── clash.rs             读取 Clash 配置、合并覆写
    │       ├── store.rs             底稿、控制信息和日志
    │       ├── process.rs           进程、作业对象和端口
    │       ├── controller.rs        内核管理接口
    │       ├── download.rs          下载订阅
    │       ├── ipcheck.rs           激活后检查出口和 DNS 地区，支持地区名单
    │       ├── subscription.rs      订阅更新状态
    │       ├── latency.rs           测延迟
    │       ├── system.rs            本机已有的代理设置和代理程序
    │       └── observe.rs           DNS 缓存和线路日志，验收用
    ├── tests/acceptance.rs          本机自动化测试
    ├── tests/acceptance/            本机自动化测试的子模块，terminal_cli_ 开头的是受管终端和命令行
    ├── tests/support/               自动化测试用的模拟服务
    ├── tests/e2e/                   真实验收和桌面界面验收
    ├── examples/                    真实验收的入口：terminal、doh-check
    ├── windows/hooks.nsh            安装包钩子：维护用户 PATH、检查旧命令行是否占用
    ├── tauri.bundle.json            打安装包时合并的配置：带上 cli/ioswitch.exe
    └── binaries/                    内置的 Mihomo，不提交
apps/ioswitch-cli/                   命令行 ioswitch.exe，和桌面端同版安装
├── src/
│   ├── main.rs                      公开命令和内部入口
│   ├── connect.rs                   ioswitch -c：普通子 Shell 和受管连接
│   ├── status.rs                    ioswitch -s 的输出
│   ├── helper.rs                    受管终端的窗口助手
│   ├── check.rs                     启动脚本执行完后的检查程序
│   ├── path.rs                      安装时维护用户 PATH
│   └── inuse.rs                     更新和卸载前查询旧命令行是否占用
└── tests/cli.rs                     真实 ioswitch.exe 的输出、退出码和子 Shell
crates/ioswitch-terminal/            桌面端和命令行共用：代理环境、协议、命名管道、Shell 启动脚本
docs/
├── testing.md                       测试策略：改了什么跑什么，结果怎么算
└── desktop/
    ├── behavior-core.md             行为：用户怎么用，出了问题看到什么、怎么恢复
    ├── design-core.md               设计：内核怎么实现，为什么这样做
    ├── acceptance.md                网络验收：每条测试验什么，真实线路怎么准备
    └── not-do.md                    明确不做的事
scripts/                             提交规范检查、Rust 测试入口、构建 ioswitch.exe、清理
.github/workflows/                   CI 和 PR 标题检查
```

## 先读什么

- 改功能前读[内核行为](docs/desktop/behavior-core.md)，改了行为同步更新它。改内核前再读[内核设计](docs/desktop/design-core.md)。
- [明确不做](docs/desktop/not-do.md)里的事不要自行加回开发或验收，涉及 Agent 联网时先读。
- 改完按[测试策略](docs/testing.md)选测试，由 Agent 自己跑。
- 提交信息按[提交规范](scripts/check-msg.ts)。

## 注意事项

- 如实报告测试结果：跳过、没匹配到用例、缺环境都不等于通过。
- PR 只写实际跑过的版本、命令和结果，模拟的要注明。缺档案、节点或订阅时，先在本机模拟并跑完再提 PR。确实模拟不了的，在对话里告诉用户试过什么、为什么不行，需要做的提 issue，不写进 PR。
- 真实线路只在本机显式运行。个人配置、订阅、节点凭据、出口记录、报告不得写入代码或提交。
- 文档只写应用本身。行为文档写用户怎么用、看到什么、出了问题怎么办，不写实现；实现写进设计文档。lint、格式化、编辑器和 Git hooks 的配置不写进文档。
