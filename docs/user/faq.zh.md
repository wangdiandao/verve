# 常见问题与排障

[English](faq.md) | 中文

<a id="port-in-use"></a>

## 提示“mixed_port 7897 is unavailable or already in use”

有其他程序占用了 Verve 的混合端口，通常是 Clash Verge Rev 等同样默认使用 `7897` 的代理客户端。请退出该客户端，或在 **设置 → 网络与接管 → 入站与系统代理** 中改用其他端口并重启内核。查找占用端口的程序：

```powershell
Get-Process -Id (Get-NetTCPConnection -LocalPort 7897 -State Listen).OwningProcess
```

同一时间只应由一个代理客户端控制 Windows 系统代理，请在另一个客户端中关闭系统代理。

<a id="no-internet"></a>

## Verve 崩溃或被强制结束后无法上网

Windows 代理设置可能仍指向 Verve。重新启动 Verve，它会恢复接管前保存的代理设置（崩溃时 panic 钩子也会尽力自动清理）；也可以在 **Windows 设置 → 网络和 Internet → 代理** 中关闭 **使用代理服务器**。卸载 Verve 时也会清除仍指向 `127.0.0.1` / `[::1]` / `localhost` 的代理。

<a id="crash-notice"></a>

## 提示“Verve 上次意外退出”

Verve 出错退出时会在日志目录写入崩溃记录（`crash-<时间>.log`，包含版本、错误信息与回溯），并在下次启动时显示一次该提示。选择 **导出诊断信息** 会打开 **设置 → 数据与维护**，在那里导出诊断包（存在崩溃记录时会自动包含最新一份），然后将诊断包附到[问题反馈](https://github.com/wangdiandao/verve/issues)中。诊断包已移除密钥与订阅链接，导出前可以预览；崩溃记录是纯文本，分享前可以自行查看。

<a id="subscription"></a>

## 订阅导入或更新失败

- 在浏览器中打开订阅链接。如果显示的是 `vmess://` / `ss://` / `trojan://` 链接列表（或一长串 base64 文本），说明它不是 Clash / Mihomo 订阅，请向服务商索取 Clash 订阅链接。Verve 要求订阅是包含 `proxies` 或 `proxy-providers` 的 YAML 配置。
- 部分面板按 `User-Agent` 决定返回格式。Verve 默认发送与 Clash Verge Rev 兼容的 `User-Agent`；如果服务商需要其他值，请在配置中设置 **自定义 User-Agent**。
- 更新失败不会覆盖可用的旧副本，配置卡片会显示最近一次失败的时间与原因。

<a id="tun"></a>

## TUN 模式无法开启

TUN 需要特权服务。打开 **设置 → 网络与接管 → 特权服务模式**：

- **不可用**：选择 **安装服务** 并在 Windows 提示中确认。
- **需要修复**（例如升级后，或服务拒绝当前 Mihomo 内核文件）：选择 **修复 / 重装服务**。

拦截新建网卡的安全软件也可能导致 TUN 无法开启，请在其中放行 Verve 服务与 Mihomo。服务日志位于 `%ProgramData%\Verve\logs\verve-service.log`。

<a id="smartscreen"></a>

## Windows 提示无法识别安装程序

Verve 尚未进行代码签名，新版本可能触发 SmartScreen 提示。请先[校验文件哈希](install.zh.md#verify)，再选择 **更多信息 → 仍要运行**。

<a id="logs"></a>

## 日志在哪里？

- 安装版：`%LOCALAPPDATA%\Verve\Verve\data\logs`
- 便携版：`verve-app.exe` 同目录下的 `Verve\data\logs`
- TUN 服务：`%ProgramData%\Verve\logs\verve-service.log`

**设置 → 数据与维护** 可以打开日志目录，并设置日志保留天数（默认 7 天）。实时内核日志位于 **活动 → 日志**。

<a id="migration"></a>

## 如何从 Clash Verge Rev、Clash Party、FlClash 等其他客户端迁移？

打开 **设置 → 数据与维护 → 从其他客户端导入**，在右侧 **选择客户端** 下拉菜单中选择原客户端（自动检测到的客户端会带有 **已检测** 标记）。Verve 支持 9 款客户端：Clash Verge Rev、Clash Party / Mihomo Party、Sparkle、Clash Nyanpasu（v1 与 v2）、原版 Clash Verge、FlClash（目录或 `backup.zip`）、Clash for Windows、Clash Mi（目录或 `*.backup.zip`）以及 GUI.for.Clash。

- **只读扫描与自动备份**：扫描过程只读，不会修改源客户端数据；应用导入前，Verve 会自动将自身的 `settings.toml`、`profiles/` 与 `overrides/` 备份至 `backups/import-<client>-<unix>/`。
- **为什么系统代理、TUN 或部分脚本没有导入？** 为避免与旧客户端冲突，系统代理、TUN 与开机自启开关不会自动导入。不兼容的脚本（Nyanpasu Lua、CFW JS Mixin/Parsers、GUI.for.Clash `onGenerate`）、AGE 加密配置以及保存在 Chromium LevelDB 中的 CFW 界面 TUN 设置无法直接导入，都会在扫描提示中列出；GUI.for.Clash 的 `subscribes/*.yaml` 仅含节点，导入后会自动从订阅链接刷新完整配置。默认路径与完整限制见[从其他客户端迁移](guide.zh.md#migration)。

<a id="two-copies"></a>

## 能否与其他代理客户端或另一份 Verve 同时运行？

同一个 Windows 会话中只能运行一个 Verve：再次启动只会把正在运行的窗口切到前台，安装版与便携版之间也是如此。其他代理客户端可以同时运行，前提是使用不同端口，并且只由其中一个管理系统代理与 TUN。

<a id="update-portable"></a>

## 如何更新便携版？

便携版会提示新版本，但不会自动安装。下载新的 `…-portable.zip` 并解压，再把旧的 `Verve\data` 文件夹复制到新的 `Verve` 文件夹中。

<a id="uninstall"></a>

## 卸载后会留下什么？

你的配置、设置与日志，服务使用的 `%ProgramData%\Verve` 文件夹，以及开启过的开机自启项。具体位置见[卸载](install.zh.md#uninstall)。
