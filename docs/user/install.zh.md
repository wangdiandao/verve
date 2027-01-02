# 安装 Verve

[English](install.md) | 中文

Verve 支持 Windows 10 与 11（x64）。每个 [GitHub Release](https://github.com/wangdiandao/verve/releases/latest) 都提供两种安装包，程序文件与内置并已校验的 Mihomo 内核完全相同：

| 安装包 | 文件 | 适用场景 |
| --- | --- | --- |
| 安装程序 | `Verve-<version>-windows-x64-setup.exe` | 日常使用：开始菜单入口、`clash://` 链接、应用内更新。 |
| 便携版 zip | `Verve-<version>-windows-x64-portable.zip` | 从任意文件夹或 U 盘直接运行，无需安装。 |

<a id="verify"></a>

## 校验下载文件

每个 Release 都为每个安装包发布一个 `.sha256` 文件，并提供同时列出两者的 `SHA256SUMS.txt`。在 PowerShell 中运行：

```powershell
Get-FileHash .\Verve-0.1.0-windows-x64-setup.exe -Algorithm SHA256
```

将输出的哈希值与 `SHA256SUMS.txt` 中对应文件的那一行比对（不区分大小写）。哈希不一致时不要运行该文件，请从发布页面重新下载。

<a id="smartscreen"></a>

## Windows SmartScreen 提示

Verve 目前尚未进行代码签名，因此新发布的版本可能触发 Microsoft Defender SmartScreen 的“Windows 已保护你的电脑”提示。确认校验值无误后，选择 **更多信息 → 仍要运行**。出于同样的原因，浏览器也可能提示该文件“不常下载”。

<a id="installer"></a>

## 安装程序

运行安装程序并在管理员权限提示中确认。安装程序会：

- 默认安装到 `C:\Program Files\Verve`（按计算机安装，TUN 服务需要这一位置）；
- 提供简体中文与英文界面，可选创建桌面快捷方式；
- 注册 `clash://` 与 `clash-verge://` 链接协议，网页上的“导入到 Clash”按钮会直接打开 Verve；
- 覆盖升级时先关闭正在运行的 Verve，并在替换文件期间停止 Verve 服务。

配置与设置按用户保存在 `%LOCALAPPDATA%\Verve\Verve\data`，不在程序目录中。

### 静默安装

安装程序支持标准 NSIS 参数：

```powershell
# 静默安装到默认目录
.\Verve-0.1.0-windows-x64-setup.exe /S
# 静默安装到其他目录（/D 必须放在最后且不加引号）
.\Verve-0.1.0-windows-x64-setup.exe /S /D=D:\Apps\Verve
# 静默安装后以当前登录用户身份启动 Verve
.\Verve-0.1.0-windows-x64-setup.exe /S /VERVE_LAUNCH=1
```

除非从已提升权限的终端启动，静默安装仍会弹出管理员权限提示。

### 更新

Verve 在启动时及之后每 12 小时检查一次 GitHub Releases（在 **设置 → 数据与维护** 中关闭 **自动检查更新** 即可停止）。选择安装更新后，Verve 会下载新的安装程序，SHA-256 校验不通过则拒绝安装，随后静默升级并重新启动。

<a id="uninstall"></a>

### 卸载

在 **Windows 设置 → 应用 → 安装的应用 → Verve → 卸载** 中卸载，或运行 `C:\Program Files\Verve\Uninstall.exe`（加 `/S` 静默卸载）。卸载程序会停止 Verve、删除 Verve 服务及其防火墙规则、按接管记录恢复系统代理，并删除程序文件、快捷方式与链接协议注册。

升级与卸载前，请退出其他目录的 Verve。若便携版注册了同名服务，请先从该副本卸载服务。安装程序仅停止目标目录的客户端。当前用户默认数据目录有接管记录时，恢复工具分别检查局域网与 VPN 的固定代理或 PAC，保留后来改用其他代理的连接。使用自定义数据目录或其他账号提权时，请先在原账号正常退出 Verve。

卸载会保留你的数据，重新安装后可直接继续使用。如需彻底删除，请手动删除以下内容：

| 位置 | 内容 |
| --- | --- |
| `%LOCALAPPDATA%\Verve\Verve\data` | 配置、覆写、设置、日志、备份 |
| `%ProgramData%\Verve` | 服务日志与运行文件（仅在安装过 TUN 服务时存在） |
| `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` → `Verve` | 自启项（卸载时仅清除指向本安装目录的标准启动命令） |

<a id="portable"></a>

## 便携版 zip

1. 将 zip 解压到任意有写入权限的位置，例如 `D:\Tools`，得到一个 `Verve` 文件夹。
2. 运行 `Verve\verve-app.exe`。

该文件夹中的空文件 `.portable` 会让 Verve 进入便携模式：全部配置、设置与日志都保存在程序旁的 `Verve\data` 中。复制整个文件夹即可迁移或备份，删除文件夹即可移除 Verve。

与安装版的区别：

- 不注册 `clash://` 链接，请粘贴订阅链接导入。
- 应用内更新只提示新版本并打开发布页面。升级时解压新的 zip，再把旧的 `Verve\data` 文件夹复制进去。
- 便携版也可以安装 TUN 服务，但服务会运行该文件夹中的文件。移动或删除文件夹前，请先在 **设置 → 网络与接管 → 特权服务模式** 中卸载服务。
- 安装版与便携版不能同时运行：后启动的一方只会把已运行的窗口切到前台。请先退出其中一个再启动另一个。

## 下一步

- [使用指南](guide.zh.md)：导入配置并开始使用代理。
- [常见问题与排障](faq.zh.md)。
