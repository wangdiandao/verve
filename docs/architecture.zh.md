# 系统架构设计

[English](architecture.md) | 中文

Verve 是一款基于 **Rust** 与 **GPUI (`gpui-material`)**、按跨平台架构设计的原生桌面代理客户端。当前聚焦 **Windows** 平台与 **Mihomo** 内核（底层保留跨平台抽象边界，以便后续适配 macOS / Linux），原生支持 **声明式 Merge** 与 **JavaScript 脚本** 双配置覆写体系。

本架构在剔除旧版客户端历史包袱后重构，核心目标为：**强模块化、低耦合、可独立重写、易于增量更新与按需扩展**。任何单个页面、内核适配器、编译阶段或同步后端都可以在不影响其余子系统的前提下独立替换或演进。

<a id="core-architectural-principles"></a>

## 1. 核心架构原则

1. **后端无头化（Headless Core）**：全部代理业务、配置编译、遥测聚合与系统集成均沉淀在无 UI 依赖的底层 Crate 中；UI 层仅是状态的只读投影与命令派发器，可随时局部重写甚至整体替换。
2. **UI 垂直功能切片（Feature-Sliced UI）**：严禁全局“上帝视图 / 上帝状态 / 全局弹窗大枚举”。每个业务页面作为独立功能模块封装，自持局部 `Entity`、表单输入状态、滚动句柄与作用域内抽屉/确认框，仅订阅自身所需的不可变快照切片。
3. **编译期单向依赖 DAG**：通过 Cargo Workspace 严格约束依赖方向，阻断循环依赖与跨层状态泄漏。
4. **单写者 CQRS + 切片投影**：所有状态变更经由 `AppCoordinator` 串行提交，读路径无锁访问结构化共享快照；每个状态域拥有独立版本号（`Revision`），仅变更域触发对应 UI 切片重绘。
5. **显式扩展点（Extension Points）**：内核协议、配置编译管线、备份后端、页面路由均通过 Trait 或声明式注册表解耦，新增能力遵循开闭原则（OCP）。
6. **原生常驻与资源有界**：窗口与后台核心解耦，关闭主窗口即释放全部 GPUI 渲染资源（天然替代“轻量模式”）；遥测流采用 RAII 租约自动回收，日志/连接/流量历史严格使用固定容量环形缓冲区。
7. **最小权限与安全隔离**：GUI 主进程始终运行在普通用户权限下；仅特权网络能力（如 TUN）经强认证本地 IPC 委托零业务逻辑的极简守护进程拉起经校验的内核。

<a id="system-topology-and-trust-boundaries"></a>

## 2. 系统拓扑与信任边界

系统划分为 **三个进程信任域** 与 **两个主进程内执行域**，跨边界通信全部收敛为强类型契约：

```mermaid
flowchart TD
    subgraph UserProc["信任域 A: verve-app 主进程 (普通用户权限)"]
        subgraph UILoop["执行域 1: GPUI 主线程 (原生渲染 / 事件循环)"]
            Shell["AppShell (窗口壳层 / Navigation / SideSheet / Toast)"]
            subgraph FeatureModules["独立 UI 功能模块 (垂直切片，互不耦合)"]
                ModOverview["feature::overview"]
                ModProxies["feature::proxies"]
                ModProfiles["feature::profiles"]
                ModActivity["feature::activity (Conn/Rules/Logs)"]
                ModSettings["feature::settings"]
            end
            UIKit["verve-ui-kit (M3 主题 / 基础复合件 / 图表)"]
            Ed["verve-editor (原生 YAML/JS 编辑器)"]
            Store["UiStore (分域 Revision 切片投影)"]
            Tray["TrayController (顶层常驻，独立于窗口)"]

            Shell --> FeatureModules
            FeatureModules --> UIKit
            ModProfiles --> Ed
            ModSettings --> Ed
            FeatureModules --> Store
        end

        subgraph Bridge["进程内零序列化桥接层"]
            CmdBus["CommandBus (mpsc::Sender<AppCommand>)"]
            SnapStore["SnapshotStore (ArcSwap<AppSnapshot> + DomainDirtyEvent)"]
            LeaseMgr["TelemetryLease (RAII 按需流租约)"]
        end

        subgraph TokioCore["执行域 2: Tokio 后台异步运行时"]
            Coord["AppCoordinator (单写者状态机 + 领域服务编排)"]
            Compiler["ConfigCompiler (可插拔 Stage 管线)"]
            Tel["TelemetryHub (单连接多路复用 + RingBuffer)"]
            Sync["SyncService (BackupBackend 抽象)"]
            Sys["SystemAdapter (Proxy / AutoLaunch / Hotkey / OsEvent)"]
            Sup["KernelSupervisor (Direct | ServiceIpc)"]

            Coord --> Compiler
            Coord --> Sys
            Coord --> Sup
            Coord --> Tel
            Coord --> Sync
        end

        FeatureModules -- "dispatch(AppCommand)" --> CmdBus
        Tray -- "dispatch(AppCommand)" --> CmdBus
        FeatureModules -- "hold TelemetryLease" --> LeaseMgr
        LeaseMgr --> Tel
        CmdBus --> Coord
        Coord -- "publish domain slice" --> SnapStore
        Tel -- "coalesced publish" --> SnapStore
        SnapStore --> Store
    end

    subgraph PrivProc["信任域 B: verve-service (SYSTEM / root，按需安装)"]
        IpcSrv["Authenticated Local IPC Server (Named Pipe / UDS)"]
        ProcMgr["Minimal Process Supervisor (白名单校验 + 防僵尸)"]
        IpcSrv --> ProcMgr
    end

    subgraph KernelProc["信任域 C: 代理内核子进程 (Mihomo)"]
        CoreBin["mihomo"]
        CtrlSock["Control Socket (Named Pipe / UDS)"]
        CoreBin --- CtrlSock
    end

    Sup <-- "verve-protocol (版本化强认证 IPC)" --> IpcSrv
    Sup -- "Direct Mode" --> CoreBin
    ProcMgr -- "Service / TUN Mode" --> CoreBin
    Coord <-- "HTTP over Pipe / UDS" --> CtrlSock
    Tel <-- "WS over Pipe / UDS" --> CtrlSock
```

<a id="workspace-module-layout-and-dependency-dag"></a>

## 3. Workspace 模块划分与依赖拓扑

通过多 Crate Workspace 在编译期强制单向 DAG，并将**备份同步**与**核心调度**解耦，避免单点膨胀：

```mermaid
flowchart BT
    proto["verve-protocol"]
    cfg["verve-config"]
    kernel["verve-kernel"]
    sys["verve-sys"]
    mihomo["verve-kernel-mihomo"]
    compiler["verve-compiler"]
    sync["verve-sync"]
    core["verve-core"]
    svc["verve-service"]
    uikit["verve-ui-kit"]
    editor["verve-editor"]
    app["verve-app"]

    mihomo --> kernel
    compiler --> cfg
    compiler --> kernel
    sync --> cfg
    core --> cfg
    core --> kernel
    core --> mihomo
    core --> compiler
    core --> sys
    core --> proto
    core --> sync
    svc --> proto
    editor --> uikit
    app --> core
    app --> uikit
    app --> editor
```

### 各 Crate 职责与边界红线

| Crate | 类型 | 核心职责 | 依赖约束与解耦红线 |
| :--- | :--- | :--- | :--- |
| `verve-protocol` | lib | `verve-app` 与 `verve-service` 间版本化 IPC 帧定义与错误码 | 零重依赖（仅 `serde` / `postcard`）；单一契约 `PROTOCOL_VERSION = 1`，严格相等协商（见 `crates/verve-protocol/CONTRACT_V1.md`） |
| `verve-config` | lib | 双域配置模型（`SyncableConfig` / `LocalMachineConfig`）、Schema 版本迁移、SQLite 元数据（`state.db`）、原子落盘 | 不依赖内核协议、网络或 UI；负责配置兼容性演进 |
| `verve-kernel` | lib | 代理领域模型（节点、分组、提供者、规则、连接、遥测）与 `ProxyKernel` / `KernelSupervisor` 抽象 | 不含任何具体内核（如 Mihomo）原始字段或传输细节 |
| `verve-kernel-mihomo` | lib | Mihomo 适配器：Pipe/UDS HTTP+WS 客户端、原地 `PATCH /configs`、配置预检（`mihomo -t`，按配置内容、内核二进制与 geo 数据库缓存有限条结果）、GeoData 更新 | 唯一知晓 Mihomo API Schema 的模块，对外仅输出 `verve-kernel` 领域类型 |
| `verve-compiler` | lib | 不可变分层配置编译管线：可插拔 `CompilerStage`、YAML Merge 引擎、`ScriptEngine` Trait 与 QuickJS 沙箱 | 纯函数式转换与校验，无全局状态、无网络 I/O |
| `verve-sys` | lib | OS 原生能力封装（优先交付 Windows 实现，保留 macOS / Linux 跨平台抽象）：系统代理（含接管前快照与自愈）、开机自启、托盘底层、全局热键、电源/网卡监听、单实例 | 屏蔽平台差异，向上输出统一 `OsEvent` 与命令句柄 |
| `verve-sync` | lib | 备份与同步子系统：`BackupBackend` 抽象、本地加密归档（ZIP + Argon2 + AES-GCM）与 WebDAV 实现 | 仅操作 `verve-config` 同步域，可独立替换或扩展 S3/Git/云盘后端 |
| `verve-core` | lib | 业务核心编排：`AppCoordinator`、`TelemetryHub`、订阅拉取/定时更新、按域拆分的 `AppSnapshot` 发布 | **严禁依赖任何 GPUI Crate**；支持 100% headless 集成测试 |
| `verve-service` | bin | 极简特权守护进程：仅限所有者的对端凭据鉴权、在受保护内核快照上执行路径与哈希白名单校验、进程托管与防僵尸 | 仅依赖 `verve-protocol` 与 OS 原语；**严禁引入**配置解析、JS 引擎或业务逻辑 |
| `verve-ui-kit` | lib | 基于 `gpui-material` 的设计系统薄层：M3 主题 Token 导出、语义组件、虚拟列表、Canvas 流量图表 | 隔离上游 `gpui-material` API 演进；**不含任何业务状态或领域逻辑** |
| `verve-editor` | lib | 独立抽取的原生代码编辑器（Rope + Tree-sitter YAML/JS 高亮 + 查找替换 + 诊断/静态补全）与 M3 配色桥接 | 不引入完整 `gpui-component`；通过门面 API 对接 `verve-compiler` 诊断 |
| `verve-app` | bin | 桌面组合根与垂直切片 UI：Tokio <-> GPUI 桥接、窗口/托盘生命周期、`AppShell` 与独立 `features/*` 模块 | 各 `feature` 模块**禁止互相直接 import 内部实现**，统一经由 `AppCommand` / `UiStore` / `ShellHandle` 通信 |

<a id="feature-sliced-ui-architecture"></a>

## 4. UI 层模块化与解耦架构（`verve-app`）

`AppShell` 持有窗口宿主、订阅和当前视图。页面切换、深链接和命令面板跳转统一检查侧栏中未保存的更改。仅在路由改变时替换已挂载的视图。标题栏从路由注册表读取标签顺序。关闭窗口时一并停止通知与配置定位监听。

桌面进程默认使用最多 4 个 Tokio 异步工作线程，保留 `TOKIO_WORKER_THREADS` 显式配置。托盘静默启动时，首次打开窗口才初始化界面主题和编辑器。托盘按语言、内核运行状态、代理模式、当前配置和配置及代理快照版本更新动态菜单。系统代理、TUN 和故障标记可单独更新，流量提示沿用独立租约与限频。

为彻底避免单体巨型页面、全局弹窗枚举与跨页状态缠绕，`verve-app` 采用 **Shell + 垂直功能切片（Feature Modules）** 架构：

```text
crates/verve-app/src/
├── main.rs                  # 入口：Windows GUI 子系统标记，委托 bootstrap 启动
├── bootstrap.rs             # 崩溃记录 panic hook、单实例锁与深链转发、PowerNetMonitor、Tokio + GPUI 桥接装配
├── crash.rs                 # panic hook 写入 logs/crash-*.log，并在启动时一次性识别未提示的崩溃记录
├── bridge/
│   ├── store.rs             # UiStore：按域持有 Arc<*Slice> 与 Revision 订阅
│   ├── commands.rs          # CommandDispatcher 异步派发封装与环形缓冲 Toast / Error 回流
│   ├── proxy_groups.rs      # 按代理模式筛选策略组（代理页、概览与托盘共用）
│   └── telemetry_lease.rs   # RAII TelemetryLease 封装（Entity Drop 自动退订）
├── shell/
│   ├── window.rs            # 窗口组装、宿主与订阅
│   ├── window/              # 窗口尺寸、外观、导航、标题栏、命令面板、运行时操作、警报与通知
│   ├── nav.rs               # 声明式 RouteDescriptor 注册表与图标字节缓存
│   ├── sheet_host.rs        # 位于 TitleBar 下方的 SideSheetHost、ConfirmDialogHost 与 ModalDialogHost
│   ├── crash_notice.rs      # 一次性“上次意外退出”横幅（打开日志 / 导出诊断信息）
│   ├── update_dialog.rs     # 应用内更新弹窗（CHANGELOG 展示、跳过/稍后/下载进度与 NSIS 安装触发）
│   ├── os_open.rs           # 委托 verve-sys 的安全 OS 文件/链接打开器
│   └── tray.rs              # 常驻 TrayController（支持动态配置与主策略组出口子菜单）
└── features/                # 各功能域完全自治，互不依赖
    ├── profile_metrics.rs   # 纯函数流量配额与到期时间共享格式化辅助
    ├── overview/            # mod, status_bar, network_card, profile_card, traffic_card, terminal_proxy
    ├── proxies/             # mod, model, group_card, providers_sheet
    ├── profiles/            # mod, card, detail_sheet, import_sheet, meta_sheet, editor_sheet/
    ├── activity/            # 活动排障中心（Tab: connections / rules / logs）
    │   ├── connections/     # mod, model, row, detail_sheet, quick_rule_sheet
    │   ├── rules.rs         # 虚拟滚动规则搜索 + Rule Providers 面板
    │   └── logs.rs          # 等宽实时日志流 + 过滤/暂停/复制/导出
    └── settings/            # 顶部水平 4 分类标签栏 + 渐进式披露子表单
        ├── validators.rs    # 纯表单校验、草稿投影与 CSPRNG 密钥生成重导出
        ├── network.rs       # 入站端口 / 默认绕过 / 代理守卫 / TUN / 特权服务模式
        ├── kernel.rs        # 日志级别 / 统一延迟 / DNS 覆写 / GeoData / 外部 TCP 控制器
        ├── general.rs       # 主题 / 动态色 / 语言 / 自启 / 静默 / 热键 / 退出确认
        ├── maintenance.rs   # 本地备份与 WebDAV 抽屉 / 多客户端导入下拉选择 / 日志清理 / 目录 / 诊断 / 关于（含更新与重置）
        └── client_import_sheet.rs # 多客户端迁移导入：扫描目录或 zip、选择部分、备份、应用
```

### UI 解耦约束（工程红线）

设置分类各自管理输入、订阅、草稿生命周期与分区顺序。子模块按快捷键录制、入站端口、TUN、DNS、控制器访问、备份和诊断等职责组织控件与对应操作。抽屉持有临时界面状态，各操作共用所属的 `SettingsView` 和命令分发器。

1. **分域只读快照（Sliced Snapshot Projection）**：`AppSnapshot` 内部按业务域拆分为独立 `Arc` 子树，并附带单调递增的 `Revision`：
   - `runtime: Arc<RuntimeSlice>`（代理模式、系统代理/TUN 开关、内核状态、当前激活配置摘要）
   - `telemetry: Arc<TelemetrySlice>`（实时上下行速率、历史环形缓冲、内存占用）
   - `proxies: Arc<ProxiesSlice>`（代理组、节点延迟、Proxy Providers）
   - `profiles: Arc<ProfilesSlice>`（配置列表、更新状态、全局覆写元信息）
   - `activity: Arc<ActivitySlice>`（连接视图切片、规则列表、Rule Providers 及其单条/批量更新进度、日志环形缓冲）
   - `settings: Arc<SettingsSlice>`（`SyncableConfig` + `LocalMachineConfig` 投影）

   高频遥测（每秒推送的 `telemetry` / `activity`）**仅刷新订阅了对应切片的视图 Entity**，不会引发 `proxies`、`profiles` 或 `settings` 的无效重绘。

2. **局部状态私有化**：输入框（`TextFieldState`）、下拉框、搜索过滤词、展开折叠状态、代码编辑器实例、局部草稿全部归属对应 `Feature` 自己的 GPUI `Entity`，页面切换销毁或重建时自动清理。若某个功能页需要在导航切走再返回时保留轻量筛选偏好（如活动页规则与日志筛选条件），仅允许在该 feature 模块内部注册私有纯数据 GPUI `Global`——禁止在 shell 层建立共享 `UiSessionState`，且严禁持有任何 `Entity` 或 `TelemetryLease`，确保离开页面后遥测租约照常归零。
3. **交互宿主化（消灭全局 `ActiveModal`）**：`AppShell` 为每个窗口创建三个宿主。各功能模块通过 `ShellHandle` 在 `SideSheetHost` 中打开详情和表单，在 `ConfirmDialogHost` 中请求确认，在 `ModalDialogHost` 中打开模态视图。
4. **按需遥测租约（RAII `TelemetryLease`）**：页面挂载时申请通道租约，离开页面或关闭主窗口时 `Entity` 销毁、`TelemetryLease` 自动 `Drop`，引用计数归零后后台立即断开对应 WebSocket 流。

5. **订阅二维码**：`profiles::qr_codec` 在内存中读取用户选择的本地 PNG 或 JPEG（最多 8 MiB，宽高各不超过 4096 像素）。仅接受单个二维码，内容上限为 2048 字节，支持 HTTP(S) 订阅和现有的 `install-config` 深链。预览只返回目标协议、主机和非默认端口供展示。用户确认后，原文由既有导入命令处理。分享只编码 HTTP(S) 订阅，输出模块矩阵，渲染方在四周保留至少四个模块的白边。错误信息不含文件名或订阅内容。

<a id="core-backend-subsystems"></a>

## 5. 核心后端子系统架构

### 5.1 状态管理、并发与双域持久化 (`verve-core` & `verve-config`)

内核启动、网络设置与客户端导入共用 `coordinator/ports.rs` 中的 TCP 端口检查。探测只绑定端口，不启动监听。服务模式重试策略和 IPv6 处理也由该模块维护。

**Windows 生命周期**。电源监视器在通知前记录当前休眠状态，协调器在网络事件入队与执行时检查该状态，避免延迟送达的休眠通知压掉唤醒恢复。安装包内置的无头恢复工具在持有应用单实例锁时复用 `SystemProxyManager`，使用当前用户默认数据目录中的接管标记逐连接还原局域网与 VPN，继承启动自愈的归属判断。

`coordinator/lifecycle.rs` 协调用户发起的启动、停止与重启，在内核退出时统一清理运行状态。子模块分别负责冷启动服务重试、进程启动与接管、进程监管、存活检测、配置重载与回滚、TUN 验证、系统代理切换和会话关停。重试与验证各自管理调度状态，仅向协调器事件循环提供下次唤醒时间，由事件循环推进。切换监管进程时，原内核的进程号、版本、启动时间、TUN 状态与旧配置提示一并清除。临时切换期间保留系统代理读回值。若新内核与回滚启动均失败，协调器会尝试还原系统代理并清理代理运行状态。

- **单写者 CQRS (`AppCoordinator`)**：按领域拆分为 `verve-core/src/coordinator/{mod,builder,lifecycle,recovery,apply,geodata,profiles,overrides,proxies,network,maintenance,hotkeys,client_import}.rs` 与 `verve-core/src/commands/{mod,profiles,kernel,proxies,activity,settings,maintenance}.rs`。所有来自 UI、托盘、全局热键、定时任务与 OS 事件的写请求均封装为 `AppCommand` 投递至有界 `mpsc` 通道；配置编译、事务式内核重载（服务模式下先经 `StageRuntime` 暂存，失败自动回滚 `last_known_good.yaml`）与网络接管严格串行执行；耗时 I/O 任务（带本地代理重试的订阅下载、节点批量测速、WebDAV 传输、特权服务安装/卸载、更新检测）在 `CancellationToken` 约束下脱离主循环并发派生，结果通过内部完成事件回流合并。
- **启动重编译、冷启动韧性、服务接管与崩溃看门狗**：`MihomoCoordinatorBuilder::spawn_or_idle()` 使用支持动态路径更新的 `DynamicMihomoKernel`，通过带严格超时保护的协议 IPC 异步探测 `verve-service`，每次启动/重启内核前始终新鲜编译 `active.yaml`，重启应用时自动接管并核对已运行的服务托管内核，修改 `external-controller` / `secret` 时执行完整重启以保证监听与密钥同步。服务模式冷启动期间若首次连接管道返回 `NotFound`，且普通用户权限的 Windows SCM 查询（`query_windows_service_state`）报告服务处于 `StartPending`，或自启服务在系统开机 120 秒内（`GetTickCount64`）仍处于 `Stopped`，`AppCoordinator::run_loop` 会在主循环内挂起非阻塞 `boot_service_retry` 退避重试（`500ms, 1s, 2s, 2s, 3s, 3s, 4s`，总窗口上限 25 秒）并保持 `KernelTransitionState::Starting`，避免在服务尚未绑定管道时误亮红灯；超时或服务为 `NotInstalled` / `Disabled` 时立即上报 `CoreError::ServiceUnavailable`。统一的 `initial_bootstrap_settled` 门控信号（`tokio::sync::watch<bool>`，在初始引导/GeoData/服务重试结算完成或最多 30 秒兜底超时后置位）用于错峰协调启动期后台任务——将启动自动更新检查推迟到引导结算之后（`--autostart` 下额外延后 15 秒以避开登录期 I/O 风暴），并为后续后台检查提供统一订阅点；若冷启动因离线失败，则武装一次性的首个 `OsEvent::NetworkChanged` 补引导重试。主动停止内核或周期看门狗确认失活（连续 3 次 IPC 失败并经兜底健康探测确认）时，立即关闭 OS 系统代理、清空 `ProxiesSlice`、将实时 `RuntimeSlice::tun_enabled` 复位、在 TUN 活跃时刷新系统 DNS 缓存，并将可操作诊断写入 `RuntimeSlice::last_error` / `service_needs_repair`，同时保留用户期望的 `syncable.system_proxy_enabled` 配置意图。
- **崩溃自动恢复与服务维护保护**：内核意外丢失后，协调器按 1 秒、2 秒、4 秒（`CoordinatorConfig::crash_restart_base_delay`）自动重启内核，并发布 `RuntimeSlice::kernel_recovery = Restarting { attempt, max_attempts, retry_at_unix_secs, reason }`；60 秒内崩溃超过 3 次（重启失败也计为一次崩溃，配置/二进制类错误立即放弃）时发布 `GaveUp` 并停止重试。内核停止期间 OS 代理保持已恢复状态，重启后的内核就绪时按持久化意图重新接管。手动启动/停止/重启会取消待执行的重启并清零计数，应用配置变更也会清零计数。特权服务安装、修复或卸载期间，看门狗忽略预期内的服务/内核断开（不计为崩溃，不拆除系统代理）；操作完成后，之前运行中的内核会被重新启动（卸载后改为直接启动），只有重启失败才按崩溃处理。`ServiceControlAction::InstallAndEnableTun` 通过 `ServiceMaintenance::enable_tun_on_success` 在服务安装/修复健康后自动衔接启用服务模式与 TUN，若安装失败或取消 UAC 则保持原有开关状态不变。
- **以最小代价应用配置**：向运行中的内核应用重新编译的 `active.yaml` 时，协调器将其与上一版 `active.yaml` 对比：内容相同则不下发；若只有 Mihomo `PATCH /configs` 支持的键发生变化（`port`、`socks-port`、`mixed-port`、`redir-port`、`tproxy-port`、`mode`、`log-level`、`allow-lan`、`bind-address`、`ipv6`、`tcp-concurrent`、`interface-name` 以及白名单内且未删除子键的 `tun`），就原地 PATCH，保留规则、节点选择与现有连接；其他变化或 PATCH 失败/不支持时回退到带 `last_known_good.yaml` 回滚的事务式重载。两种方式都会提交 `active.yaml`。
- **内置、首次启动与统一 GeoData 更新引擎（`verve-core/src/geo.rs`、`coordinator/geodata.rs`）**：正式版安装包与便携包在 `verve-app.exe` 同级 `geodata/` 目录内附带经校验的默认 geo 数据库（`Country.mmdb`、`GeoIP.dat`、`GeoSite.dat`、`ASN.mmdb`）。协调器启动时以及每次用户发起启动、引导或重启前，先将运行目录中缺失的数据库从该内置目录经格式校验后原子释放（绝不覆盖用户已有或已更新文件）。首次缺失下载、手动更新（`KernelCommand::UpdateGeoData`，内核停机亦可用）与后台定时检查统一收敛到 `GeoDataDownloader` 并共享 `geo_download_in_flight` 单飞互斥：依次尝试 `KernelProxy -> SystemProxy -> Direct(DirectBypass)` 与 GitHub `MetaCubeX/meta-rules-dat` + jsDelivr 双源；先拉 `<1 KiB` `.sha256sum` 比对本地 SHA-256，一致直接跳过大文件下载，不一致再下载并执行 SHA-256 与 MaxMind/v2ray 格式校验（128 MiB 上限）。若 `detect_custom_geox_urls(&compiled_yaml)` 检测到非默认 `geox-url`，优先用 Verve 三线路下载器拉取用户自定义源（仅运行中自定义源失败时回退 `POST /configs/geo`，绝不静默替换成 `meta-rules-dat`）。若 Windows 上 Mihomo `mmap` 文件锁阻止原子替换，则落盘 `<name>.pending`（`GeoDataState::PendingRestart`）并在下次启停内核前经 `apply_pending_geo_updates()` 原子替换——后台定时更新遇锁绝不自动重启内核断连。定时周期（`SyncableConfig::geo_auto_update_interval_days`，默认 `7` 天，可选 `0 / 3 / 7 / 14 / 30`）通过 `state.db` `kv_meta`（`geo:last_checked` / `geo:last_result`，保持 `v1` 冻结）持久化，在 `initial_bootstrap_settled` 后错峰 3 秒检查，并受 `CoordinatorConfig::allow_online_geo_download` 门控（无头 `CoordinatorConfig::default()` 默认 `false` 零外网请求，`MihomoCoordinatorBuilder` 默认 `true`）。
- **运行态开关反映真实状态而非意图**：`RuntimeSlice::system_proxy_enabled` 与 `RuntimeSlice::tun_enabled` 均从操作系统与内核回读，`SyncableConfig` 仅保存用户意图。内核运行期间，协调器每 5 秒、在唤醒/网络变化事件以及每次开启/关闭/应用系统代理（无论成功或失败）后回读 OS 代理，与系统代理守护是否开启无关；守护仅决定是否按其自身间隔重新应用漂移。守护关闭时若 OS 代理被外部修改，Verve 放弃接管标记，停止内核时不会覆盖更新的设置。若其他应用在 60 秒内修改 OS 代理超过 5 次，守护会暂停而不是与之反复争抢（`RuntimeSlice::sysproxy_guard_paused`，在系统代理开关下方提示），直到用户切换系统代理或守护设置。恢复接管前的代理（停止、崩溃、退出、关闭系统代理）时，只有 OS 代理仍指向 Verve 的接管端点才写回原值，否则只删除接管标记。TUN 通过 Mihomo `GET /configs`（`tun.enable`，设备创建失败时 Mihomo 会将其复位）确认：内核启动、干净重启或原地 `PATCH /configs` 修改 TUN 后先立即探测一次，若设备尚未就绪（例如 Windows 冷启动时 PnP 启动 Wintun 网卡耗时较长），则在 `run_loop` 内进入最长 20 秒、每 250 ms 轮询的非阻塞宽限窗口（不阻塞系统代理接管或协调器命令，且在宽限期内抑制周期回读与 `network_changed` 的过早告警）；宽限期届满仍未就绪或运行中设备消失时，开关保持关闭并在 `last_error` 给出可操作提示（需要特权服务/管理员权限，或网卡冲突；且不会被无关的系统代理切换清除）。显式开启 TUN 的请求在异步创建路径下最多同步等待 10 秒，失败时返回 `CoreError::TunUnavailable`、回滚 TUN 意图，且不会执行“开启 TUN 时自动关闭系统代理”。OS 代理无法表达的自定义绕过条目通过 `RuntimeSlice::sysproxy_bypass_dropped` 发布并以警告呈现，而不是静默消失。变更成功后（重载、选择节点、取消固定、更新 Provider）的代理拓扑刷新失败仅记录警告，绝不回滚内核已应用的设置。
- **事务式网络、TUN 与服务控制**：内核未运行时拒绝 `SetSystemProxy(true)`（`KernelError::NotRunning`）；Windows 启用 TUN 严格校验 `(service_mode_enabled && service_ready)` 或进程提权（服务就绪时自动从直连升级为服务模式；未安装或需修复时返回结构化 `CoreError::TunUnavailable(TunUnavailableReason::{ServiceNotInstalled, ServiceNeedsRepair})` 以驱动一键确认安装/修复并开启 TUN 闭环），切换后刷新系统 DNS 缓存并在出错时原子回滚；切换服务模式前先探测服务连通性与版本兼容性，失败时自动回滚回直连模式；修改自定义 Mihomo 内核路径（`handle_set_mihomo_binary_path`）后立即触发一次 `verve-service` 探测以刷新漂移诊断；便携版迁移至未安装服务的新主机时，`RuntimeFault` 提供 `RecoveryAction::SwitchToDirectMode` 一键切回直连模式；全局覆写与快捷规则先编译预检并重载成功后再写入 `settings.toml`；`OsEvent::SessionEnding` 触发带 `2s` 硬超时的注销/关机清理。
- **多客户端迁移导入（`verve-core/src/client_import/` + `coordinator/client_import.rs`）**：通用只读规划器（`read_client_import_plan`）配合统一的 `SourceReader`（支持本地目录、带 Zip-Slip 防护的 `.zip` 备份归档，以及 FlClash v0.9.x+ 的只读 SQLite 读取）与隔离的客户端解析子模块（`verge.rs`、`party.rs`、`cfw.rs`、`flclash.rs`、`clash_mi.rs`、`gui_for_clash.rs`），支持 9 款客户端（`ImportClient`）：Clash Verge Rev、Clash Party / Mihomo Party、Sparkle、Clash Nyanpasu（v1 与 v2）、原版 Clash Verge、FlClash（目录与 `backup.zip`）、Clash for Windows、Clash Mi（目录与 `*.backup.zip`）以及 GUI.for.Clash。`detect_installed_clients()` 按需探测各客户端的默认、便携与自定义路径（包括 Nyanpasu 的 `storage-location.yaml` 与注册表 `HKCU\Software\Clash Nyanpasu\AppDir`），供设置页客户端下拉选择器标记已检测项。`MaintenanceCommand::PlanClientImport` 生成包含 5 个独立 `ClientImportPart`（`Profiles`、`GlobalOverrides`、`Dns`、`Network`、`Preferences`）与结构化 `ClientImportNote` 的 `ClientImportPlan`（自动跳过重复配置、未修改模板、AGE 加密文件与不安全路径；源端口被占用时保留 Verve 端口；从不导入系统代理/TUN/开机自启开关；可选映射 `tcp-concurrent` 以在源端缺省时保留 Verve 默认的 `true`，并通过 `normalize_delay_test` 过滤源端内置测速默认值［如 `gstatic`、`cp.cloudflare` 的 HTTPS 变体及 `5000 ms` 等］，仅在用户确实自定义过时才覆盖 Verve 的 `http://cp.cloudflare.com/generate_204` / `10000 ms` 默认值；明确标注不兼容脚本、已合并覆写与部分映射）。`MaintenanceCommand::ApplyClientImport` 完全与源客户端解耦：先将 Verve 的 `settings.toml`、`profiles/` 与 `overrides/` 备份至受管保护快照 `backups/import-<client>-<unix>/`（按 `KEEP_LOCAL_SAFETY_SNAPSHOTS_PER_KIND = 5` 自动裁剪更早的 `import-*` 快照），再经由常规处理函数独立应用各勾选部分，并在导入后自动从订阅链接刷新缺少完整本地 YAML 的远程配置。
- **远程订阅拉取与定时更新**：请求使用 `rustls` 并同时信任 WebPKI 与操作系统原生根证书（`rustls-tls-native-roots`，并支持按配置开启 `accept_invalid_certs`），支持 `gzip`/`brotli`/`deflate` 压缩，默认携带兼容 Clash Verge Rev 的 `User-Agent`（`clash-verge/v<cvr> mihomo Verve/<ver>`，可按配置覆盖），确保机场面板返回 Mihomo YAML。条件请求缓存将每个订阅的 `ETag` 与 `Last-Modified` 校验信息保存在 `state.db` `kv_meta` 的 `sub_http:<profile_id>` 键下（严格保持 `state.db` schema `v1` 不变；修改订阅 URL 或删除配置时立即失效，本地 YAML 缺失时自动跳过条件请求头）：后续刷新自动发送 `If-None-Match` / `If-Modified-Since`，收到 HTTP `304 Not Modified` 时保留原本地 YAML 不重写，仅刷新 `subscription-userinfo` 与更新时间。重定向链（最多 10 跳）中保留 `subscription-userinfo`、有效 `profile-title`（支持 `base64:`、`%XX`、RFC 2047 或原始 UTF-8）、有效 `content-disposition`（RFC 5987 `filename*`，绝不被后续空响应头覆盖）、`profile-update-interval` 与 `profile-web-page-url`，名称推断严格按 `profile-title` → `content-disposition` → 原始订阅 URL → 最终重定向 URL 降级，避免 CDN/OSS 随机哈希名污染配置名称；并兼容解码非 UTF-8（UTF-16/Latin-1/Windows GBK）与 Base64 封装的 Clash YAML 正文。远程配置必须是包含 `proxies` 或 `proxy-providers` 的 YAML 映射；分享链接列表（错误中附带检测到的节点数量）与 HTML 页面不做转换，直接返回可操作的错误提示。每次下载最多依次尝试三种线路，直到成功：先用该 URL 上次成功的线路（本次运行期间保存在内存中，修改订阅 URL 或拉取设置后清除），再用订阅首选线路（`use_proxy` 表示内核代理），然后按直连（`.no_proxy()`；TUN 活跃时复用 `verve-core/src/direct_bypass.rs` 绑定主物理网卡源 IP 并经内核 `/dns/query` 解析非 Fake-IP 的真实地址，回环地址跳过绑定）→ 内核代理（`127.0.0.1:<mixed-port>`，仅在内核运行时可用，并把运行配置 `authentication` 中的第一组凭据作为代理 `Basic` 认证发送）→ 系统代理（仅在已开启且不指向 Verve 自己端口时可用）的顺序回退；同套 TUN 物理网卡直连绕过也用于直连模式下的 WebDAV 同步，所有出站 HTTP 客户端统一展开脱敏后的 `Error::source()` 错误链（通用代理回退并在代理返回 HTTP `407` 时继续回退，GeoData 按批次构建最新 OS 代理客户端）。换线路也无法解决的错误立即返回；所有线路都失败时合并各线路的错误信息。每次拉取均在内存 `ProfilesSlice::last_fetch_diagnostics`（并随 `DiagnosticPreview` / `system-info.json` 导出，永不写入 `settings.toml`）记录脱敏后的 `FetchDiagnostics`（最终线路、总耗时、`304` 状态、重定向跳数及 URL 脱敏后的逐线路尝试链）。刷新失败记录在 `ProfilesSlice::refresh_failures`（错误信息、时间、连续失败次数及脱敏诊断；仅内存保存，成功、修改拉取设置或删除后清除），`RefreshAllProfiles` 以有界并发（`4`）执行，启动期到期自动更新等待 `initial_bootstrap_settled` 结算后错峰 3 秒触发，调度器按指数退避（5、10、20…分钟，上限为该订阅的更新间隔，系统唤醒或网络变化时重置退避）重试，不再每个周期重复拉取。
- **共享 TUN 物理网卡直连旁路（`verve-core/src/direct_bypass.rs`）**：将 TUN 活跃时的物理网卡源 IP 绑定（`verve_sys::discover_physical_outbound_addrs()` + IPv4/IPv6 双栈回退）与经 Mihomo `/dns/query` 的非 Fake-IP 真实地址解析抽取为内部共享模块，供订阅拉取、应用内更新检查/下载及后续出站下载器共同复用（自动跳过回环地址）。
- 下载、校验、待安装或安装期间，更新快照保留对应版本、说明、资产和触发来源。再次检查时调用方仍收到最新结果，快照仅更新检查时间。取消下载后再次检查可切换到新版本。
- 安装交接前，协调器在后台按下载时已校验的 SHA-256 重新读取安装包。Windows 以共享只读方式持有文件到启动安装程序为止。文件丢失、内容变化或校验取消时保持内核和系统代理原状。验证期间重新下载会作废旧结果，服务维护中保留已验证的安装包供重试。
- **更新完整性校验、下载韧性与安装失败回滚**：应用内更新仅在能从 GitHub 资产 `digest` 或同级 `.sha256` / `SHA256SUMS.txt` 获得 SHA-256 时才下载安装包；两者皆无时在下载前拒绝，摘要不匹配则丢弃 `.part` 文件。更新检查与下载依次按内核代理 → 系统代理 → TUN 感知的 `DirectBypass` 真直连 / 普通直连回退；流式下载强制 30 秒分块空闲超时，超时或流中断时切换线路并发起 HTTP `Range: bytes=<n>-` 断点续传（`206 Partial Content` 沿用已有 `.part` 文件与增量 SHA-256 hasher；`200 OK` 重置文件与 hasher 并重头下载）。便携版保留版本与发布页信息，协调器过滤安装包。安装版在服务维护期间保留待安装状态，维护结束后可重试。启动 NSIS 前，`finish_install_verification` 记录内核运行态与系统代理意图并停止内核。停止失败时中止安装。停止或安装程序启动失败时，协调器尝试接管仍在运行的原内核或重启内核，再按原设置恢复系统代理。脱敏诊断（`DiagnosticPreview` / `system-info.json`）同步记录当前安装形态（`installed` / `portable`）以及更新器阶段与经 URL 脱敏的最近错误。
- **WebDAV 定时同步、本地指纹去重与自动快照保留**：定时 WebDAV 备份将同步元数据持久化在 `state.db` 的 `kv_meta` 命名空间键 `webdav:last_sync` 与 `webdav:fingerprint` 中（保持全 `v1` schema 与 `ARCHIVE_FORMAT_VERSION = 1` 冻结，不新建运行时 JSON 文件）。自动同步上传前先对同步域（`settings.toml`、`profiles/`、`overrides/`）计算确定性本地 SHA-256 指纹（`verve_sync::syncable_fingerprint`，绝不上传远端），内容未变更时跳过上传仅刷新检查时间，消除每次启动重复上传；手动备份始终立即上传。失败后按有界指数退避（`min(interval, 5min * 2^(n-1))`）重试，并将纯内存状态投影至 `RuntimeSlice::webdav_sync_status`（结果、时间戳、连续失败次数、下次重试时间与 URL 脱敏错误）供设置页展示。自动快照 ID 追加 `-auto` 后缀（`verve-backup-<ts>-<hash>-auto`，兼容旧版 ID 与时间戳解析），每次自动上传成功后尽力裁剪超出固定上限 `KEEP_AUTO_SNAPSHOTS = 10` 的旧 `-auto` 快照，绝不删除手动快照；`WebDavBackend` 将 HTTP `507 Insufficient Storage` 显式归类为 `SyncError::InsufficientStorage`。
- **本地保护快照与一键撤销恢复（`verve-sync/src/safety_snapshot.rs`）**：本地加密归档恢复（`MaintenanceCommand::RestoreLocalBackup`）与 WebDAV 远端恢复（`MaintenanceCommand::WebDavRestoreSnapshot`）均在先解密并校验来包通过后、修改磁盘之前，自动对当前同步域（`settings.toml`、`profiles/`、`overrides/`）创建明文目录保护快照 `backups/pre-restore-<unix>[-<n>]/`，并将最近一份可撤销快照投影至 `RuntimeSlice::latest_undo_restore_snapshot`（启动时自动从 `backups/` 水合）。`pre-restore-*` 与多客户端导入前快照 `import-*` 共享统一留存策略：**每类各保留最新 5 份（`KEEP_LOCAL_SAFETY_SNAPSHOTS_PER_KIND = 5`）**，严格按受管目录命名模式匹配，绝不误删 `backups/` 下的用户手动备份文件或自定义目录。通过 `MaintenanceCommand::ListLocalSafetySnapshots` 与 `MaintenanceCommand::RestoreLocalSafetySnapshot` 经 `restore_plain_snapshot_dir`（复用 `apply_restore_files_and_commit` 事务回滚，绝不递归生成新的 `pre-restore-*`）完成配置与运行态重载并清除已撤销的 `latest_undo_restore_snapshot`。
- **出口 IP 错峰竞速与共享运行态状态**：`ReqwestExitIpLookup` 按 `1.2s` 错峰间隔并发竞速全部探测端点（`FuturesUnordered` 首个成功即返回，总预算硬上限 `8s`，避免最坏 24 s 串行等待）；`ExitIpInfo::route` 区分 `Proxy`（内核经代理且系统代理或 TUN 活跃）、`PortOnly`（仅经内核 `mixed_port`、系统代理与 TUN 均关闭）与 `Direct`（直连）。探测结果与加载/错误态上移至内存 `RuntimeSlice::exit_ip`（`ExitIpState { info, stale }`，不落盘、单飞去重），协调器在选节点、切模式、开关系统代理/TUN、内核启停与激活配置时标记 `stale = true`，概览页仅在已挂载、窗口可见且已有前次结果时对 `stale` 执行一次 1.5 s 去抖重探。
- **网络协调（`coordinator/network/`）**。内核命令按路由模式、系统代理、TUN、DNS、监听端口和内核设置分派。入站、DNS 和内核设置共用候选配置应用流程，运行时重载失败时恢复原配置。TUN 变更涉及本地设置，控制器变更涉及内核重启，各自保留独立回滚逻辑。唤醒恢复、代理守护、服务操作和服务状态检查仍由同一协调器调度。
- **双域配置隔离与版本迁移 (`verve-config`)**：
  - **可同步域 (`SyncableConfig`, `settings.toml`)**：代理策略（含默认绕过列表、系统代理守卫、TUN/系统代理互斥策略）、DNS 覆写策略、订阅与覆写源文件及官网链接、外观/语言/热键偏好。备份与 WebDAV 仅同步此域，杜绝跨操作系统本机配置污染。
  - **本机环境域 (`LocalMachineConfig`, `local.toml`)**：持久化窗口几何尺寸、本机高对比度偏好（`high_contrast`，默认关闭，系统高对比度优先）、界面密度偏好（`ui_density`：`compact` / `standard` / `comfortable`）、终端代理默认 Shell 偏好（`terminal_shell`：`powershell` / `bash` / `zsh` / `fish` / `nushell` / `cmd`，由概览、顶栏、命令面板与系统托盘共用；6 种 Shell 命令统一附带 `no_proxy=localhost,127.0.0.1,::1`）、本机内核路径、服务模式状态、TUN 网卡偏好、开机自启与静默启动开关，以及 WebDAV 凭据与备份口令（Windows 下通过 DPAPI `CryptProtectData` 透明加密并以 `dpapi:` 前缀落盘，同时无感兼容旧版明文读取）。
  - **运行元数据 (`state.db`, SQLite WAL)**：订阅流量与到期记录、各配置的节点选择记忆、延迟缓存，以及有界命名空间键值元数据表（`kv_meta`，单值 `<= 4 KiB`，例如 `geo:*`、`sub_http:<profile_id>`、`webdav:*`、`service:receipt`）。
  - **Schema v1 冻结与演进策略**：**非必要不增加 schema 版本号**。仅当既有字段发生破坏性语义变更或必须改写存量数据时，才递增 `settings.toml` / `local.toml` 的 `schema_version` 或 `state.db` 的 `PRAGMA user_version`。新增能力优先采用 TOML `#[serde(default)]` 可选字段（全仓库不使用 `deny_unknown_fields`）、`state.db` 幂等 `CREATE TABLE IF NOT EXISTS` 扩展表（同时写入基线迁移与每次打开时的 `ensure_additive_tables()`，不新增 `schema_migrations` 行）或 `kv_meta` 命名空间键，**禁止 `ALTER` 既有表**。降级说明：若旧版 Verve 读取并重新保存 `settings.toml` 或 `local.toml`，其无法识别的新字段会在重写时被丢弃。
  - 所有配置文件均含 `schema_version` 支持向前确定性迁移，落盘统一采用同目录 `tempfile -> sync_all -> atomic rename`；统一的 `APP_ID` 与默认数据目录（`ConfigManager::default_data_dir()`）收敛在 `verve-config` 中：可执行文件同目录存在 `.portable` 标记时使用 `<程序目录>/data`，否则使用平台数据目录；Debug 构建改用独立的 `Verve-dev` 目录与 `DEV_APP_ID` 单实例标识（`instance_app_id()`），开发客户端不会读写已安装正式版的数据，也不会激活其窗口。`--data-dir` / `VERVE_DATA_DIR` 优先于以上全部规则。`verve-config` v1 向前迁移管线会对未知未来版本返回 `ConfigError::UnsupportedSchemaVersion`，在升级 `settings.toml` / `local.toml` 前原子生成 `.v<old>.bak` 预迁移备份，并通过 SQLite `PRAGMA user_version` 管理 `state.db` 架构迁移。
  - **启动恢复**：每次保存 `settings.toml` / `local.toml` 前，先把仍可解析的旧文件复制为 `<file>.bak`。启动时（`ConfigManager::load_{syncable,local}_or_recover`）无法解析或校验失败的文件会被移到 `<file>.broken-<unix 秒>`，并用最新的可读备份（先 `<file>.bak`，再按 `N` 从大到小的 `<file>.v<N>.bak`）或默认值替代；`schema_version` 高于当前支持版本的文件保持原样，尽量按支持的版本解码，该域在本次运行中只读（跳过保存，修改只保留在内存）。保存时若发现启动后写入的新版架构，也会拒绝覆盖。替换 TOML 前必须将原始内容写入独占新建的隔离文件并同步到磁盘。`ConfigManager::open_state_store_or_recover` 仅在收到 `SQLITE_CORRUPT`、`SQLITE_NOTADB` 或 `PRAGMA quick_check(1)` 明确报告损坏时重建 `state.db`。先移动已有的 WAL 和 SHM 文件，再移动主库，失败时尝试回滚。锁冲突、读写或隔离失败会中止恢复。成功恢复后通过 `SettingsSlice::store_notices` 发布 `StoreNotice`，在设置页显示横幅。

### 5.2 可插拔不可变配置编译管线 (`verve-compiler`)

所有订阅源文件均视为**只读输入**，运行时配置由纯函数式 `CompilerPipeline` 按序合成，每一阶段均可独立测试、启停与扩展：

```mermaid
flowchart LR
    Raw["Raw Profile (只读订阅，展开 << *anchor)"] --> S1["Stage 1: Global Merge (YAML + prepend/append/delete)"]
    S1 --> S2["Stage 2: Global Script (QuickJS 沙箱)"]
    S2 --> S3["Stage 3: Profile Merge"]
    S3 --> S4["Stage 4: Profile Script"]
    S4 --> S5["Stage 5: Quick Rules Layer (连接页一键加规则)"]
    S5 --> S6["Stage 6: 权威运行时注入 (Pipe / Port / Profile / TUN / DNS)"]
    S6 --> S7["Stage 7: 规范化 (失效引用、空代理组、LAN 监听地址)"]
    S7 --> PF["Preflight: 内核预检 (mihomo -t -f tmp)"]
    PF -- "通过" --> Commit["原子切换 active.yaml + 保留 last_known_good.yaml"]
    PF -- "失败" --> Keep["旧配置保持在线 + 返回结构化 CompileDiagnostic"]
```

- **覆写顺序（对齐 Clash Verge Rev）**：全局 Merge → 全局 Script → 订阅 Merge → 订阅 Script，与 Clash Verge Rev `clash-verge-config-render` 的顺序一致（`render()` 先处理 `(global_merge, global_script)`，再处理 `(merge_item, script_item)`）。Verve `0.1.0` 及更早版本先执行订阅覆写；现在订阅覆写能看到（并调整）全局覆写的结果，两者都 prepend 规则时订阅的规则排在最前。升级后请检查修改相同键的覆写。
- **失败的覆写被跳过而不是中止编译**：覆写阶段（`CompilerStage::is_override`）出错时，`CompilerPipeline::compile_report` 把文档恢复到该覆写执行前的状态，将诊断记入 `CompileReport::skipped` 并输出一条 error 级 `StageLog`，然后继续执行，订阅仍以其余覆写启动。订阅本身解析失败与运行时注入错误仍是致命错误；`compile_to_yaml` 保持严格模式。在覆写编辑器中，正在保存、校验或启用的那个覆写失败时仍按错误处理（保留正在运行的配置），其他被跳过的覆写作为 `OverrideCompileReport::warnings` 返回。后台编译会把被跳过的覆写发布到 `ProfilesSlice::last_compile_skipped`（订阅页显示警告横幅）。
- 严格编译在覆写失败时终止，无需回滚副本。报告模式默认在覆写前保存快照。仅在失败时保证文档未变的阶段可通过 `needs_rollback_snapshot` 省去快照，例如空 Merge 和先校验结果再替换文档的脚本。
- **对应用控制字段的修改会被忽略并结构化提示**：每个覆写阶段前后，管线精确读取 `RuntimeInjectionStage` 将覆盖的字段（`mixed-port` 及旧监听端口、`allow-lan`、`allow-lan` 关闭时的非回环 `bind-address`、`ipv6`、`unified-delay`、`tcp-concurrent`、`find-process-mode`、`mode`、`log-level`、`external-controller*`、`secret`、`profile.store-*`、`tun.enable`；TUN 开启时的 `tun.*`；`sniffer_mode` 为 `on` / `off` 时的 `sniffer.enable`［默认 `auto` 下不锁定，完全尊重订阅与覆写自定义 `sniffer` 块］；DNS 精简表单模式下仅保护表单实际写入的 `dns.*` 字段及 `dns.hosts` 中配置的特定 `hosts.<key>`，避免对深度合并保留的 `dns.prefer-h3`、`dns.cache-algorithm` 及其他 `hosts` 条目误报；DNS 原始 YAML 模式下保护除 `proxy-server-nameserver` / `nameserver-policy` 外的 `dns.*`，且仅当原始 YAML 包含顶层 `hosts:` 时保护 `hosts.*`；TUN 开启且未启用 DNS 覆写时保护 `dns.enable`、`dns.ipv6` 与非 `redir-host` 的 `dns.enhanced-mode`）。每处被忽略的改动既保留既有 `StageLog::warning` 日志，也输出结构化 `IgnoredFieldChange { stage, path, owner, attempted, effective, line }`（`AuthorityOwner` 区分 `network` / `kernel` / `dns` / `tun` / `external_controller` / `core_invariant`，并定位 YAML/JS 1-based 行号），经 `CompileReport`、`StageTrial`、`OverrideCompileReport` 与 `ProfilesSlice::ignored_changes` 透传至编辑器。默认 `sniffer_mode = "auto"` 仅在 Stage 6 前文档尚未定义 `sniffer` 映射时自动补齐安全默认嗅探块（含 `force-dns-mapping: true`、`parse-pure-ip: true`、HTTP/TLS/QUIC 规则与 `DEFAULT_SNIFFER_SKIP_DOMAINS`）。
- 规范化阶段检查覆写后的静态节点中转链。若 `proxies[].dialer-proxy` 自引用或形成闭环，编译器报告闭环路径并在预检前终止提交，保留当前配置和上次可用备份。链路遇到策略组时停止静态追踪，组内选择由内核运行时决定。
- **规范化（`NormalizeStage`）**：在运行时注入之后，使用三色 DFS 打破多跳 `proxy-groups` 循环引用，将 `type: hysteria` 节点上的旧式字符串 `alpn` 自动规范化为单元素数组（`[alpn]`），移除 `proxy-groups[].proxies` 中指向不存在的节点/代理组（或组自身）的成员以及 `use` 中指向不存在的 `proxy-providers` 的项，清理失效的 `dialer-proxy`/`sub-rules` 引用，校验 `RULE-SET` 对应的 `rule-providers`，为没有 `proxies`、`use` 和 `include-all*` 的代理组补上 `DIRECT`，删除策略指向不存在的节点或代理组的规则（并将 `MATCH,<缺失>` 改写为 `MATCH,DIRECT`），在 `allow-lan` 开启时把回环 `bind-address` 改为 `*`。每项修正都输出 warning 级 `StageLog`，脚本删除节点或旧订阅格式不再导致 `mihomo -t` 失败。
- **试运行**：`CompilerPipeline::trial_stage` 先执行到某个覆写之前（之前失败的覆写被跳过），再对当时配置的副本应用该覆写，返回 `StageTrial`（控制台输出、结构化 `ignored_changes` 与警告日志、错误，以及按顶层键的 `KeyChange`：新增 / 删除 / 修改、列表/映射元素增删改数量，以及 `authority_impact`［`none` / `partial` / `full`］与 `ignored_paths`）。`ProfileCommand::TrialOverride` / `CommandBus::trial_override` 对未保存的草稿提供该功能且不写任何文件，覆写编辑器将本阶段被接管字段映射为不阻断保存的行内黄色警告波浪线，并在 **试运行** 面板行内展示「设置接管 / 部分接管」徽标。
- **黄金样本测试**：`crates/verve-compiler/tests/golden/<case>/` 包含 `profile.yaml`、可选的 `{global,profile}.{merge.yaml,script.js}` 与运行时参数 `case.yaml`，以及期望输出 `expected.yaml` / `expected-logs.json`；`VERVE_GOLDEN_BLESS=1 cargo test -p verve-compiler --test golden` 会用实际输出重写期望文件。

- **YAML 锚点展开与键序保留**：在转 JSON 前调用 `serde_yaml_ng::Value::apply_merge()` 递归展开 `<<: *anchor` 合并键，并开启 `serde_json` 的 `preserve_order` 特性，完整保留 `dns.nameserver-policy`、`hosts` 等顺序敏感映射的原始顺序。
- **声明式 Merge**：深度映射合并，并为 `rules`、`proxies`、`proxy-groups` 提供序列补丁，可写成平铺键（`prepend-rules`、`append-rules`、`delete-rules`，`-proxies` / `-proxy-groups` 同理；原有 `prepend-*` / `append-*` 键继续有效），也可写成只含 `prepend` / `append` / `delete` 键的嵌套映射（`rules: { delete: [...], prepend: [...] }`，即 Clash Verge Rev 序列文件的形式）。补丁在深度合并之后按 delete → prepend → append 顺序执行。`delete` 对规则按逗号分段去空白后的文本匹配，对节点/代理组按名称匹配（名称字符串或带 `name` 的条目）；删除节点或代理组时会同时从所有 `proxy-groups[].proxies` 中移除。未匹配或格式不对的 `delete` 项会产生警告。
- **连接页一键加规则层（Quick Rules Layer）**：不手工改写原始订阅 YAML，而是作为独立声明式规则片自动注入编译管线，订阅刷新后依然持久生效。
- 设置与备份按顺序保存快捷规则。保留 `quick_rules` 字符串列表，仅写入已启用的全局规则。可选字段 `additional_quick_rules` 保存停用或单配置规则的位置、内容、配置 ID 与启用状态。旧版可读取全局列表，重新保存时会丢弃扩展条目。编译和预览先选取目标配置的启用规则，再追加启用的全局规则并去重。删除配置时一并移除其专属规则。再次添加已停用的规则时在原位启用。
- 连接快捷规则提交成功后，验证抽屉持有连接遥测租约。排除基线 ID 和起始时间不晚于提交的连接，按目标、端口、协议及可用进程信息比对活跃和已关闭连接。只在配置、编译快照、内核会话和路由模式一致时，对唯一可核对的条件、规则来源及实际出口策略作判断。撤销按稳定 ID 恢复此前启用状态。
- `x-verve-chains` 是原始配置中的具名列表。每项的 `name` 是可引用的出站名，`hops` 按入口到出口记录 2 至 8 个互异静态节点名，最多 64 条链。归一化阶段按覆写后的节点生成独立副本，出口沿用链名，中间名称由链名和位置确定。自动匹配组排除未显式选择的链及内部副本，默认 GLOBAL 只展示链出口和原有成员。缺失、重名、已设置上游的节点或嵌套链使编译失败。运行配置移除该扩展键。
- 图形化编辑仅操作原始配置草稿。`verve-config` 校验对象名称、引用和依赖环，重命名时同步改写已识别的引用。仅重新序列化发生变化的顶层区段，区段内格式和注释可能改变。重新解析结果与预期结构不符时拒绝替换。工作台统一执行预检、保存、回滚、订阅刷新提醒和外部文件修改确认。
- 快捷规则预览按配置专属、全局、启用片段的顺序去重。配置快照只在内存中共享当前提交的 `active.yaml` 规则列表。配置 ID 和原注入前缀相符时，剥离前缀，保留经过覆写与规范化后的基础规则及重复项，按拟添加后的顺序编号。遇到兜底规则停止比较。配置缺失或前缀不符时仅比较快捷规则和片段。嵌套 AND、OR、NOT 按完整包含判断遮蔽，部分分支命中单独标识。表达式上限为 8 KiB、12 层、64 个节点。内联 RULE-SET 支持 domain、ipcidr 和 classical，按并集展开并共用表达式上限。条目不完整或超出支持范围时保留原引用。无法分析的条件只比较原文，提交配置和主动刷新规则时，从本地运行目录读取文件规则集和 HTTP 缓存（YAML payload 或文本）。HTTP 未指定路径时按 Mihomo 的 URL 缓存键定位。每次最多读取 64 个文件，单文件上限 256 KiB，合计 2 MiB。文件或缓存规则集可索引最多 65,536 条，每次载入合计最多 131,072 条。无法索引时，单条件逐项比较上限为 4096 条。读取 MRS v1 域名树和 IP 区间，解压后单文件上限 4 MiB。域名和网段集合在加载时合并区间并建立索引，支持顶层跨集合比较。跳过链接、越界路径、压缩包及不完整的集合。预览不联网，不推断历史连接。
- 每条快捷规则保留独立 ID 和最多 120 个 Unicode 字符的单行备注。旧条目按作用域和规范化规则确定性补齐 ID，新建条目随机分配 ID。启用的全局规则通过 `quick_rule_metadata` 按规范化内容摘要关联元数据，停用和配置专属条目直接保存 ID 和备注。排序、启停和备份还原保留身份，旧客户端重新保存会丢失扩展元数据。按 ID 编辑已删除条目会失败。备注不参与编译、重载或诊断导出。
- **沙箱化 JS 覆写 (`ScriptEngine`)**：兼容 `function main(config, profileName)`、`async function main(...)`（通过执行 QuickJS 任务队列求值返回的 Promise；Promise 被拒绝或永不完成时返回诊断，而不会用 `{}` 覆盖整个配置）以及 CommonJS 风格的 `module.exports = fn` / `module.exports.main` / `exports.main`（检测到旧版 Clash for Windows 的 `module.exports.parse` 时给出明确迁移提示）。基于 `rquickjs` 在 `spawn_blocking` 中以短生命周期 `Runtime/Context` 执行，采用 `64 MiB` 默认堆上限、超时中断钩子、直接 `JSON.stringify` + Rust 侧单遍孤立代理转义修复的零拷贝序列化、共享 `256 KiB` 上限的 `console.{log,info,warn,error,debug,dir,table,assert,group,groupCollapsed,groupEnd,time,timeEnd}` 日志采集，内置 `atob`/`btoa`、`URL`/`URL.canParse`/`URLSearchParams`、`TextEncoder`/`TextDecoder`、`structuredClone` 与单调 `performance.now()` 兼容层，不开放文件/网络/定时器权限（保持 `typeof fetch === 'undefined'`，并在触发对应 `ReferenceError` 时附加明确沙箱说明），执行完毕立即释放内存。
- **权威控制面、TUN 与 DNS 不变量（`RuntimeInjectionStage`）**：注入 `mixed-port` 与 `allow-lan` 时自动剥离冲突的旧监听端口（`port`、`socks-port`、`redir-port`、`tproxy-port` 及冲突 `bind-address`）；注入 `profile: { store-selected: true, store-fake-ip: true }` 保持重载后的 Fake-IP 缓存连续；启用 TUN 时强制保证 `auto-detect-interface: true`、默认 `tcp://any:53` DNS 劫持与 `dns.enable: true` 不变量，缺省 DNS 时以低延迟 IP DoT（`tls://223.5.5.5:853`）+ `https://doh.pub/dns-query` 与 `system` 引导解析兜底，并补齐 `use-hosts: true`、`use-system-hosts: true` 与 `ipv6-timeout: 100`（启用 IPv6 时）；精简 DNS 覆写采用深度合并语义（保留订阅自带的 `prefer-h3`、`cache-algorithm`、`proxy-server-nameserver`、`nameserver-policy` 等高级字段），默认 `respect-rules: false` 且 `fallback` 留空以降低常规解析延迟，仅在用户显式开启或填写时注入 `fallback-filter` 与 Windows NCSI/NTP/LAN `fake-ip-filter`。
- **可诊断闭环**：任一阶段出错均返回结构化 `CompileDiagnostic { stage, line, col, message }` 与脚本控制台输出，直接投射至 `verve-editor` 行内高亮；内核维持旧配置在线不断网。`StageLog` 带有 `level`（`info` / `warning` / `error`），编辑器控制台据此高亮修正、被忽略的修改与被跳过的覆写。

#### 组合选定节点

进入覆写管线前，`verve-compiler` 可以从一份基础文档和其他原始配置中按顺序选取节点，生成候选配置。其他来源只提供选中的节点和独立的内联节点提供方。组成员以基础配置为准，规则、DNS 和监听沿用基础配置。每个来源的可选 `providers` 数组记录原名、别名和目标组，按顺序追加到组的 `use` 列表。内联列表和目标组均不能为空。若目标遗漏自动包含所有提供方的组，预检要求重新确认。遇到外部文件、下载、附加提供方选项或依赖其他出口的拨号引用时拒绝生成候选。提供方单独记录来源。来源的可选字段 `all_nodes` 将原始 `proxies` 列表作为内联提供方，绑定时确定名称。每次编译使用与单个节点相同的缓存快照重建列表。列表缺失、为空或有歧义时预检失败。来源自身的策略组、脚本和提供方不会扩展这份列表。每项选择记录来源 ID、原节点名、可选稳定别名和已有目标组，也可只选作拨号前置节点。导入节点的拨号引用只能指向同来源已选节点或内置出口。编译器将引用改写为最终名称并返回来源 ID 与原名映射。引用缺失或有歧义、来源重复、名称冲突或拨号成环时拒绝生成候选。组合过程不执行来源脚本。

#### 配置来源绑定

`settings.toml` 的可选字段 `profile_node_sources` 以基础配置 ID 为键保存有序节点选择。组合读取各来源缓存的原始 YAML，禁止嵌套组合和删除仍被引用的来源。预览时记录基础配置、来源和编译设置，确认时重新核对，再应用已预检的结果。移除全部绑定后恢复基础配置。来源刷新和历史恢复先预检依赖配置，重载当前使用的组合后再提交。归档审阅读取归档内的来源文件。入站授权始终沿用基础配置的本机策略。旧客户端重新保存时会丢弃绑定。

#### 共享规则片段

`settings.toml` 的可选字段 `rule_library` 按稳定 ID 保存命名片段，每项配置按列表顺序引用片段并独立启停。编译时依次应用配置专属快捷规则、全局快捷规则、启用的片段和基础规则。前三层同一条规则仅保留首次出现的位置。片段禁止兜底规则，引用不能重复或悬空。删除配置会清理其引用，其他配置继续使用原片段。旧客户端保存时会丢弃此扩展字段。

预览列出生效规则发生变化的配置，对每份配置独立编译和预检。确认时复核库内容、当前配置和编译输入。运行配置应用或设置写入失败时恢复原配置。归档预检按归档中的引用还原顺序。

### 5.3 内核适配与按需遥测 (`verve-kernel-mihomo` & `TelemetryHub`)

- **默认本地管道控制面**：优先使用 Mihomo `external-controller-pipe`（Windows Named Pipe）或 `external-controller-unix`（Unix Domain Socket）进行 REST 与 WebSocket 通信，解耦重载超时（`DEFAULT_RELOAD_TIMEOUT`）并内置瞬态重试退避，避免本地端口冲突与未授权访问；仅在用户显式启用外部控制时监听 TCP 并强制高熵 Secret。
- **单一遥测中枢 (`TelemetryHub`)**：全局仅维持一套内核流连接，具备 WebSocket 空闲读超时与 `reconnect_all()` 唤醒/切网重连能力，按 `TelemetryLease` 引用计数按需启停 `Traffic`、`Memory`、`Connections`、`Logs` 四类流；后台完成速率差分、固定容量 `VecDeque` 环形缓冲管理、基于同一 `Connections` 租约的按进程/按域名会话增量流量聚合（`verve-core/src/connection_stats.rs` 中的 `ConnectionAggregator`，硬上限 512 进程桶 / 1024 域名桶并按非活跃最久 LRU 淘汰，零额外 WebSocket 或租约，投影至 `ActivitySlice::connection_stats` / `connection_stats_rev`，支持 `ActivityCommand::ResetConnectionStats` 清零，并在最后一个 `Connections` 租约归零时同步清空，实现 0 租约、0 CPU、0 B 常驻）、过滤与排序，UI 线程零重计算。`Logs` 流按配置的 `log_level` 订阅（`/logs?level=<level>`，经 `ProxyKernel::set_log_level` 下发，设置变更时通过 `TelemetryHub::reconnect(Logs)` 重连），不再固定订阅 `debug`；无法解析的遥测帧会被跳过，不会中断整条流。
- **连接帧复用**：连接速率基线与活动快照共享上一帧，按内核代次、连接 ID 和开始时间计算差量。关闭历史只复制有界队列能保留的尾部。统计桶达到上限后，每帧按需生成一次淘汰顺序。连续空帧仍向已授权的用量记录器传递累计计数，活动表不重复发布，最后一个租约释放时清空基线。
- **单次目标检测**。用户通过 `CommandBus::probe_target` 指定当前叶节点和 HTTP(S) 地址。每个协调器同时接受一次检测，共用常规测速的并发上限，按指定超时执行一次，沿用常规测速的 30 秒上限。返回节点、目标源、时间与延迟或状态。调用方退出或测速代次失效时取消，内核代次、活动配置或目标节点的中转链路变化后的过期结果丢弃。命令不写 Verve 延迟缓存或测速快照，后续刷新仍会读取 Mihomo 自身维护的节点历史。
- **专项网络检测**。用户选择 GitHub、YouTube、Netflix 或 ChatGPT 后，`CommandBus::probe_service` 并行检测该服务预设的公开 HTTPS 根地址。整组占用一个单次检测槽位，每个地址占用一个常规测速许可，共用最长 30 秒的截止时间。系统路径返回分阶段计时与 HTTP 状态，指定叶节点时只返回内核测得的延迟或错误。结果按预设顺序排列，附带路径与时间。调用方退出时停止检测，内核代次、活动配置或相关路由变化会使整组结果失效。结果不写入 Verve 延迟缓存，端点响应不能证明账号权限、地区解锁或播放能力。
- **系统路径诊断**。`CommandBus::diagnose_target` 使用系统解析和 TCP 路由，不显式指定 HTTP 代理，仍可能经过 TUN。自定义目标和专项检测的系统路径请求均发送不含版本号的 `User-Agent: Verve`。用户发起一次 HEAD 请求，在最长 30 秒的总时限内分别记录解析、TCP、可选 TLS（WebPKI 根证书）与 HTTP 响应头耗时。IP 地址跳过解析。重定向和错误响应均保留状态码，不跟随跳转或收集正文。内核停止时也可使用，与节点检测共用单次检测名额，取消后丢弃结果。仅向调用方返回目标源和阶段结果，不留历史，不后台探测。
- **流式延迟测试与节点元数据**：单节点、整组与全部分组测速均在协调器主循环之外执行，最多同时进行 12 个探测；批量测速的首批并发槽位按每槽 25 ms 轻量错峰启动，以减少本地上行与 NAT 瞬时拥塞，并在探测超时时短退避重试一次。策略组使用自身的 `testUrl`（Mihomo 策略组 `url` 选项，映射为 `ProxyGroup::test_url`；与 Mihomo 自带面板的约定一致，Mihomo 内置默认值 `https://www.gstatic.com/generate_204` 视为未设置），未设置时使用设置中的默认测速 URL（默认 `http://cp.cloudflare.com/generate_204`，默认超时 `10000 ms`，与 Clash Verge Rev 保持一致）。对于自动策略组（`URLTest` / `Fallback` / `Smart`），整组测速与全部分组测速均优先调用 Mihomo 原生 `GET /group/{group}/delay` 接口以立即触发内核重选最优节点，其余未覆盖的叶子节点再按首次包含它的策略组 URL 逐一探测一次。探测结果区分为四态结构（`ProxyDelayState::{Untested, Measured, Timeout, Error}`）并附带 `delay_tested_at_unix_secs`（同时保留 `latest_delay_ms` 兼容）；`state.db`（保持 `v1` 不改表结构）仅持久化有效 `Measured` 延迟与时间戳（失败写入的 `0` 哨兵重启后读作 `Untested`，经 `get_delay_cache_entries()` 校验时间戳避免旧缓存覆写更新的内核探测），`Timeout` / `Error` 仅保存在内存 `ProxiesSlice` 中。`ProxyNode` 的只读 `dialer-proxy` 中转信息优先解析自 Mihomo `GET /proxies`（`dialer-proxy` / `dialerProxy`），并由已编译的 `active.yaml`（`proxies[].dialer-proxy` 与 `proxy-providers.*.override.dialer-proxy`）零额外请求兜底回填。探测结果完成即回传协调器，按 250 ms 合并并发布到 `ProxiesSlice::nodes`；`ProxiesSlice::delay_testing` 列出正在探测的节点。清空代理切片（内核停止、崩溃、删除配置）会丢弃进行中的批次与会话期失败态，其失败结果不会覆盖已缓存的延迟。批次结束后重新拉取拓扑，使自动策略组显示其新选中的节点。

#### 按需汇总流量

`TelemetryHub::subscribe_usage()` 只允许一个记录者持有共享的 `Connections` 租约。默认情况下，容量为 256 帧的队列只接收时间、内核代次、累计上下行字节和断流事件。生产者无需等待记录者读取。释放订阅会撤销队列和租约。

记录者每分钟调用 `take_ready()` 读取按 60 秒和 UTC 整点分开的批次，停用时用 `finish()` 取回尾批次。清空历史时通过 `reset()` 替换队列，丢弃尾批次、基线和待提交的缺口。首帧只建立基线，后续差值记入后一个样本所在的小时。断流、内核换代、计数回退、时间倒退和队列丢帧会重建相应基线并记录缺口。单向计数归零时，该方向从下一次正值重新建立基线，另一方向继续累计。连续样本超过 60 秒时，仍可确认的同代增量计入总量，同时标记采样缺口。默认批次只包含总量和缺口计数，独立于活动页的会话统计。

#### 按授权采集用量明细

`UsageSubscription::set_details` 分别控制进程名和域名，默认均关闭。两个维度复用同一连接流和总量批次，仅汇总可归因的连接增量。每个维度每帧和每批最多保留 64 个名称，超额、缺失和不合规的名称合并到其他。进程只接受文件名，域名只接受 ASCII DNS 名，最多 253 个 UTF-8 字节。队列排除路径、URL、IP 地址及连接 ID。两个维度独立展示，不相加。短连接等未观测到的用量可能使明细小于内核总量。

切换授权前可用 `flush_detailed()` 取回尾批次。切换保留累计计数基线，丢弃未提交的旧明细，第一帧只计总量。清空会替换队列和全部基线，同时保留授权。换代、断流、时钟回退或丢帧后重新建立基线。只对连续样本和可确认在采样区间内新建的连接归因。某方向的连接增量之和超过内核增量时，该方向暂不归因。

#### 限定连接集合的断开操作

运行时按内核启停和进程身份变化递增代次，连接帧及其暂停副本保留采集代次。确认框冻结匹配的连接 ID 与启动时间。Mihomo 客户端保留请求路径中 UUID 的连字符，避免内核将转义后的 ID 视为另一条连接并在未断开时返回 HTTP 204。核心在同一代次复核仍活动的连接，单批最多并发 4 个按 ID 断开请求，禁止回退为全部断开。代次失效时停止发出请求，协调器仅从同一代次的当前列表剔除成功且身份一致的连接。分流详情取自原连接，避免用当前规则表推断历史来源。

#### 本机用量历史

`ConfigManager::open_usage_store` 按需打开数据根目录下的 `usage.db`。常规配置启动不访问该库，备份、同步和诊断均排除该文件。单个后台写入者按 UTC 观测时间提交汇总后的字节增量和缺口次数，库中不接收连接明细。每批数据携带清空令牌、会话 ID、内核代次和批次序号。SQLite 在同一事务内完成去重、小时合计和每日合计。清空时同步更换令牌并删除合计与去重记录，已排队的旧批次无法重新写入。

保留范围为含当前时段在内的 168 个 UTC 小时和 90 个 UTC 日，去重记录与每日合计同时过期。打开和写入时单向推进保留边界。查询按左闭右开的 Unix 时间范围筛选时段起点。调用方提供时钟、转换显示时区并呈现记录缺口。数据库文件上限为 100 MiB，写入失败时整批回滚。

#### 进程与域名用量汇总

用量库 v2 增加可选的分类汇总表。打开 v1 时在事务中升级，保留合计、去重记录和清空令牌，历史分类数据初始为空。旧版拒绝打开 v2，避免清空时遗留标签。仅记录总量的接口继续可用。

经授权的批次可附带进程文件名和 ASCII DNS 名，每个标签最多 253 个 UTF-8 字节。存储层拒绝路径、URL、IP 地址和控制字符，错误信息省略标签原文。每个 UTC 时段按维度独立保留前 64 个不同名称，缺失和超限的名称归入「其他」。进程与域名数据存在重叠，各自独立查询，内核总量只使用原始计数器。批次去重和各时段写入在同一事务中完成。分类数据随对应合计一起过期和清空，共用 100 MiB 的数据库上限。

#### 用量记录

记录默认关闭，开启时只记录总量。记录期间可分别授权进程名和域名，选择仅存本机并随重启恢复。暂停会撤销两项授权并保留历史，暂停后仍可明确查询细分。每个维度独立统计能观测到的连接增量，可能与内核总量不同。总量查询和导出均不含标签。

独立写入线程持有连接遥测租约，每分钟以及查询、暂停和退出时提交。首次采样只设基线。写入失败保留最多 120 个批次，重试沿用原批次号，超出容量按缺口记录。暂停释放租约并保留已有记录。清空轮换存储令牌并重置采集基线。未开启且无历史库时查询返回空结果。

### 5.4 特权守护进程与安全 IPC (`verve-service` & `verve-protocol`)

特权服务保持**零业务逻辑、极简长期稳定**：

```mermaid
sequenceDiagram
    participant App as verve-app (普通用户)
    participant Svc as verve-service (SYSTEM / root)
    participant Core as mihomo 内核进程

    App->>Svc: 连接 Named Pipe / UDS
    Note over App: 校验管道服务端即 SCM 登记的服务进程
    Note over Svc: 管道 DACL 仅含 SYSTEM、Administrators 与所有者 SID<br/>校验对端令牌 (ImpersonateNamedPipeClient / SO_PEERCRED)
    App->>Svc: Handshake { client_proto_ver: 1 }
    Svc-->>App: HandshakeAck { server_proto_ver, service_version, capabilities, policy, running_pid }
    App->>Svc: StageRuntime { config_path, work_dir } (热重载暂存)
    Svc-->>App: RuntimeStaged { config_path, work_dir }
    App->>Svc: StartKernel { kernel_id, config_path, work_dir, ctrl_pipe }
    Note over Svc: 1. 校验受信任目录并拒绝符号链接<br/>2. 复制二进制至受保护内核目录，对副本计算哈希并核对 SHA-256 钉选<br/>3. 暂存配置与白名单非可执行资产至服务私有运行目录<br/>4. 绑定 OS 防僵尸生命周期并清理遗留孤儿 PID
    Svc->>Core: spawn(runtime_dir/kernel/mihomo, -d runtime_dir, -f staged_config, -ext-ctl-pipe ctrl_pipe)，使用清空后的环境变量
    Svc-->>App: KernelStarted { pid, ctrl_pipe }
    App-->>Core: 后续业务控制与遥测直连 Mihomo Control Pipe
```

- **Windows SCM 服务注册与 NSIS 事务化升级**：`verve-protocol`、`verve-service` 与 NSIS 安装脚本（`verve.nsi`）统一使用服务名 `verve-service`（显示名 `"Verve Privileged Service"`）。原生 `windows-service` `--install` / `--uninstall` 将服务二进制部署至受保护目录 `%ProgramData%\Verve\service\verve-service.exe`，记录所有者 SID（`--owner`；安装包触发的重装未传 `--owner` 时沿用已注册服务的所有者），配置 `AutoStart`、声明 `nsi`（Network Store Interface）服务依赖与 SCM 故障恢复（`5s/10s/30s`），为受保护内核快照管理 Windows 防火墙入站规则，Named Pipe 绑定成功后才向 SCM 上报 `ServiceState::Running`，接受 `SERVICE_CONTROL_PRESHUTDOWN` 并设置 `20s` 预关机超时，确保系统关机前停止内核（恢复 Wintun 路由与 DNS），刚卸载的旧服务仍处于 `ERROR_SERVICE_MARKED_FOR_DELETE` 时重试创建服务，并写入持久化轮转日志（`%ProgramData%\Verve\logs\verve-service.log` / `--log-file`）。`--install` 同时支持可选的 `--no-start` 标志（其他模式一律拒绝），仅更新暂存二进制与系统服务配置而不启动服务（Windows 下保留既有非禁用的启动类型，如 `OnDemand`）。提权安装只执行与 `verve-app` 同目录的 `verve-service` 可执行文件，不搜索 `PATH`。升级阶段，`verve.nsi` 采用两阶段 `.new` / `.old` 文件事务（先将全部核心二进制与 GeoData 完整解包为 `.new`，再将既有文件备份为 `.old` 并将 `.new` 切换为正式文件，全部提交成功后才统一清理 `.old`）：中途任意写入或重命名失败均按逆序完整回滚 `.old` 恢复原文件并清理 `.new`，若升级前服务在运行则恢复启动原服务，并经 `LaunchVerveAsUser` 重新拉起恢复后的旧版 `verve-app.exe`（绝不将用户丢在断网状态）；升级成功且检测到服务已注册且未被禁用时，原先运行中的服务执行 `--install --trusted-dir "$INSTDIR"`，原先已停止的服务执行 `--install --no-start --trusted-dir "$INSTDIR"`（杜绝残留旧服务二进制，且绝不强启已停止或已禁用的服务）。
- **单一协议版本与服务私有运行时隔离**：`verve-protocol` 只有一个契约 `PROTOCOL_VERSION = 1`，按严格相等协商（见 `crates/verve-protocol/CONTRACT_V1.md`）。`Handshake` / `Error` 的判别值保持冻结，今后任何版本不匹配都会干净地返回 `UnsupportedVersion`。`StageRuntime` → `RuntimeStaged` 支持热重载。`HandshakeAck` 携带 `service_version`、`feature_flags` 与 `ServicePolicySummary`，`KernelServiceStatus` 携带 `last_exit_reason`、`restart_count` 与 `staged_config_path`。`verve-service` 只把 `active.yaml` 及白名单非可执行资产（`.mmdb`、`.metadb`、`.dat`、`.yaml`、`.yml`、`.txt`、`.mrs`、`.list`、`.json`、`.crt`、`.pem` 及 `providers/`、`ruleset/`）暂存到受保护的 `%ProgramData%\Verve\service-runtime`（Unix 为 `/var/lib/verve/runtime`），并拦截符号链接/重解析点以及 `.dll`/`.exe`/`.sys` 投递。暂存的每个名称都必须是单个安全路径段（不含分隔符、`:` 数据流、`.`/`..`、结尾的点或空格，也不能是 `CON`/`NUL` 等 DOS 设备名），因此暂存文件只能落在目标目录的直接子级。
- **清理内核环境变量并固定控制器地址**：内核从空环境启动，只加入固定白名单：Windows 为 `SystemRoot`、`SystemDrive`、`windir`、`ProgramData`、`ALLUSERSPROFILE`、`ComSpec`、`PATHEXT`，由 `System32`、Windows 目录与 `System32\Wbem` 组成的 `PATH`，以及指向 `<runtime_dir>\tmp` 的 `TEMP`/`TMP`；Unix 为固定的系统 `PATH` 与 `TMPDIR`。Mihomo 视为覆盖项的变量（`SAFE_PATHS`、`CLASH_*`、代理变量）因此不会被继承，暂存 YAML 能访问的文件也被限制在运行时目录内。控制器地址由命令行参数固定，在进程整个生命周期内优先于暂存 YAML：Windows 传入 `-ext-ctl-pipe <ctrl_pipe>`，并额外传入 `-ext-ctl-unix <runtime_dir>\ctl.sock`（Mihomo 在 Windows 上同样会绑定 `external-controller-unix`，且删除该路径前不做 `SAFE_PATHS` 检查）；Unix 传入 `-ext-ctl-unix <ctrl_socket>`。服务只接受 Verve 内核命名空间内的控制器地址：Windows 为 `\\.\pipe\verve-mihomo-<slug>`；Unix 为不含 `.`/`..` 的绝对路径 `verve-mihomo-<slug>.sock`，若该路径已存在则必须是 socket。
- **受保护内核快照（消除先检查后使用竞争）**：服务从不直接执行调用方提供的 `bin_path`。路径校验（位于受信任目录、不是符号链接或重解析点、用户可写位置必须钉选 SHA-256）通过后，服务把二进制复制到只有 SYSTEM/root 与 Administrators 可写的 `<runtime_dir>/kernel/mihomo[.exe]`，对实际写入的字节计算哈希并与钉选值比对。只有这份已验证的副本会被启动，`current_dir` 也位于受保护内核目录，因此替换源文件或投放 `wintun.dll` 都无法以 SYSTEM 身份运行。重启时先完成快照与校验再停止旧进程，二进制被拒时当前内核保持在线。
- **仅限所有者的 Named Pipe SDDL、对端鉴权与韧性 IPC 循环**：服务管道 DACL 为 `D:P(D;;GA;;;NU)(A;;GA;;;SY)(A;;GA;;;BA)(A;;0x0012019b;;;<owner>)`。其中没有 Authenticated Users ACE，所有者的掩码也不含 `FILE_CREATE_PIPE_INSTANCE`，所有者无法抢注管道。随后 `ImpersonateNamedPipeClient` + `OpenThreadToken` 只放行 SYSTEM、所有者、服务自身账户或启用了 Administrators 组的令牌，并拒绝 AppContainer。未记录所有者时，服务只放行 SYSTEM 与管理员。Mihomo 控制管道使用同样仅限所有者的 `LISTEN_NAMEDPIPE_SDDL`。客户端会校验管道服务端是 SCM 登记的 `verve-service` 进程（或以客户端自身用户运行），从而避免连上被抢注的管道。Unix Socket 权限为 `0600`，属主改为所有者 uid，并通过 `SO_PEERCRED` / `LOCAL_PEERCRED` 校验。Accept 循环遇到瞬态错误时有界退避重建而不退出，变更类指令必须先完成 `Handshake`，并执行连接级超时与 `ReadStderrTail` 负载上限（`<= 48 KiB`）。
- **优雅停止、防僵尸与孤儿清理**：直连与服务托管均先尝试优雅退出再强制终止（Windows `CTRL_BREAK_EVENT` `2.5s` → `TerminateProcess` + `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`；Unix `SIGTERM` `3s` → `SIGKILL` + `setpgid`、`umask 077`，Linux 另设 `PR_SET_PDEATHSIG` 并复查父进程），确保 Mihomo 完整清理 Wintun 网卡与 DNS 状态；启动时通过 `runtime_pid.json` 身份校验清理异常崩溃遗留的孤儿 `mihomo` 进程。
- **升级友好的二进制信任、安装回执与 Linux 免常驻路径**：`verve-core` 与 `verve-service` 在 Windows 上统一使用完全一致的受保护安装目录白名单（`%ProgramFiles%`、`%ProgramFiles(x86)%`、`%ProgramW6432%`、`%ProgramData%\Verve`）。位于该白名单内的内核通过 `--trusted-dir` 放行而无需 `--allow-sha256` 钉选，每次启动均重新复制，应用与 Mihomo 升级无需改动服务即可生效。白名单之外的路径（含 `D:\Apps\Verve` 等自定义盘符与便携目录）在两端一致判定为用户可写并必须钉选 `--allow-sha256`；应用只信任解析出的 Mihomo 二进制所在目录，从不整体信任配置根目录。服务安装成功后，`verve-core` 在 `state.db` 的 `kv_meta` 表写入键 `"service:receipt"` 的有界诊断 JSON 回执（`service_version`、`kernel_path`、`kernel_sha256`、`trusted_dirs`；卸载时清理，且 `verve-service` 永不读取或信任该回执），从而在启动内核前即可将策略漂移精准归类为 5 种 `ServiceDriftReason`（`VersionMismatch`、`BinaryOutsideTrustedDirs`、`UnpinnedUserWritableBinary`、`KernelDigestChanged`、`OwnerSidMismatch`）。Linux 下 `verve_sys::check_tun_capability` 通过 `getcap` 检测 `cap_net_admin,cap_net_bind_service+ep`，支持免常驻守护进程启用 TUN。

### 5.5 网络接管、自愈与系统集成 (`verve-sys`)

- **三平台模块目录（`verve-sys/src/platform/{windows,macos,linux}/`）**：将 `tray`、`hotkey`、`instance`、`netinfo`、`power_net`、`shell_open` 与 `elevation` 的平台实现完全收敛在 `platform/` 子树中，对外暴露统一 Trait 与 `PlatformCapabilities::current()`。
- UWP 诊断仅在打开抽屉、刷新或确认更改时运行。后台线程读取 Windows 网络隔离 API 和当前系统代理，检查本地固定代理端口。以容器 SID 为标识，写入前重新校验目标、权限状态与代理条件，通过系统目录的 `CheckNetIsolation.exe` 调整单项并回读。应用清单不持久化。
- Windows 的 `local.toml` 可选项 `system_proxy_pac_url` 指向外部 HTTP(S) 脚本，缺省为固定代理。地址不参与同步或诊断导出。接管时仅启用指定模式，PAC 模式关闭手动代理和自动检测。守卫比对 LAN 与活动拨号连接。切换保留首次接管前的快照，关闭、退出或崩溃恢复时只还原仍由 Verve 接管的设置。
- **原生 WinINET `PerConnectionOption` + RAS 代理与 DNS 缓存刷新**：Windows 系统代理接管采用原生 WinINET `InternetQueryOptionW` / `InternetSetOptionW`（`INTERNET_PER_CONN_OPTION_LISTW`），同时覆盖默认 LAN 与活跃 RAS/拨号/VPN 连接并广播 `INTERNET_OPTION_SETTINGS_CHANGED` + `INTERNET_OPTION_REFRESH`；完整保留接管前 PAC/AutoDetect/代理快照与崩溃恢复标记，自动合并 OS 默认绕过列表（`use_default_bypass`）并按平台语法规范化绕过条目（Windows 下为裸 IPv6 加方括号、将 IPv4 CIDR 精确展开为八位组通配符如 `192.168.*`，2000 UTF-16 码元上限采用双层配额分配：249 码元核心默认［RFC1918、`169.254.*`、`*.local`/`*.lan`/`*.internal`/`*.home.arpa`/`*.localdomain`］→ 用户自定义 → 604 码元扩展默认［`100.64.0.0/10` CGNAT，空间不足时整体让步以保护长自定义列表］→ 末尾预留 `<local>`，默认总计 853/2000 码元且不加入 `[fe80::*]`；无法表达或超限被丢弃的条目经 `RuntimeSlice::sysproxy_bypass_dropped` 告警，避免整表因 os error 87 被拒），接管写入按连接一次性完成且失败时回滚到接管前状态、不残留接管标记，周期性检测代理、绕过与 PAC/AutoDetect 漂移（`sysproxy_guard_enabled`），并在 TUN/停止切换时调用 `flush_dns_cache()`（`DnsFlushResolverCache`）。
- **电源、网络、`SessionEnding` 与提权诊断**：`PowerNetMonitor` 通过隐藏顶层 Windows 消息窗口（`HWND`）监听 `WM_POWERBROADCAST`、`NotifyIpInterfaceChange` 与 `WM_QUERYENDSESSION`/`WM_ENDSESSION`，发射 `OsEvent::{WakeUp, NetworkChanged, SessionEnding}` 确保系统注销/关机前恢复 WinINET 代理；其中网络变更回调过滤回环、Wintun/VPN 隧道及 Hyper-V/WSL/Docker/蓝牙等虚拟辅助网卡，并在 800 ms 尾沿防抖后对比主物理出口指纹（活跃物理网卡 LUID、IPv4/网关与 IPv6 `/64` 前缀/网关），仅在主物理出口确实切换或断网重连时才发射 `OsEvent::NetworkChanged`；协调器对 `network_changed` 施加 5 秒恢复冷却，且唤醒/切网恢复保留 Mihomo Fake-IP 映射表（不自动清空 Fake-IP 缓存），并将 OS 级 DNS 刷新限定于系统唤醒、TUN 切换与内核停止场景；`SingleInstanceGuard` + `ActivationListener`（按用户与会话隔离的激活管道 `verve-activate-<slug>-<SID>-s<session>`，与会话级互斥体一致）转发
 `clash://` 与 `clash-verge://` 深链至主实例；UAC 提权通过 `--log-file` 捕获安装/卸载诊断日志并回传 UI。
- **富交互常驻托盘、防幽灵兜底与零提权开机自启**：Windows/macOS 使用 `tray-icon`（Windows 采用隐藏消息窗口防止关停死锁，并在登录瞬间 Explorer 任务栏未就绪时执行最多 5 次、累计约 5.75 秒的退避重试；macOS 严格在主线程操作），Linux 使用纯 D-Bus `ksni`（零 GTK 依赖）；支持动态「配置」与「出口节点」子菜单及「重启内核」快捷操作，关闭主窗口立即释放渲染资源。通过 `TrayBackend::is_native()` 区分原生托盘与 `HeadlessTrayBackend`，当静默启动且原生托盘彻底不可用时自动显示主窗口以防无头幽灵进程。开机自启坚持零 UAC 的 `HKCU\...\Run`（严禁引入提权计划任务），默认写入 `--autostart`（启用静默启动时追加 `--silent`），启动对账校验可执行路径与参数漂移，且在启动对账与切换静默启动时均尊重任务管理器 `StartupApproved\Run` 的用户禁用决定。

#### 本机网络标识

`verve-sys` 的 `NetworkIdentityBackend` 提供阻塞式只读查询，调用方在工作线程执行。Windows 后端复用网络变化监听的主物理出口筛选，按适配器 GUID 关联 Network List Manager 的已连接网络。只有出口明确且对应唯一的非零网络 ID 时才返回本机标识和接口类型。无出口、同优先级多出口、双栈出口不一致和系统读取失败分别按离线、歧义或不可用处理。读取结果不含 SSID、网络名、IP 或 MAC。网络 ID 仅供本机绑定，调试输出隐藏其值。

### 接管诊断快照

协调器在捕获诊断输入时同时读取持久化意图与运行时切片。预览和 system-info.json 共用同一份目标、回读、TUN 验证状态及服务版本。诊断仅记录结构化故障码、服务偏差和建议的恢复动作，不传递服务或内核原始错误。

### 订阅修订与中断恢复

`verve-config` 在 `state.db` 以附加表保存本机修订、来源摘要与定时更新暂停状态，沿用 v1。替换订阅原文前先提交旧原文与候选摘要，待提交数据不出现在列表中。协调器在文件写入与必要的内核应用成功后确认修订，在同一 SQLite 事务内轮转历史并清除旧 HTTP 验证器。内容相同和 304 不产生新修订。手动恢复走当前编译和内核校验，成功后暂停自动刷新，直至下一次成功手动刷新。

启动时先核对来源和磁盘上的候选摘要，再恢复未提交的原文并清除旧验证器。已在外部编辑过的文件不被覆盖。活动配置在启动或接管内核时按现有流程重新编译。仅修订编号、归档时间、大小和暂停状态投影到界面。历史原文与待提交记录留在本机，排除在备份、诊断与日志之外。

<a id="core-extension-contracts"></a>

### 5.6 归档恢复预检与提交

在 `coordinator/maintenance` 中，协调器统一分发命令，作为唯一写入者提交执行结果。活动与出口 IP 跟踪、偏好设置、服务模式切换、日志保留、更新和诊断分别由独立模块处理。备份模块应用本地快照与恢复后的设置。WebDAV 将传输任务和连接配置与调度持久化、指纹跟踪及重试决策分开。

本地和 WebDAV 加密归档共用一次性恢复候选。后台任务解密、校验、迁移并编译归档中的配置。核心将待写入的文件与本机同步域的内容指纹绑定，界面只读取变更摘要。单写者在提交前核对指纹、配置版本及预检编译所用的本机入站授权，变化时要求重新预览。确认只使用已审阅的内存候选，先保存本机安全快照，再通过既有回滚写入路径恢复。口令、归档原文和本机凭据不进入界面快照。 确认有效期为十分钟。写入期间，`backups/restore.pending` 指向恢复前的保护快照。启动时若标记仍在，先从快照还原再加载设置。

手动还原本机保护快照（含撤销恢复和还原导入前快照）在校验通过后复用同一标记，记录目标快照 ID 和设置、配置文件及覆写的内容指纹。轮转保留标记指向的快照。启动时若发现写入中断，先重新校验指纹，再完成还原。目标变化或重试失败时保留标记。写入出错时先回滚并逐项核对磁盘内容。设置、配置文件和覆写全部恢复原状后清除本次标记，回滚不完整时保留标记以便启动时重试。

#### 本机自动加密归档

由单写者在后台显式调用。归档仅包含可同步配置、所引用的配置文件及覆写，写入 `backups/automatic/`。手动导出禁止写入该托管目录。索引仅记录加密文件的元数据，按写入顺序保留最近十份。去重先核对上一份归档的密文摘要，再使用当前口令解密并按恢复规则校验，比较可同步内容指纹。新归档通过相同校验并原子落盘后才更新索引、轮转较早文件。口令不匹配时中止。轮转跳过未登记的手动备份、内容已改变的文件和链接。时钟回退或同秒写入不改变轮转顺序。

#### 本机备份计划

Windows 上的本机备份计划默认关闭。启用时先验证口令并完成一次备份，再持久化计划。间隔为 1 至 43,200 分钟。口令通过当前用户的 DPAPI 保护，密文和运行状态仅存本机状态库。关闭计划清除凭据，保留已有归档。协调器在启动及周期检查时执行到期任务，与 WebDAV 备份和恢复互斥。失败按分钟指数退避至计划间隔，手动重试跳过等待。启用计划后，协调器首次发现可同步设置、配置文件或覆写写入时，将下次检查提前至发现后 30 秒，到期后由空闲的维护轮询启动任务。后续编辑沿用这一时间，提前的检查时间写入本机状态库，重启后继续生效。配置管理器各副本共享进程内写入计数，备份期间的新写入留给下一轮检查。本机设置不计入，外部改动由定时检查覆盖。后台检查遵守失败退避。启用计划后，主动删除配置和保存编辑器内容前先由同一后台任务创建或复用加密检查点，相当于手动重试。协调器继续处理其他消息，仅在检查点校验成功、可同步写入计数未变且调用方仍在等待时提交修改。已有备份或恢复任务时拒绝本次编辑。状态返回最近可恢复时间、归档路径和失败类型。

### 导入分流差异

协调器在扫描工作线程复用编译器，传入当前运行设置、全局快捷规则、转换后的配置 Merge，以及当前或所选的导入全局 Merge。两种计算都排除脚本。界面只接收计数和变化标记。比较基于缓存 YAML 和声明式编译结果，不运行源客户端或下载提供方。

### FlClash 组合迁移

SQLite 扫描在缓存校验、去重后，用配置 ID 连接选择组引用。只转换来源齐全、顺序可保持且规则目标明确的组合。计划用来源端 ID 记录整份节点列表绑定。用户逐项选择，提交时将来源 ID 替换为本次导入生成的本地 ID，并用缓存重新组合校验。基础 YAML、来源和绑定与普通配置共享一次保存及失败清理。组合默认不激活。

### 本机网络与配置绑定

协调器按 Windows 本机网络 ID 保存显式选择，映射只写入本机状态库。查询结果仅用于本次绑定确认，保存前重新读取网络，拒绝过期确认。没有绑定时不进行后台查询。启动、唤醒及网络变化触发后台采样，连续两次确认同一网络后才执行切换。更新的事件、挂起和手动选择会使旧采样失效。离线、结果不明确或读取失败时保留当前配置。

手动激活在当前网络内优先。离开自动切换的网络时，仅在当前配置仍是自动选择且原配置仍存在时恢复。连续进入多个已绑定网络时保留第一次切换前的配置。删除目标时移除绑定。自动激活复用现有预检与重载流程。

## 6. 核心扩展契约

桌面端应用自定义 Mihomo 前，由 `verve-core` 在独立临时目录中运行合成配置，使用随机本地控制端点和直接进程监督器。结果只对应当次路径和文件摘要，提交前重新校验。适配器的静态能力声明和单次实测结果分开，探测不写入用户配置，不启用 TUN、代理端口或特权服务。临时目录隔离配置，程序仍具有当前用户权限。

```rust
// crates/verve-kernel: 内核协议抽象（首期实现: verve-kernel-mihomo；未来可扩展 sing-box 等）
pub trait ProxyKernel: Send + Sync + 'static {
    fn capabilities(&self) -> KernelCapabilities;
    fn validate_config(&self, path: &Path) -> impl Future<Output = Result<(), Vec<ConfigDiagnostic>>> + Send;
    fn reload_config(&self, path: &Path) -> impl Future<Output = Result<(), KernelError>> + Send;
    fn fetch_proxies(&self) -> impl Future<Output = Result<ProxyTopology, KernelError>> + Send;
    fn select_proxy(&self, group: &str, name: &str) -> impl Future<Output = Result<(), KernelError>> + Send;
    fn test_delay(&self, name: &str, url: &str, timeout: Duration) -> impl Future<Output = Result<u16, KernelError>> + Send;
    fn fetch_rules(&self) -> impl Future<Output = Result<RuleSnapshot, KernelError>> + Send;
    fn update_provider(&self, kind: ProviderKind, name: &str) -> impl Future<Output = Result<(), KernelError>> + Send;
    fn close_connection(&self, id: Option<&str>) -> impl Future<Output = Result<(), KernelError>> + Send;
    fn open_telemetry(&self, kind: TelemetryKind) -> impl Future<Output = Result<TelemetryStream, KernelError>> + Send;
}

// crates/verve-kernel: 进程托管策略（封闭枚举静态分发，零虚表）
pub enum KernelSupervisor {
    Direct(DirectProcessSupervisor),
    Service(DaemonIpcSupervisor),
}

// crates/verve-compiler: 可插拔编译阶段抽象
pub trait CompilerStage: Send + Sync {
    fn name(&self) -> &'static str;
    /// Merge / Script 阶段：失败时跳过，并检查被忽略的修改。
    fn is_override(&self) -> bool { false }
    fn needs_rollback_snapshot(&self, _ctx: &CompileContext) -> bool { true }
    fn apply(&self, ctx: &CompileContext, doc: &mut serde_json::Value) -> Result<Vec<StageLog>, CompileDiagnostic>;
}

// crates/verve-compiler: 脚本覆写引擎抽象（默认: 短生命周期 QuickJS 沙箱）
pub trait ScriptEngine: Send + Sync + 'static {
    fn eval_override(
        &self,
        script: &str,
        config: serde_json::Value,
        profile_name: &str,
        limits: SandboxLimits,
    ) -> Result<ScriptOutput, CompileDiagnostic>;
}

// crates/verve-sync: 可扩展备份后端抽象（本地加密归档 / WebDAV / 未来 S3 等）
pub trait BackupBackend: Send + Sync + 'static {
    fn list_snapshots(&self) -> impl Future<Output = Result<Vec<BackupMeta>, SyncError>> + Send;
    fn push_snapshot(&self, archive: &[u8], meta: &BackupMeta) -> impl Future<Output = Result<(), SyncError>> + Send;
    fn pull_snapshot(&self, id: &str) -> impl Future<Output = Result<Vec<u8>, SyncError>> + Send;
    fn delete_snapshot(&self, id: &str) -> impl Future<Output = Result<(), SyncError>> + Send;
}
```

<a id="ecosystem-reuse"></a>

## 7. 开源生态复用策略

| 能力域 | 复用的成熟开源 Crate | 项目自研薄层 |
| :--- | :--- | :--- |
| **UI 与 Material 3 体系** | `gpui` + `gpui-base` + `gpui-material` | `verve-ui-kit` 主题 Token、少量业务复合件与 Canvas 流量图 |
| **原生代码编辑器** | 抽取 `gpui-component` 基于 `gpui-base` 的 `Editor` 核心 + `ropey` + `tree-sitter`（YAML / JS） | `verve-editor`：M3 配色桥接、Mihomo 静态补全与编译诊断渲染 |
| **异步并发与切片共享** | `tokio` + `tokio-util` (`CancellationToken`) + `async-channel` + `arc-swap` | 分域 `Revision` 切片投影与 `TelemetryLease` RAII 租约 |
| **本地 IPC 与管道通信** | `tokio`（Named Pipe / UDS）+ `hyper` + `hyper-util` + `tokio-tungstenite` + `postcard` | 对端凭据鉴权、IPC 帧封装与 Named Pipe / UDS 传输适配 |
| **特权服务管理** | `service-manager` + `windows-service` | 极简 `verve-service` 白名单校验与防僵尸托管循环 |
| **系统代理与 OS 集成** | `tray-icon` / `ksni`、`auto-launch`、`single-instance`、`windows-sys` / `libc`（非 Windows 使用 `sysproxy`） | 原生 WinINET `PerConnectionOption` + RAS 代理与 DNS 缓存刷新、接管快照与异常自愈、安全 OS 打开/提权诊断、Win32 热键与电源/网络/`SessionEnding` 监听、统一 `TrayBackend`、`OsEvent` 归一化 |
| **配置与持久化** | `serde_yaml_ng` + `toml` + `rusqlite` (bundled WAL) + `tempfile` + `directories` | 双域配置 Schema、版本迁移与原子落盘 |
| **JS 覆写沙箱** | `rquickjs` (QuickJS-NG) | `ScriptEngine` 内存/超时沙箱隔离与日志捕获 |
| **订阅拉取与加密同步** | `reqwest`（HTTP / WebDAV）+ `quick-xml` + `argon2` + `aes-gcm` + `zip` | `BackupBackend` 实现与同步域加密归档 |
| **观测与多语言** | `tracing` + `tracing-subscriber` + `tracing-appender` + `rust-i18n` | 结构化诊断包导出与自动日志轮转清理 |

### 订阅预览事务

核心复用订阅路由和条件请求，在后台编译候选。预览不写配置、缓存验证器或运行状态。只向视图暴露摘要和不可复制的一次性候选，避免将原文放入快照。提交前校验来源、原文件、编译输入、活动配置和选择是否仍匹配。应用时不重复下载或执行脚本，运行中沿用内核校验、增量应用和失败回滚。

### 远程订阅的额外入站授权

远程来源的 `listeners` 与 `tunnels` 在解析后、全局覆写前检查。编译器将当前原文这两个字段的规范化摘要与编译上下文携带的本机授权比对。未授权或内容不一致时移除这两个来源字段并写入 `inbound-policy` 阶段警告，订阅原文、节点和其他配置保留。预览、试运行、激活、自动更新和启动共用同一检查。本地文件和用户覆写遵循现有规则。

定时更新在替换前比较远程候选和本地原文的入站摘要。新增或变化的入站未经本机授权时，按配置和来源持久暂停定时更新，丢弃候选，保留原文件、HTTP 校验值和运行配置。声明未变、全部移除或已经授权时正常更新。手动更新成功后恢复调度，更新本身不授予入站权限。
授权记录在本机 `state.db` 的 `kv_meta`，按配置 ID 关联 URL 摘要和入站摘要，排除于同步与备份。修改 URL 或删除配置时清除记录。首次升级只为现有活动远程配置保留与本机 `active.yaml` 一致的入站范围。授权提交时核对来源和入站内容，配置已变化则要求重新审阅。对正在运行的配置立即应用，失败时恢复原授权。
