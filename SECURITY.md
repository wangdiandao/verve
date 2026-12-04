# Security policy / 安全策略

## Supported versions / 受支持版本

Only the latest release receives security fixes.
仅最新发布版本会获得安全修复。

## Reporting a vulnerability / 报告漏洞

Please **do not** open a public issue for security problems. Report them privately through [GitHub Security Advisories](https://github.com/wangdiandao/verve/security/advisories/new) and include:

- affected version and Windows version;
- the component involved (desktop app, `verve-service` privileged service, installer or updater);
- steps to reproduce and the impact you observed.

You will receive an acknowledgement within a few days. Fixes are released as soon as practical and credited in the changelog unless you prefer otherwise.

请**不要**通过公开 Issue 报告安全问题，而是通过 [GitHub Security Advisories](https://github.com/wangdiandao/verve/security/advisories/new) 私下提交，并附上受影响的版本与 Windows 版本、涉及组件（桌面客户端、`verve-service` 特权服务、安装包或更新器）、复现步骤与实际影响。我们会在数日内回复，修复发布后会在变更日志中致谢（除非你希望匿名）。

## Scope / 范围

Particularly relevant: privilege escalation through `verve-service` or its named pipe, installer/updater integrity, leaking subscription URLs or credentials, and system proxy changes that persist after Verve exits. Vulnerabilities in the Mihomo kernel itself should be reported to [MetaCubeX/mihomo](https://github.com/MetaCubeX/mihomo).

重点关注：通过 `verve-service` 或其命名管道的提权、安装包与更新器完整性、订阅链接或凭据泄露，以及 Verve 退出后仍残留的系统代理修改。Mihomo 内核本身的漏洞请报告至 [MetaCubeX/mihomo](https://github.com/MetaCubeX/mihomo)。
