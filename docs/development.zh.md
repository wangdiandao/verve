# 开发指南

[English](development.md) | 中文

<a id="contribution-workflow-and-branch-naming"></a>

## 贡献流程与分支命名

- Issue 提议、范围合规与评审要求见[贡献指南](../CONTRIBUTING.zh.md)。
- 从最新 `main` 创建分支，使用小写英文与连字符 `<类型>/<简短主题>`（如 `feat/config-compiler`、`fix/tun-dns-hijack`、`docs/architecture-update`），并在 PR 说明中关联对应 Issue。
- 前缀按改动目的选用：`feat/`、`fix/`、`docs/`、`test/`、`refactor/`、`ci/`、`chore/`、`release/`。

<a id="workspace-and-module-organization"></a>

## Workspace 与模块组织

Verve 通过多 Crate Workspace 强制单向依赖 DAG，完整拓扑见[系统架构](architecture.zh.md#3-workspace-模块划分与依赖拓扑)：

- **无头核心与适配层（`crates/verve-{protocol,config,kernel,kernel-mihomo,compiler,sys,sync,core}`）**：承载全部代理领域逻辑、持久化、配置编译、IPC 与系统集成，零 GPUI 依赖；其中 `verve-core` 按域拆分为 `src/coordinator/` 与 `src/commands/`，`verve-sys` 将平台实现隔离在 `src/platform/{windows,macos,linux}/`。
- **特权守护进程（`crates/verve-service`）**：仅依赖 `verve-protocol` 与 OS 原语（按 `src/platform/{windows,macos,linux}.rs` 分层），严禁引入配置解析、JS 引擎或业务逻辑。
- **UI 底座（`crates/verve-ui-kit`、`crates/verve-editor`）**：封装 `gpui-material` 主题/复合件与原生 YAML/JS 编辑器，不持有业务领域状态。
- **桌面主程序（`crates/verve-app`）**：严格采用 **Shell + 垂直功能切片** 结构（`shell/` + `features/{overview,proxies,profiles,activity,settings}/`）。Workspace DAG 与功能切片零交叉依赖约束由 `crates/verve-core/tests/workspace_dag.rs` 自动守护，所有 12 个 crate 统一继承根 `Cargo.toml` 的 `[workspace.lints.rustdoc]`（`broken_intra_doc_links = "deny"`）。

运行 `cargo test --locked -p verve-core --test workspace_dag` 检查锁定版本且启用全部特性的 Cargo 依赖图，覆盖构建和测试依赖。`features/` 内应显式导入共享工具。测试解析 Rust 路径与分组导入，禁止直接引用其他切片，也禁止通过通配符或别名整体导入 crate 根模块或功能模块。切片源码缺失或无法读取时检查失败。

<a id="coding-conventions"></a>

## 编码规范

- **文档先行**：从[文档索引](index.zh.md)定位当前规格。涉及架构、契约或用户可见行为变更时，在同一个 PR 中同步更新中英双语文档（`*.md` 与 `*.zh.md`）。
- **严守模块与切片边界**：
  - `verve-core` 及更底层 crate 保持 100% 无头可测。
  - 每个 UI 功能模块独占自身的 GPUI `Entity`、`TextFieldState`、`ScrollHandle` 及局部 `SideSheet`/确认视图；禁止向根窗口塞入跨页字段或维护全局弹窗大枚举。
  - 高频遥测流必须绑定由订阅视图持有的 RAII `TelemetryLease`，卸载或关窗时自动回收。
- **禁止纯假数据 UI 堆砌**：`verve-app` 中呈现的每个控件必须对应 `verve-core` 中真实存在的 `AppCommand` 与 `AppSnapshot` 分域切片。
- **原子落盘**：配置文件与编译产物写入统一经过同目录 `tempfile -> sync_all -> atomic rename`。
- **Schema 稳定约束（非必要不增加 schema 版本号）**：除非既有字段发生破坏性语义变更或必须改写存量数据，否则保持 `CURRENT_SYNCABLE_SCHEMA_VERSION`、`CURRENT_LOCAL_SCHEMA_VERSION` 与 `CURRENT_STATE_DB_SCHEMA_VERSION` 为 `1`。新增能力优先使用 `#[serde(default)]` 可选 TOML 字段（不使用 `deny_unknown_fields`）、在基线迁移与每次打开时的 `ensure_additive_tables()` 中同步执行的幂等 `CREATE TABLE IF NOT EXISTS` 表，或 `state.db` 的 `kv_meta` 命名空间键（单值不超过 4 KiB）；**禁止 `ALTER` 既有 SQLite 表**。注意降级限制：旧版本读取并重写 `settings.toml` 或 `local.toml` 时会丢弃它不认识的新字段。
- **Rust 工程约定**：收窄内部可见性（`pub(super)` / `pub(crate)`），库边界使用 `thiserror` 明确领域错误类型，优先静态分发与封闭枚举，避免无必要的动态虚表。

<a id="testing-conventions"></a>

## 测试规范

按需验证的行为选择最低有效测试层级：

| 层级 | 机制与位置 | 覆盖范围 |
| --- | --- | --- |
| 纯逻辑单元测试 | `crates/` 下的普通 `#[test]` | 双域配置序列化与版本迁移、YAML Merge 与 QuickJS 沙箱配额/超时、`verve-protocol` 帧编解码、环形缓冲区与纯格式化器。 |
| 无头核心集成测试 | `crates/verve-core/tests/` | 无需 GUI 窗口端到端验证 `AppCoordinator` 命令串行化、`CompilerPipeline` 预检与回滚、`TelemetryHub` 租约引用计数，以及基于 Mock `ProxyKernel` / `BackupBackend` 的编排流程。 |
| 无头 UI 集成测试 | 基于 `gpui_material::test` 的 `#[gpui::test]` | 功能切片渲染、`UiStore` 分域增量刷新、抽屉开关与焦点恢复、`verve-editor` 诊断与补全闭环。 |
| 桌面冒烟与系统集成 | 手工 / 平台环境验证 | 原生托盘（`tray-icon` / `ksni`）、关窗释放渲染资源与重开恢复、系统代理快照/异常自愈、`verve-service` 特权 TUN 接管及系统 IME 输入法行为。 |

测试编写约定：

- 不依赖 GPUI `App` / `Window` 时优先使用普通 `#[test]`。
- 同步更新 `en-US.yml` 与 `zh-CN.yml`，保持 YAML 键唯一、译文非空且两种语言的 `%{name}` 变量一致。原生托盘直接替换 `tray.omitted_items` 中的 `{count}`。运行 `cargo test --locked -p verve-app --test locale_contracts` 检查两份文件。
- 通过内存/Mock 版 `ProxyKernel`、`ScriptEngine`、`BackupBackend` 确定性验证失败回滚、任务取消与边界错误路径。
- 保持高信噪比，行为演进时及时清理过时测试夹具。

### 大代理组

在 GPUI 测试窗口用 `$env:VERVE_PROXY_SAMPLES=100; cargo test --locked -p verve-app --test proxies_feature proxies_large_group -- --nocapture` 测量万节点代理组。离线夹具分别测量搜索变更、延迟排序和无变化重绘，从执行视图操作到 `window.draw` 返回。耗时不含系统输入分派和显示器呈现。使用相同 Cargo 构建配置和机器负载对照中位数与 p95。

### Windows 客户端资源基线

使用同一台机器、同一套本地订阅和操作顺序，分别测量 Verve、FlClash、Clash Verge Rev 和 Clash Party 的发行版。每轮只运行一款客户端。记录机器、电源模式、内核版本和功能开关。分别测量窗口打开、托盘空闲及历史统计开启的工况，保持预热时间一致。用任务管理器的“详细信息”确认桌面主进程和单独运行的服务 PID。将示例参数换成本轮实际值，在 PowerShell 7 中运行。

```powershell
./scripts/measure-client.ps1 -Client 'Verve' -Version '0.8.0' -Kernel 'Mihomo 1.19.35' -Scenario 'tray' -ClientId 1234 -ServiceId 5678 -Intervals 900 |
    Export-Csv "$env:TEMP/verve-tray.csv" -NoTypeInformation -NoClobber
```

没有独立服务时省略 `-ServiceId`。脚本只读取 Windows 进程计数器。每秒采集一次，默认 30 个间隔，可用 `-IntervalMs` 调整。每个间隔分别输出客户端和服务树的合计值。显式指定的服务子树只计入服务。按同一 `Sample` 相加得到整体用量，工作集之和可能重复计入共享页。CPU 百分比以整机逻辑处理器数量和实际经过时间归一化。进程成员变化时保留内存和句柄快照，留空 CPU 并标记 `MembershipChanged`，避免把存量进程的累计 CPU 当成区间增量。采样间隔内启动并退出的进程不会出现在快照中。根进程退出或 PID 被复用会中止本轮。

`ElapsedMs` 是自首个快照以来的时间。操作耗时请独立记录，从发出操作开始，到窗口可交互、内核就绪或目标请求成功等预先选定的终点结束。对每组报告有效样本数、中位数和 p95，分开比较冷启动与热启动。

### 大型配置编译

使用 `cargo test --locked -p verve-compiler --test golden measure_profiles -- --ignored --nocapture` 分别测量严格编译与可跳过失败覆写的报告模式。离线负载包含 100、1,000 和 10,000 个节点，每组配置的规则数为节点数的十倍。每档先预热，`VERVE_SAMPLE_COUNT` 指定计时轮数（默认 3）。比较相同构建配置下各档的中位数和 p95。将 `VERVE_EXPORT_PROFILES` 设为新目录可同时导出输入与编译后的 YAML，跨版本比对输出时逐字节检查。

<a id="upstream-contributions"></a>

## 上游贡献

- 确认 `gpui-material`、`gpui-base`、GPUI 或 Mihomo 存在缺陷时，先基于当前锁定版本构造最小复现。
- 遵循对应上游仓库的贡献、测试与许可规则，保持补丁最小化。
- 在本地跟踪 Issue 中关联上游 Issue/PR，并记录临时适配逻辑的移除条件。

<a id="development-environment"></a>

## 开发环境

安装 [Rustup](https://rustup.rs/) 并与 `rust-toolchain.toml` 中锁定的工具链版本保持一致。

> 当前仅以 **Windows** 作为受支持的开发与桌面目标；macOS 与 Linux 支持在规划中。CI 另在 Ubuntu 与 macOS 上对无头 crate（`verve-{protocol,config,compiler,kernel,kernel-mihomo,sys,sync,core}` 与 `verve-service`）运行 Clippy，确保其非 Windows 代码路径持续可编译。

| 平台 | 支持状态 | 构建依赖 |
| --- | --- | --- |
| Windows 11 x64 | 受支持 | Visual Studio Build Tools（「使用 C++ 的桌面开发」工作负载，含 MSVC x64 与 Windows SDK）。 |
| macOS（Apple Silicon / x64） | 规划中 | Xcode 命令行工具。 |
| Linux（Ubuntu 24.04 x64） | 规划中 | 标准 Rust/C 编译工具链、GPUI 所需的 Wayland/X11 开发头文件，以及托盘/TUN 所需的 `dbus` / `libcap` 环境。 |

多个 Git worktree 并行开发时，在各自检出目录中使用 PowerShell 7 执行 `./scripts/cargo-worktree.ps1 test --locked --workspace`。构建、测试、Clippy 和 Rustdoc 都使用这个入口。脚本仅在命令运行期间将 `CARGO_TARGET_DIR` 和 `CARGO_BUILD_BUILD_DIR` 固定到当前检出目录下已忽略的 `target/`，覆盖终端继承的共享路径。每个工作区独立复用自己的增量产物和可执行文件，Cargo 仍共享注册表和 Git 下载缓存。退出相关进程后只清理该工作区的 `target/`，新任务使用新的工作区。

直接调用脚本时，给参数分隔符加引号以便 PowerShell 将它传给 Cargo，例如 `./scripts/cargo-worktree.ps1 clippy --locked --workspace '--' -D warnings`。通过新进程调用时可以直接使用分隔符，例如 `pwsh -NoProfile -File scripts/cargo-worktree.ps1 test --locked --workspace -- --include-ignored`。

<a id="safe-local-testing"></a>

### 本地测试与运行的隔离

- 运行测试或调试客户端时设置 `VERVE_DRY_RUN_SYSPROXY=1`，系统代理与开机自启改用内存后端，避免改写本机真实设置。
- 调试客户端时使用 `--data-dir <临时目录>`（或 `VERVE_DATA_DIR`），不要读写日常使用的数据目录。
- Debug 构建（`debug_assertions`，如 `cargo run -p verve-app`）与已安装的正式版相互隔离：默认数据目录为 `%LOCALAPPDATA%\Verve\Verve-dev\data`，单实例锁与激活管道使用 `io.github.wangdiandao.verve.dev`，Mihomo 控制管道为 `\\.\pipe\verve-mihomo-dev`。`verve-service` Windows 服务及其 `\\.\pipe\verve-service` 管道、`Verve` 开机自启项每台机器（或每个用户）只有一份，因此在已安装 Verve 的机器上，不要从 Debug 构建安装或修复服务，也不要在未设置 `VERVE_DRY_RUN_SYSPROXY=1` 时切换开机自启。
- 在 `verve-app.exe` 同目录放置空文件 `.portable` 可让任意构建进入便携模式（数据位于 `<程序目录>\data`）；`--data-dir` 与 `VERVE_DATA_DIR` 仍然优先。
- 不要在开发机上直接改写 WinINET 设置做实验：向不存在的连接名调用 `InternetSetOptionW` 会写入 LAN 设置。系统代理行为通过 `InMemorySystemProxyBackend` 验证。
- 禁止在 Windows 端口可用性探测或测试中对通配/局域网地址（`0.0.0.0`、`[::]`）调用 `listen()`（包括 `std::net::TcpListener::bind` 与 `tokio::net::TcpListener::bind`）：Windows Defender 防火墙会对非回环监听弹窗，导致正式版 `verve-app.exe` 与每次重编的测试二进制反复触发权限申请。端口预检统一使用 `probe_tcp_port_bindable`（仅调用 `socket2` `bind()` 而不 `listen()`，IPv6 启用 `only_v6(true)`，Windows 上结合 `GetExtendedTcpTable` 被动检测重叠监听），测试中的监听端口统一绑定回环地址（`127.0.0.1` / `[::1]`）。

<a id="mihomo-sidecar"></a>

## 锁定版本的 Mihomo 侧车

Verve 在 [`scripts/mihomo-sidecar.json`](../scripts/mihomo-sidecar.json) 中统一锁定官方 `MetaCubeX/mihomo` 发布版本、各平台产物（`x86_64` 平台采用 `amd64-v2` 构建，`aarch64` 平台采用 `arm64` 构建）与 SHA-256 校验和。本地运行桌面端前，先拉取并校验同目录侧车到 `target/debug`：

```powershell
# Windows (PowerShell)
./scripts/fetch-mihomo.ps1
# 指定输出目录或仅校验已有侧车版本
./scripts/fetch-mihomo.ps1 -OutDir target/release
./scripts/fetch-mihomo.ps1 -VerifyOnly
```

```sh
# macOS / Linux
./scripts/fetch-mihomo.sh
```

拉取脚本会在解压前严格校验下载归档的 SHA-256 摘要，原子落盘后通过 `mihomo -v` 验证版本。发布打包复用同一脚本并将 `mihomo.exe` / `mihomo` 与 `verve-app` 同目录打包作为内置侧车。运行时内核探测优先级为：（1）`local.mihomo_binary_path` 显式路径（可在 **设置 > 内核与覆写** 配置）、（2）`VERVE_MIHOMO_BIN` 环境变量、（3）当前可执行文件同目录的内置侧车、（4）系统 `PATH` 与平台默认安装路径。

检查或升级上游 Mihomo 版本：

```sh
# 仅检查 MetaCubeX/mihomo 是否有更新的稳定版本
python scripts/update-mihomo.py --check
# 下载各平台归档、校验 SHA-256，并同步更新 scripts/mihomo-sidecar.json、
# assets/THIRD-PARTY-LICENSES.txt 与 CHANGELOG.md
python scripts/update-mihomo.py
```

定时工作流 [`.github/workflows/mihomo-update.yml`](../.github/workflows/mihomo-update.yml) 每日自动执行（亦支持 `workflow_dispatch` 手动触发），在检测到新的稳定版 Mihomo 时自动更新上述文件并创建或更新 PR。若使用默认 `GITHUB_TOKEN` 创建 PR，需在仓库 **Settings → Actions → General** 中启用「Allow GitHub Actions to create and approve pull requests」。

<a id="windows-nsis-build"></a>

## Windows NSIS 安装包构建

Windows 安装包锁定为 **NSIS 3.x** 方案（[`packaging/windows/nsis/verve.nsi`](../packaging/windows/nsis/verve.nsi)），本地构建与打包校验命令如下：

```powershell
# 完整编译 Release 二进制、拉取锁定 Mihomo 侧车，构建 NSIS 安装包与便携版 zip 及 SHA-256 校验文件
./scripts/build-nsis-installer.ps1

# 仅执行负载暂存与侧车校验（未安装 makensis 时也可验证打包管线）
cargo build --locked -p verve-app -p verve-core -p verve-service
./scripts/tests/windows-maintenance.ps1
./scripts/build-nsis-installer.ps1 -SkipBuild -ReleaseDir target/debug -StageOnly
```

`verve.nsi` 对全部随附二进制与内置 GeoData 数据库采用两阶段 `.new` / `.old` 事务化升级（中途失败时按逆序回滚全部 `.old` 文件、恢复升级前运行中的 `verve-service`，并经 `LaunchVerveAsUser` 重新拉起旧版 `verve-app.exe`）；全部文件提交后，对已注册且未禁用的 `verve-service` 按原运行态分别执行 `--install --trusted-dir "$INSTDIR"`（原运行中）或 `--install --no-start --trusted-dir "$INSTDIR"`（原已停止）。

<a id="supply-chain-checks"></a>

## 供应链与第三方许可证声明

- CI 使用固定版本并经 SHA-256 校验的 cargo-deny 运行 `cargo deny --locked check`，执行 [`deny.toml`](../deny.toml) 策略：RustSec 安全公告与已撤回（yanked）的 crate 直接失败；禁止 `openssl-sys` / `native-tls`（TLS 统一使用 rustls）；只允许 crates.io 来源；所有许可证必须在与 GPL-3.0-or-later 兼容的白名单内。发现问题优先升级依赖；确实无法升级时，添加附带书面理由的 `ignore` / 例外条目。独立的 `fuzz/` 工作区有自己的 `Cargo.lock`，通过 `cargo deny --locked --manifest-path fuzz/Cargo.toml check advisories bans sources` 检查；它不会随产品分发，因此不受许可证白名单与下文第三方声明约束。
- zbus 5 系列的最低版本为 5.19.2，仅允许由 Linux GPUI 的 AccessKit、AT-SPI 和 ashpd 引入。zbus 6 系列从 6.10.0 起使用，zvariant 从 5.15.2 起使用。CI 检查 Windows、macOS 和 Linux 无头依赖树，排除 zbus 5。
- [`assets/THIRD-PARTY-LICENSES.txt`](../assets/THIRD-PARTY-LICENSES.txt) 列出链接进发布的 Windows 二进制（`verve-app`、`verve-service`）的全部 crate 及其许可证正文，并说明随附的 Mihomo 可执行文件。安装包与便携版 zip 都会把它与 `LICENSE` 一起分发。`Cargo.lock` 变化时需要重新生成，文件过期时 CI 会失败：

```powershell
python scripts/third-party-licenses.py          # 重新生成
python scripts/third-party-licenses.py --check  # 校验（CI）
```

  包内不含许可证正文的 crate 会附上 [`scripts/licenses/`](../scripts/licenses/) 中的 SPDX 标准文本；需要新增时脚本会提示缺少的文件。

<a id="local-checks"></a>

## 本地检查

Windows CI 仅在 PR 差异非空且只涉及 `docs/` 下的 Markdown、根目录常规文档与许可证或 GitHub Issue 和 PR 模板时跳过 Rust 检查。重命名同时检查原路径和新路径。资源、crate 内 Markdown、未知路径、主分支推送和手动运行均执行完整 Rust 检查。PR 差异读取失败时终止任务。运行 `pwsh -File scripts/tests/ci-changes.ps1` 可在本地验证判定逻辑。

提交或更新 PR 前，按改动范围运行检查：

```powershell
git diff --check origin/main
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
$env:RUSTDOCFLAGS = '-D warnings'; cargo doc --locked --workspace --no-deps --all-features
cargo test --locked --workspace --all-features
# 依赖有变化时
cargo deny --locked check
python scripts/third-party-licenses.py --check
```

后端迭代期间的定向无头测试：

```powershell
cargo test --locked -p verve-config -p verve-compiler -p verve-core
```

<a id="fuzzing"></a>

## 模糊测试

`fuzz/` 是独立的 [cargo-fuzz](https://github.com/rust-fuzz/cargo-fuzz) 工作区（不属于主工作区，有自己的 `Cargo.lock`），覆盖特权服务的信任边界：

| 目标 | 模糊测试对象 | 不变量 |
| --- | --- | --- |
| `ipc_frame` | `verve-protocol` 对 `IpcRequest` 与 `IpcResponse` 的帧头/负载解码 | 不会 panic 或过量分配；解码出的消息经编码再解码后不变。 |
| `runtime_staging` | `verve-service` 的暂存名称与控制器地址校验（`crates/verve-service/src/path_guard.rs`，通过 `#[path]` 编译进目标） | 通过校验的名称是运行时目录下的单个直接子路径段；暂存配置名始终是安全的 `.yaml`/`.yml`；通过校验的地址限定在 `verve-mihomo-*` 命名空间内。 |
| `backup_archive` | `verve-sync` 解密后的备份 ZIP 解析（`verve_sync::fuzzing`，由 `fuzzing` feature 开启） | 不会 panic 且遵守大小上限；通过校验的 `profiles/` / `overrides/` 名称不会越出所在目录。 |

`path_guard.rs` 必须只依赖 `std`，以便模糊测试目标直接引入。使用 nightly 工具链与 cargo-fuzz `0.13.2` 在本地运行：

```sh
cargo install cargo-fuzz --version 0.13.2 --locked
cd fuzz
cargo +nightly fuzz run ipc_frame -- -max_total_time=60
cargo +nightly fuzz run runtime_staging -- -max_total_time=60
cargo +nightly fuzz run backup_archive -- -max_total_time=60 -dict=backup_archive.dict
```

在 Windows 上，AddressSanitizer 需要把 MSVC 工具集中的 `clang_rt.asan_dynamic-x86_64.dll`（位于 `VC\Tools\MSVC\<version>\bin\Hostx64\x64`）加入 `PATH`。`Fuzz` 工作流（`.github/workflows/fuzz.yml`）每周在 Linux 上对每个目标运行 20 分钟并缓存语料，在改动了被测代码的 PR 上运行 60 秒冒烟测试，并把导致崩溃的输入上传为构件。使用 `cargo +nightly fuzz run <target> <artifact>` 复现崩溃。结束后删除 `fuzz/target`、`fuzz/corpus` 与 `fuzz/artifacts`（均已忽略）。
