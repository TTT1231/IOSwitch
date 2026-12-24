# 桌面端真实验收

用真实的内核、受管终端和浏览器跑一遍，业务请求访问真实网站。这里写每条命令要准备什么线路、跑的时候注意什么、结果怎么看。加测试用例不用改这里，命令、线路准备或判定标准变了才改。

什么时候跑哪条见[测试策略](../testing.md)，要验的行为见[内核行为](behavior-core.md)。每条用例怎么核对和重试，写在 [tests/e2e](../../apps/ioswitch-desktop/src-tauri/tests/e2e) 的代码和注释里。

## 命令

| 命令                         | 验什么                                                                                            | 需要的线路                             |
| ---------------------------- | ------------------------------------------------------------------------------------------------- | -------------------------------------- |
| `pnpm test:e2e:smoke`        | 激活、代理环境、curl、子进程、Git 克隆、npm 安装、[IP 和 DNS 检测](#ip-和-dns-检测)               | 一个可用节点                           |
| `pnpm test:e2e`              | 包含冒烟，再加常用开发工具、多终端、SSH、网页版有没有直连、测速、切档、换节点并切回、重新打开后端 | 同一 YAML 的两个不同节点               |
| `pnpm test:e2e:switch`       | 完整验收的一段：多终端、测速、切档、换节点并切回、重新打开后端                                    | 同一 YAML 的两个不同节点               |
| `pnpm test:e2e:tools`        | 完整验收的一段：常用开发工具                                                                      | 一个可用节点                           |
| `pnpm test:e2e:ssh`          | 完整验收的一段：受管终端里的 SSH                                                                  | 放行 22 端口的节点                     |
| `pnpm test:e2e:web`          | 完整验收的一段：网页版有没有直连                                                                  | 一个可用节点                           |
| `pnpm test:e2e:desktop`      | 在真实界面上导入代理、新建档案、激活、打开终端、关闭窗口、用托盘、退出和重新启动                  | 一个可用节点                           |
| `pnpm test:e2e:doh`          | 内核自己查询 DNS 时走档案线路                                                                     | 用环境变量指定的 YAML 和节点           |
| `pnpm test:e2e:subscription` | 内核自动刷新在用订阅前后，业务请求、内核和终端都正常                                              | 在用线路依赖有更新周期的 HTTP provider |
| `pnpm test:e2e:failure`      | 断开中转后，终端、Edge 和 Chrome 的请求只失败、不直连，恢复后接着用                               | 走 TCP 的中转，用 TLS 时写明 SNI       |

命令从普通终端运行，全程不用手动点击。它们打开独立的临时档案，不切换桌面上正在用的档案。`pnpm test`、`pnpm test:rust` 和 CI 都不会触发。

需要 PowerShell 7、Node、Git、curl 和 npm。完整验收还需要 Python、pip、pnpm 和 Edge，故障验收需要 Edge 和 Chrome。

## 准备线路

线路按这个顺序选，选定后跑失败就报失败，不会换成别的：

1. 用环境变量指定的配置和节点。
2. 当前已激活档案的底稿和出口记录。底稿通常只有一条线路，要验换节点得指定包含两个节点的 YAML。
3. 两者都没有时，冒烟、完整（包括单独跑的几段）和订阅验收自动[模拟线路](#模拟线路)，不用准备任何东西。其他命令报未执行。

DoH 验收只认环境变量。

个人配置保存在仓库之外。在 PowerShell 7 中设置当前会话的环境变量，后续可以反复运行命令。

```powershell
$env:IOSWITCH_E2E_CONFIG = (Resolve-Path -LiteralPath (Read-Host 'Clash YAML 路径')).Path
$env:IOSWITCH_E2E_NODE = Read-Host '主节点名'
pnpm test:e2e:smoke

$env:IOSWITCH_E2E_NODE_2 = Read-Host '仅用于切换验证的第二个节点名'
pnpm test:e2e
```

- 节点名要和 YAML 里的一字不差，包括前面的国旗，否则报「未找到指定节点」。
- 设置了环境变量但缺少配置或主节点，或者档案文件损坏、缺少出口记录，都报未执行，不会改用模拟。
- 订阅缓存的相对路径从 YAML 所在目录算起。订阅和故障验收可以用 `IOSWITCH_E2E_PROVIDER_DIR` 另外指定。来源文件和缓存保持只读。

### 模拟线路

本机启动两个 HTTP 节点、一个中转和一份 HTTP 订阅，终端和报告的每条结果都标明“模拟”。

- 覆盖：Mihomo、受管终端、代理环境、换节点和订阅定时更新都是真的，业务请求访问真实的 GitHub、npm、PyPI 和出口查询服务。
- 不覆盖：服务商的真实节点和加密协议、真实订阅的格式和网络状况、出口 IP 的变化。两个模拟节点的出口 IP 相同。
- 不跑 IP 和 DNS 检测：模拟节点没有自己的出口，还会替程序在本机解析域名。
- 模拟节点经环境变量 `https_proxy` 或 `http_proxy` 里的 HTTP 代理访问外网，没有设置就直连。连不上外网时报失败。

## 跑之前要知道的

### 桌面界面

跑的时候可以继续工作，日常使用的 IOSwitch 也可以同时开着。整轮在单独的 Windows 桌面里跑，窗口、文件选择器和托盘菜单都看不到，也不抢焦点。需要已登录的 Windows。

### DoH

默认查询 `registry.npmjs.org` 的 A 记录，启用 Cloudflare 和 Google 两台解析器，至少一台有完整的线路证据就算通过。要分别验证，把 `--doh` 设为 `cf` 或 `google` 各跑一次，报告写到 `--out` 指定的新文件：

```powershell
$report = Join-Path $env:TEMP "doh-$(New-Guid).json"
cargo run --manifest-path apps/ioswitch-desktop/src-tauri/Cargo.toml --example doh-check -- $env:IOSWITCH_E2E_CONFIG $env:IOSWITCH_E2E_NODE --doh cf --out $report
```

### 检查正在用的终端

只想检查桌面上已经打开的受管终端时，先构建检查程序：

```powershell
cargo build --manifest-path apps/ioswitch-desktop/src-tauri/Cargo.toml --example terminal
```

在「设置」里把 PowerShell 的窗口选成「控制台窗口」，从 IOSwitch 打开 PowerShell，再在里面运行 `apps\ioswitch-desktop\src-tauri\target\debug\examples\terminal.exe`。在 Windows Terminal 里打开的会报未执行。

## IP 和 DNS 检测

冒烟和完整验收激活后对主节点跑一次，完整验收换节点、切回后各再跑一次。它回答两个问题：Claude 看到的出口和实际查询 DNS 的服务器是不是都在 Claude 支持的地区；从 IOSwitch 启动的程序有没有在本机解析业务域名。

| 检查         | 通过                                                     | 失败                             | 拿不到结果                                       |
| ------------ | -------------------------------------------------------- | -------------------------------- | ------------------------------------------------ |
| 档案出口地区 | 档案的 IPv4 出口在支持地区                               | 不在支持地区                     | 地区查不到                                       |
| 网站出口地区 | curl 和 Node 各看 3 个 Claude 网站，6 个结果都在支持地区 | 任一不在                         | 任一结果重试后仍无效                             |
| DNS 地区     | 观测到的 DNS 服务器都在支持地区                          | 任一不在，IPv4 和 IPv6 都算      | 没查到本次会话的服务器，或有服务器的地区查不到   |
| 本机 DNS     | 随机域名都经过档案线路，Windows DNS 缓存里都没有         | Windows DNS 缓存里有任一随机域名 | 缓存查不了或保留时间太短，或日志里找不到随机域名 |

桌面端激活后[自己做的检查](design-core.md#出口和-dns-检查)也会等它查完，记成「桌面端检查/出口」和「桌面端检查/DNS」。

- 前三项和桌面端检查靠第三方检测网站，拿不到数据时只提醒，不影响退出码，分项汇总仍写未执行。查到不支持的地区照常算失败。本机 DNS 缺证据、有轮次没跑到、桌面端检查缺项都算未执行。
- 通过只说明这一次看到的出口和 DNS 服务器在支持地区，不代表能通过 Claude 的风控。
- DNS 地区不受支持不等于 DNS 泄露。业务域名交给节点解析，外部看到的服务器多半来自节点或 DNS 服务商。
- 跨地区、出口地址不一致、网站看到 IPv6 只提醒，不影响结果。
- 手动试检测接口时，也要在受管 PowerShell 里请求。Agent 自己的终端走的是本机代理或直连，不要在那里请求 IPLeak 或 `/cdn-cgi/trace`。

## 结果怎么看

通过、失败、未执行和退出码的通用规则见[结果怎么算](../testing.md#结果怎么算)。报告保存在 `%LOCALAPPDATA%\com.ioswitch.desktop\logs`，每次新建 `ioswitch-e2e-*.jsonl` 或 `ioswitch-doh-*.json`，记下运行时的 Git 提交和工作区有没有改动。报告不提交。

冒烟和完整验收最后分开写业务回归和真实网络验收，不要只看退出码就当成真实线路通过。模拟线路下后三项都是未执行：

```text
线路类型        模拟线路
业务回归        通过
真实出口检测    未执行
真实 DNS 检测   未执行
真实网络验收    未执行
```

- 出口 IP 正确不代表线路正确，两个节点的出口可能相同。以内核日志里的 `profile-proxy` 和请求的源端口为准。
- Windows DNS 缓存里没有本次的随机域名，只说明没观察到，不等于证明没有泄露。
- 超时、连接被拒绝不等于直连。
- 订阅验收只能说明被观察的请求是否成功，不保证服务商恰好更换了节点参数。

## 覆盖不到的地方

- 业务命令只在 PowerShell 里跑，它们只依赖终端留给子进程的环境。Cmd 和 Git Bash 的代理环境由本机自动化测试核对。
- 桌面界面验收用 debug 构建，所在的桌面不接收输入，验不了窗口能不能抢到前面。托盘图标由验收程序代替任务栏接收，点击由脚本发给图标所属的窗口，没有经过真实的任务栏和鼠标。
- Edge 直连微软取账号资料只在 Windows 登录了微软账号时发生，没登录的电脑和 CI 上测不到。
- Chrome 的 WebRTC 防护要改系统策略并经管理员确认，自动化测试只读写测试用的注册表键，真实验收不碰。
- 睡眠由本机自动化测试冻结进程并断开旧连接来模拟，没有让电脑真正睡眠。
- 程序不经 Windows DNS Client、自己发 DNS 请求时，缓存里没有记录。内核自己的解析由 `pnpm test:e2e:doh` 验证。
- 没有用抓包或系统 DNS 日志证明没有泄露，也没有测过 DoH 返回错误证书或错误结果。
- 暂不做的检测见[明确不做](not-do.md#下期再做)。
