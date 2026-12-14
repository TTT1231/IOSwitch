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
