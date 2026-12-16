# 桌面端网络验收

改动内核、配置生成、进程管理或档案逻辑后，先跑自动化测试。发布前或改了线路相关代码，再做一遍真实验收。行为说明见[桌面端内核行为](behavior-core.md)。

## 自动化测试

使用真实的 Mihomo，其余服务都在本机模拟，不访问外网。需要 Node、Python 和 PowerShell 7，以及一个内网 IPv4 地址。内核文件的获取方式见 [binaries](../../apps/ioswitch-desktop/src-tauri/binaries/README.md)。

在仓库根目录执行：

```powershell
pnpm test:rust
```

编译后约 1 分钟。平时可以只跑名字里带某个词的测试，例如 `pnpm test:rust subscription`，提交前再跑全部。CI 目前不跑这些测试。

| 验收内容                                             | 测试                                                                                     |
| ---------------------------------------------------- | ---------------------------------------------------------------------------------------- |
| 内核版本正确，管理接口必须有密钥                     | `controller_requires_secret`、`missing_secret_aborts_start`                              |
| 配置完整，只有一个入口，没有备用线路                 | `generated_config_is_complete`、`running_config_matches_profile`                         |
| 只监听本机的两个端口，不开 UDP                       | `listeners_belong_to_core`                                                               |
| 端口被占用时换端口和密钥，不给占用者发数据           | `port_conflict_uses_new_ports`                                                           |
| 出口核对不通过就不启动应用                           | `exit_mismatch_blocks_launch`、`exit_probe_*`                                            |
| 节点类型不对或是直连节点，不能激活                   | `unsupported_node_types_block_activation`、`http_node_type_matches_running_profile`      |
| 应用、终端和子进程都带上代理环境                     | `app_env_points_to_listener`、`node_env_off_*`、`ordinary_node_requests_obey_lan_policy` |
| 密钥不出现在命令行、环境、日志和界面                 | `secret_is_not_exposed`、`reopening_keeps_ports_and_secret`                              |
| 外部域名完整交给上游，本机不解析                     | `external_domain_uses_profile`、`node_hostname_uses_system_dns_*`                        |
| 本机服务可访问，代理端口、遥测、IPv6、局域网被拒绝   | `loopback_service_*`、`known_prox*`、`telemetry_*`、`ipv6_*`、`lan_*`                    |
| DoH 走档案出口，都失败时不用系统 DNS                 | `doh_*`                                                                                  |
| **线路断开时只报错，不直连**                         | `upstream_down_never_direct`、`ordinary_children_fail_*`、`subscription_dead_relay_*`    |
| 出口变化、内核退出、端口变化、管理接口失联时停掉应用 | `runtime_*`、`core_exit_stops_apps`、`controller_loss_*`                                 |
| 管理接口偶尔失败不误停                               | `controller_brief_failures_*`、`healthy_controller_*`                                    |
| 停止或切换后没有残留，清理失败就不启动新档案         | `stopping_profile_*`、`switch_*`、`node_change_rebuilds_core`                            |
| ioswitch 被强制结束，内核和应用也结束                | `killing_ioswitch_stops_core_and_apps`                                                   |
| 同一档案可以开多个终端，停止时一起关闭               | `second_terminal_opens_in_same_profile`                                                  |
| 订阅更新、失败、过期和直连范围                       | `subscription_*`                                                                         |
| 首次导入 Clash Verge 的配置，档案靠自己的底稿启动    | `default_source_follows_clash_verge`                                                     |
| 代理的导入、改名、删除限制，快照不含订阅地址         | `proxies_can_be_imported_*`                                                              |
| 多个档案共用代理，同名节点的出口记录不串             | `proxies_are_shared_*`                                                                   |
| 订阅直连下载，失败保留旧节点，按时更新和重试         | `proxies_download_*`、`proxies_update_only_when_due`                                     |
| 更新后原地换节点，节点消失时拒绝请求                 | `proxies_update_running_line_in_place`、`proxies_file_replacement_*`                     |
| 出口参数变了才接受新 IP                              | `proxies_exit_*`、`subscription_exit_*`                                                  |
| 测延迟不影响运行中的档案，不留进程和目录             | `proxies_latency_*`                                                                      |
| 激活一次后自动启动，端口和密钥不变                   | `only_activated_profile_resumes_on_open`、`reopening_keeps_ports_and_secret`             |
| 换节点不换档案                                       | `profile_keeps_identity_when_node_changes`                                               |
| 正在启动时退出，不用等超时                           | `quitting_while_starting_does_not_wait`                                                  |
| 测试运行时不能切换或启动应用                         | `running_tests_block_other_operations`                                                   |
| 能采集到子进程的连接，测试页的线路证据才可信         | `shell_child_connection_is_observed`                                                     |

## 真实验收

自动化全部通过后，由用户在 ioswitch 里操作。**业务请求必须从 ioswitch 打开的终端发出**，其他终端可能带着别的代理设置，结果不可靠。

先构建：

```powershell
cargo build --manifest-path apps/ioswitch-desktop/src-tauri/Cargo.toml --bin ioswitch-desktop --example terminal
```

开发版的界面由本机的 vite 服务提供。另开一个终端启动它，验收期间不要关闭，否则窗口会显示“localhost 拒绝连接”：

```powershell
pnpm -C apps/ioswitch-desktop dev
```

再打开 ioswitch：

```powershell
& apps/ioswitch-desktop/src-tauri/target/debug/ioswitch-desktop.exe
```

| 步骤 | 操作                                                                                         | 预期                                                         |
| ---- | -------------------------------------------------------------------------------------------- | ------------------------------------------------------------ |
| 1    | 激活档案，在测试页运行全部                                                                   | 除 B10、B12 外全部通过。这两项要先切换过才能执行             |
| 2    | 换到另一个节点，再运行全部                                                                   | B01–B12、D01–D04 全部通过                                    |
| 3    | 打开 PowerShell 7，运行 `apps\ioswitch-desktop\src-tauri\target\debug\examples\terminal.exe` | 8/8 通过                                                     |
| 4    | 再点一次 PowerShell 7                                                                        | 能打开第二个终端                                             |
| 5    | 开着 PowerShell 7 切换档案                                                                   | 先提示会关闭哪些应用，确认后旧终端关闭                       |
| 6    | 换到一个连不上的节点                                                                         | 激活失败并说明原因，应用不启动                               |
| 7    | 在任务管理器结束 ioswitch 目录下的 `mihomo.exe`                                              | 应用关闭，界面显示“内核意外退出”                             |
| 8    | 关闭窗口，再点托盘图标                                                                       | 关闭后 PowerShell 7 仍能联网，窗口能重新打开                 |
| 9    | 从托盘退出                                                                                   | 弹窗写明会关闭的应用。取消后一切照旧，确定后内核和应用都停止 |
| 10   | 重新打开 ioswitch                                                                            | 自动启动上次的档案，端口不变                                 |
| 11   | 在“代理”页导入 Clash Verge 里的其他配置、一个订阅地址和一个 YAML 文件                        | 名称、流量和到期时间正确，文件能用“选择文件”选到             |
| 12   | 打开机场代理，看节点延迟                                                                     | 逐个出结果，和 Clash Verge 里大致相当，正在用的终端不受影响  |
| 13   | 用机场节点激活档案，开着 PowerShell 7 点代理卡片上的更新                                     | 更新成功，终端不关闭，仍能联网                               |
| 14   | 在档案页换代理，弹出节点列表后按 Esc，再换一次并选好节点                                     | 第一次保持原线路，第二次确认后换到新线路                     |
| 15   | 保持运行，等自动更新到期（可先把间隔改短）                                                   | 卡片时间变化，内核 PID 不变，应用不停                        |

测试页每一项执行的命令都显示在页面上。结果保存在 `%LOCALAPPDATA%\com.ioswitch.desktop\logs`，测试页写入 `evidence.jsonl`，终端检查写入 `terminal-check.log`。

## 怎么判定

- 只有通过、失败、未执行三种。跳过、缺环境、没有证据都算未执行。
- 失败后重跑成功，两次都要写明。
- 出口 IP 正确不代表线路正确，两个节点的出口可能相同。以内核日志里的 `profile-proxy` 和请求的源端口为准。
- 系统 DNS 缓存里没有业务域名，只说明没观察到，不等于证明没有泄露。
- 超时、连接被拒绝不等于直连。

## 明确不做

以下由用户确认，不要自行加回验收或开发。

- 用户主动给命令指定别的代理。
- 程序刻意忽略代理设置或绕过代理。日常命令意外直连仍要处理，先修正该工具的代理配置。
- 为此引入全局 TUN、WFP 拦截或透明代理。
- 修改 Windows 的系统代理、DNS、路由或 IPv6。
- 隔离本机其他程序，或测试与其他代理软件的兼容。
- 用本机公网直连做对照。
- 线路暂时不通时停掉应用。只要求请求失败。
- 保证所有桌面应用、浏览器内置 DoH、UDP/QUIC、SSH、WSL、Docker 都走代理。

ChatGPT、Codex、Claude 桌面应用放到下期。agent 不操作已登录的客户端，也不读取其账号和配置。

## 还没覆盖

- 真实机场的订阅更新和延迟，由上面第 11 到 15 步人工验收。
- 在真实线路上连续运行 24 小时、运行中断开中转，或电脑睡眠后恢复。
- 用抓包或系统 DNS 日志证明没有泄露。
- 真实的 `git clone`、`pip`、`pnpm` 下载，以及 `cmd`、`Start-Job` 启动的子进程。
- DoH 返回错误证书或错误结果。
- 托盘、退出弹窗没有自动化测试，靠真实验收第 8、9 步。
