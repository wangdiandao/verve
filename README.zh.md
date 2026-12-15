<p align="center">
  <img src="assets/verve-icon.png" alt="Verve 图标" width="96" height="96" />
</p>

<h1 align="center">Verve</h1>

<p align="center">
  轻快、克制的原生 <a href="https://github.com/MetaCubeX/mihomo">Mihomo</a> 桌面代理客户端。
</p>

<p align="center">
  <a href="https://github.com/wangdiandao/verve/releases/latest"><img src="https://img.shields.io/github/v/release/wangdiandao/verve?style=flat-square&label=Release" alt="最新版本" /></a>
  <img src="https://img.shields.io/badge/Platform-Windows%2010%2F11%20x64-0078D4?style=flat-square" alt="Windows 10/11 x64" />
  <a href="LICENSE"><img src="https://img.shields.io/github/license/wangdiandao/verve?style=flat-square&label=License" alt="GPL-3.0-or-later" /></a>
</p>

<p align="center">
  <a href="README.md">English</a> | 中文
</p>

<p align="center">
  <img src="assets/screenshots/overview.png" alt="Verve 概览页：实时速率曲线、内核状态与系统代理/TUN 接管开关" width="92%" />
</p>

Verve 基于 **Rust** 与 **GPUI** 原生构建，不依赖 Electron 或内嵌浏览器。它以支持动态主题色的 Material 3 Expressive 界面管理你的订阅、节点与分流规则；关闭主窗口后，仅保留轻量的后台内核与系统托盘图标，不打扰日常工作。

---

## 核心特性

- **一目了然的概览页**：实时上下行速率曲线、内核运行状态、`规则 / 全局 / 直连` 模式切换、一键开启**系统代理**与 **TUN 模式**，以及可一键复制的终端代理环境变量。
- **流畅的节点切换与测速**：代理组胶囊切换、节点搜索与排序、单节点或整组延迟测试，重启或重载后自动记住你的选择。
- **省心的配置管理**：支持订阅链接、`clash://` / `clash-verge://` 一键导入与本地 YAML，支持定时更新并展示流量与到期信息。
- **安全无感的流量接管**：系统代理具备外部篡改守护，退出或异常时自动恢复原系统设置；**TUN 模式**通过极简特权服务 `verve-service` 托管，客户端主程序始终以普通用户权限运行。
- **内置覆写工作台**：支持单配置与全局 **YAML Merge** 叠加及沙箱化 **JavaScript** 脚本，内置语法高亮、补全、实时诊断与试运行校验。
- **实时排查与进阶调优**：查看实时连接、检索分流规则、浏览内核日志，可从任意连接一键创建快捷规则；支持精简表单或原始 YAML 配置 DNS，并内置 GeoData 更新。
- **备份同步与日常体验**：支持本地加密备份与 WebDAV 同步、浅色/深色与动态取色主题、托盘菜单、全局快捷键、开机自启、静默启动、应用内校验更新，以及简体中文 / English 界面。

| 代理组管理与延迟测试 | 内置 YAML / JS 覆写编辑器 |
| :---: | :---: |
| ![Verve 代理页](assets/screenshots/proxies.png) | ![Verve 全局覆写编辑器](assets/screenshots/overrides.png) |

---

## 下载与安装

> **系统要求**：Windows 10 / 11（x64），暂不支持 macOS 与 Linux。
> 所有发行版均已内置经过校验的 Mihomo 内核，无需额外下载。

前往 [**最新版本（Releases）**](https://github.com/wangdiandao/verve/releases/latest) 选择适合你的版本：

| 安装方式 | 适用场景 | 说明 |
| --- | --- | --- |
| **`Verve-<版本>-windows-x64-setup.exe`** *（推荐）* | 日常使用与自动更新 | 运行安装程序，安装至 `Program Files` 并注册 `clash://` 协议；后续新版本会在应用内提示并校验安装。 |
| **`Verve-<版本>-windows-x64-portable.zip`** | 免安装 / U 盘便携使用 | 解压后直接运行 `verve-app.exe`，全部配置与日志保存在其自身的 `Verve\data` 目录中。 |

可选：使用同版本附带的 `SHA256SUMS.txt` 核对文件校验值。关于校验方法、SmartScreen 提示、静默安装参数与卸载步骤，见[安装 Verve](docs/user/install.zh.md)。

---

## 快速开始

1. **导入配置**：打开 **配置** 页，粘贴订阅链接（或选择本地 YAML 文件）并点击 **导入**。
2. **启用配置**：点击该配置的 **启用**，Mihomo 内核会自动启动。
3. **开启接管**：在 **概览** 页打开 **系统代理**（适用于浏览器与大多数桌面应用），或开启 **TUN 模式** 接管全部系统流量。
4. **选择节点与模式**：在 **代理** 页挑选节点，并随时在概览页、代理页或系统托盘中切换 **规则**、**全局**、**直连** 模式。

### 使用 TUN 模式

TUN 模式仅在创建虚拟网卡时需要管理员权限。请在 **设置 → 网络与接管** 中安装一次轻量后台服务 `verve-service`（Windows 会弹出授权确认），随后即可直接开关 **TUN 模式**。Verve 客户端本身始终以普通用户权限运行。

---

## 常见问题

<details>
<summary><strong>提示「端口已被占用」怎么办？</strong></summary>

说明其他代理客户端（例如 Clash Verge Rev）正在使用相同的混合端口。请退出冲突客户端，或在 **设置 → 网络与接管** 中更换混合端口。

</details>

<details>
<summary><strong>订阅导入或更新失败？</strong></summary>

请先在浏览器中确认订阅链接可以正常访问。若服务商返回的是普通节点分享链接而非 Clash / Mihomo YAML 配置，请向服务商获取 Clash 格式订阅。

</details>

<details>
<summary><strong>异常退出后无法上网？</strong></summary>

重新打开 Verve 即可自动恢复先前的系统代理设置；也可以直接在 Windows 设置中关闭系统代理开关。

</details>

<details>
<summary><strong>日志与诊断信息在哪里？</strong></summary>

日志默认保存在 `%LOCALAPPDATA%\Verve\Verve\data\logs`（便携版为 `Verve\data\logs`）。提交问题反馈时，可在 **设置 → 数据与维护** 中一键导出已脱敏的诊断包。

</details>

更多使用技巧与排查方案，请参阅[使用指南](docs/user/guide.zh.md)与[常见问题](docs/user/faq.zh.md)。

---

## 文档导航

- **面向用户**：[安装 Verve](docs/user/install.zh.md) · [使用指南](docs/user/guide.zh.md) · [常见问题](docs/user/faq.zh.md)
- **面向开发者**：[文档索引](docs/index.zh.md) · [开发指南](docs/development.zh.md) · [贡献指南](CONTRIBUTING.zh.md)
- **项目信息**：[变更日志](CHANGELOG.md) · [安全策略](SECURITY.md)

## 从源码构建

安装 [`rust-toolchain.toml`](rust-toolchain.toml) 指定的 Rust 工具链与 Visual Studio Build Tools（「使用 C++ 的桌面开发」），然后运行：

```powershell
./scripts/fetch-mihomo.ps1
cargo run -p verve-app
```

代码检查、测试与打包说明见[开发指南](docs/development.zh.md)。

## 许可协议

Verve 采用 [GPL-3.0-or-later](LICENSE) 许可协议。Mihomo 为独立项目，遵循其自身的许可协议。
