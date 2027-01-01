# Verve 使用指南

[English](guide.md) | 中文

本指南介绍日常使用流程。安装方法见[安装 Verve](install.zh.md)，遇到问题请查看[常见问题](faq.zh.md)。

<a id="first-run"></a>

## 首次使用

1. 从开始菜单启动 Verve（便携版运行文件夹中的 `verve-app.exe`）。
2. 打开 **配置**，添加一个配置（见下文）并激活，Mihomo 内核会自动启动。
3. 在 **概览** 中开启 **系统代理**，让浏览器和大多数应用经过 Verve；或开启 **TUN 模式** 接管全部流量。
4. 在 **代理** 中选择节点，并按需在 **规则**、**全局**、**直连** 模式之间切换。

关闭窗口后，Verve 只保留轻量的后台核心与系统托盘图标。通过托盘菜单可以重新打开窗口，切换系统代理、TUN、模式、配置或出口节点，或退出 Verve。

<a id="profiles"></a>

## 配置与订阅格式

Verve 运行 Clash / Mihomo 配置文件（YAML），可通过三种方式添加：

- **订阅链接**：在 **配置** 页的导入栏粘贴 `http://` / `https://` 链接（或使用 **从剪贴板导入**）。Verve 使用与 Clash Verge Rev 兼容的 `User-Agent` 下载订阅，使机场面板返回 Clash / Mihomo 格式；也可以为每个配置设置自定义 `User-Agent`。
- **`clash://install-config?url=…` 链接**：安装程序注册了 `clash://` 与 `clash-verge://`，服务商网页上的“导入到 Clash”按钮会打开 Verve 并导入订阅。
- **本地文件**：**新建 / 导入本地** 可从粘贴的 YAML 创建配置，或导入 `.yaml` / `.yml` 文件。

下载的订阅必须是包含 `proxies` 或 `proxy-providers` 的 YAML 文档。纯分享链接列表（`vmess://`、`ss://`、`trojan://` 等，包括 base64 编码后的列表）和 HTML 页面会被拒绝并给出说明；请向服务商索取 Clash / Mihomo 订阅链接。

服务商返回 `subscription-userinfo` 响应头时，远程配置会显示流量用量与到期时间，并按服务商建议（或你设置）的间隔自动更新。**全部更新** 会刷新所有远程配置；更新失败时保留原有副本，并在配置卡片上显示错误。

### 订阅版本历史

在 **配置 → 远程配置的更多操作 → 版本历史** 中，按保存时间选择旧版本，点击 **恢复** 并确认。Verve 用当前的覆写、设备授权和网络设置重新编译。恢复成功后，原版本也会进入历史。为保留你的选择，定时更新会暂停，手动刷新成功后恢复。

旧版本原文保存在本机数据目录的 `state.db` 中，每个订阅最多保留 5 份，所有历史原文合计最多 100 MiB，超出时先淘汰最早的版本。更换订阅地址或删除订阅会清除对应历史。历史不随备份同步。

<a id="system-proxy-and-tun"></a>

### Sub-Store

在 **配置 → Sub-Store** 选择 **订阅** 或 **组合订阅**，输入外部 Sub-Store 后端地址和名称。地址可包含私有路径前缀及令牌参数。Verve 按名称构建下载地址并指定 ClashMeta 输出。已有适用于 Mihomo 的下载链接时，选择 **下载链接** 原样导入。

核对预览中的站点后选择 **导入**。此时才会请求外部服务。导入后按普通远程订阅更新，外部服务需要保持可用。复制或分享订阅链接会包含完整的私有路径和令牌。

### 订阅二维码

在 **配置** 的订阅栏选择 **从二维码导入**，打开仅含一个二维码的本地 PNG 或 JPEG 图片（最大 8 MiB，宽高各不超过 4096 像素）。支持 HTTP(S) 订阅地址和 Verve 支持的订阅深链，内容上限为 2048 字节。图片在本机解析，核对来源后选择 **导入** 才会请求订阅。

打开远程配置详情，选择 **分享二维码**，确认后让接收方扫码。二维码包含完整订阅地址，可能含有访问凭据。仅向可信对象展示，用后关闭抽屉。

## 系统代理与 TUN

在 **设置 → 网络与接管 → 系统代理模式** 选择固定代理或 PAC。使用 PAC 时填入可信的 HTTP(S) 脚本地址并应用。Windows 按脚本决定每个目标的路由，固定代理的绕过列表仅在固定模式下生效。系统代理已开启时切换立即生效，关闭时只保存本机选择。

- **固定代理** 将 Windows 代理设置指向 Verve 的混合端口（默认 `7897`），大多数浏览器和应用都会遵循。关闭系统代理、退出 Verve 或注销时，Verve 会恢复之前的代理设置；如果 Verve 意外退出，下次启动时也会恢复。
- **TUN 模式** 创建虚拟网卡来接管全部流量，包括不遵循系统代理的应用。创建网卡需要管理员权限，Verve 通过一个小型后台服务获得该权限，自身无需以管理员身份运行：
  1. 打开 **设置 → 网络与接管 → 特权服务模式**，选择 **安装服务**（Windows 会请求一次授权）。
  2. 在 **概览** 中开启 **TUN 模式**。

  之后如果 Verve 提示服务需要修复（例如升级后），在同一位置选择 **修复 / 重装服务**；**卸载服务** 可将其移除。

<a id="overrides"></a>

### Windows UWP 应用

在 **设置 → 网络与接管 → UWP 应用** 搜索应用名或包名。若浏览器可用、某个应用无法连接本机固定代理，先检查端口和该应用的回环权限。仅当固定代理指向运行中的 Verve 且端口可达时，才能新增豁免。同名应用可按包名区分。仅为确需访问本机服务的可信应用选择 **允许回环**，确认后在 Windows 授权，再重新打开该应用测试。可在同一处选择 **撤销豁免**。豁免会持续生效，范围包括其他本机服务。

TUN 处理路由，PAC 由脚本选择代理。两者的启用状态都不能证明某个应用需要回环。诊断读取的是容器权限和代理状态，应用自身是否使用代理需结合实际请求判断。

### 专项网络检测

在 **设置 → 数据与维护 → 诊断信息 → 网络检测** 检查系统路径，或在 **代理 → 策略组详情** 检查当前节点。

选择 GitHub、YouTube、Netflix 或 ChatGPT 后，先核对列出的域名，再点 **检测**。系统路径显示 HTTP 状态、分阶段耗时或失败阶段，可能经过 TUN。HTTP 405 表示该地址不接受 HEAD 请求。节点路径显示内核返回的逐域名延迟。结果只反映本次端点响应，账号权限、地区限制和实际播放能力均无法据此判断。切换目标或关闭抽屉会取消检测并清空结果。

## 覆写

覆写在不修改下载文件的前提下调整配置，因此订阅更新后依然生效。每个配置以及全局范围（**配置 → 全局覆写**）都可以有一个 YAML Merge 文件和一个 JavaScript 脚本。内置编辑器提供高亮与补全，保存时显示编译诊断；只有编译并校验通过的配置才会让内核重新加载。

### 交换覆写文件

在单个配置或全局覆写工作台中，切到 Merge 或脚本页，选择 **导入覆写文件**。Merge 接受 `.yaml` 和 `.yml`，脚本接受提供 `function main(config)` 的兼容 `.js` 插件。使用不超过 1 MiB 的 UTF-8 文本。导入只替换当前草稿，已有未保存编辑时需确认。检查内容后再手动校验、试运行或保存。脚本沿用 Verve 的授权与沙箱限制。

选择 **导出覆写草稿** 可将当前内容（包括未保存的更改）写入新文件。分享前检查其中的私密信息。

<a id="activity"></a>

## 活动

**活动** 页显示实时连接、当前规则与内核日志。可以从某个连接一键为其域名或 IP 创建规则。

<a id="settings"></a>

## 设置

- **网络与接管**：混合端口、局域网连接、IPv6、系统代理绕过列表、TUN 选项与特权服务。
- **内核与覆写**：Mihomo 内核文件、日志级别与延迟测试、DNS、GeoData 与外部控制器。
- **常规与外观**：主题、语言、登录时 **开机自启**、**静默启动**（启动到托盘）、全局快捷键。
- **数据与维护**：本地加密备份、WebDAV 同步、[从其他 Clash / Mihomo 客户端迁移](#migration)、日志保留、数据 / 日志 / 运行目录入口、诊断信息导出、更新检查与重置设置。

<a id="migration"></a>

### 恢复加密备份

在 **设置 → 数据与维护** 选择本地加密备份文件或 WebDAV 历史快照，输入备份口令并选择恢复。核对即将添加、替换或移除的配置及覆写后确认。本机设置保留，恢复前的配置可从本地保护快照找回。预览期间如果本机配置发生变化，请重新选择恢复以查看最新差异。

## 从其他客户端迁移

Verve 支持从 9 款 Clash / Mihomo 客户端只读导入配置、覆写、DNS、网络设置与偏好，不会修改源客户端的任何文件：

1. 打开 **设置 → 数据与维护 → 从其他客户端导入**，点击右侧 **选择客户端** 下拉菜单选择源软件。系统检测到默认数据目录的客户端会显示 **已检测** 标记。
2. 核对自动填充的数据路径；如需导入自定义路径或便携版目录，点击 **选择目录…**；对于 **FlClash**（`backup.zip`）与 **Clash Mi**（`*.backup.zip`），也可以点击 **选择备份…** 直接选择 `.zip` 备份包。
3. 预览扫描结果中的可勾选部分（**配置**、**全局覆写**、**DNS**、**网络**、**偏好设置**）及兼容性提示，按需取消不需要的部分。扫描到多份配置时，点击名称逐项选择，分类开关可全选或清空。点击 **备份并导入**，仅写入选中的配置及其关联覆写。修改路径后请重新扫描。

应用任何更改前，Verve 会自动将你现有的 `settings.toml`、`profiles/` 与 `overrides/` 备份到数据目录下的 `backups/import-<client>-<unix>/`。每个勾选部分独立执行，某一部分失败不会影响其余部分。

### 支持的客户端（Windows 默认路径）

| 客户端 | Windows 默认路径 | 便携版 / 备份包支持 |
| --- | --- | --- |
| **Clash Verge Rev** | `%APPDATA%\io.github.clash-verge-rev.clash-verge-rev` | 自定义目录 |
| **Clash Party / Mihomo Party** | `%APPDATA%\mihomo-party`（同时检查 `%APPDATA%\Clash Party`） | 便携目录 `<dir>\data` |
| **Sparkle** | `%APPDATA%\sparkle` | 便携目录 `<dir>\data` |
| **Clash Nyanpasu**（v1 与 v2） | `%APPDATA%\Clash Nyanpasu\config`（同时读取 `storage-location.yaml`、注册表 `AppDir` 与旧版 `%USERPROFILE%\.config\clash-nyanpasu`） | 便携目录 |
| **Clash Verge**（原版） | `%USERPROFILE%\.config\clash-verge` | 便携目录 `<dir>\.config\clash-verge` |
| **FlClash**（v0.8.x 与 v0.9.x+） | `%APPDATA%\com.follow\clash` | `backup.zip` 备份包 |
| **Clash for Windows** | `%USERPROFILE%\.config\clash` | 便携目录 `<dir>\data` |
| **Clash Mi** | `%APPDATA%\clashmi\clashmi` | 便携目录 `<dir>\portable` 或 `*.backup.zip` |
| **GUI.for.Clash** | `%LOCALAPPDATA%\GUI.for.Clash` | 便携目录 `<dir>\data` |

### 迁移内容与已知限制

- **会迁移的内容**：远程与本地配置（自动跳过 Verve 中已存在的重复配置）、兼容的 YAML Merge 覆写与 `function main(config)` JavaScript 脚本（自动转换各客户端的规则/序列增强，并在存在多个 YAML 覆写时按序合并）、DNS 覆写、网络设置（源端口被占用时保留 Verve 端口，含 `allow-lan`、`ipv6`、系统代理绕过与守卫、TUN 参数）以及偏好设置（主题、语言、强调色、全局快捷键、日志级别、`unified-delay`、切节点断连、延迟测试默认值）。
- **不导入运行开关**：系统代理、TUN 与开机自启开关不会被自动开启，请在核对设置后于 Verve 中手动启用。
- **AGE 加密配置**：Clash Party、Sparkle、FlClash、Clash Mi 中使用 AGE 加密存储在磁盘上的配置或覆写会被跳过并给出提示。
- **不兼容的脚本**：Clash Nyanpasu 的 **Lua** 脚本、Clash for Windows 的 **JS Mixin / Parsers**（`module.exports.parse`）、GUI.for.Clash 的 **`onGenerate` / `onSubscribe` 脚本**与插件，以及依赖非标准全局对象（`fetch`、`yaml`、`Buffer`、`b64d`/`b64e`）的 Sparkle 脚本无法在 Verve 的沙箱 `function main(config)` 环境中直接运行，会被跳过或提示。
- **Clash for Windows**：界面中设置的 TUN 对话框参数及 Mixin/TUN 开关保存在 Chromium LevelDB（`%APPDATA%\clash_win`）而非 YAML 中，因此仅当 `config.yaml` 或 YAML Mixin 中包含相关配置时才会导入 TUN/DNS；CFW Parser 的 `commands` / `key-orders` 语法以及三方差异文件（`*.base.yml` / `*.change.yml`）在 Verve 中无直接对应能力。
- **GUI.for.Clash**：`subscribes/*.yaml` 仅保存节点列表（不含 `proxy-groups` 与 `rules`），因此 HTTP 订阅会作为远程配置导入并在导入后自动从订阅链接刷新；图形化拼装的策略组/规则集（`proxyGroupsConfig` / `rulesConfig` / `rulesets.yaml`）以及 `priority: gui` 的 Mixin 无法无损迁移。
- **其他客户端特有项**：`tun.stack: mips` 会保留 Verve 当前的协议栈（支持 `system` / `gvisor` / `mixed`）；FlClash 的 `custom` 组合配置与 Nyanpasu v2 的 `composition` 配置没有独立完整 YAML；WebDAV 凭据、PAC 脚本、托盘偏好、分流模板及客户端插件会被忽略并在扫描提示中列出。

在导入预览展开「分流差异」，可逐份比较勾选配置的缓存原文与声明式覆写结果。节点、策略组、组成员和规则显示前后数量与等量变化。规则重排、缓存缺失、跳过 Merge、编译失败和未运行脚本用状态标签标记。切换全局覆写时同步切换比较结果。

**FlClash 组合来源**　扫描 SQLite 数据目录和备份时，Verve 按原有顺序读取配置、组与规则，并将 `DOMAIN_SUFFIX` 等规则名还原为 `DOMAIN-SUFFIX` 等内核格式。扫描和导入结果按配置 ID 分组列出跳过的 `custom` 组合。每行显示组 ID、引用位置、匹配到的来源 ID 和计划状态。每个组合最多显示 64 项明细，区分可单独导入、待刷新、未列入计划、缺失、重名和无法解析的来源。匹配使用 FlClash 的配置标签，空标签回退到订阅主机名或配置 ID。组合本身、组设置及其规则不会自动写入其他配置。

支持按需导入只引用已缓存配置的普通选择组。组内可保留 DIRECT 和 REJECT，规则支持 DOMAIN、DOMAIN-SUFFIX、DOMAIN-KEYWORD 和末尾的 MATCH。额外组参数、脚本、来源缺失或顺序无法保持时会跳过组合。选齐来源后打开对应组合开关。导入后可在「节点来源」调整整份列表绑定。

<a id="files-and-logs"></a>

## Verve 的文件位置

| 内容 | 安装版 | 便携版 |
| --- | --- | --- |
| 配置、覆写、设置 | `%LOCALAPPDATA%\Verve\Verve\data` | `Verve\data` |
| 应用日志（`verve.log.<日期>`，默认保留 7 天） | `…\data\logs` | `Verve\data\logs` |
| 崩溃记录（`crash-<时间>.log`） | `…\data\logs` | `Verve\data\logs` |
| 服务日志（TUN 服务） | `%ProgramData%\Verve\logs\verve-service.log` | 同左 |

**设置 → 数据与维护** 可以打开这些目录，并导出诊断包（`.zip`），其中包含系统与网络信息、你的设置和最近的日志。订阅链接、密码与密钥会被移除，导出前可以逐项预览。

如果 Verve 意外退出，下次启动时会显示一次性提示，提供打开日志目录与导出诊断信息的按钮；[反馈问题](https://github.com/wangdiandao/verve/issues)时请附上诊断包（以及 `crash-*.log` 文件）。

### 订阅中的额外入站

订阅声明的额外监听器和隧道默认停用。在**配置 → 更多 → 详情**查看数量，核对订阅原文后可打开**允许额外入站**。只有当前设备上的这份订阅和入站配置获得授权。变更订阅地址、修改入站内容或换机后需要重新确认。已有活动订阅在升级时保留与上次运行配置一致的入站。原文始终保留，可随时关闭开关。降级到不含此功能的旧版时，旧版会按原逻辑加载订阅原文。
