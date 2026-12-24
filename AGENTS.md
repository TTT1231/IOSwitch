# ioswitch

Windows 桌面端 IOSwitch 和命令行 `ioswitch`。每个档案起一个 Mihomo 内核，给从 IOSwitch 打开的受管终端和账号网页版设好代理，里面的程序按代理设置联网时走档案选定的节点。不改系统网络，其他程序照常联网。

## 项目目录

```text
apps/ioswitch-desktop/               桌面端，Tauri
├── src/                             界面
│   ├── main.ts                      档案页：激活、换节点、切档、终端菜单
│   ├── proxies.ts                   代理页：导入、编辑、更新
│   ├── settings.ts                  设置页：终端和浏览器的程序、窗口、数据存放位置、出口检查密钥
│   ├── accounts.ts                  账号列表：添加、换浏览器、打开网页版。启动应用的后端还没接
│   ├── browsers.ts                  浏览器单选和检查结果里的浏览器环境
│   ├── registration.ts              检查结果里的登记信息和 Google 地图
│   ├── google.ts                    Google 把出口认成哪里：标签和检查结果里的一栏
│   ├── errors.ts                    后端报错转成人话
│   ├── fence.ts                     没装断网保护时请用户授权安装
│   ├── types.ts                     后端快照的结构
│   ├── ui.ts                        图标、弹窗、提示和时间格式
│   ├── dom.ts                       局部更新页面、悬停提示和菜单位置
│   └── assets/                      Edge、Chrome 和 Google 的图标
└── src-tauri/
    ├── src/
    │   ├── main.rs、lib.rs          启动：单实例、窗口、托盘、本地管道，注册前端命令
    │   ├── app.rs                   档案、代理和出口记录，前端调用的命令
    │   ├── accounts.rs              账号的保存和删除，打开网页版，换线路后重新打开
    │   ├── browser/                 网页版用的浏览器，不碰会话和内核
    │   │   ├── mod.rs               找程序、启动参数、自带的 Edge 扩展
    │   │   ├── check.rs、check.html 后台核对页：出口、语言、时区、WebRTC
    │   │   ├── files.rs             数据目录：语言、标签页和窗口位置的还原、删除
    │   │   ├── locale.rs            地区对应的语言和时区
    │   │   └── window.rs            唤起和正常关闭窗口
    │   ├── proxies.rs               代理的导入、改名、更新、定时和测延迟
    │   ├── terminals.rs             受管终端用的窗口：找装了哪些、默认顺序、启动参数
    │   ├── badge.rs                 受管终端的标识：国家代码和节点编号
    │   ├── map.rs、map.js           Google 地图：经档案线路加载，滚轮直接缩放
    │   ├── tray.rs                  托盘、单实例和退出确认
    │   ├── ipc.rs                   给 ioswitch 命令的本地管道：状态、连接、打开受管终端和网页
    │   ├── links.rs                 终端里打开的网页：问用哪个账号，转到网页版
    │   └── network/                 内核和受管应用
    │       ├── mod.rs               激活、监视、清理、启动应用，运行编号和实例登记
    │       ├── instance.rs          正在启动的受管实例：登记、确认、取消
    │       ├── browser.rs           账号网页版：核对、打开、监视窗口、关闭
    │       ├── terminal.rs          受管终端的启动保护：助手报到、作业、脚本复核、最终确认
    │       ├── window.rs            受管终端的窗口里点击的链接：拦下窗口程序打开的浏览器
    │       ├── config.rs            生成运行配置和线路
    │       ├── base.yaml            规则和 DNS 模板
    │       ├── clash.rs             读取 Clash 配置、合并覆写
    │       ├── store.rs             底稿、控制信息和日志
    │       ├── process.rs           进程、作业对象和端口
    │       ├── controller.rs        内核管理接口
    │       ├── download.rs          下载订阅
    │       ├── ipcheck.rs           激活后检查出口和 DNS 地区、出口质量、登记信息，边查边写回，支持地区名单
    │       ├── subscription.rs      订阅更新状态
    │       ├── latency.rs           测延迟
    │       ├── system.rs            本机已有的代理设置和代理程序
    │       └── observe.rs           DNS 缓存和线路日志，验收用
    ├── tests/acceptance.rs          本机自动化测试
    ├── tests/acceptance/            本机自动化测试的子模块，terminal_cli_ 开头的是受管终端和命令行
    ├── tests/support/               自动化测试用的模拟服务
    ├── tests/e2e/                   真实验收和桌面界面验收
    ├── examples/                    真实验收的入口：terminal、doh-check
    ├── windows/hooks.nsh            安装包钩子：维护用户 PATH、更新和卸载前关掉开着的程序、装断网保护，卸载时删掉它和 WebRTC 策略
    ├── tauri.bundle.json            打安装包时合并的配置：带上 cli/ioswitch.exe
    └── binaries/                    内置的 Mihomo，不提交
apps/ioswitch-cli/                   命令行 ioswitch.exe，和桌面端同版安装
├── src/
│   ├── main.rs                      公开命令和内部入口
│   ├── args.rs                      公开命令的参数
│   ├── client.rs                    连接桌面端并核对对方
│   ├── detect.rs                    找出发起命令的 Shell
│   ├── ctrl.rs                      启动期间的 Ctrl+C 和关闭窗口
│   ├── connect.rs                   ioswitch -c：普通子 Shell 和受管连接，子 Shell 开着时核对断网保护
│   ├── status.rs                    ioswitch -s 的输出
│   ├── helper.rs                    受管终端的窗口助手
│   ├── open.rs                      ioswitch <网址>：终端里的网页交给桌面端
│   ├── check.rs                     启动脚本执行完后的检查程序
│   ├── ssh.rs                       终端用的 ssh、scp、sftp：启动真正的程序，经档案代理转发
│   ├── curl.rs                      终端用的 curl：加参数，不去查证书有没有被吊销
│   ├── claude.rs                    终端用的 claude：设置里写了别的代理时加参数盖过去
│   ├── path.rs                      安装时维护用户 PATH
│   └── close.rs                     更新和卸载前关掉 IOSwitch、终端和网页版
├── shims/                           cli/ssh 里给 Git Bash 用的脚本
└── tests/                           cli.rs 测真实 ioswitch.exe 的输出、退出码和子 Shell，ssh.rs 测真实的 ssh 和 Git，curl.rs 测系统自带的 curl，claude.rs 用假的 claude 测参数
crates/ioswitch-terminal/            桌面端和命令行共用：代理环境、SSH 参数、协议、命名管道、Shell 启动脚本、断网保护、拦下终端里打开的浏览器、Chrome 的 WebRTC 策略
crates/aside/                        在单独的 Windows 桌面里跑测试，窗口不打扰用户
crates/clean-env/                    测试程序的护栏：不在干净的终端环境里就不运行
docs/
├── testing.md                       测试策略：pnpm verify 管不了的部分，结果怎么算
└── desktop/
    ├── behavior-core.md             行为：用户怎么用，出了问题看到什么、怎么恢复
    ├── design-core.md               设计：为什么这样做，试过什么不行，实测结论
    ├── acceptance.md                真实验收：线路怎么准备，跑的时候注意什么，结果怎么看
    └── not-do.md                    明确不做的事
scripts/                             提交信息、PR 正文、凭据和文档检查，测试的总入口、给 Agent 用的测试服务、构建 ioswitch.exe、清理
.github/workflows/                   CI，PR 标题和正文检查
```

## 先读什么

- 改功能前读[内核行为](docs/desktop/behavior-core.md)，改了行为同步更新它。改内核前再读[内核设计](docs/desktop/design-core.md)。
- [明确不做](docs/desktop/not-do.md)里的事不要自行加回开发或验收，涉及 Agent 联网时先读。
- 写代码时只跑相关的用例，准备提 PR 时才跑 `pnpm test:clean "pnpm verify"`。哪层跑什么、脚本判断不了的部分见[测试策略](docs/testing.md)。

## 注意事项

- 确实模拟不了的测试，在对话里告诉用户试过什么、为什么不行，需要做的提 issue，不写进 PR。
- 文档只写应用本身。行为文档写用户怎么用、看到什么、出了问题怎么办，不写实现。设计文档写为什么这样做、试过什么不行和实测结论；次数、超时、变量名、判断条件这类看代码就知道的不写，抄了会过期。lint、格式化、编辑器和 Git hooks 的配置不写进文档。
