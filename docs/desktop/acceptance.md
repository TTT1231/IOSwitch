# 桌面端网络验收

每条测试命令验什么、真实线路怎么准备、结果怎么判定。什么时候跑哪条见[测试策略](../testing.md)，要验的行为见[内核行为](behavior-core.md)。

## 本机自动化测试

`pnpm test:rust` 使用真实的 Mihomo 和真实的 `ioswitch.exe`，其余服务都在本机模拟，不访问外网。需要 Node、Python、PowerShell 7 和 Git Bash，以及一个内网 IPv4 地址。内核文件的获取方式见 [binaries](../../apps/ioswitch-desktop/src-tauri/binaries/README.md)。

编译后约 2 分半，其中连续运行和模拟睡眠两个用例各约 2 分钟。`pnpm test:rust:fast` 跳过这两个，约 1 分钟。

| 验收内容                                                   | 测试                                                                                     |
| ---------------------------------------------------------- | ---------------------------------------------------------------------------------------- |
| 内核版本正确，管理接口必须有密钥                           | `controller_requires_secret`、`missing_secret_aborts_start`                              |
| 配置完整，只有一个入口，没有备用线路                       | `generated_config_is_complete`、`running_config_matches_profile`                         |
| 只监听本机的两个端口，不开 UDP                             | `listeners_belong_to_core`                                                               |
| 端口被占用时换端口和密钥，不给占用者发数据                 | `port_conflict_uses_new_ports`                                                           |
| [相同订阅来源下的双内核独立运行测试](#相同订阅来源下的双内核独立运行测试) | `dual_core::system_proxy_in_rule_mode`、`dual_core::system_proxy_in_global_mode` |
| 出口核对不通过就不启动应用                                 | `exit_mismatch_blocks_launch`、`exit_probe_*`                                            |
| 节点类型不对或是直连节点，不能激活                         | `unsupported_node_types_block_activation`、`http_node_type_matches_running_profile`      |
| 应用、终端和子进程都带上代理环境                           | `app_env_points_to_listener`、`node_env_off_*`、`ordinary_node_requests_obey_lan_policy` |
| 密钥不出现在命令行、环境、日志和界面                       | `secret_is_not_exposed`、`reopening_keeps_ports_and_secret`                              |
| 外部域名完整交给上游，本机不解析                           | `external_domain_uses_profile`、`node_hostname_uses_system_dns_*`                        |
| 本机服务可访问，代理端口、遥测、IPv6、局域网被拒绝         | `loopback_service_*`、`known_prox*`、`telemetry_*`、`ipv6_*`、`lan_*`                    |
| DoH 走档案出口，都失败时不用系统 DNS                       | `doh_*`                                                                                  |
| **线路断开时只报错，不直连**                               | `upstream_down_never_direct`、`ordinary_children_fail_*`、`subscription_dead_relay_*`    |
| 出口变化、内核退出、端口变化、管理接口失联时停掉应用       | `runtime_*`、`core_exit_stops_apps`、`controller_loss_*`                                 |
| 管理接口偶尔失败不误停                                     | `controller_brief_failures_*`、`healthy_controller_*`                                    |
| 停止或切换后没有残留，清理失败就不启动新档案               | `stopping_profile_*`、`switch_*`、`node_change_rebuilds_core`                            |
| IOSwitch 被强制结束，内核和应用也结束                      | `killing_ioswitch_stops_core_and_apps`                                                   |
| 同一档案可以开多个终端，停止时一起关闭                     | `second_terminal_opens_in_same_profile`                                                  |
| 三种 Shell 的受管终端：代理、目录、受管状态，切档一起关闭  | `terminal_cli_managed_terminals_are_protected_and_close_on_switch`                       |
| 启动脚本首行就有代理，脚本改的代理被提醒并修正             | `terminal_cli_startup_scripts_see_the_proxy_first_and_changes_are_fixed`                 |
| 启动脚本提前退出、放行前中断、启动中停档，不留可输入的终端 | `terminal_cli_failed_startup_*`、`terminal_cli_interrupting_*`、`terminal_cli_stopping_*` |
| 商店版 PowerShell 在执行用户配置前被拒绝                   | `terminal_cli_store_powershell_is_refused_before_any_script`                             |
| `ioswitch -c --managed` 按发起目录另开受管终端             | `terminal_cli_managed_connection_*`                                                      |
| `ioswitch -s` 区分档案、配置和受管；桌面端未开、无档案     | `terminal_cli_status_*`                                                                  |
| `ioswitch -c` 切档不跟随，显示不匹配和已失效，不嵌套       | `terminal_cli_plain_connection_*`                                                        |
| 用过的启动请求重放被拒；同名终端单独关闭不影响另一个       | `terminal_cli_replayed_*`、`terminal_cli_closing_one_*`                                  |
| 有节点标识才改提示符，多行提示符加在输入行                 | `terminal_cli_prompt_badge_*`                                                            |
| 订阅更新、失败、过期和直连范围                             | `subscription_*`                                                                         |
| 首次导入 Clash Verge 的配置，档案靠自己的底稿启动          | `default_source_follows_clash_verge`                                                     |
| 代理的导入、改名、删除限制，快照不含订阅地址               | `proxies_can_be_imported_*`                                                              |
| 多个档案共用代理，同名节点的出口记录不串                   | `proxies_are_shared_*`                                                                   |
| 订阅直连下载，失败保留旧节点，按时更新和重试               | `proxies_download_*`、`proxies_update_only_when_due`                                     |
| 订阅地址的参数、中文和跳转正确，报错和日志不含地址         | `proxies_address_keeps_*`、`proxies_address_follows_redirects`                           |
| 拒绝访问、证书无效、下载中断时不留残余，保留旧节点         | `proxies_address_failures_*`                                                             |
| 更新后原地换节点，线路节点变了或没了时断开旧连接           | `proxies_update_running_line_in_place`                                                   |
| 机场换了密钥，更新后旧连接和 DoH 通道立即断开              | `proxies_key_change_closes_old_connections`                                              |
| ioswitch 写入的节点文件被改，全部关闭                      | `proxies_file_tampering_stops_line`                                                      |
| 线路连续连不上时分段测，机场节点不通提前更新一次           | `proxies_stalled_line_updates_early_once`                                                |
| 出口参数变了才接受新 IP                                    | `proxies_exit_*`、`subscription_exit_*`                                                  |
| 测延迟不影响运行中的档案，不留进程和目录                   | `proxies_latency_*`                                                                      |
| 连续使用 2 分钟，定时更新两次，长连接只在中转换了时断开    | `line_stays_up_for_two_minutes`                                                          |
| 模拟睡眠 65 秒，醒来后断网时不直连，联网后恢复并补上更新   | `line_recovers_after_simulated_sleep`                                                    |
| 网页版核对通过才访问账号网站，多个账号同时开，停档时自己退出 | `browser::web_opens_each_account_in_its_own_browser`                                  |
| 网页版出口不一致、查不到时不打开，不留进程；首次超时会重试 | `browser::web_stays_closed_unless_the_exit_matches`                                      |
| 网页版出口请求断开会重试，设置文件损坏也能打开             | `browser::web_recovers_from_a_dropped_request_and_broken_settings`                       |
| 网页版核对中停档或内核退出就取消                           | `browser::web_opening_is_cancelled_when_the_profile_stops`、`browser::web_opening_is_cancelled_when_the_core_exits` |
| 网页版开着时断线，请求只会失败、不直连，恢复后接着用；断线时新开的打不开 | `browser::web_never_goes_direct_while_the_line_is_down`                    |
| 内核退出或卡死、IOSwitch 被强制结束时，网页版全部关闭，恢复后不自动打开 | `browser::web_closes_when_*`                                                |
| 网页版从核对到打开后 30 秒，Edge 和 Chrome 都没有直连外网  | `browser::web_never_connects_around_the_proxy`                                           |
| 网页版让档案重查新出口；出口意外变化时全部关闭，不自动打开 | `browser::web_asks_the_profile_to_recheck_a_new_exit`                                    |
| 换线路后重新打开原来开着的网页版，切档后不打开             | `browser::web_reopens_after_changing_the_line`                                           |
| 网站语言和浏览器菜单跟随出口地区，关掉后换回原来的         | `browser::web_language_follows_the_exit_region`                                          |
| 换存放位置时登录跟着搬，位置不见了不新建空的             | `browser::web_data_moves_to_the_chosen_place_and_back`                                   |
| 自己选浏览器程序，选的没了用自动找到的                     | `browser::browser_program_can_be_chosen`                                                 |
| 账号的保存、换浏览器和删除，数据被占用时不删               | `browser::accounts_*`                                                                    |
| 激活一次后自动启动，端口和密钥不变                         | `only_activated_profile_resumes_on_open`、`reopening_keeps_ports_and_secret`             |
| 换节点不换档案                                             | `profile_keeps_identity_when_node_changes`                                               |
| 正在启动时退出，不用等超时                                 | `quitting_while_starting_does_not_wait`                                                  |
| 勾了「不再提醒」后重开仍然记得，设置页可以改回             | `quit_confirmation_is_remembered`                                                        |
| 激活前、运行中、停止后的系统代理、用户代理变量和网卡名一致 | `activation_preserves_host_network_settings`                                             |
| 按子进程 TCP 源端口核对线路，拒绝误用后台探测记录          | `shell_child_connection_is_observed`、`background_exit_probe_is_not_a_client_request`    |
| 激活后在后台检查出口和 DNS 地区，不挡激活，旧结果不写回    | `ip_check_*`、`subscription_exit_may_change_with_its_parameters`、`network::ipcheck`     |

网页版的用例用本机真实的 Edge 和 Chrome，窗口放在屏幕外，数据目录是临时的，账号网站由模拟线路回答。Edge 直连微软取账号资料只在 Windows 登录了微软账号时发生，没登录的电脑和 CI 上测不到。没有这条系统策略的电脑上，Chrome 的 WebRTC 防护和管理员确认测不到，自动化测试只读写测试用的注册表键。

业务请求只依赖终端留给子进程的环境，所以完整的业务请求只在 PowerShell 里跑。受管终端和命令行的用例在 `terminal_cli_` 和 `apps/ioswitch-cli/tests/cli.rs`，要真窗口或授权的标了 `#[ignore]`，改到对应代码时 `pnpm verify` 会带上。

### 相同订阅来源下的双内核独立运行测试

`pnpm test:rust dual_core` 验证两个内核在订阅来源相同时能否各自独立运行。外部 Mihomo 先加载模拟的 Clash Verge 运行配置 `clash-verge.yaml`。IOSwitch 再从该订阅提取所选节点和必要的中转，用自己的规则、DNS 和端口生成 `active.yaml`，启动档案内核。

两个内核都不开 TUN。测试进程用临时注册表键模拟已启用的 Windows 系统代理，启动方的代理环境变量也指向外部内核。注册表映射只对测试进程生效，不改用户的系统代理。节点、DNS 和目标网站都在本机模拟。

- 两条用例分别从规则模式和全局模式启动，覆盖外部应用改写订阅的 `7890` 和沿用订阅端口两种情况。IOSwitch 必须另选端口，拒绝回连外部入口。
- 保持两个内核运行，用外部内核的管理接口切换模式再切回。每次都回读模式并发对照请求，规则模式通过机场 DNS 直连模拟网站，全局模式走另一个 HTTP 节点。外部内核的日志只允许出现对照请求。
- 切换前、切换后和切回后，档案运行编号、内核进程、端口、规则模式和出口必须保持不变。每轮重新检查出口和 DNS，用新域名验证 HTTP、HTTPS 和 DoH 都经过档案节点。
- 订阅带有 `fake-ip`、`respect-rules`、按域名指定的 DNS 和后备解析器。分别记录机场 DNS、系统 DNS 和档案 DoH 收到的查询。两台 DoH 都失败时不能改用机场或系统 DNS。档案节点断开时业务请求必须失败，恢复后原档案可继续使用。

## 真实验收

用例在 [tests/e2e](../../apps/ioswitch-desktop/src-tauri/tests/e2e)，由 [terminal](../../apps/ioswitch-desktop/src-tauri/examples/terminal.rs) 和 [doh-check](../../apps/ioswitch-desktop/src-tauri/examples/doh-check.rs) 两个程序启动。命令用[桌面后端](../../apps/ioswitch-desktop/src-tauri/tests/e2e/workflow.rs)打开独立的临时档案，启动真实 Mihomo 和受管 PowerShell。驱动命令可以从普通终端执行，业务请求由 ioswitch 启动的 PowerShell 发出。全程无需手动点击，也不会切换桌面上正在用的档案。

| 命令                         | 运行场景                                                                                                                                                                       | 需要的线路                             |
| ---------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | -------------------------------------- |
| `pnpm test:e2e:smoke`        | 激活、代理环境、指定入口和继承环境的 curl、子进程、Git 浅克隆、npm 安装、[IP 和 DNS 检测](#ip-和-dns-检测)、下载后复查和清理                                                   | 一个可用节点                           |
| `pnpm test:e2e`              | 包含冒烟，再验证 Git 和 npm 查询、Python、Node fetch 和 https.get、PowerShell、cmd、Start-Job、pnpm、pip、多终端、用全新的 Edge 目录打开一次网页版并看 30 秒有没有直连、主节点测速、切档、换节点并切回、重新打开后端，窗口都不显示在屏幕上 | 同一 YAML 的两个不同节点               |
| `pnpm test:e2e:desktop`      | 只做[桌面界面验收](#桌面界面)：导入代理、新建档案、关闭窗口、托盘、退出弹窗、退出后重新启动                                                                                    | 一个可用节点                           |
| `pnpm test:e2e:doh`          | 核对 Mihomo 的诊断查询和实际解析器线路                                                                                                                                         | 指定 YAML 和节点                       |
| `pnpm test:e2e:subscription` | 缩短临时内核的订阅周期，检查自动刷新前后的业务连续性                                                                                                                           | 在用线路依赖有更新周期的 HTTP provider |
| `pnpm test:e2e:failure`      | 断开本次测试到中转的 TCP 连接，核对终端、Edge 和 Chrome 的请求失败、恢复及进程状态                                                                                                                    | 走 TCP 的中转，用 TLS 时写明 SNI       |

冒烟、完整和订阅验收没有线路时会自动[模拟](#模拟线路)。普通 `pnpm test`、`pnpm test:rust` 和 CI 都不会触发真实验收。

### 本机配置

线路按这个顺序选，选定后跑失败就报失败，不会换成别的：

1. 用环境变量指定的配置和节点。
2. 当前已激活档案的底稿和出口记录。底稿通常只有一条线路，换节点需指定包含两个节点的 YAML。
3. 两者都没有时，冒烟、完整和订阅验收自动[模拟线路](#模拟线路)，不用准备任何东西。其他命令报未执行。

个人配置保存在仓库之外。在 PowerShell 7 中设置当前会话的环境变量，后续可以反复运行命令。

```powershell
$env:IOSWITCH_E2E_CONFIG = (Resolve-Path -LiteralPath (Read-Host 'Clash YAML 路径')).Path
$env:IOSWITCH_E2E_NODE = Read-Host '主节点名'
pnpm test:e2e:smoke

$env:IOSWITCH_E2E_NODE_2 = Read-Host '仅用于切换验证的第二个节点名'
pnpm test:e2e
```

- 节点名要和 YAML 里的一字不差，包括前面的国旗，否则报「未找到指定节点」。
- 设置了环境变量但缺少配置或主节点，或者档案文件损坏、缺少出口记录，都报未执行，不会改用模拟。提供 YAML 时，激活核对到的出口作为本次后续请求的基准。完整验收切到第二个节点再切回主节点，两次切换后都重新检查出口和 DNS。
- 订阅缓存相对路径默认从 YAML 所在目录算起。订阅和故障专项可以用 `IOSWITCH_E2E_PROVIDER_DIR` 指定缓存相对路径的起点。来源文件和缓存保持只读。
- 需要 Git、curl、npm，完整验收还需要 Node、Python、pip 和 pnpm。实际执行的[业务命令](../../apps/ioswitch-desktop/src-tauri/tests/e2e/client.ps1)在新建的临时目录里克隆或下载，验证提交和检出文件、包名和版本、wheel 内容，禁用依赖安装脚本。每条命令单独检查进程树和线路。
- 只想检查已打开的真实桌面终端时，可用 `cargo build --manifest-path apps/ioswitch-desktop/src-tauri/Cargo.toml --example terminal` 构建，再在 IOSwitch 打开的 PowerShell 里直接运行 `apps\ioswitch-desktop\src-tauri\target\debug\examples\terminal.exe`。先在「设置」里把 PowerShell 的窗口选成「控制台窗口」再打开，在 Windows Terminal 里打开的会报未执行。它核对 IOSwitch → 助手 → PowerShell 的进程链和代理监听者，与完整验收共用客户端检查。

### 模拟线路

[simulate.mjs](../../apps/ioswitch-desktop/src-tauri/tests/e2e/simulate.mjs) 在 `127.0.0.1` 上启动两个 HTTP 节点、一个中转和一份 HTTP 订阅。终端和报告的每条结果都标明“模拟”。

- 覆盖：Mihomo、受管终端、代理环境、换节点和订阅定时更新都是真的，业务请求访问真实的 GitHub、npm、PyPI 和出口查询服务。切档、换节点和切回后，指定代理和继承环境的两次 curl 分别核对转发记录，要求只到达所选节点。
- 不覆盖：服务商的真实节点和加密协议、真实订阅的格式和网络状况、出口 IP 的变化。两个模拟节点的出口 IP 相同。
- 模拟节点经环境变量 `https_proxy` 或 `http_proxy` 里的 HTTP 代理访问外网，没有设置就直连。代理地址不写入输出和文件。连不上外网时报失败。
- 中断后由模拟服务清理进程和临时目录。整棵进程树被一起强制结束时来不及清理，临时目录由下一次验收删除。

### 桌面界面

`test:e2e:desktop` 用单独的构建配置编译真实的 `ioswitch-desktop.exe`，不覆盖开发版。它使用独立的数据目录和单实例标识，[脚本](../../apps/ioswitch-desktop/src-tauri/tests/e2e/desktop.rs)只按本次启动的 PID 查找窗口，日常使用的 ioswitch 可以同时开着。

| 步骤     | 检查                                                                           |
| -------- | ------------------------------------------------------------------------------ |
| 导入文件 | 点「选择文件」，在系统的文件选择器里选中 YAML 并导入                           |
| 导入订阅 | 填入本机模拟的订阅地址并导入，订阅内容更换后点「更新」，节点跟着变             |
| 新建档案 | 填写名称、选择节点并创建                                                       |
| 启动     | 点「激活」，查完在检查结果里核对出口，从「终端」菜单打开 PowerShell 并发出请求 |
| 关闭窗口 | 窗口隐藏，内核、端口和终端不变，请求仍走档案线路                               |
| 托盘     | 左键和右键菜单「打开」都恢复原窗口                                             |
| 重复启动 | 第二个进程自行退出，原窗口恢复                                                 |
| 取消退出 | 窗口里的确认框列出正在运行的应用。取消后内核和终端不变，请求正常               |
| 确认退出 | 桌面程序正常退出，内核、终端、子进程和监听端口都已清理                         |
| 重新启动 | 不点激活，自动恢复原档案、出口、端口和密钥。没有运行应用时，退出弹窗不提应用   |
| 不再提醒 | 勾选后退出，再次打开时从托盘退出不再确认                                       |

跑的时候可以继续工作。主窗口放在屏幕外，不进任务栏，退出确认在主窗口里，不另外弹出。文件选择器会出现约 1 秒，托盘菜单闪约 0.1 秒，一次验收约 40 秒，其间会短暂切换焦点，正在打字可能漏掉个别按键。这些减少干扰的改动只在 `desktop-e2e` 特性里，正式版不受影响。

脚本不移动鼠标，也不模拟键盘。窗口、托盘和菜单用 Windows 消息操作，网页控件、退出确认和文件选择器用 UI Automation 填写和点击。需要已登录且未锁屏的 Windows 10 桌面，托盘图标被折叠时会临时展开通知区，结束后恢复。Windows 11 的任务栏结构不同，找不到展开按钮时报未执行。

### 订阅和线路故障

`test:e2e:subscription` 只在内存里把内核 HTTP provider 的更新周期缩短至 20 秒。完成首次业务请求后以缓存时间为基线，持续发起请求，等待下一次定时刷新，再次核对出口、内核 PID、端口和终端。每次请求都记录证据。采样结果只能说明被观察的请求是否成功。ioswitch 自行下载订阅地址的定时机制，以及线路节点变了时断开旧连接的行为由本机自动化覆盖。

`test:e2e:failure` 在本机回环地址为本次测试单独建立 TCP 转发，目标仅为所选中转。断开转发后应观察到连接尝试、请求报错和对应源端口的内核失败记录。恢复后新请求必须重新经档案出口成功。不会禁用系统网卡或停止其他应用。

受管终端之外，还用全新的目录打开 Edge 和 Chrome，在本机页面里不停地查出口 IP，不访问账号网站。断开前和恢复后看到的必须是档案出口；断开期间请求必须连续失败，窗口留着；看到别的 IP，或者浏览器进程直接连了外网，都算失败。

### IP 和 DNS 检测

冒烟和完整验收激活后对主节点跑一次。完整验收换到第二个节点、切回原节点后各再跑一次。每次由受管 PowerShell 里的 curl 和 Node 各跑一轮，回答两个问题：Claude 看到的出口和实际查询 DNS 的服务器是不是都在 Claude 支持的地区；从 ioswitch 启动的程序有没有在本机解析业务域名。终端和报告按「主节点」「换节点」「切回原节点」分别记录，每轮使用新的检测会话。如果换节点失败，只记一次失败。未跑到的每一轮分别列出「出口检测」「DNS 检测」未执行，已发现的失败仍保留。切档和切回时核对主节点的原出口，重新打开后端时核对档案、代理、节点、出口和端口。[模拟线路](#模拟线路)下不跑：模拟节点没有自己的出口，还会替程序在本机解析域名。

所有外部请求只从受管 PowerShell 经档案线路发出。手动试接口也一样，不要在 Agent 自己的终端里直接请求 IPLeak 或 `/cdn-cgi/trace`，那里走的是本机代理或直连。

| 检查         | 通过                                                         | 失败                               | 拿不到结果                                                                              |
| ------------ | ------------------------------------------------------------ | ---------------------------------- | --------------------------------------------------------------------------------------- |
| 档案出口地区 | 档案的 IPv4 基准出口在支持地区                               | 不在支持地区                       | 地区查不到                                                                              |
| 网站出口地区 | curl 和 Node 各看 3 个网站，6 个结果的地区都在支持地区       | 任一不在                           | 任一结果重试 1 次后仍无效                                                               |
| DNS 地区     | 观测到的 DNS 服务器都在支持地区                              | 任一不在，IPv4 和 IPv6 都算        | IPLeak 没返回本次会话的服务器，或有服务器的地区查不到                                   |
| 本机 DNS     | 每个随机域名在内核日志里都经过 `profile-proxy`，缓存里都没有 | Windows DNS 缓存里有任一个随机域名 | 缓存查询出错，`Dnscache` 服务没在运行，`MaxCacheTtl` 小于 60 秒，或日志里找不到随机域名 |

- **拿不到结果**：档案出口地区、网站出口地区、DNS 地区和桌面端检查靠第三方检测网站，结果取决于它们和节点能不能互相访问，和 IOSwitch 无关。拿不到数据时只提醒，不计入未执行，不影响退出码；查到不支持的地区照常算失败。分项汇总里的真实出口检测、真实 DNS 检测仍写未执行。本机 DNS、流程没跑到的轮次和桌面端检查缺项仍算未执行。
- **网站出口**：访问 `claude.ai`、`claude.com`、`api.anthropic.com` 的 `/cdn-cgi/trace`，不跟随跳转。只认 HTTP 200 且有有效 `ip` 和 `loc` 的结果，人机验证页、错误页、`loc=XX` 都算没返回。`colo` 不用于判定。结果按客户端和网站分别判定，不能因为每个网站都有一次成功就算通过。
- **档案出口**：基准是激活时 `api.ipify.org` 核对到的 IPv4 出口。看到这个地址的网站都有对应的线路日志且给的 `loc` 都一致就直接用，否则经档案线路查 `https://ipleak.net/json/<IP>`，返回的地址必须和查询的一致。
- **DNS**：每个客户端用自己的 40 位会话，先后请求两个 `https://<会话>-<标签>.ipleak.net/dnsdetection/`，间隔 1 秒，两次返回的服务器合并判定。服务器地址去重后经档案线路查 IPLeak 的地区。每次 curl 按自己的源端口匹配进程树和内核日志，同一域名下其他地址的查询不能代替它。不在支持地区时叫“DNS 地区不受支持”，不叫“DNS 泄露”：业务域名交给节点解析，外部看到的服务器多半来自节点或 DNS 服务商。
- **本机 DNS**：两个随机域名都要在内核日志里按源端口找到并经过 `profile-proxy`。之后只读查询 Windows DNS 缓存，用 CIM 定向查这两个域名（`Get-DnsClientCache -Entry` 查不到时会抛异常），并确认 `Dnscache` 在运行、`MaxCacheTtl` 没设置或不小于 60 秒。不清空缓存，不改系统设置。缓存里有任一个就判失败，不论是哪个程序解析的。通过时只写“未观察到本机解析记录”。
- **Python 和 PowerShell**：完整验收在主节点上各访问一个随机的 IPLeak 域名，按上一条的办法核对线路日志和 Windows DNS 缓存，记成「主节点/DNS 检测/本机 DNS（Python、PowerShell）」。检测网站返回什么不影响结果。不重复查 DNS 地区：看到的服务器取决于节点，和用哪个程序无关。
- **请求**：每个外部请求最多等 15 秒。传输中断、非 200、人机验证页、`loc=XX`、会话不符等无效结果重试 1 次，报告记下实际次数。收到 429 响应头就算限流，不重试，直接算未执行。一个请求的空正文或坏数据不影响同批其他请求。命令失败时照样核对已采到的连接和内核日志，有错误线路就判失败。这些异常由回环服务测试 `client.ps1` 的 curl、Node、Python 和 PowerShell，随 Rust 测试在 CI 里跑。
- **重试**：每次尝试的正文都留着。DNS 合并每次传输完整、会话一致的返回里的服务器，重试成功或超时都不会丢掉第一次看到的不支持地区。重试的地址只认重试那一轮的线路日志，第一轮的连接替它作不了证，缺日志就算未执行。
- **支持名单**照 [Anthropic 支持地区](https://www.anthropic.com/legal/supported-regions)（2026-11-12 生效版）抄成国家代码，写在 [ipcheck.rs](../../apps/ioswitch-desktop/src-tauri/src/network/ipcheck.rs)，桌面端和验收共用，官网更新后手动改。已列国家的属地按所属国家算，例如 `PR` 算美国。乌克兰有几个地区不支持，`loc` 分不出来，`UA` 算地区查不到。
- **桌面端检查**：桌面端激活后也会自己检查一次，见[内核设计](design-core.md#出口和-dns-检查)。它另外用 browserleaks、surfshark 找 DNS 服务器，用 IPPure 看出口质量，填了密钥时用 ipapi.is 看风险标记，curl 和 Node 不用。真实验收不填 ipapi.is 密钥。冒烟、完整验收和 `--ip` 每轮都在上面四项之后等当前内核和出口的检查完成，记成「桌面端检查/出口」和「桌面端检查/DNS」，分别计入真实出口检测和真实 DNS 检测。它由 ioswitch 经档案入口发请求，和 curl、Node 互不依赖。模拟线路、订阅和故障专项不开这个检查。
- 跨地区、出口地址不一致、网站看到 IPv6 只提醒，不影响结果。每次都提醒 DNS 只有 IPLeak 一个来源、只代表 curl 和 Node 这一次的结果。报告写明出口地区来自 Cloudflare，DNS 服务器和地区来自 IPLeak，不写“Claude 风控通过”。
- 报告最后的“统计”记下每个外部请求的状态和耗时、第三方请求总数、限流次数、DNS 服务器的 IPv4 和 IPv6 数量、第二次请求多出的服务器。

终端和报告最后分开写业务回归和真实网络验收，避免只看退出码就当成真实线路通过。模拟线路下后三项都是未执行：

```text
线路类型        模拟线路
业务回归        通过
真实出口检测    未执行
真实 DNS 检测   未执行
真实网络验收    未执行
```

报告最后一行是同样内容的 JSON（`simulated`、`business_regression`、`real_ip_check`、`real_dns_check`、`real_network_acceptance`），供程序读取，不计入通过、失败、未执行的数量。

开发检测本身时可以用 `terminal.exe --ip`：准备和收尾与冒烟相同，中间只跑这四项和桌面端检查，供稳定性测试连续调用。没有真实线路时报未执行。日常验收不用它。

查不到的情况：程序不经 Windows DNS Client、自己发 DNS 请求时缓存里没有记录；内核自己解析时不一定经过缓存，由 `pnpm test:e2e:doh` 验证；比第二次请求还晚到的 DNS 查询统计不到。暂不做的检测见[明确不做](not-do.md#下期再做)。

### DoH

用 [doh-check](../../apps/ioswitch-desktop/src-tauri/examples/doh-check.rs) 验证 Mihomo 的 `/dns/query`。它单独启动临时内核，只读取指定的 Clash YAML 和节点，订阅缓存的相对路径以 YAML 所在目录为准。无需打开桌面应用或安装 Clash Verge。日常业务通常把域名交给上游解析，仍需做上面的终端验收。

设置上述主节点和配置后运行 `pnpm test:e2e:doh`。默认查询 `registry.npmjs.org` 的 A 记录，须有对应答案，且 DNS 和 TCP 日志能确认同一解析器走了 `profile-proxy`。检查期间不能采样到内核直连解析器，Windows DNS 缓存也不能新增或刷新目标域名。缺少证据算未执行。

默认启用两台解析器，至少一台有完整证据即可。要分别验证 Cloudflare 和 Google，可用下面的命令各跑一次，将 `--doh` 设为 `cf` 或 `google`。`--out` 可选，报告写到新的文件中。

```powershell
$report = Join-Path $env:TEMP "doh-$(New-Guid).json"
cargo run --manifest-path apps/ioswitch-desktop/src-tauri/Cargo.toml --example doh-check -- $env:IOSWITCH_E2E_CONFIG $env:IOSWITCH_E2E_NODE --doh cf --out $report
```

## 怎么判定

返回值和通过、失败、未执行的通用规则见[结果怎么算](../testing.md#结果怎么算)。报告保存在 `%LOCALAPPDATA%\com.ioswitch.desktop\logs`，每次新建 `ioswitch-e2e-*.jsonl` 或 `ioswitch-doh-*.json`，记下运行时的 Git 提交和工作区有没有改动。报告不提交。

- 出口 IP 正确不代表线路正确，两个节点的出口可能相同。以内核日志里的 `profile-proxy` 和请求的源端口为准。
- Windows DNS 缓存里没有本次的随机域名，只说明没观察到，不等于证明没有泄露。
- 超时、连接被拒绝不等于直连。

## 覆盖不到的地方

- 桌面界面验收用 debug 构建，窗口位置、焦点和弹窗置顶与正式版不同。
- 睡眠由冻结 ioswitch、内核和终端进程并断开旧连接来模拟，没有让电脑真正睡眠。
- 托盘点击由脚本发给图标所属的窗口，没有经过真实鼠标。
- 订阅刷新不保证服务商恰好更换节点参数。节点消失、出口变化、更新失败等可控场景见本机自动化测试。
- 目前没有用抓包或系统 DNS 日志证明没有泄露，DoH 返回错误证书或错误结果也尚未覆盖。
