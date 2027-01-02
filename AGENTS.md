# ioswitch

Windows 桌面端 IOSwitch 和命令行 `ioswitch`。每个档案起一个 Mihomo 内核，给从 IOSwitch 打开的受管终端和账号网页版设好代理，里面的程序按代理设置联网时走档案选定的节点。不改系统网络，其他程序照常联网。

## 代码在哪

- `apps/ioswitch-desktop/src/`：界面
- `apps/ioswitch-desktop/src-tauri/src/`：后端。`network/` 管内核和受管应用，`browser/` 管网页版用的浏览器
- `apps/ioswitch-desktop/src-tauri/tests/`：`acceptance/` 是本机自动化测试，`e2e/` 是真实验收
- `apps/ioswitch-cli/`：命令行 `ioswitch.exe`
- `crates/ioswitch-terminal/`：桌面端和命令行共用的代理环境、SSH、管道、启动脚本和断网保护
- `scripts/`：测试入口，提交、PR 和文档的检查

## 改之前

- 用户看到什么、出了问题怎么恢复，见[行为](docs/desktop/behavior-core.md)。改了行为同步更新它。
- [明确不做](docs/desktop/not-do.md)里的事不要自行加回。

## 测试

```powershell
pnpm test:unit subscription                     # 写代码时：只跑名字里带这个词的单元测试，不影响正在用的 IOSwitch
pnpm test:clean "pnpm test:rust subscription"   # 同上，连要启动内核的一起跑。会换掉整台电脑的断网保护，用户在用 IOSwitch 时不跑
pnpm vm                                         # 提 PR 前：按改动选出会开窗口的，放进虚拟机跑，结果算进 pnpm verify
pnpm test:clean "pnpm verify"                   # 提 PR 前：按改动选出 CI 跑不了的，提交后再跑一次生成 PR 的测试表
pnpm test:clean "pnpm verify --effect"          # 提 PR 前，用户要求了才跑：连会影响电脑操作的一起跑
pnpm test:clean "pnpm verify --release"         # 发布前：CI 不跑的全部跑一遍
```

- GitHub 的 CI 只跑命令级别的测试。要开窗口、真实点击、装卸应用的不加进 CI，由 `pnpm verify` 按改动选。新加会开浏览器和桌面应用窗口的用例时，同步改 `.config/nextest.toml` 里的两处名单。
- 下面几条命令自己会等、会筛输出，放到后台跑一次就行，不要另写脚本或循环去轮询：
    - `pnpm vm`：虚拟机只有一台，几个会话同时用会自动排队。写上组名只跑那几组，`--list` 看有哪些。
    - `pnpm ci:result [PR 编号]`：等检查跑完，只打印没过的用例和报错。
    - `pnpm pr --body <文件> --title <标题>`：合入 main、检查、放进测试表、推送，建 PR 或更新正文。正文只写改动说明。
    - `pnpm pr:merge <PR 编号>`：检查全过才合并。用户说了合并才用。
- 会影响电脑操作的测试（开窗口、真实点击、装卸应用），`pnpm verify` 只列出来，用 `pnpm verify --effect` 才跑：
    - 不主动跑。想跑时先问用户，用户已经要求跑的就直接跑。
    - 不为它停下别的工作，留到提 PR 前，把列出的测试和影响告诉用户，由用户决定让你跑，还是自己在虚拟机里跑。
    - 用户自己跑的，把给你的结果放进 PR 的测试表。没有结果不要自己编。
- 偶发失败先当成真的竞争去查，不要靠重跑盖过去。
- 测的必须是要发布的行为，减少干扰的改动只放在 `desktop-e2e` 特性里。
- 改了按钮和输入框的文字，同步改 `tests/e2e/` 的 `desktop.rs` 和 `ui.rs`，界面验收按文字找控件。
- 看界面用 `pnpm -C apps/ioswitch-desktop dev`，给 `window.__TAURI_INTERNALS__` 塞一个返回模拟 `Snapshot` 的 `invoke`。
- 确实模拟不了的，在对话里告诉用户试过什么、为什么不行，需要做的提 issue，不写进 PR。
- 真实验收只留 CI 测不了的。CI 能用模拟线路测的，写成 CI 的用例。测过没问题、相关代码也没再改的，不重跑。
- 真实线路怎么准备、结果怎么看，见[真实验收](docs/desktop/acceptance.md)。

## 写文档

- 只写用户看到的行为。不写实现，也不另写设计文档。
- 踩过的坑写成代码旁的注释，只留以后容易再犯、测试又拦不住的。修好就不会再犯的不写。
- 脚本和 CI 能检查的规则不写进文档。
