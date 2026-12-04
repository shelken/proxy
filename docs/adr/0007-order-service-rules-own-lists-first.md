# 服务规则排序：自有具体清单优先，宽泛兜底靠后

**日期**：2026-10-09

`route.rules` 首匹配优先，规则的先后就是行为。`settings.yaml` 的 `rules` 书写顺序直接决定产物顺序：自有具体清单排在外部清单之前，出站组默认 `direct` 的服务模块排在服务规则最后，TLD 级与地区级兜底排在全部服务规则之后。

## Context

- `github.com` 被上游的 `geosite:microsoft` 抢走：上游把 GitHub 整块归在微软名下（该清单含 `github.com`、`github.io`、`githubusercontent.com`、`githubcopilot.com`、`github-production-*.s3.amazonaws.com`），而 `Microsoft` 规则排在自有的 `dev` 之前（`custom/dev.yaml` 里显式写了 `github.com`），于是 `github.com` 落进默认 `direct` 的 `microsoft` 组，`git` 直连被重置
- 上游清单宽泛且每天刷新（`update_interval: 1d`），自有清单是「这些域名我要它走哪里」的显式声明，两者优先级不能靠偶然顺序
- 反过来，`MyDirect` 里的 `cn` 是 TLD 级兜底，与具体服务规则冲突时若排在前面，`zai` 这类具体清单永远命中不到（`dimagent.cn` 被 `cn` 截走），specific 输给 broad（ADR-0017）

## Decision

1. 自有具体清单（`MyDirect` / `MyProxy` / `MySelfhost` 的显式域名、窄后缀、端口、进程名、CIDR）排在外部清单（`geosite:` / `geoip:`）与服务规则之前；`MySelfhost` 先于 `MyProxy`，避免重叠域名被 `MyProxy` 抢走
2. 出站组默认 `direct` 的服务模块排在服务规则最后，避免默认直连的宽泛组抢占代理流量
3. TLD 级与地区级兜底（`MyCatchAll` 的 `cn` / `lan` / `local` / `home.arpa`、`ChinaMax`、`Lan`、`cftunnel`、`geoip-cn`）排在全部服务规则之后
4. 拦截类 `MyReject` 与广告、劫持、隐私清单排在模式开关与服务分流之前，确保在解析前短路终结（ADR-0008）
5. 顺序由 `settings.yaml` 的 `rules` 书写顺序决定，没有文件名号段；新增服务插到具体清单段，新增兜底插到兜底段
6. 路由层不使用 `action: resolve`；代理域名交给出口节点解析，直连域名由 `default_domain_resolver` 在拨号时解析

## Consequences

- `github.com` 先命中 `dev`，不再落进 `microsoft` 组
- `dimagent.cn` 先命中 `zai`，不再被 `cn` 兜底截走；其他 `.cn` 域名仍由 `MyCatchAll` 直连
- 排序可推理：具体清单 → 外部清单与服务 → 兜底；新增服务只需决定放具体段还是兜底段
- 出站组在客户端的展示顺序与 `groups` 书写顺序一致，`microsoft` / `paypal` / `apple` 三个默认直连组排在最后
- 回滚：调整 `settings.yaml` 的 `rules` 顺序后 `just template-build`
