# sbtools 架构

客户端加密编码与服务端原生合并的双形态单二进制；客户端只持有服务端公钥，服务端只持有自身私钥，订阅凭据全程不经第三方

## 1. 为什么是双形态

采用 SFM 官方 Remote Profile 订阅机制：客户端产出一条加密 URL，服务端产出标准 sing-box 配置 JSON

| | 客户端 | 服务端 |
| :--- | :--- | :--- |
| 子命令 | `encode`、`keygen`、`check`（离线校验）、`config`（脱敏配置）、`logs`（内核日志）、`trace`（诊断） | `server` |
| 运行位置 | arm Mac（mise 安装） | 容器（home-ops） |
| 输入 | 本机 YAML 配置 | 加密 URL 查询参数 |
| 输出 | 剪切板订阅 URL | sing-box 配置 JSON |
| 持有密钥 | 服务端**公**钥 | 服务端**私**钥 |
| 网络行为 | 无 | 拉订阅 + 拉底模 + 调 CLI |

## 2. 端到端链路

```mermaid
flowchart LR
    subgraph C["客户端 (arm Mac)"]
        Y["config.yaml<br/>subs / nodes / overlay"] --> K["load_config<br/>+ validate"]
        K --> E["encrypt_payload<br/>X25519 + HKDF + AES-GCM"]
        E --> U["剪切板 URL<br/>/sub?d=&lt;base64url&gt;"]
    end

    S2["server 地址<br/>(encode -s 命令行参数)"]
    S2 -.->|"GET /pubkey"| PUB["服务端公钥<br/>由私钥推导"]
    PUB -.-> E

    U -->|粘贴一次| SFM["SFM Remote Profile<br/>之后定时自动拉取"]
    SFM -->|"GET /sub?d="| S

    subgraph SVR["服务端 (容器)"]
        S["server.rs<br/>axum"] --> D["decrypt_payload"]
        D --> P["parse_payload<br/>subs / nodes / overlay"]
        P --> A["assemble_base"]
        A --> M["sing-box merge"]
    end

    M -->|配置 JSON| SFM
```

客户端与服务端之间只有一条 URL，无凭证交换、无长连接、无会话状态；公钥非机密，经 `/pubkey` 明文传输即可，省去手工同步密钥材料

## 3. 客户端

```text
sbtools encode -s <server> [-c <config.yaml>]   # 取公钥 → 校验 YAML → 加密 → 写剪切板
sbtools check [-c <config.yaml>]                # 离线校验: 合并 overlay 到底模并跑内核 check
sbtools config [--path <file>]                  # 打印脱敏后的生效配置与发现链
sbtools logs [-n N] [-f] [--level <lvl>]        # 读内核日志: 回看末 N 行或跟踪
sbtools keygen                                  # 生成服务端 X25519 密钥对
```

`check` 是纯离线入口：读取本机 YAML，将 `overlay` 合并到底模并执行内核 `check`，打印生效摘要
改动 overlay 后先运行 `check`，确认配置合法且有效覆盖底模

`encode` 流程

```text
cmd_encode
  config::normalize_server           # 校验 http(s):// 并去尾斜杠
  paths::client_config_path          # 默认 ~/.config/sing-box/config.yaml
  config::load_config                # serde_yaml，deny_unknown_fields
  config::fetch_server_public_key    # GET {server}/pubkey，拉取后立即校验 Hex
  config::encode_payload
    config::validate                 # 字段合法性与 overlay 安全审查
    crypto::encrypt_payload
  config::build_url                  # {server}/sub?d={ciphertext}
  pbcopy                             # 非 macOS 失败不阻断，仅打印提示
```

服务端地址是命令行参数，不写入 YAML：同一份配置可指向不同服务端，切换仅需改动命令；公钥每次从服务端 `/pubkey` 实时拉取并由私钥推导，无需手动同步密钥材料

密文载荷即为本机 YAML 内容本身，且每次 `encode` 均采用新的临时密钥对与随机 nonce；修改 YAML 后需重新 `encode` 并将新 URL 覆盖至 SFM 的 Remote Profile；仅修改服务端文件或订阅节点时无需重新生成 URL，服务端请求时会自动拉取最新内容

## 4. 加密协议

ECIES（X25519 + HKDF-SHA256 + AES-256-GCM），每次 `encode` 采用新临时密钥对，同一配置两次编码得到不同密文

```text
密文报文（Base64URL 无填充）
┌──────────────┬───────────┬────────────────────┐
│ 32B 临时公钥  │ 12B Nonce │ 密文 + 16B GCM Tag │
└──────────────┴───────────┴────────────────────┘

派生：HKDF-SHA256(salt="sb-sync-v1", info="aes-256-gcm", ikm=DH(eph_sk, server_pk))
```

服务端解密失败统一返回 403 且日志不回显密文，协议常量定义于 `scripts/sbtools-rs/src/crypto.rs`

## 5. 服务端

```mermaid
sequenceDiagram
    participant SFM as SFM / 客户端
    participant H as HTTP 服务
    participant Hd as handle_sub
    participant As as assemble
    participant CLI as sing-box CLI

    SFM->>H: GET /sub?d=<密文>
    H->>H: 检查请求长度
    H->>Hd: decrypt_payload
    Note over Hd: 失败 → 403
    Hd->>Hd: parse_payload（防御性校验）
    Hd->>As: collect_nodes（订阅 + 节点 URI）
    As-->>Hd: 节点全集
    Hd->>As: load_template（template_url 或内嵌）
    Hd->>As: generate_node_direct_rule → 独立层 00-direct
    Hd->>As: finalize（策略组展开 + outbounds）
    Hd->>CLI: merge result.json -c 00-direct -c 01-overlay -c 02-base
    CLI-->>Hd: result.json
    Hd-->>SFM: 200 application/json
```

路由表

| 方法 | 路径 | 语义 |
| :--- | :--- | :--- |
| GET | `/healthz` | 200 `ok`，供容器探针 |
| GET | `/pubkey` | 200，私钥推导出的 X25519 公钥（64 字符 Hex），供客户端 `encode` 自动获取 |
| GET | `/sub?d=` | 解密 → 装配 → 合并 → 配置 JSON |
| GET | `/sub`（无 d） | 400 |
| 其他 | 任意 | 404 |

错误码

| 码 | 触发 |
| :--- | :--- |
| 403 | 密文 Base64URL 非法、长度不足、GCM 校验失败（错误公钥加密或篡改） |
| 400 | 缺少 `d`、载荷结构非法、底模内容校验失败、节点解析失败、CLI 合并失败 |
| 502 | 订阅或远程底模的网络层失败（拒绝连接、非 2xx、读取出错） |
| 504 | 订阅或远程底模的网络层超时（默认 30 秒，由 `UPSTREAM_TIMEOUT_SECS` 调整） |
| 404 | 未匹配的路径或非 GET 方法 |
| 414 | HTTP 服务拒绝超长 URL |

每行日志以 UTC 时间（RFC3339，毫秒）与级别开头：2xx 为 `INFO`，4xx 与装配告警为 `WARN`，5xx 为 `ERROR`。级别由 `LOG_LEVEL` 控制（`debug` / `info` / `warn` / `error`，缺省 `info`），非法值启动即失败。请求日志含方法、路径、状态码与耗时，失败时追加 `原因:`，原因带出失败阶段（节点解析、底模加载、策略组装配、配置合并）；响应体给出同一原因。`/healthz` 是容器探针，不记日志；`debug` 级别下失败请求额外输出一行阶段、各阶段耗时与完整错误（内核 stderr 不截断）

日志**不含 query string**，所有正文输出前把 `scheme://…` 整段替换为 `[链接已隐藏]`，订阅地址、token 与节点 URI 不会进入日志与响应体；节点参数提示只输出参数名，不输出参数值

```text
2026-11-08T10:11:12.345Z INFO GET /sub -> 200 (1258ms) 底模: dynamic
2026-11-08T10:11:22.540Z ERROR GET /sub -> 504 (30012ms) 原因: 节点解析失败: 订阅拉取失败: timeout: global
2026-11-08T10:11:22.541Z DEBUG GET /sub 失败详情 阶段=节点与底模装配 耗时=[解密=1ms 载荷解析=0ms] 原因=节点解析失败: 订阅拉取失败: timeout: global
```

### 反回环直连规则

节点域名和 IP 字面量的直连规则在节点全集确定后生成，作为独立输入层 `00-direct` 参与合并，字典序保证它在最终产物里最先命中

> 规则**不放进底模**：底模排在 overlay 之后，放进去会被 overlay 的路由规则挤到后面而失去保护。

```text
IP server      → ip_cidr（v4 /32、v6 /128）
域名 server    → domain 列表，不在服务端解析 IP
```

### 实例复用

服务端直接复用装配管线（`collect_nodes` / `finalize` / `populate_selectors`），底模声明的静态出站与 `endpoints`（如 `direct` 及其自定义字段、iOS 的 `ts-ep`）原样保留并可被策略组直接引用，策略组其它字段按底模原样透传（不擅自回填 `interrupt_exist_connections`）。策略组匹配不到节点时整组跳过并告警，同时剪掉其它组对它的引用（含 `default`），并将指向该组的悬空出站引用（路由规则、`route.final`、DNS / `http_clients` / `ntp` detour、`rule_set.download_detour`、`clash_api.external_ui_download_detour`）依次回退到 `route.final`、`proxy` 或底模直连出站，避免产物留下悬空 tag 触发 sing-box `dependency[...] not found` 致命错误

## 6. 合并机制

服务端不自研合并算法，直接调用官方 CLI。输入层的**文件名前缀是承重设计**，不是随手命名：字典序即优先级

```text
00-direct.json    反回环直连规则（必须在所有规则之前，含 overlay 的规则）
01-overlay.json   客户端提交的 overlay
02-base.json      服务端装配好的底模（含节点、策略组）
```

实测（sing-box 1.14.3，即 `.mise.toml` 固定版本；1.14.1 的旧结论见下方版本差异）：生效顺序由**文件路径字典序**决定，与 `-c` 的 argv 顺序、文件 mtime 都无关

| 类型 | 行为 | 在本层序下的结果 |
| :--- | :--- | :--- |
| 标量（`log.level`、`dns.strategy`、`route.final`） | **字典序先者胜** | `01-overlay` 压过 `02-base`，设备可覆盖底模标量 |
| 数组（`route.rules`） | 按字典序拼接，不覆盖 | `00-direct` 的规则排最前，反回环优先命中 |
| `dns.servers` 同名 tag | 1.14.2 及以前：合并产物中两条并存，运行期后者替换前者（末者胜）；**1.14.3 起：`check` 与 `run` 直接 FATAL** | **按 tag 覆盖不可用**（见 §9） |
| `inbounds` / `outbounds` / `http_clients` 同名 tag | 合并阶段即 FATAL（1.14.0-1.14.3 一致） | **按 tag 覆盖不可用** |

> 标量方向易被误记成「后者胜」。判据：标量取**首份**出现的值，故要让 overlay 生效它必须排在**前**。同名 tag 与它要求相反，一个字典序无法同时满足，故**按 tag 覆盖在两种内核语义下都不可用**：旧版静默让 `02-base` 胜出，1.14.3 起直接报错。

`merge` 自身只做结构合并，不看 tag 语义：同名 `dns.servers` 在 1.14.0-1.14.3 的合并产物里都是**两条并存**。重复检测分两层，这是 `dns.servers` 跨版本行为不同的原因：`inbounds` / `outbounds` / `http_clients` 由 `option.checkOptions` 在反序列化阶段拦截（`option/options.go`），因此 `merge` 就失败；`dns.servers` 不在该清单内，直到运行期建 DNS 传输时才检查（`dns/transport_manager.go`），1.14.2 及以前该处是「替换旧的」逻辑，1.14.3 改为报错

复现

```bash
# 层名与顺序的唯一定义处：kernel.rs 的 LAYER_DIRECT / LAYER_OVERLAY / LAYER_BASE
d=$(mktemp -d)
printf '%s' '{"dns":{"servers":[{"type":"udp","tag":"shared","server":"9.9.9.9"}]}}' \
  > "$d/01-overlay.json"
printf '%s' '{"dns":{"servers":[{"type":"udp","tag":"shared","server":"1.1.1.1"}]}}' \
  > "$d/02-base.json"
mise exec -- sing-box merge "$d/result.json" -c "$d/01-overlay.json" -c "$d/02-base.json"
python3 -c "import json,sys;print([(s['tag'],s['server']) for s in json.load(open(sys.argv[1]))['dns']['servers']])" \
  "$d/result.json"   # 两条并存，证明 merge 不看 tag
mise exec -- sing-box check -c "$d/result.json"   # 1.14.3 起在此 FATAL
```

`sing-box` 版本固定在容器镜像里。升版本必须重跑 `cargo test`（`duplicate_dns_server_tag_is_rejected_not_overridden` 会因内核语义变化失败），因为该行为随实现变化

## 7. 配置文件

### 7.1 客户端 `config.yaml`

默认路径 `~/.config/sing-box/config.yaml`，可用 `-c` 指定。未知顶层字段直接拒绝，防止拼错字段被静默忽略。服务端地址不在配置中，它是 `encode` 的命令行参数

| 字段 | 必填 | 说明 |
| :--- | :--- | :--- |
| `subs` | 二选一 | 机场订阅 URL 列表，逐项须 `http(s)://` |
| `nodes` | 二选一 | 私有节点 URI 列表，支持 `ss`（含 `plugin`/`network`/`detour`/`fallback-delay`）、`hysteria2`/`hy2`（含 `user:pass`、多端口/`mport`、`hop-interval`、`up`/`down`、`obfs`/`obfs-password`、`sni`/`insecure`/`alpn`/`pin-pubkey-sha256`、`network`/`detour`/`fallback-delay`）、`anytls`（含 `sni`/`insecure`/`alpn`/`fp`/`pin-pubkey-sha256`、`idle-session-*`/`min-idle-session`、`detour`/`fallback-delay`）、`socks`/`socks5`（带 `?detour=...` 时视为二跳节点，不写进直连反回环规则且仅由精确 tag 绑定）、`proxy1024://user:pass[@host[:port]][?detour=...]`（兼容 `1024proxy://`，单条凭据注入底模中带 `${1024_USER}`/`${1024_PASS}`/`${1024_SID}` 的 1024proxy 占位出站；未配置时服务端自动裁剪全部占位出站与分组引用，且禁止进入 `urltest`；`pin-pubkey-sha256` 应在 URI 中填写 64 位纯 hex（避免标准 base64 的 `+` 在 URL query 中被解码为空格），由 `sbtools` 内部转为 base64 写入 `tls.certificate_public_key_sha256`；官方 `pinSHA256` 为整证书 DER 指纹，在 `sing-box 1.14` 下会被直接报错拒绝；`fallback-delay` 仅对 TCP 协议（`anytls`/`ss`/`socks`）有效，Hysteria2（UDP/QUIC）因本地 UDP `connect()` 瞬间成功不会做双栈竞速，需拆分为单栈节点） |
| `overlay` | 否 | 原生 sing-box JSON 文本，须为 Object |
| `template_url` | 否 | 远程底模 URL，仅 `https`，配置后替代内嵌底模 |

`subs` 与 `nodes` 至少一个非空

未支持的节点 URI 查询参数按订阅请求汇总：同一参数名只提示一次，并显示涉及的节点数。同一节点的重复参数只计一次，私有节点与机场订阅共用统计，下一次请求重新计数；参数值不会输出。

```yaml
subs:
  - https://airport.example/api/v1/client/subscribe?token=...
nodes:
  - hy2://password@host:8388/?sni=example.com#selfhost
template_url: https://raw.githubusercontent.com/shelken/proxy/main/config/sing-box/template.json
overlay: |
  {
    "log": { "level": "warn" },
    "dns": { "strategy": "prefer_ipv6" }
  }
```

```bash
sbtools encode -s https://sub.example.com
```

### 7.2 overlay 的安全边界

密钥永不出本机，但 overlay 会送到服务端并在那里被 CLI 解析。sing-box 的 `merge` 会**读取服务器本地文件并内联进结果**，因此以下字段在客户端 `encode` 与服务端 `parse_payload` 均被拒绝（含 ECH 等嵌套位置）

```text
certificate_path
key_path
private_key_path
config_path
```

需要证书时改为内联内容（如 `certificate`）。实现见 `scripts/sbtools-rs/src/config.rs::reject_path_fields`

### 7.3 服务端环境变量

| 变量 | 必填 | 说明 |
| :--- | :--- | :--- |
| `SERVER_PRIVATE_KEY` | 是 | 32 字节 Hex，缺失则启动即失败 |
| `PORT` | 否 | 缺省 8080，可被 `--port` 覆盖 |
| `SING_BOX` | 否 | 内核可执行文件路径。缺省回落到 PATH 上的 `sing-box`。沙箱内内核不在 PATH 上，靠它定位（见 `justfile` 的 `sing_box_cmd`）；空值视作未设置 |
| `UPSTREAM_TIMEOUT_SECS` | 否 | 订阅与远程底模的抓取超时（秒），缺省 30；非正整数启动即失败 |
| `LOG_LEVEL` | 否 | `debug` / `info` / `warn` / `error`，缺省 `info`；非法值启动即失败 |

### 7.4 底模来源

```mermaid
flowchart LR
    Q{"配置了 template_url?"}
    Q -->|否| EM["编译期内嵌底模<br/>include_str! 打包"]
    Q -->|是| DL["下载该 URL 的底模<br/>https 限定 + 1MB 上限"]
    DL --> V{"严格校验"}
    V -->|通过| OK["使用"]
    V -->|失败| ERR["请求失败<br/>不静默回退"]
```

不给 URL 时用内嵌底模，这是默认路径。配置了 `template_url` 就改用下载的底模，此时失败**不会**回退到内嵌版：用户显式指定了底模，静默换成另一份会让节点与策略组对不上，比直接报错更难排查

远程底模按 URL 缓存在服务端内存里（`template.rs::TemplateCache`）：

- 5 分钟内同一 URL 不重复下载，日志的底模来源为 `cache`
- 过期后重新下载（`dynamic`）。下载失败时使用**同一 URL** 上次成功的底模，来源为 `stale`，并写一条 `WARN`。这不属于「换成另一份底模」
- 该 URL 从未成功过则仍然报错
- 最多缓存 8 个 URL，超过时淘汰最旧的：`template_url` 由请求方指定，不设限就能擑大服务端内存
- 容器重启后缓存为空

改了远程底模后要立即生效，需等最多 5 分钟或重启容器；`raw.githubusercontent.com` 自己的 CDN 缓存也是 5 分钟

下载内容的校验（`template.rs::fetch_template`）：

| 校验 | 原因 |
| :--- | :--- |
| 仅 `https` | 明文传输的底模可被中间人替换 |
| 拒绝内网 IP 字面量（含 `169.254.169.254` 云元数据端点） | 载荷公钥经 `/pubkey` 公开，任何能访问 `/sub` 的人都能指定 URL，不设限等于把服务端当 SSRF 跳板 |
| 响应 ≤ 1MB | 挡超大响应 |
| 必须是合法 JSON 且顶层为 Object | 恶意或损坏内容不得进入装配 |
| 无 `certificate_path` 等路径字段 | 底模同样进 `sing-box merge`，会内联服务器文件 |

`https` 与内网 IP 两条在 `encode` 阶段就先对 `template_url` 校验，JSON Object 与路径字段两条先对 overlay 校验，响应大小限制只在服务端生效。配置写错时本地立刻报错，不浪费一次网络往返

### 7.5 本地观测命令的配置来源

`config` 用 `config::load_effective`、`logs` 与 `trace` 用宽松版 `config::load_effective_lenient` 加载配置，路径发现顺序为显式 `config --path`、`~/.config/sing-box/config.yaml`、`~/.config/sing-box/singbox.json`

- controller 决议由 `clashapi::resolve_controller` 统一处理，顺序为 `trace --api`、已加载配置顶层、overlay、缺省 `127.0.0.1:9090`
- 非回环 controller 被拒绝时，`trace` 与 `logs -f` 报错退出，`config` 保留脱敏输出并跳过运行时摘要；`trace --api` 也受同一守卫约束
- `logs -n N` 只查询已加载配置的 `log.output`，顶层优先于 overlay；缺 `log.output` 时报错退出（`-n` 是显式回看请求，不擅自转 `-f` 跟踪）。YAML 存在时不再额外读取旧 JSON 的日志路径
- 缺配置仍可连接缺省 9090（此时会打印缺省口提示）；配置损坏现在直接报错（`config::load_effective_lenient` 区分「不存在」与「损坏」），只有「配置不存在」按无配置处理。网络隔离由网络命名空间/独立环境提供，只替换 `HOME` 不构成隔离

共享 controller 决议的回归检查：

```sh
cargo test -p sbtools controller_resolution_rejects_non_loopback_instead_of_fallback
```


## 8. 部署

```mermaid
flowchart TD
    TAG["合并 Release PR<br/>main 清单版本变化"] --> BIN["GitHub Actions: 三平台各自原生<br/>cargo test → build<br/>上传 darwin + 两种 Linux musl 二进制"]
    TAG --> IMG["GitHub Actions: docker build<br/>用 CI 预编译的二进制<br/>推送 GHCR sbtools-server"]
    BIN --> MISE["mise 安装到客户端 Mac<br/>（仅取 darwin 产物）"]
    BIN --> BOX["沙箱 VM 与服务端容器<br/>（取 Linux 产物）"]
    IMG --> VPS["home-ops: VPS Docker Compose<br/>Azure Key Vault 注入私钥"]
    VPS --> CD["VPS Caddy 反代<br/>域名转发到容器 8080"]
```

发布操作规范见 `RELEASE.md`。镜像不再在容器内编译 Rust：二进制由 CI 在原生 runner 上编好后经 artifact 传入构建上下文，Dockerfile 只 `COPY` 它并补可执行位（artifact 不保留权限位，见 `postmortems/003`）。上游 sing-box 镜像只提供内核 CLI，其版本由 `--build-arg SING_BOX_VERSION` 传入，取值来自 `.mise.toml`。

```text
Dockerfile                     内核基底 + alpine 运行层（COPY 预编译 sbtools）
.github/workflows/             release-plz 准备版本，release-sbtools 发布二进制与镜像
发布资产                       sbtools-aarch64-apple-darwin          客户端
                              sbtools-aarch64-unknown-linux-musl    沙箱 VM / arm64 节点
                              sbtools-x86_64-unknown-linux-musl     amd64 节点
                              SHA256SUMS                            三份产物的校验和
```

大坑：`include_str!` 的基准是源文件所在目录，`src/../../../config/...` 三级上跳后落在容器**根**，所以 `COPY` 目标必须是 `/config/sing-box/template.json`，放 `/build/config/` 会编译失败

## 9. 已知遗留

- 设备 `overlay` 只能做**标量覆盖**（`log.level` 这类）与**追加入栈**，不能按 tag 覆盖底模已有的 `dns.servers` 条目。原 `local.json` 链路的按 tag 替换语义未迁移（当前无使用需求，见 `docs/adr/0002`）。同名 tag 在 1.14.2 及以前静默取末份，1.14.3 起直接 FATAL，语义与版本边界见 §6

## 10. 关键文件

| 文件 | 职责 |
| :--- | :--- |
| `Cargo.toml` / `Cargo.lock` | 仓库根 workspace 清单与锁文件（release-plz 版本推导要求清单与 `.git` 同目录） |
| `scripts/sbtools-rs/Cargo.toml` | crate 清单，版本真源 |
| `scripts/sbtools-rs/src/main.rs` | CLI 入口与 `encode` / `server` / `trace` / `check` / `config` / `logs` / `keygen` / `version` 分派 |
| `scripts/sbtools-rs/src/config.rs` | YAML 结构、校验、overlay 安全审查、公钥拉取、URL 组装与本地观测配置加载 |
| `scripts/sbtools-rs/src/crypto.rs` | X25519 + HKDF + AES-GCM 加解密，私钥推导公钥 |
| `scripts/sbtools-rs/src/settings.rs` | 运行期设置：上游超时与日志级别的环境变量解析 |
| `scripts/sbtools-rs/src/server.rs` | HTTP 路由、载荷解析、装配编排 |
| `scripts/sbtools-rs/src/kernel.rs` | 内核 CLI：定位 `sing-box`、各层 merge、离线 check |
| `scripts/sbtools-rs/src/assemble.rs` | 节点解析、策略组展开、反回环规则生成 |
| `scripts/sbtools-rs/src/template.rs` | 底模来源（内嵌或 template_url 下载，含缓存）、URL 安全校验、HTTP GET |
| `scripts/sbtools-rs/src/node.rs` | 节点 URI 解析（ss / hysteria2 / anytls / socks） |
| `scripts/sbtools-rs/src/trace/` | 真机全链路探测：日志捕获（log）、连接与探针（probe）、网段判定（net）、报告（report，事实与渲染分离） |
| `scripts/sbtools-rs/src/clashapi.rs` | controller 统一决议与 Clash API 请求 |
| `scripts/sbtools-rs/src/paths.rs` | 本地观测配置路径发现，YAML 优先于旧 JSON |
| `scripts/sbtools-rs/src/redact.rs` | 生效配置脱敏：`subs` / `nodes` 整元素隐藏、敏感键替换、URL userinfo 兜底 |
| `scripts/sbtools-rs/src/lib.rs` | 模块声明与 crate 级 lint 门禁（`forbid(unsafe_code)`、`deny(warnings, clippy::all, pedantic)`、生产代码禁 panic） |
| `config/sing-box/template.json` | 生产底模（策略组与路由骨架） |
