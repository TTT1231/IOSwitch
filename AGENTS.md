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

## 避免过度设计

- 以用户确认的使用场景为准。区分正常操作中复现的故障和刻意构造的边界情况，不把后者自动升级为 P0 或首版验收条件。
