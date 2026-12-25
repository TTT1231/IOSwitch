# 桌面端真实验收

用真实的内核、受管终端和浏览器跑一遍，业务请求访问真实网站。全程不用手动点击，不切换桌面上正在用的档案。

## 准备线路

| 命令 | 验什么 | 需要的线路 |
| --- | --- | --- |
| `pnpm test:e2e` | 完整验收，包含下面五段 | 同一 YAML 的两个不同节点 |
| `pnpm test:e2e:smoke` | 激活、代理环境、IP 和 DNS 检测 | 一个可用节点 |
| `pnpm test:e2e:tools` | 常用开发工具 | 一个可用节点 |
| `pnpm test:e2e:ssh` | 受管终端里的 SSH | 放行 22 端口的节点 |
| `pnpm test:e2e:web` | 网页版有没有直连 | 一个可用节点 |
| `pnpm test:e2e:switch` | 多终端、测速、切档、换节点、重新打开后端 | 同一 YAML 的两个不同节点 |
| `pnpm test:e2e:desktop` | 真实界面从导入到退出 | 一个可用节点 |
| `pnpm test:e2e:rules` | 打开前的[节点条件](behavior-core.md#节点要符合的条件) | 一个可用节点，指定了第二个就都测。要先在 IOSwitch 的设置里填 ipapi 密钥，每个节点只查一次 |
| `pnpm test:e2e:doh` | 内核自己查 DNS 时走档案线路 | 只认环境变量指定的 |
| `pnpm test:e2e:subscription` | 内核刷新订阅前后请求都正常 | 依赖有更新周期的 HTTP provider |
| `pnpm test:e2e:failure` | 断开中转后只失败、不直连，恢复后接着用 | 走 TCP 的中转，用 TLS 时写明 SNI |

线路先用环境变量指定的，其次是当前已激活的档案。选定后跑失败就报失败，不换别的。

```powershell
$env:IOSWITCH_E2E_CONFIG = 'Clash YAML 的完整路径'
$env:IOSWITCH_E2E_NODE = '主节点名，和 YAML 里一字不差，包括国旗'
$env:IOSWITCH_E2E_NODE_2 = '第二个节点名，换节点时用'
```

YAML 里的订阅缓存不在它旁边时，用 `IOSWITCH_E2E_PROVIDER_DIR` 指定目录。

两者都没有时，冒烟、完整（包括各段）和订阅验收用本机模拟的线路，其他命令报未执行。模拟线路不覆盖真实节点、加密协议和出口变化，也不跑 IP 和 DNS 检测。

只想检查桌面上已经打开的受管终端时，运行 `cargo build --manifest-path apps/ioswitch-desktop/src-tauri/Cargo.toml --example terminal`，再从 IOSwitch 打开窗口是「控制台窗口」的 PowerShell，在里面运行 `apps\ioswitch-desktop\src-tauri\target\debug\examples\terminal.exe`。

## 结果怎么看

- 退出码 0 是通过，1 是失败，2 是未执行。跳过、缺环境、没有证据都算未执行。
- 用模拟线路时只能算业务回归通过，真实网络验收仍是未执行，不要只看退出码。
- IP 和 DNS 检测看的是：Claude 看到的出口和查询 DNS 的服务器在不在支持的地区，程序有没有在本机解析业务域名。第三方检测网站拿不到数据时只提醒，查到不支持的地区照常算失败，多半是节点的问题，换一个再跑。
- 出口 IP 正确不代表线路正确，两个节点的出口可能相同，以内核日志里的 `profile-proxy` 和请求的源端口为准。
- 超时、连接被拒绝不等于直连。
- Agent 自己的终端走的是本机代理或直连，手动试检测接口要在受管 PowerShell 里请求。

报告在 `%LOCALAPPDATA%\com.ioswitch.desktop\logs`，不提交。

## 覆盖不到的地方

- 点托盘的「退出」后弹出确认框、点「取消」不退出，以及窗口能不能抢到前面，没有自动测试。退出和清理本身测了。
- Edge 直连微软取账号资料，只在 Windows 登录了微软账号的电脑上测得到，CI 测不到。
- Chrome 的 WebRTC 防护要改系统策略并经管理员确认，自动化测试只读写测试用的注册表键。
- 电脑真正睡眠：只用冻结进程、断开旧连接来模拟。
