# ioswitch

## 项目目录

```text
apps/                 应用
packages/             共享包，直接导出 TypeScript 源码
├── request/          Axios 客户端，依赖 utils
└── utils/            通用工具函数
internal              配置内部包
scripts/              检查与清理
.github/workflows/    CI 与 PR 检查
docs/                 项目文档
```

## 注意事项

- [测试与 CI](docs/testing.md)
- [新增应用或包](docs/testing.md#新增应用或共享包)
- [提交规范](scripts/check-msg.ts)
- 如实报告测试结果：跳过、没匹配到用例、缺环境都不等于通过。
- 桌面端按[改了什么，跑什么](docs/desktop/acceptance.md#改了什么跑什么)选择命令，优先由 Agent 执行。日常用 `pnpm test:e2e`，不弹窗。`pnpm test:e2e:desktop` 会短暂抢焦点，只在改了窗口、托盘、退出逻辑或发布前跑，不要为了测试临时去掉退出确认框。PR 说明本次实际验证的版本、命令、结果及未执行项。真实线路只在本机显式触发，个人配置、订阅、节点凭据、出口记录、报告不得写入代码或提交。

## 避免过度设计

- 以用户确认的使用场景为准。区分正常操作中复现的故障和刻意构造的边界情况，不把后者自动升级为 P0 或首版验收条件。
- 涉及 Agent 联网时，先读[明确不做的事](docs/desktop/acceptance.md#明确不做)。首版不为防止程序主动绕过代理而引入全局 TUN、WFP 拦截或透明代理。
- 用户已确认：主动指定其他代理、刻意忽略代理并直接联网、刻意绕过代理、隔离本机其他应用、修改 Windows 全局网络（系统代理/DNS/路由/TUN）均不纳入首版验收；不恢复本机公网直连对照；普通线路暂时不可用只要求请求失败，不要求立即停止所有应用。改内核前先读[桌面端内核行为](docs/desktop/behavior-core.md)，改完按[桌面端网络验收](docs/desktop/acceptance.md)执行。
