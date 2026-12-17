# 内置内核

应用通过 Tauri `externalBin` 携带 Mihomo v1.19.33（Windows amd64）。构建前把
[Mihomo v1.19.33](https://github.com/MetaCubeX/mihomo/releases/tag/v1.19.33) 的
`mihomo-windows-amd64-v1.exe` 复制到本目录，命名为
`mihomo-x86_64-pc-windows-msvc.exe`。可执行文件不提交到 git。
升级版本时同步改 [ci.yml](../../../../.github/workflows/ci.yml) 里的下载地址和校验值。

Mihomo 以 GPL-3.0 许可发布。分发带内置内核的应用时，需要同时提供
[Mihomo 源码](https://github.com/MetaCubeX/mihomo/tree/v1.19.33) 和
[GPL-3.0 许可文本](https://github.com/MetaCubeX/mihomo/blob/v1.19.33/LICENSE)。
