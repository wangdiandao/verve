<p align="center">
  <img src="assets/verve-icon.png" alt="Verve" width="88" height="88" />
</p>

<h1 align="center">Verve</h1>

<p align="center">
  <a href="README.md">English</a> | 中文
</p>

Verve 是一款基于 **Rust** 与 **GPUI (`gpui-material`)**、按跨平台架构构建的原生桌面代理客户端，当前（截至 `0.1.0`）聚焦 **Windows** 平台（macOS 与 Linux 适配规划在 `0.1.0` 之后）。首期聚焦 **Mihomo** 内核并通过抽象边界保持低耦合，原生支持 **声明式 Merge** 与沙箱化 **JavaScript** 双配置覆写体系，采用克制、高密度的 Material 3 Expressive 原生界面。

> **当前状态**：已发布 **`0.2.0`**（全链路可靠性升级与特权服务 Protocol v2）：统一 `verve-service` 及服务私有运行时隔离、升级原生 WinINET 全连接系统代理与 DNS 缓存刷新/会话退出兜底、强化配置编译器 YAML 锚点与 DNS/TUN 不变式、全面落地界面状态真实性与服务修复引导，并提供锁定 **NSIS** 方案的 Windows 安装包（`Verve-0.2.0-windows-x64-setup.exe`，内置锁定版本 Mihomo 侧车）及完整应用内更新能力；macOS / Linux 适配与安装包代码签名仍在后续规划中。完整版本路线与递进规则见[版本与发布](docs/release.zh.md)。

## 设计目标

- **原生常驻与窗口解耦**：基于 GPUI 原生 GPU 渲染；关闭主窗口即释放全部窗口与渲染资源，后台核心与系统托盘零感常驻。
- **强模块化与低耦合**：编译期强制 Cargo Workspace 单向依赖 DAG、无头后端核心（`verve-core`）、UI 垂直功能切片（`verve-app`）以及显式扩展契约（`ProxyKernel`、`CompilerStage`、`ScriptEngine`、`BackupBackend`）。
- **精简日常体验**：剔除老客户端历史包袱，收敛为 5 个高频核心视图（概览、代理、配置、活动、设置），坚持 Material 3 内联控件与右侧抽屉交互，消灭多层弹窗套娃。
- **最小权限与安全隔离**：GUI 始终以普通用户权限运行；TUN 模式通过强认证本地 IPC 委托零业务逻辑的极简守护进程（`verve-service`）拉起经校验的内核。配置编译全程不可变预检并支持原子回滚。

## 版本路线概览

开发顺序严格以实际版本号驱动：

| 目标版本 | 交付范围 |
| --- | --- |
| `0.0.1` | Workspace 骨架与无头内核闭环（`verve-config`、`verve-kernel`、`verve-kernel-mihomo`、`verve-compiler` Merge 与预检、`verve-core`）。 |
| `0.0.2` | 原生 UI 底座（`verve-ui-kit`）、系统集成（`verve-sys`）、特权守护进程（`verve-service`）以及 `verve-app` 壳层、托盘、`UiStore` 桥接与 `rust-i18n` 中英双语本地化（`zh-CN` / `en-US`）。 |
| **`0.0.3`** | **首个达到日常主力可用的里程碑（P0 刚需核心）**：概览、代理、配置、网络与基础设置、系统代理与 TUN 接管，可独立承担日常代理上网。 |
| `0.0.4` | 原生 `verve-editor`（YAML/JS 高亮、静态补全与预检诊断）、QuickJS 覆写沙箱、活动中心（连接监控与右键一键加规则、规则、日志）与 Providers 管理。 |
| `0.0.5` | `verve-sync`（本地加密归档与 WebDAV 同步）、DNS 覆写双模式、GeoData 更新与完整设置项。 |
| `0.0.6` | 全局快捷键、出口 IP 按需检测、可选外部 TCP 控制、已关闭连接历史、脱敏诊断包导出，以及 Windows 端性能与体验深度打磨（冷启动、关窗内存释放、万级规则/连接虚拟列表）。 |
| **`0.1.0`** | **首个稳定契约里程碑（仅 Windows）**：锁定 `verve-config` 配置向前迁移保障并冻结 `verve-protocol` v1 IPC 稳定契约，完成 Windows 端验收（macOS / Linux 适配、安装包签名与自动化发布顺延至 `0.1.0` 之后）。 |
| **`0.2.0`** | **全链路可靠性与特权服务 v2 升级**：升级 `verve-protocol` v2、统一 `verve-service` 与服务私有运行时隔离、切换原生 WinINET 系统代理、强化编译器 YAML/DNS/TUN 不变式，并全面落地界面状态真实性。 |

## 项目文档

- [文档索引](docs/index.zh.md)
- [系统架构](docs/architecture.zh.md)
- [产品设计与功能盘点](docs/design.zh.md)
- [开发指南](docs/development.zh.md)
- [版本与发布](docs/release.zh.md)
- [贡献指南](CONTRIBUTING.zh.md)
- [变更日志](CHANGELOG.md)

## 许可协议

Verve 计划采用 **GPL-3.0-or-later** 开源许可协议。
