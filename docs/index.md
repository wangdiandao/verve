# Documentation index

English | [中文](index.zh.md)

<a id="user-documentation"></a>

## User documentation

- [Installing Verve](user/install.md) compares the installer and the portable zip, and covers checksum verification, SmartScreen, silent install flags and uninstalling.
- [User guide](user/guide.md) walks through profiles and subscription formats, system proxy and TUN, overrides, settings, and where Verve keeps its files and logs.
- [FAQ and troubleshooting](user/faq.md) answers port conflicts, connectivity after a crash, subscription and TUN problems.

<a id="product-and-architecture"></a>

## Product and architecture

- [Product design and feature audit](design.md) records the complete legacy UI feature audit, triage decisions (`P0` / `P1` / `P2` / `Drop`), streamlined 5-page information architecture, and Material 3 desktop interaction guidelines.
- [System architecture](architecture.md) describes trust domains, Cargo Workspace DAG boundaries, feature-sliced UI modularization, backend subsystems, core extension traits, and ecosystem reuse.

<a id="development-and-releases"></a>

## Development and releases

- [Contributing](../CONTRIBUTING.md) describes issues, scope and architecture compliance, PR review, and upstream collaboration.
- [Development](development.md) describes branch conventions, module coding rules, testing tiers, build environments, and local verification checks.
- [Versioning and releases](release.md) defines the version policy, changelog rules, Windows installer packaging, and the release workflow.
- [Security policy](../SECURITY.md) explains how to report vulnerabilities privately.
