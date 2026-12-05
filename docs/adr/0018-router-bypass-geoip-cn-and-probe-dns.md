# 旁路由内核直通国内真实 IP 并为测速域返回真实地址

**日期**：2026-12-06

路由器底模在 `tun` 入站增加 `route_exclude_address_set: [geoip-cn]`，同时在路由器 DNS 规则前置公开测速域 `ip.zstaticcdn.com` 指向 `dns-direct-cn`。局域网设备与旁路由本机的国内真实 IP 流量（含三网 TCP 延迟探测）在内核层直接转发给主路由，绕过透明代理本地握手，同时保持其余域名按 ADR-0017 走 FakeIP 与域名分流

## Context

- `tun` 配合 `auto_redirect` 属于 L4 透明代理：进入 sing-box 的 TCP 连接会先在旁路由本地完成三次握手（回 `SYN-ACK`），再由出站拨号远端。以 TCP 建连计时测量延迟的探针因此只能测到局域网握手耗时（1–7ms），无法反映真实公网 RTT
- sing-box 1.14 的 L3 转发不支持 `direct` 出站的 TCP 连接，无法靠路由出站消除本地握手
- 内核层绕过要求连接携带真实公网目的 IP。客户端若向 FakeIP（`198.18.0.0/15`）建连，绕过 sing-box 后发往主路由会落入黑洞
- ADR-0017 明确 DNS 层只按解析需求决定真实 IP 或 FakeIP，不按路由直连清单（如整个 `MyDirect` 或 `cn` 后缀）返回真实 IP，以保证需走代理的 `.cn` 域名仍能被路由层按域名匹配

## Decision

1. 在 `config/sing-box/platforms/router.yaml` 的 `tun-in` 增加 `route_exclude_address_set: [geoip-cn]`，复用 `settings.yaml` 已声明的 `geoip-cn` 规则集（同时包含国内 IPv4 与 IPv6 CIDR），在 `auto_redirect` 预匹配阶段由内核直接放行。该项不加入 Mac 与 iOS 底模：Apple 图形客户端无 `auto_redirect`，无法承载由数千条 CIDR 展开的系统排除路由（sing-box 官方文档明确不支持）
2. 在 `config/sing-box/platforms/router.yaml` 的 `dns.rules` 最前面增加 `{ domain_suffix: [ip.zstaticcdn.com], server: dns-direct-cn }`。端到端延迟探测需要真实目的 IP，属于 ADR-0017 界定的「解析需求」，仅收敛到公开测速域且只写入路由器底模，不影响 Mac / iOS 底模
3. 在 `config/sing-box/tests/router-template.test.ts` 补齐两项结构契约断言，锁定 `route_exclude_address_set` 引用完整性与测速域排在 FakeIP 之前

## Considered Options

- **固定测速节点 `/32` 写入 `route_exclude_address`**：把具体探针 IP 硬编码进底模，上游节点变更即失效，且耦合过重
- **改用 ICMP 探测并提权（或 patch 探针改非特权 ICMP）**：扩大宿主权限面或增加自维护二进制成本，上游默认联通与移动测速节点屏蔽 ICMP，且对 FakeIP 仍 100% 丢包
- **路由表 `action: bypass` 放行**：TCP 预匹配遇 `sniff` 即停，规则次序脆弱；放行国内 IP 段不如 `tun` 原生 `route_exclude_address_set` 语义直接

## Consequences

- 旁路由本机与局域网设备对国内真实 IP（含双栈测速节点的 IPv4 与 IPv6）均在内核层直通主路由，TCP 探测恢复真实端到端 RTT，并降低旁路由用户态转发开销
- 需走代理的 `.cn` 域名仍从 DNS 取得 FakeIP，不会命中 `geoip-cn`，继续进入 sing-box 按域名分流，ADR-0017 的收益保持不变
- `clash_mode: global` 下，经域名访问的目标因使用 FakeIP 仍走全局代理，直接连接裸国内 IP 会跳过代理
- 内核层预匹配排除依赖 Linux 内核启用 `nfnetlink_queue`，单臂拓扑下依赖旁路由放行非对称转发流量
- 回滚：移除 `platforms/router.yaml` 的 `route_exclude_address_set` 与 `ip.zstaticcdn.com` DNS 规则，删除对应测试断言并执行 `just template-build`
