# 拦截规则先于 clash_mode 与分流服务

**日期**：2026-10-15

`route.rules` 首匹配优先。`clash_mode` 的两条规则只能决定「业务流量走哪条线路」，不能顺手放行广告与黑名单，因此排在拦截规则之后；按域名关键词分流的规则也必须排在拦截之后，否则会截胡本该 reject 的域名。

## Context

- `clash_mode: global` 的规则排在 `Advertising` / `Hijacking` / `MyReject` / `Privacy` 的 `reject` 之前，导致该模式下广告与黑名单全部放行——`clash_mode` 本是「业务出口」开关，却顺带关掉了拦截
- `torrent` 规则集曾用 `domain_keyword: [tracker, announce, torrent, peer_id]` 做识别。`domain_keyword` 是子串匹配，且该规则排在 `reject` 之前，于是命中关键词的拦截域名被改成直连而非拒绝：`adeventtracker.spotify.com`（`Advertising`）、`tracker.xiaomixiaoai.com`（`Advertising`）、`spider-tracker.xiaohongshu.com`（`MyReject`）
- 同一个域名在 DNS 侧被正确 reject（`MyReject-dns` 排在前面），路由侧却被放行——两侧顺序不一致，故障只在路由层可见
- ADR-0007 只约定了「自有清单先于外部清单」「默认直连靠后」，没有约定拦截与分流的先后

## Decision

1. 拦截类规则（`Advertising` / `Hijacking` / `MyReject` / `Privacy`）排在 `clash_mode` 与全部服务分流规则之前
2. `clash_mode` 的两条规则排在拦截之后
3. 按域名关键词分流的规则集不再排在拦截之前；`torrent` 的域名关键词整体删除（见 ADR-0009）
4. QUIC 守卫（UDP 443/80）排在拦截之后、`clash_mode` 之前：一律 `reject`，不设国内直连豁免，并置 `no_drop: true`
5. 顺序契约固化为 `template.test.ts` 与 `tests/lib/contracts.ts` 断言：全部 `reject` 规则必须早于首条 `clash_mode` 规则；QUIC 守卫必须早于首条 `clash_mode`；路由规则不含 `action: resolve`
6. 接受 QUIC 拒绝先于 `clash_mode` 的行为变化：`direct` 与 `global` 两个模式下 QUIC 均被拒（旧序中 `clash_mode: direct` 在前，该模式 QUIC 全放行）

QUIC 守卫本身是有意设计——机场节点 UDP 承载差、丢包高、易被 QoS，强制客户端从 QUIC 降级到 TCP 走代理。守卫不设国内直连豁免：任何按清单放行的豁免都会让宽泛清单截走具体服务域名，`dimagent.cn` 同属 `ChinaMax` 的 `+.cn` 与 `zai`，UDP 443 先命中豁免，`zai` 轮不到，站点按 region 跳国内。代价是国内 CDN（B 站 / 阿里 / 腾讯 / 抖音）的 HTTP/3 也降级 TCP，首包多一个 RTT；这是为分流正确性放弃的优化。`no_drop` 的取舍依据在源码：`route/rule/rule_action.go` 的 `RuleActionReject.Error` 在 30 秒内触发超过 50 次后会把 ICMP 不可达退化为静默丢包，届时客户端只能等 QUIC 超时，置 true 恒回 ICMP。

**守卫排在拦截之后**：国内 CDN 承载大量广告与统计域名（实测 `hm.baidu.com` 同时命中 `ChinaMax` 与 `Advertising`，`loggw-ex.alipay.com` 同时命中 `ChinaMax` 与 `MyReject`）。守卫与拦截都是 `reject`，顺序不影响当前结果；保持「拦截 → 守卫 → 模式开关」的分层，后续若在守卫前加回按清单放行的豁免，广告域名仍先被拦截。

**两个模式的行为一致**：守卫在 `clash_mode` 之前，`direct` 与 `global` 下 QUIC 均被拒后降级 TCP。`direct` 下降级 TCP 后仍是直连，语义不受影响；`global` 下则降级 TCP 后经 `proxy` 出站——这正是守卫的原意。若把守卫放到 `clash_mode` 之后，`global` 模式下会直接以 UDP QUIC 打向节点，恰是要避免的情形。

## Consequences

- `global` 模式下广告与黑名单恢复正常拦截，BT 直连也不再被 `clash_mode` 短路
- 拦截与 DNS 侧顺序重新对齐，同一域名在两侧得到一致裁决
- 排序策略补上第三条：**拦截 > 模式开关 > 服务分流**。新增服务时若需排在拦截之前，必须显式说明理由
- `direct` 模式下 QUIC 从「全放行」变为「拒绝并降级 TCP」；国内 QUIC 同样降级 TCP，这是为分流正确性放弃的优化
- 回滚：删除 QUIC 守卫，或把它移到 `clash_mode` 之后
