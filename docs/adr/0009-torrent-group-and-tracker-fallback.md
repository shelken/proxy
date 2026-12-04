# BT 直连经策略组下发，tracker 依赖兜底代理

**日期**：2026-10-15

BitTorrent 识别只保留协议嗅探：`route-policy` 里 `protocol: bittorrent` 送往 `torrent` 策略组，候选 `direct` / `selfhost` / `proxy`，默认 `direct`。不建 tracker 规则集，域名类 tracker 落 `final: proxy`。

## Context

- 早期的 `torrent` 规则集用 `domain_keyword: [tracker, announce, torrent, peer_id]` 兜 tracker 域名。子串匹配会误伤 `tracker.gg`、`issuetracker.google.com`、`torrentfreak.com`、`libtorrent.org`，且该规则排在拦截之前，把广告与黑名单域名一起截胡（见 ADR-0008）
- 海外 tracker 普遍被墙。命中关键词后走直连 → tracker 握手失败 → 客户端拿不到 peer 列表，下载报红
- `process_name` 会把 BT 客户端的全部流量（WebUI、RSS、内置搜索、普通 HTTP 下载）拖进直连组，与协议探测无增量
- `port` / `port_range` 只匹配目的端口：BT peer 端口随机（协议嗅探必中）、tracker 端口任意（TLS/HTTP 嗅探出域名），出站方向抓不到；唯一作用是入站 DHT（需端口转发），本机在 NAT 后不做转发
- 内核对 BT 的 UDP 侧识别无法区分 tracker 与 peer：`BitTorrent`（TCP 握手）、`UTP`（uTP 包结构）、`UDPTracker`（BEP-15 magic）三个嗅探器全部写入同一个 `metadata.Protocol`，而 `protocol` 字段只匹配单个字符串（`route/rule/rule_item_protocol.go`）

## Decision

1. BitTorrent 识别只保留协议嗅探：`route-policy` 的 `protocol: bittorrent` 送往 `torrent` 组
2. `torrent` 是 selector，候选 `direct` / `selfhost` / `proxy`，默认 `direct`；客户端可切换出口
3. 不建 tracker 规则集，也没有 `torrent` 自定义清单。域名类 tracker 不被任何规则命中，落 `final: proxy`
4. 不维护 `torrent-dns` 伴生；没有域名条目，DNS 层不引用它

## Consequences

- 广告与黑名单域名不再被 BT 关键词截胡；域名类 tracker（HTTP/HTTPS）恢复走代理
- 误伤归零：不再有域名被 `tracker` / `torrent` 等子串命中
- 残余限制（内核能力边界，无配置可解）：
  - **UDP tracker 与 peer 无法区分，且都落 `torrent` 组（默认 direct）**。`route/rule/rule_action.go` 把 `sniff.UDPTracker` 注册为 `protocol: bittorrent` 的 PacketSniffer，按 BEP-15 magic（`0x41727101980` + connect flag `0`）识别。故 UDP tracker 命中 `protocol: bittorrent` → `torrent` → 默认 direct。**公网 tracker 以 UDP 为主，境外 UDP tracker 因此仍走直连、仍被墙**；若把 `torrent` 组切到 `proxy`，其 uTP peer 流量会一并进入代理
  - 「tracker 恢复可用」只对 HTTP(S) tracker 域名成立，对 UDP tracker 不成立
  - DHT（KRPC）与 UDP tracker 的 ANNOUNCE 包（非 CONNECT）不被任何嗅探器识别，落 `final: proxy`
  - MSE/PE 加密的 TCP peer 握手无法识别，落 `final: proxy`
- 回滚：在 `settings.yaml` 恢复 `torrent` 规则集与域名关键词，或把 `torrent` 组默认切到 `proxy`
