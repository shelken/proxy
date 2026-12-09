# Changelog

## [0.8.14](https://github.com/shelken/proxy/compare/v0.8.13...v0.8.14) - 2026-12-09

### Other

- *(postmortems)* harden automated guards and curate 001-014 ([#213](https://github.com/shelken/proxy/pull/213))

## [0.8.13](https://github.com/shelken/proxy/compare/v0.8.12...v0.8.13) - 2026-12-09

### Added

- *(sbtools)* support programmable 1024proxy templates via single credential URI ([#211](https://github.com/shelken/proxy/pull/211))

## [0.8.12](https://github.com/shelken/proxy/compare/v0.8.11...v0.8.12) - 2026-12-08

### Added

- *(sbtools)* make upstream timeout and log level configurable ([#207](https://github.com/shelken/proxy/pull/207))

## [0.8.11](https://github.com/shelken/proxy/compare/v0.8.10...v0.8.11) - 2026-12-07

### Other

- update Cargo.lock dependencies

## [0.8.10](https://github.com/shelken/proxy/compare/v0.8.9...v0.8.10) - 2026-12-07

### Other

- update Cargo.lock dependencies

## [0.8.9](https://github.com/shelken/proxy/compare/v0.8.8...v0.8.9) - 2026-12-07

### Fixed

- resolve audited issues in sbtools, rule sets, and test/sandbox scripts ([#202](https://github.com/shelken/proxy/pull/202))

## [0.8.8](https://github.com/shelken/proxy/compare/v0.8.7...v0.8.8) - 2026-12-02

### Added

- *(sbtools)* support full official protocol URI parameters and TLS public-key pinning ([#194](https://github.com/shelken/proxy/pull/194))

## [0.8.7](https://github.com/shelken/proxy/compare/v0.8.6...v0.8.7) - 2026-11-29

### Fixed

- *(sbtools)* 拆分 00-direct 反回环规则避免隐式 AND、补规则 lint 与 macOS Tailscale 进程直连 ([#191](https://github.com/shelken/proxy/pull/191))

## [0.8.6](https://github.com/shelken/proxy/compare/v0.8.5...v0.8.6) - 2026-11-24

### Fixed

- *(sbtools)* remove hardcoded template policy overrides and close server validation gaps ([#187](https://github.com/shelken/proxy/pull/187))
- *(sing-box)* 停用 urltest 断流、放宽测速周期并将国内直连 DNS 切为阿里 DoH ([#185](https://github.com/shelken/proxy/pull/185))

## [0.8.5](https://github.com/shelken/proxy/compare/v0.8.4...v0.8.5) - 2026-11-22

### Added

- *(sing-box)* 新增 socks 二跳节点支持、tr 分流及容器化沙箱重构 ([#184](https://github.com/shelken/proxy/pull/184))

### Other

- *(deps)* update dependency bun to v1.4.5 ([#181](https://github.com/shelken/proxy/pull/181))

## [0.8.4](https://github.com/shelken/proxy/compare/v0.8.3...v0.8.4) - 2026-11-08

### Fixed

- *(sbtools)* 上游超时返回 504/502，远程底模按 URL 缓存 ([#175](https://github.com/shelken/proxy/pull/175))

## [0.8.3](https://github.com/shelken/proxy/compare/v0.8.2...v0.8.3) - 2026-11-08

### Fixed

- *(sbtools)* endpoint 不再被当成无节点分组回退；server 日志带时间与失败原因 ([#170](https://github.com/shelken/proxy/pull/170))

## [0.8.2](https://github.com/shelken/proxy/compare/v0.8.1...v0.8.2) - 2026-11-07

### Fixed

- *(ci)* 修复 target 缓存污染导致旧 CPU 上 SIGILL，固定 runner 并精简流水线 ([#161](https://github.com/shelken/proxy/pull/161))

## [0.8.1](https://github.com/shelken/proxy/compare/v0.8.0...v0.8.1) - 2026-11-07

### Fixed

- *(deps)* 固定 ureq 为 3.4.2，并禁止 Renovate 升级 ([#159](https://github.com/shelken/proxy/pull/159))

## [0.8.0](https://github.com/shelken/proxy/compare/v0.7.4...v0.8.0) - 2026-11-06

### Added

- *(sing-box)* 固化 Loon 手写分流规则 ([#137](https://github.com/shelken/proxy/pull/137))

### Fixed

- *(sing-box)* 路由角色的 DNS 归属交给设备侧，53 端口交回路由规则 ([#151](https://github.com/shelken/proxy/pull/151))
- *(sbtools)* 按请求汇总未支持节点参数并修正 HTTP 验收 ([#140](https://github.com/shelken/proxy/pull/140))

### Other

- *(sbtools)* trace 报告改为结论行加因果链 ([#156](https://github.com/shelken/proxy/pull/156))
- *(scripts)* 同一件事收进一个 module，删除零使用字段 ([#155](https://github.com/shelken/proxy/pull/155))
- *(sbtools)* 假内核脚本遇到「文本文件忙」时重试，修复 CI 偶发失败
- *(sbtools)* 移除节点域名二次解析 ([#139](https://github.com/shelken/proxy/pull/139))
- *(sbtools)* 钉住同名 tag 不可覆盖的内核语义

## [0.7.4](https://github.com/shelken/proxy/compare/v0.7.3...v0.7.4) - 2026-10-23

### Added

- *(sing-box)* iOS 底模内嵌 Tailscale，MyProxy 先于国内直连豁免 ([#127](https://github.com/shelken/proxy/pull/127))

### Fixed

- *(sing-box)* 底模护栏补齐 iOS 废弃写法检查与共享断言变异 ([#128](https://github.com/shelken/proxy/pull/128))
- *(sbtools)* 订阅节点名撞上 iOS 底模的 endpoint 标签 `ts-ep` 时自动改名，避免内核报重复 tag 拒绝启动 ([#128](https://github.com/shelken/proxy/pull/128))
- *(sing-box)* 恢复广播与组播的 TUN 排除，修复沙箱 e2e 失败 ([#132](https://github.com/shelken/proxy/pull/132))
- *(sing-box)* iOS 底模同样排除组播与有限广播 ([#133](https://github.com/shelken/proxy/pull/133))
- *(deps)* 升级 rustls-webpki 与 webpki-roots 修复 2 项 RustSec 漏洞 ([#129](https://github.com/shelken/proxy/pull/129))

## [0.7.3](https://github.com/shelken/proxy/compare/v0.7.2...v0.7.3) - 2026-10-11

### Fixed

- *(crypto)* 适配 rand 0.10 与 aes-gcm 0.11 API
- *(crypto)* 适配 x25519-dalek v3 随机密钥生成 API
- *(deps)* update rust crate x25519-dalek to v3

### Other

- *(sbtools)* 替换 tiny_http 为 axum 并完成 ureq v3 全量迁移 ([#116](https://github.com/shelken/proxy/pull/116))
- *(deps)* 移除归档依赖 serde_yaml 并升级到 edition 2024

## [0.7.2](https://github.com/shelken/proxy/compare/v0.7.1...v0.7.2) - 2026-10-09

### Added

- *(sing-box)* 拆分 BT 直连规则为 torrent，新增 Download 分组承接 Mega ([#96](https://github.com/shelken/proxy/pull/96))

### Other

- *(sing-box)* 模块按服务切分，底模装配改用官方 merge ([#101](https://github.com/shelken/proxy/pull/101))

## [0.7.1](https://github.com/shelken/proxy/compare/v0.7.0...v0.7.1) - 2026-10-01

### Fixed

- *(sbtools)* 消除擅自改变命令行为的静默退化 ([#85](https://github.com/shelken/proxy/pull/85))

## [0.7.0](https://github.com/shelken/proxy/compare/v0.6.1...v0.7.0) - 2026-09-30

### Other

- 统一 sbtools 配置加载与 controller 决议

## [0.6.1](https://github.com/shelken/proxy/compare/v0.6.0...v0.6.1) - 2026-09-30

### Fixed

- *(config)* 配置的非回环 controller 显式拒绝并跳过摘要

### Other

- Merge pull request #78 from shelken/fix/config-controller-guard

## [0.6.0] - 2026-09-30

全仓改名 sb-sync → sbtools:二进制、镜像(ghcr.io/shelken/proxy/sbtools-server)与 CLI 名称同步更名。新增三个子命令:config(隐私化查看生效配置)、logs(实时日志跟踪)、trace(全链路探测,新增 live 归属/静态规则/dns 推演段)。mise(ubi/vmg 后端)用户需重装:二进制名已从 sb-sync 变为 sbtools,旧安装不会自动迁移。

## [0.5.5](https://github.com/shelken/proxy/compare/v0.5.4...v0.5.5) - 2026-09-29

### Added

- *(dns)* dns-proxy 出口改走 hk 测速组，装配器回退悬空 detour

### Fixed

- *(sb-sync)* lib 内 unwrap 被 clippy 拒绝，改 unwrap_or_default
- *(template)* 保留 HTTPS 记录并新增经代理兜底的加密 DoH

### Other

- *(assemble)* 在真实装配产物上验证策略组可达性与 tailscale 移除
- *(assemble)* 恢复策略组顺序断言并同步移除已删除的 tailscale 组
- *(template)* 移除无法证明SSH修复的结构断言并记录验证失误

## [0.5.4](https://github.com/shelken/proxy/compare/v0.5.3...v0.5.4) - 2026-09-29

### Fixed

- *(trace)* 无 id 的 DNS 判定按相邻 exchange 行回填，路由缺失按 exclude 分层
- *(trace)* 不丢无请求号的日志，采集窗口等到达拨号证据
- *(trace)* 报出站拨号解析路径，沙箱不再替换 local resolver
- *(trace)* 决策按请求号关联域名，fakeip 不计成功，失败分类并可检出控制面不可达
- *(sb-sync)* 策略组剔除后剪掉对它的悬空引用

### Other

- Merge pull request #56 from shelken/fix/trace-correctness
- *(rules)* 规则集 1024 改名为 1024proxy

## [0.5.3] - 2026-09-24

Cargo workspace 上移仓库根：修复 release-plz git_only 在子目录清单下找不到 Git 仓库的问题，自动版本 PR 恢复可用；CI 缓存键与发版校验路径同步

## [0.5.2] - 2026-09-24

恢复并增强 trace 子命令，通过内核 debug 日志流全链路探测 DNS/路由决策与链路

## [0.5.1] - 2026-09-24

统一版本真源：Cargo.toml 成为唯一版本来源，CI 只校验不改写；发布链路改为先校验、再构建三平台二进制与双架构镜像，全部通过后才公开带资产的 Release。

