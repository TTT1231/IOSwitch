# 测试策略

| 什么时候        | 跑什么                                                                               |
| --------------- | ------------------------------------------------------------------------------------ |
| 写代码、修 bug  | 只跑相关的用例：`pnpm test:rust subscription` 只跑名字里带这个词的                   |
| 改完，准备提 PR | `pnpm verify`：按改动选出 CI 跑不了的，跑一次                                        |
| 推送以后        | CI 跑静态检查、脚本测试和全部 Rust 测试，结果看 PR 的检查，不在本机重跑，也不写进 PR |
| 发布前          | [全部跑一遍](#脚本判断不了的)，包括完整验收 `pnpm test:e2e`                          |

- 修一个失败的用例，就反复跑这一个，过了再往下走。不要每改一处就跑 `pnpm verify`，也不要用整套 Rust 测试或完整验收代替相关的用例。
- `pnpm verify` 里有一项失败，修好后再跑 `pnpm verify`，只补跑失败的和受影响的。测过的内容没变就不重跑：先测后提交、只改注释或单元测试、合并 main、中途被打断都不用重来。
- 提交后再跑一次 `pnpm verify`，把 PR 的「测试」小节写进 `target/pr-tests.md`。没有要在本机跑的，PR 就不写这一节。CI 按同样的规则核对：漏跑的、测完又改了相关代码的、CI 已经跑过的都过不了。
- `pnpm verify --list` 只列出要跑哪些。觉得选多了，改 [test-plan.ts](../scripts/test-plan.ts) 的规则。

需要 Node 24 或更高版本、pnpm、Python、PowerShell 7 和 Git Bash，以及一个内网 IPv4 地址。Rust 测试用真实的 Mihomo、`ioswitch.exe`、Edge 和 Chrome，其余服务都在本机模拟，不访问外网。没装过断网保护的电脑第一次跑会弹一次管理员确认。内核文件的获取方式见 [binaries](../apps/ioswitch-desktop/src-tauri/binaries/README.md)。要改注册表的 Cmd AutoRun 用例和要删掉断网保护的用例只在 CI 跑，用完就销毁的机器改了没有影响。

真实验收的命令、线路准备和结果怎么看，见[真实验收](desktop/acceptance.md)。

## Agent 跑测试

除了 `pnpm test`，测试都用 `pnpm test:clean` 跑，直接跑会被拦下，不要清掉变量绕过：

```powershell
pnpm test:clean "pnpm test:rust subscription"
```

- 默认用 PowerShell 7，换 Shell 加 `--shell powershell|cmd|bash`。多行或带引号的命令从标准输入传。
- 要指定线路，先在自己的终端里设好 `IOSWITCH_E2E_*`，会一起带过去。
- 卡住了用 `pnpm test:service stop` 关掉，下次自动重开。
- 提示总测试服务没有启动时，请用户在自己的终端里运行 `pnpm test:service`。
- 几个工作树可以同时跑：16 线程的电脑上真实验收（包括界面验收）最多 4 份，成批的 Rust 测试和要用户桌面的各 1 份，按名字跑几个用例不限。满了会显示「排队中」，等着就行，不要停掉重来。
- 有用例偶发失败时，先当成真的竞争去查，不要靠重跑或减少同时跑的份数盖过去。
- 测试在单独的 Windows 桌面里跑，窗口都看不到，用户可以照常用电脑。只有 `windows_terminal` 要发真实按键和鼠标、`elevation` 要点管理员确认，会占用用户的桌面，先问用户现在方不方便。
- 新加的用例会开窗口时，不要靠移到屏幕外或最小化来躲，确实要用户桌面的才加进 [test-rust.ts](../scripts/test-rust.ts) 的 `needsScreen`。

## 脚本判断不了的

- 改了界面，测试表里「浏览器看界面」一行要自己填看过的操作。`pnpm -C apps/ioswitch-desktop dev` 起界面。页面的数据都来自 Tauri 后端，普通浏览器里只有加载动画。给 `window.__TAURI_INTERNALS__` 塞一个返回模拟快照的 `invoke`，快照结构见 [types.ts](../apps/ioswitch-desktop/src/types.ts) 的 `Snapshot`。页面每 0.8 秒取一次快照，塞进去就能显示。
- 界面验收按按钮和输入框的文字找控件。改了这些文字，同步改 [desktop.rs](../apps/ioswitch-desktop/src-tauri/tests/e2e/desktop.rs) 和 [ui.rs](../apps/ioswitch-desktop/src-tauri/tests/e2e/ui.rs)。
- 测的必须是要发布的行为。不要为了好跑，临时去掉退出确认框这类正式行为：那样验的不是要发布的版本，漏改回来还会让误点「退出」直接关掉所有终端。减少干扰的改动只放在 `desktop-e2e` 特性里。
- 发布前把 `pnpm test:e2e`、`test:e2e:desktop`、`test:e2e:doh`、`test:e2e:subscription`、`test:e2e:failure` 各跑一遍，再跑一遍标了 `#[ignore]` 的用例：`pnpm test:rust -- --ignored --skip autorun` 和 `cargo test --manifest-path crates/ioswitch-terminal/Cargo.toml -- --ignored`，最后用 `pnpm -C apps/ioswitch-desktop bundle` 构建一次安装包。托盘的「退出」和确认框没有自动测试，[手动看一次](desktop/acceptance.md)。

## 结果怎么算

验收命令的退出码：0 是通过，1 是失败，2 是未执行。跳过、缺环境、没有证据都算未执行；只有第三方检测网站拿不到地区数据时只提醒，见[真实验收](desktop/acceptance.md#ip-和-dns-检测)。没有档案时冒烟、完整和订阅验收自动改用模拟线路，这时只能算模拟业务回归通过，真实网络验收仍是未执行。
