<p align="center">
  <img src="assets/verve-icon.png" alt="Verve 图标" width="96" height="96" />
</p>

<h1 align="center">Verve</h1>

<p align="center">
  轻快的原生 <a href="https://github.com/MetaCubeX/mihomo">Mihomo</a> 桌面代理客户端。
</p>

<p align="center">
  <a href="README.md">English</a> | 中文
</p>

Verve 基于 **Rust** 与 **GPUI** 构建，以支持动态主题色的 Material 3 Expressive 界面管理 Mihomo 订阅、代理组、系统代理与 TUN 模式。关闭窗口后仅保留轻量的后台核心与托盘图标。

## 功能

- **配置**：通过链接、`clash://` / `clash-verge://` 一键导入或本地 YAML 导入订阅；支持定时更新，并显示流量与到期信息。
- **代理**：代理组节点搜索、排序与单节点/整组测速，记住你的选择。
- **系统代理与 TUN**：一键接管系统代理，退出或异常时自动恢复原设置；TUN 模式通过极简特权服务运行，客户端本身无需管理员权限。
- **覆写**：单配置与全局 YAML Merge 及沙箱化 JavaScript 脚本，内置带高亮、补全与实时诊断的编辑器。
- **活动**：实时连接、规则与日志，可从连接一键添加规则。
- **DNS、GeoData 与内核设置**：DNS 精简表单或原始 YAML、GeoData 更新、混合端口、局域网访问、IPv6 等。
- **备份与同步**：本地加密归档与 WebDAV 同步。
- **日常便利**：浅色/深色与动态主题色、托盘菜单、全局快捷键、开机自启、静默启动、应用内更新，支持简体中文与 English。

## 系统要求

- Windows 10 / 11（x64）。暂不支持 macOS 与 Linux。
- 安装包已内置经过校验的 Mihomo，无需另行下载。

## 安装

1. 从[最新版本](https://github.com/wangdiandao/verve/releases/latest)下载 `Verve-<版本>-windows-x64-setup.exe`。
2. 可选：使用同一版本中的 `SHA256SUMS.txt` 校验安装包。
3. 运行安装程序。Verve 会安装到 `Program Files` 并注册 `clash://` 链接。

之后的新版本会在应用内提示，并在校验通过后安装。

不想安装？也可以解压 `Verve-<版本>-windows-x64-portable.zip` 使用便携版，全部数据保存在其自身的 `Verve\data` 文件夹中。校验、SmartScreen 提示、静默安装参数与卸载说明见[安装 Verve](docs/user/install.zh.md)。

## 快速开始

1. 打开 **配置** 页，粘贴订阅链接并点击 **导入**。
2. 激活该配置，内核会自动启动。
3. 在 **概览** 页开启 **系统代理**（适用于浏览器和大多数应用），或开启 **TUN 模式** 接管全部流量。
4. 在 **代理** 页选择节点，并按需切换 **规则**、**全局** 与 **直连** 模式。

### TUN 模式

TUN 需要管理员权限来创建虚拟网卡。请先在 **设置 → 网络与接管** 中安装一次小型后台服务 `verve-service`（Windows 会请求授权），然后开启 **TUN 模式**。Verve 客户端本身始终以普通用户身份运行。

### 常见问题

- **提示端口已被占用**：其他代理客户端（例如 Clash Verge Rev）正在使用相同的混合端口。请退出该客户端，或在 **设置 → 网络与接管** 中修改端口。
- **订阅更新失败**：先在浏览器中确认链接可访问。如果服务商返回的是分享链接而非 Clash/Mihomo 配置，请向服务商获取 Clash 格式的订阅。
- **异常退出后无法上网**：重新启动 Verve 会自动恢复原有系统代理，也可以在 Windows 设置中关闭代理。
- 日志位于 `%LOCALAPPDATA%\Verve\Verve\data\logs`（便携版为 `Verve\data\logs`）；反馈问题时可在 **设置 → 数据与维护** 中导出已脱敏的诊断包。

更多内容见[使用指南](docs/user/guide.zh.md)与[常见问题](docs/user/faq.zh.md)。

## 从源码构建

安装 [`rust-toolchain.toml`](rust-toolchain.toml) 指定的 Rust 工具链与 Visual Studio Build Tools（「使用 C++ 的桌面开发」），然后运行：

```powershell
./scripts/fetch-mihomo.ps1
cargo run -p verve-app
```

检查、测试与打包说明见[开发指南](docs/development.zh.md)。

## 文档

- [安装 Verve](docs/user/install.zh.md)、[使用指南](docs/user/guide.zh.md)与[常见问题](docs/user/faq.zh.md)
- [文档索引](docs/index.zh.md)
- [变更日志](CHANGELOG.md)
- [贡献指南](CONTRIBUTING.zh.md)
- [安全策略](SECURITY.md)

## 许可协议

Verve 采用 [GPL-3.0-or-later](LICENSE) 许可协议。Mihomo 为独立项目，遵循其自身的许可协议。
