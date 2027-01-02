# 版本与发布

[English](release.md) | 中文

<a id="version-policy"></a>

## 版本号规则

Workspace 内全部 Crate 统一使用根清单 `[workspace.package]` 的语义化版本号。

1. **`0.y.z`（`1.0.0` 之前）**
   - 递增 `minor`（`y`，同时将 `z` 归零）：新功能、核心能力扩展，或配置 Schema / `verve-protocol` IPC 破坏性变更。
   - 递增 `patch`（`z`）：向后兼容的缺陷修复、平台适配修正、依赖安全更新与交互微调。
   - 同一版本混合多种变更时采用最高适用级别；所有破坏性变更必须在 [CHANGELOG.md](../CHANGELOG.md) 中写明迁移步骤。
2. **`1.0.0` 及之后**：严格遵循 [SemVer 2.0.0](https://semver.org/lang/zh-CN/)。
   - `major`：配置 Schema、`verve-protocol` IPC 或公开扩展契约的不兼容变更。
   - `minor`：向后兼容的新功能与公开弃用。
   - `patch`：向后兼容的缺陷修复与安全补丁。

`verve-protocol` 的 IPC 协议版本（`PROTOCOL_VERSION`）独立于应用版本号，仅在客户端与特权服务之间的契约发生不兼容变更时递增。

<a id="changelog"></a>

## 变更日志

面向用户的变更在 PR 合并时记入 [CHANGELOG.md](../CHANGELOG.md) 的 `Unreleased`，包括新功能、可感知修复、安全与性能改进、平台要求变化以及配置/IPC 迁移说明。纯文档、仅 CI 调整或无外部影响的内部重构不写入变更日志。条目按模块分组（`Core & Kernel`、`Compiler & Overrides`、`UI & UX`、`System & Service`、`Sync & Backup`、`Breaking & Migration`）。

准备发版时：

1. 对照上一个发布 tag 至今的全部提交核对 `Unreleased`。
2. 将本次变更移至 `## X.Y.Z - YYYY-MM-DD` 标题下，并在顶部保留空的 `## Unreleased` 节。
3. 对外发布 GitHub Release 时，在版本节末尾附贡献者列表与 `Full Changelog` 对比链接，直接作为发布正文。

<a id="windows-nsis-packaging"></a>

## Windows 安装包方案（锁定 NSIS）

构建时一并编译 `verve-recover.exe`，安装与卸载时从 NSIS 私有临时目录调用。它不进入便携压缩包。替换文件前核对应用进程与服务的路径，遇到其他目录的副本则停止维护。

Windows 平台安装包统一锁定为 **NSIS 3.x（MUI2）** 方案，不引入 WiX/MSI 或多套并行安装包格式：

- **安装脚本与图标**：[`packaging/windows/nsis/verve.nsi`](../packaging/windows/nsis/verve.nsi) 与多分辨率图标 [`packaging/windows/verve.ico`](../packaging/windows/verve.ico)。
- **打包内容**：`verve-app.exe`、`verve-service.exe`、由 [`scripts/fetch-mihomo.ps1`](../scripts/fetch-mihomo.ps1) 拉取并完成 SHA-256 校验的锁定版本 `mihomo.exe`、由 [`scripts/fetch-geodata.ps1`](../scripts/fetch-geodata.ps1) 拉取并校验的默认 geo 数据库（`geodata/{Country.mmdb,GeoIP.dat,GeoSite.dat,ASN.mmdb}`）、`verve.ico`、`LICENSE` 与 `THIRD-PARTY-LICENSES.txt`（由 `scripts/third-party-licenses.py` 生成，见[供应链与第三方许可证声明](development.zh.md#supply-chain-checks)），默认安装至受信任的只读目录 `$PROGRAMFILES64\Verve`（满足 `verve-service` 二进制安全白名单要求）。
- **Release 构建配置**：`[profile.release]` 使用 thin LTO、`codegen-units = 4` 与 `strip = "debuginfo"`，以更长的发布构建时间换取更小、更快的二进制，同时保留符号名，使崩溃记录中的回溯仍然可读。`panic` 保持默认的 `unwind`。
- **便携版 zip**：`Verve-<version>-windows-<arch>-portable.zip` 内含 `Verve\` 目录，包括相同的二进制、`geodata\` 数据库、`LICENSE`、`THIRD-PARTY-LICENSES.txt` 与空的 `.portable` 标记文件。`verve-app.exe` 同目录存在该标记时，Verve 将全部数据保存在 `Verve\data`，应用内更新也不会运行 NSIS 安装包，而是打开发布页面。zip 条目采用固定顺序与 `SOURCE_DATE_EPOCH` 时间戳，发布流水线将其固定为发布提交的时间。
- **安装器能力**：支持简体中文 / English 双语向导、注册 `clash://` 与 `clash-verge://` 协议、开始菜单/桌面快捷方式、添加/删除程序注册、覆盖升级前优雅关闭运行中的进程与特权服务、`/S` 静默升级。应用内更新以 `/S /VERVE_LAUNCH=1` 运行校验通过的安装包，原地升级后经资源管理器重新启动 Verve，使客户端以当前登录用户的普通权限而非安装器的管理员权限运行（完成页的“启动 Verve”选项同理）。
- **应用内更新**：Verve 在启动时及常驻期间每 12 小时检查一次 GitHub Releases（关闭自动检查、或已有更新正在下载/等待安装时跳过），按 SemVer 优先级比较版本，拒绝没有 SHA-256 校验值的安装包，并在启动时清理 `runtime/updates` 中残留的安装包。
- **构建脚本与产物命名**：[`scripts/build-nsis-installer.ps1`](../scripts/build-nsis-installer.ps1) 统一产出 `Verve-<version>-windows-<arch>-setup.exe`（默认 `x64`）、`Verve-<version>-windows-<arch>-portable.zip`、各自同名的 `.sha256` 文件及同时列出两者的 `SHA256SUMS.txt`，并与应用内更新器的 Windows NSIS 产物匹配及 SHA-256 校验契约保持一致（更新器只考虑 `.exe` 安装包，不会选中 zip）；自动化发布流水线定义于 [`.github/workflows/release-windows.yml`](../.github/workflows/release-windows.yml)。

<a id="prepare-and-publish"></a>

## 准备与发布

1. **发布 PR**：更新 `[workspace.package].version`（及内部 crate 依赖版本）、刷新 `Cargo.lock`、整理 `CHANGELOG.md` 并同步文档中的版本说明。
2. **CI 与桌面冒烟检查**：确认 `main` 上全部 CI 检查通过（Windows checks：`verve-core` 无头测试、`verve-compiler` 沙箱测试、`gpui_material::test` 界面测试、Clippy、Rustdoc；Supply chain：`cargo deny` 与第三方许可证声明；Ubuntu 与 macOS 上的无头 crate Clippy），并执行 Windows 桌面冒烟检查（托盘常驻、关窗再打开、配置编译、节点切换、系统代理与 TUN 异常恢复）。
3. **打标与 Windows NSIS 分发**：在 `main` 上创建带附注的 `vX.Y.Z` tag 后，[`.github/workflows/release-windows.yml`](../.github/workflows/release-windows.yml) 会：
   - 校验 tag 与 `[workspace.package].version` 一致，且 `CHANGELOG.md` 存在非空的 `## X.Y.Z` 节（否则拒绝发布）；
   - 将 `SOURCE_DATE_EPOCH` 设为发布提交的时间，并校验 `assets/THIRD-PARTY-LICENSES.txt` 是否为最新；
   - 调用 `scripts/build-nsis-installer.ps1` 构建安装包与便携版 zip，并上传为 Actions 产物；
   - 以该 `CHANGELOG.md` 节作为正文，将 `Verve-X.Y.Z-windows-x64-setup.exe`、`Verve-X.Y.Z-windows-x64-portable.zip`、各自的 `.sha256` 与 `SHA256SUMS.txt` 发布到 GitHub Release。版本号含 `-` 后缀（如 `0.2.0-rc.1`）时发布为预发布版本，否则标记为 Latest。

   手动触发（`workflow_dispatch`）只构建并上传产物，不创建 Release，可用于发版前验证打包。代码签名与 macOS / Linux 分发尚未提供。
