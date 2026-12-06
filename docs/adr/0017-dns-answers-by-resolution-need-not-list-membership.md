# 分流按具体程度与解析需求决定，不按清单归属

**日期**：2026-12-05

DNS 层不再按路由清单决定给真实 IP 还是 FakeIP：只有本地解析必需的名字（内网、DDNS、PTR、静态应答）走本地解析器，其余 A/AAAA 一律 FakeIP，让路由按域名决定走向。路由层同时确立「具体规则先于宽泛兜底」，把 TLD 级后缀（如 `cn`）排到服务规则之后。两项合起来，同一个域名在 DNS 层与路由层看到的是同一份信息。

## Context

- 一条连接只携带一个目的地址。DNS 给真实 IP，路由层只能按 IP 匹配，域名规则集失效；DNS 给 FakeIP，内核在匹配前把假 IP 还原成域名（`route/route.go` 的 `prepareMatchMetadata`），域名规则才生效
- 代理出站拿到域名时由节点解析；拿到 IP 时节点只能连那个 IP。区域由解析方决定，不由出口节点决定
- 此前把「路由会直连」当成「DNS 必须给真实 IP」的判据：`MyDirect-dns` 的伴生规则把 `cn` 这种 TLD 级后缀送进本地解析器。`dimagent.cn` 在 DNS 层就被钉成真实 IP，路由层的 `zai` 规则永远看不到域名
- 反过来，把所有直连域名都改成 FakeIP 也不行：拨号解析（`default_domain_resolver` 或出站 `domain_resolver`）绕过 `dns.rules`（`dns/router.go` 的 `Lookup` 走 `options.Transport` 分支），规则上的 `disable_optimistic_cache` 不生效。DDNS 与 LAN 会拿共享缓存里的旧地址，这正是 3751268 / f2c3388 修过的问题
- 路由层此前按「自有清单整体优先」（ADR-0007）排序，`MyDirect` 里的 `cn` 因此排在 `zai` 之前，specific 输给 broad

## Decision

1. DNS 层只回答「能不能解析、要不要本地新鲜」，不回答「走哪里」。给真实 IP 的只有四类：`reject` 清单、`predefined`（local / 内网静态应答）、`PTR`、需要控制缓存新鲜度的名字（LAN、DDNS、自建域名）。其余 A/AAAA 一律 `dns-fakeip`；其余类型走代理侧加密 DNS。`clash_mode: direct` 是用户显式切换，保留为模式例外
2. 路由层排序按具体程度：具体域名与窄后缀规则先于 TLD 级与地区级兜底（`cn`、`ChinaMax`、`geoip-cn`、`Lan`）。ADR-0007 的「自有清单优先」只适用于具体条目，不适用于清单里的宽泛后缀
3. DNS 层的本地解析清单与路由层的直连清单分开维护。不再把整份路由清单派生成 DNS 伴生；需要本地解析的自建域与 DDNS 统一声明在 `shared.yaml`（三端同源走 `dns-lan`），内网静态 IP 应答留在 mac 与 iOS 平台文件（ADR-0014）
4. 直连拆成两个出站：`direct` 跟随 `route.default_domain_resolver`（`dns-lan`），承接内网名、私网 IP 与 direct 模式；`direct-cn` 设 `domain_resolver: dns-direct-cn`（阿里 DoH），承接 `ChinaMax` / `cftunnel` / `geoip-cn` / `MyCatchAll`。mixed-in 的 CONNECT 直接带域名，内网名必须留给 `dns-lan`

## Consequences

- `dimagent.cn` 等「代理清单里的 .cn 域名」拿 FakeIP，路由按域名命中具体服务规则，节点解析
- 普通国内域名（`taobao.com`）也拿 FakeIP，直连时由 `direct-cn` 出站的 `domain_resolver`（`dns-direct-cn`，阿里 DoH）解析真实 IP。多一次拨号解析，命中缓存，成本很小
- DDNS / LAN 保留真实 IP 与 `disable_optimistic_cache`，缓存新鲜度不变；`lan` / `local` 补进 `Lan-dns`，内网名在查询阶段或 `direct` 出站拿真实 IP，不会交给 DoH
- `dns-direct-cn` 不再做查询期分流，改由 `direct-cn` 出站消费；#185 的防明文 53 劫持与低延迟收益保留
- 回滚：恢复 `shared.yaml` 的 `MyDirect-dns` 规则与 `MyDirect` 的原有排序；删除 `MyCatchAll` 规则；把 `ChinaMax` / `cftunnel` / `geoip-cn` 的去向改回 `direct` 并移除 `direct-cn` 出站；移除 `Lan.yaml` 的 `lan` / `local`
