//! 服务端：`sbtools server` — 解密客户端载荷、装配节点、调用官方 sing-box CLI 合并并响应。

use crate::assemble;
use crate::crypto;
use crate::kernel;
use crate::logging::{self, Level};
use crate::template;
use axum::{
    Router,
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::io::Read;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// 订阅响应体单请求上限。
const MAX_SUB_BODY: usize = 5 * 1024 * 1024;

/// 解密后的客户端载荷。
#[derive(Debug)]
struct Payload {
    subs: Vec<String>,
    nodes: Vec<String>,
    overlay: Option<Value>,
    template_url: Option<String>,
}

fn parse_string_list(v: &Value, field: &str) -> Result<Vec<String>, String> {
    match &v[field] {
        Value::Null => Ok(Vec::new()),
        Value::Array(items) => items
            .iter()
            .enumerate()
            .map(|(i, item)| {
                item.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| format!("载荷 {field}[{i}] 必须是字符串"))
            })
            .collect(),
        _ => Err(format!("载荷 {field} 必须是字符串数组")),
    }
}

/// 解析解密后的 JSON 载荷。公钥经 `/pubkey` 公开，客户端校验可被绕过，服务端必须独立执行完整安全校验。
fn parse_payload(plaintext: &[u8]) -> Result<Payload, String> {
    let v: Value =
        serde_json::from_slice(plaintext).map_err(|e| format!("载荷 JSON 解析失败: {e}"))?;
    if !v.is_object() {
        return Err("载荷顶层必须是 JSON Object".into());
    }
    let subs = parse_string_list(&v, "subs")?;
    for (i, sub) in subs.iter().enumerate() {
        let trimmed = sub.trim();
        if !trimmed.starts_with("http://") && !trimmed.starts_with("https://") {
            return Err(format!("载荷 subs[{i}] 必须是 http(s) URL"));
        }
    }
    let nodes = parse_string_list(&v, "nodes")?;
    let overlay = match &v["overlay"] {
        Value::Null => None,
        ov if ov.is_object() => {
            crate::config::reject_path_fields(ov).map_err(|e| format!("overlay 校验失败: {e}"))?;
            Some(ov.clone())
        }
        other => return Err(format!("overlay 顶层必须是 JSON Object，当前: {other}")),
    };
    let template_url = match &v["template_url"] {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        other => return Err(format!("template_url 必须是字符串，当前: {other}")),
    };
    if subs.is_empty() && nodes.is_empty() {
        return Err("载荷 subs 与 nodes 均为空".into());
    }
    Ok(Payload {
        subs,
        nodes,
        overlay,
        template_url,
    })
}

/// 复用现有装配管线：sources → 节点全集 → 反回环层 → finalize。
/// 返回填充好的完整底模 JSON、反回环层（无节点时为 `None`）、实际底模来源。
///
/// 反回环规则单独成层而不压进底模：它必须在最终产物里排在**所有**规则之前，
/// 包括设备 overlay 的规则。而 merge 的数组顺序由输入文件名的字典序决定
/// （实测：与 `-c` 的 argv 顺序无关），压进底模的规则必然排在 overlay 之后，
/// 节点拨号就可能先命中 overlay 的代理规则而形成回环。
fn assemble_base(
    payload: &Payload,
    upstream_timeout: Duration,
) -> Result<(Value, Option<Value>, template::TemplateSource), String> {
    let sources = assemble::collect_sources(&payload.subs, &payload.nodes, |url| {
        fetch_subscription_bounded(url, upstream_timeout)
    })
    .map_err(|e| format!("节点解析失败: {e}"))?;

    let (mut tpl, source) = template::load_template(payload.template_url.as_deref())
        .map_err(|e| format!("底模加载失败: {e}"))?;
    let direct_tag = assemble::direct_outbound_tag(&tpl)
        .unwrap_or("direct")
        .to_string();
    let direct_rules = assemble::generate_node_direct_rules(&sources.nodes, &direct_tag);
    let direct_layer =
        (!direct_rules.is_empty()).then(|| json!({"route": {"rules": direct_rules}}));
    if let Some(layer) = direct_layer.as_ref() {
        assemble::validate_no_implicit_and_rules(layer)?;
    }
    assemble::finalize(&mut tpl, sources.nodes, sources.proxy1024.as_ref())
        .map_err(|e| format!("策略组装配失败: {e}"))?;
    assemble::validate_no_implicit_and_rules(&tpl)?;
    Ok((tpl, direct_layer, source))
}

/// 网络层失败的错误前缀，见 `template::MSG_FETCH_FAILED`。
const MSG_SUB_FETCH_FAILED: &str = "订阅拉取失败";
const MSG_SUB_READ_FAILED: &str = "订阅读取失败";

/// 订阅抓取：带 5MB 上限，防止机场响应过大拖垮服务。
fn fetch_subscription_bounded(url: &str, timeout: Duration) -> Result<String, String> {
    fetch_subscription_with_timeout(url, timeout)
}

fn fetch_subscription_with_timeout(
    url: &str,
    timeout: std::time::Duration,
) -> Result<String, String> {
    let res = crate::clashapi::agent_with_timeout(timeout)
        .get(url)
        .call()
        .map_err(|e| format!("{MSG_SUB_FETCH_FAILED}: {e}"))?;
    let mut body = String::new();
    std::io::Read::take(res.into_body().into_reader(), MAX_SUB_BODY as u64 + 1)
        .read_to_string(&mut body)
        .map_err(|e| format!("{MSG_SUB_READ_FAILED}: {e}"))?;
    if body.len() > MAX_SUB_BODY {
        return Err(format!(
            "订阅响应超过 {}MB 上限",
            MAX_SUB_BODY / 1024 / 1024
        ));
    }
    Ok(body)
}

/// 单次 /sub 各阶段的耗时，只在 debug 日志里输出。
struct StageClock {
    last: Instant,
    marks: Vec<(&'static str, u128)>,
}

impl StageClock {
    fn new() -> Self {
        Self {
            last: Instant::now(),
            marks: Vec::new(),
        }
    }

    fn mark(&mut self, stage: &'static str) {
        let now = Instant::now();
        self.marks
            .push((stage, now.duration_since(self.last).as_millis()));
        self.last = now;
    }

    fn summary(&self) -> String {
        self.marks
            .iter()
            .map(|(stage, ms)| format!("{stage}={ms}ms"))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// 单次 /sub 失败：`reason` 进日志与响应体；`detail` 只在 debug 级别输出。
///
/// 常规日志保持一行可扫读，debug 时补阶段、耗时与完整错误（如内核 stderr 全文）。
#[derive(Debug)]
struct SubFailure {
    reason: String,
    stage: &'static str,
    timings: String,
    detail: String,
}

impl SubFailure {
    fn new(stage: &'static str, reason: String, clock: &StageClock) -> Self {
        Self {
            detail: reason.clone(),
            reason,
            stage,
            timings: clock.summary(),
        }
    }

    fn with_detail(self, detail: String) -> Self {
        Self { detail, ..self }
    }

    fn debug_line(&self) -> String {
        format!(
            "GET /sub 失败详情 阶段={} 耗时=[{}] 原因={}",
            self.stage, self.timings, self.detail
        )
    }
}

/// 单次请求完整处理：解密 → 装配 → 合并 → JSON 字符串。
fn handle_sub(
    secret_key: &crypto::CryptoStaticSecret,
    query_d: &str,
    upstream_timeout: Duration,
) -> Result<(String, template::TemplateSource), SubFailure> {
    let mut clock = StageClock::new();
    let plaintext = crypto::decrypt_payload(secret_key, query_d)
        .map_err(|e| SubFailure::new("解密", e, &clock))?;
    clock.mark("解密");
    let payload = parse_payload(&plaintext).map_err(|e| SubFailure::new("载荷解析", e, &clock))?;
    clock.mark("载荷解析");
    let (base, direct_layer, source) = assemble_base(&payload, upstream_timeout)
        .map_err(|e| SubFailure::new("节点与底模装配", e, &clock))?;
    clock.mark("装配");
    // 层名字典序 = 合并优先级：反回环规则优先于一切，overlay 压过底模标量。
    let mut layers: Vec<(&str, &Value)> = Vec::with_capacity(3);
    if let Some(direct) = direct_layer.as_ref() {
        layers.push((kernel::LAYER_DIRECT, direct));
    }
    if let Some(overlay) = payload.overlay.as_ref() {
        layers.push((kernel::LAYER_OVERLAY, overlay));
    }
    layers.push((kernel::LAYER_BASE, &base));
    let merged = kernel::merge_layers(&layers).map_err(|e| {
        SubFailure::new("配置合并", format!("配置合并失败: {e}"), &clock)
            .with_detail(format!("配置合并失败: {}", e.detail()))
    })?;
    clock.mark("合并");
    Ok((merged, source))
}

struct ServerState {
    sk: crypto::CryptoStaticSecret,
    pk_hex: String,
    merge_semaphore: Arc<tokio::sync::Semaphore>,
    upstream_timeout: Duration,
}

#[derive(Deserialize)]
struct SubQuery {
    d: Option<String>,
}

/// 一行请求日志：方法、路径、状态码、耗时；失败时带原因。
fn request_message(
    method: &str,
    path: &str,
    status: StatusCode,
    elapsed_ms: u128,
    detail: &str,
) -> String {
    format!(
        "{method} {path} -> {} ({elapsed_ms}ms){detail}",
        status.as_u16()
    )
}

fn log_request(method: &str, path: &str, status: StatusCode, started: Instant, detail: &str) {
    let level = if status.is_server_error() {
        Level::Error
    } else if status.is_client_error() {
        Level::Warn
    } else {
        Level::Info
    };
    let msg = request_message(method, path, status, started.elapsed().as_millis(), detail);
    logging::log(level, &msg);
}

/// 失败的状态码与对外原因。原因同时写进日志与响应体，因此先脱敏：
/// 错误文本可能夹带订阅地址。
///
/// 解密失败 403；订阅或底模的网络层失败是上游故障：超时 504，其余 502；
/// 载荷与内容校验类错误是 400。
fn sub_failure(e: &str) -> (StatusCode, String) {
    let upstream = [
        MSG_SUB_FETCH_FAILED,
        MSG_SUB_READ_FAILED,
        template::MSG_FETCH_FAILED,
        template::MSG_READ_FAILED,
    ]
    .iter()
    .any(|m| e.contains(m));
    let status = if e.contains("解密失败") || e.contains("Base64URL") || e.contains("载荷长度")
    {
        StatusCode::FORBIDDEN
    } else if upstream && (e.contains("timeout") || e.contains("timed out")) {
        StatusCode::GATEWAY_TIMEOUT
    } else if upstream {
        StatusCode::BAD_GATEWAY
    } else {
        StatusCode::BAD_REQUEST
    };
    (status, logging::scrub(e))
}

/// 容器探针每个周期都会请求，不写日志，避免掩盖真正的请求记录。
async fn handle_healthz() -> impl IntoResponse {
    (StatusCode::OK, "ok")
}

async fn handle_pubkey(State(state): State<Arc<ServerState>>) -> impl IntoResponse {
    let started = Instant::now();
    log_request("GET", "/pubkey", StatusCode::OK, started, "");
    (StatusCode::OK, state.pk_hex.clone())
}

async fn handle_sub_route(
    State(state): State<Arc<ServerState>>,
    Query(query): Query<SubQuery>,
) -> Response {
    let started = Instant::now();
    let Some(d) = query.d.filter(|s| !s.is_empty()) else {
        let reason = "缺少 d 参数";
        log_request(
            "GET",
            "/sub",
            StatusCode::BAD_REQUEST,
            started,
            &format!(" 原因: {reason}"),
        );
        return (StatusCode::BAD_REQUEST, reason).into_response();
    };

    let Ok(permit) = state.merge_semaphore.clone().try_acquire_owned() else {
        log_request(
            "GET",
            "/sub",
            StatusCode::SERVICE_UNAVAILABLE,
            started,
            " 原因: 并发合并队列已满",
        );
        return (StatusCode::SERVICE_UNAVAILABLE, "服务繁忙，请稍后重试").into_response();
    };

    let sk = state.sk.clone();
    let upstream_timeout = state.upstream_timeout;
    let res = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        handle_sub(&sk, &d, upstream_timeout)
    })
    .await;
    match res {
        Ok(Ok((json, src))) => {
            log_request(
                "GET",
                "/sub",
                StatusCode::OK,
                started,
                &format!(" 底模: {}", src.as_str()),
            );
            (
                StatusCode::OK,
                [("Content-Type", "application/json; charset=utf-8")],
                json,
            )
                .into_response()
        }
        Ok(Err(failure)) => {
            let (status, reason) = sub_failure(&failure.reason);
            log_request("GET", "/sub", status, started, &format!(" 原因: {reason}"));
            logging::debug(&failure.debug_line());
            (status, reason).into_response()
        }
        Err(e) => {
            log_request(
                "GET",
                "/sub",
                StatusCode::INTERNAL_SERVER_ERROR,
                started,
                &format!(" 原因: 合并任务异常退出: {e}"),
            );
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("任务调度失败: {e}"),
            )
                .into_response()
        }
    }
}

async fn handle_fallback(req: axum::extract::Request) -> impl IntoResponse {
    let started = Instant::now();
    log_request(
        req.method().as_str(),
        req.uri().path(),
        StatusCode::NOT_FOUND,
        started,
        "",
    );
    (StatusCode::NOT_FOUND, "not found")
}

/// 服务端主循环。
pub fn run(port: u16) -> Result<(), String> {
    let sk_hex = std::env::var("SERVER_PRIVATE_KEY")
        .map_err(|_| "环境变量 SERVER_PRIVATE_KEY 未设置（32 字节 Hex）".to_string())?;
    let sk = crypto::parse_private_key_hex(&sk_hex)?;
    // 公钥由私钥推导，供客户端 encode 自动获取，无需人工配置
    let pk_hex = crypto::derive_public_key_hex(&sk_hex)?;
    let upstream_timeout = crate::settings::upstream_timeout()?;

    let state = Arc::new(ServerState {
        sk,
        pk_hex,
        merge_semaphore: Arc::new(tokio::sync::Semaphore::new(4)),
        upstream_timeout,
    });

    let app = Router::new()
        .route("/healthz", get(handle_healthz))
        .route("/pubkey", get(handle_pubkey))
        .route("/sub", get(handle_sub_route))
        .fallback(handle_fallback)
        .method_not_allowed_fallback(handle_fallback)
        .with_state(state);

    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("启动 Tokio 运行时失败: {e}"))?
        .block_on(async {
            let listener = tokio::net::TcpListener::bind(format!("0.0.0.0:{port}"))
                .await
                .map_err(|e| format!("监听 {port} 失败: {e}"))?;
            logging::info(&format!(
                "sbtools server 监听 0.0.0.0:{port}（上游超时 {}s）",
                upstream_timeout.as_secs()
            ));
            axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = tokio::signal::ctrl_c().await;
                    logging::info("收到中断信号，开始优雅停机");
                })
                .await
                .map_err(|e| format!("服务异常退出: {e}"))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::kernel_unavailable_reason;

    /// 测试只关心参数传递，不关心超时长短；网络不可达由各自用例单独构造。
    const TEST_UPSTREAM_TIMEOUT: Duration = Duration::from_secs(5);

    /// 失败请求的日志必须带路径、状态码、耗时与原因；订阅地址不得进入日志与响应。
    #[test]
    fn failed_request_log_has_path_status_elapsed_and_reason() {
        let e =
            "节点解析失败: 订阅拉取失败: timeout: global (https://airport.example/s?token=SECRET)";
        let (status, reason) = sub_failure(e);
        assert_eq!(status, StatusCode::GATEWAY_TIMEOUT);
        let line = logging::format_line(
            std::time::SystemTime::UNIX_EPOCH,
            Level::Warn,
            &request_message("GET", "/sub", status, 10196, &format!(" 原因: {reason}")),
        );
        for want in [
            "GET /sub -> 504",
            "(10196ms)",
            "订阅拉取失败",
            "timeout: global",
        ] {
            assert!(line.contains(want), "缺少 {want}: {line}");
        }
        for leak in ["SECRET", "airport.example"] {
            assert!(
                !line.contains(leak) && !reason.contains(leak),
                "泄漏 {leak}"
            );
        }
    }

    /// 上游超时是 504，不是 400：用真实的 ureq 超时文本做分类，不手写错误串。
    #[test]
    fn upstream_timeout_maps_to_504() {
        // 只接受连接、永不回应的上游
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/sub", listener.local_addr().unwrap());
        let err = fetch_subscription_with_timeout(&url, std::time::Duration::from_millis(300))
            .unwrap_err();
        let (status, reason) = sub_failure(&format!("节点解析失败: {err}"));
        assert_eq!(status, StatusCode::GATEWAY_TIMEOUT, "实际原因: {reason}");
    }

    #[test]
    fn unreachable_upstream_maps_to_502() {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let err = fetch_subscription_with_timeout(
            &format!("http://127.0.0.1:{port}/sub"),
            std::time::Duration::from_secs(2),
        )
        .unwrap_err();
        let (status, reason) = sub_failure(&format!("节点解析失败: {err}"));
        assert_eq!(status, StatusCode::BAD_GATEWAY, "实际原因: {reason}");
    }

    #[test]
    fn template_fetch_failure_maps_to_upstream_status() {
        assert_eq!(
            sub_failure("底模加载失败: 底模拉取失败 https://h.example/t.json: timeout: global").0,
            StatusCode::GATEWAY_TIMEOUT
        );
        assert_eq!(
            sub_failure("底模加载失败: 底模拉取失败 https://h.example/t.json: http status: 503").0,
            StatusCode::BAD_GATEWAY
        );
    }

    /// 载荷与内容校验类错误仍是 400。
    #[test]
    fn validation_failures_stay_400() {
        for e in [
            "底模加载失败: 底模不是合法 JSON: expected value",
            "节点解析失败: 未解析出任何节点：请检查源列表内容",
            "template_url 仅支持 https，当前: http",
        ] {
            assert_eq!(sub_failure(e).0, StatusCode::BAD_REQUEST, "{e}");
        }
    }

    #[test]
    fn decrypt_failures_map_to_403() {
        assert_eq!(sub_failure("解密失败: x").0, StatusCode::FORBIDDEN);
    }

    #[test]
    fn parse_payload_roundtrip() {
        let payload = json!({
            "subs": ["https://airport.example/sub"],
            "nodes": ["hy2://pass@192.0.2.1:8388?sni=example.com#selfhost"],
            "overlay": {"log": {"level": "warn"}}
        });
        let parsed = parse_payload(&serde_json::to_vec(&payload).unwrap()).unwrap();
        assert_eq!(parsed.subs, vec!["https://airport.example/sub"]);
        assert_eq!(parsed.nodes.len(), 1);
        assert_eq!(parsed.overlay.as_ref().unwrap()["log"]["level"], "warn");
    }

    #[test]
    fn parse_payload_rejects_null_overlay_ok_and_empty_sources() {
        let payload = json!({"subs": [], "nodes": [], "overlay": null});
        let err = parse_payload(&serde_json::to_vec(&payload).unwrap()).unwrap_err();
        assert!(err.contains("均为空"), "实际: {err}");
    }

    #[test]
    fn parse_payload_rejects_non_object_overlay() {
        let payload = json!({"subs": ["https://a.example/s"], "nodes": [], "overlay": "string"});
        let err = parse_payload(&serde_json::to_vec(&payload).unwrap()).unwrap_err();
        assert!(err.contains("JSON Object"), "实际: {err}");
    }

    #[test]
    fn parse_payload_reads_template_url() {
        let payload = json!({
            "subs": ["https://a.example/s"],
            "nodes": [],
            "overlay": null,
            "template_url": "https://example.com/t.json"
        });
        let parsed = parse_payload(&serde_json::to_vec(&payload).unwrap()).unwrap();
        assert_eq!(
            parsed.template_url.as_deref(),
            Some("https://example.com/t.json")
        );

        // 缺字段与显式 null 都视作未配置
        for absent in [
            json!({"subs": ["https://a.example/s"], "nodes": []}),
            json!({"subs": ["https://a.example/s"], "nodes": [], "template_url": null}),
        ] {
            let parsed = parse_payload(&serde_json::to_vec(&absent).unwrap()).unwrap();
            assert!(parsed.template_url.is_none());
        }
    }

    #[test]
    fn parse_payload_rejects_non_string_template_url() {
        let payload = json!({"subs": ["https://a.example/s"], "nodes": [], "template_url": 42});
        let err = parse_payload(&serde_json::to_vec(&payload).unwrap()).unwrap_err();
        assert!(err.contains("template_url"), "实际: {err}");
    }

    #[test]
    fn end_to_end_encrypt_assemble_merge() {
        let Some(reason) = kernel_unavailable_reason() else {
            return run_end_to_end();
        };
        eprintln!("skip: {reason}");
    }

    fn run_end_to_end() {
        let (sk_hex, pk_hex) = crypto::generate_keypair_hex();
        let sk = crypto::parse_private_key_hex(&sk_hex).unwrap();

        let payload = json!({
            "subs": [],
            "nodes": ["hy2://pass@192.0.2.1:8388?sni=example.com#selfhost"],
            "overlay": {"log": {"level": "warn"}}
        });
        let plaintext = serde_json::to_vec(&payload).unwrap();
        let ciphertext =
            crypto::encrypt_payload(&crypto::parse_public_key_hex(&pk_hex).unwrap(), &plaintext)
                .unwrap();

        let (result, source) =
            handle_sub(&sk, &ciphertext, TEST_UPSTREAM_TIMEOUT).expect("端到端解密装配合并成功");
        let merged: Value = serde_json::from_str(&result).unwrap();
        // overlay 覆盖底模 log.level
        assert_eq!(merged["log"]["level"], "warn");
        // 底模 outbounds 与节点被填充
        assert!(merged["outbounds"].as_array().unwrap().len() > 2);
        // 三级回退必须有确定来源（有网=remote，无网=cache/embedded）
        assert!(
            ["remote", "cache", "embedded"].contains(&source.as_str()),
            "意外的底模来源: {}",
            source.as_str()
        );
    }

    #[test]
    fn wrong_key_returns_403_semantics() {
        let (sk_hex, _) = crypto::generate_keypair_hex();
        let sk = crypto::parse_private_key_hex(&sk_hex).unwrap();
        let err = handle_sub(&sk, "not-a-valid-payload", TEST_UPSTREAM_TIMEOUT).unwrap_err();
        assert_eq!(err.stage, "解密", "失败阶段应能定位到解密");
        assert!(
            err.reason.contains("Base64URL")
                || err.reason.contains("载荷长度")
                || err.reason.contains("解密失败"),
            "实际: {}",
            err.reason
        );
    }

    /// 反回环直连规则必须恒定置于最终产物的 route.rules 首位：底模自带嗅探、
    /// clash_mode 与分流规则，任何一条先于它命中都会让节点自身流量走代理而形成回环。
    ///
    /// 断言落在**合并产物**上而不是底模层上：规则曾放在底模里，合并后会被设备
    /// overlay 的规则挤到后面（数组按文件名字典序拼接，overlay 在 base 之前），
    /// 只查底模层会漏掉这个回归。
    #[test]
    fn node_direct_rule_is_pinned_to_first_position() {
        let payload = Payload {
            subs: vec![],
            nodes: vec![
                "hy2://pass@192.0.2.1:8388#a".into(),
                "anytls://pass@[2001:db8::1]:8443#b".into(),
            ],
            overlay: None,
            template_url: None,
        };
        let (base, direct_layer, _) =
            assemble_base(&payload, TEST_UPSTREAM_TIMEOUT).expect("装配失败");
        let direct = direct_layer.expect("应生成反回环层");
        let merged = merge_layers_for_test(&direct, None, &base);
        let rules = merged["route"]["rules"].as_array().expect("rules 为数组");

        let first = &rules[0];
        assert_eq!(first["outbound"], json!("direct"), "首条规则应为直连");
        let cidrs = first["ip_cidr"].as_array().expect("首条应含 ip_cidr");
        for expected in ["192.0.2.1/32", "2001:db8::1/128"] {
            assert!(
                cidrs.iter().any(|c| c == expected),
                "首条 ip_cidr 应含 {expected}，实际: {cidrs:?}"
            );
        }
        // 底模原有的嗅探规则必须仍在，且排在反回环规则之后
        assert!(
            rules.iter().skip(1).any(|r| r["action"] == json!("sniff")),
            "底模嗅探规则不应被丢弃"
        );
        assert!(
            rules.len() > 3,
            "底模原有规则应保留，实际条数: {}",
            rules.len()
        );
    }

    /// 反回环规则必须压过**设备 overlay 的规则**：最危险的用例是 overlay 带一条
    /// 宽泛的代理规则（如按域名后缀把节点域名也代理掉），若它先命中就会形成回环。
    #[test]
    fn node_direct_rule_outranks_overlay_rules() {
        let payload = Payload {
            subs: vec![],
            nodes: vec!["hy2://pass@192.0.2.1:8388#a".into()],
            overlay: None,
            template_url: None,
        };
        let (base, direct_layer, _) =
            assemble_base(&payload, TEST_UPSTREAM_TIMEOUT).expect("装配失败");
        let direct = direct_layer.expect("应生成反回环层");
        let overlay = json!({
            "route": {"rules": [{"domain_suffix": ["192.0.2.1"], "outbound": "proxy"}]}
        });

        let merged = merge_layers_for_test(&direct, Some(&overlay), &base);
        let rules = merged["route"]["rules"].as_array().expect("rules 为数组");
        assert_eq!(
            rules[0]["outbound"],
            json!("direct"),
            "overlay 的规则不得越过反回环规则，实际首条: {}",
            rules[0]
        );
    }

    /// 按生产同样的层名与顺序合并（`handle_sub` 的层构造逻辑）。
    fn merge_layers_for_test(direct: &Value, overlay: Option<&Value>, base: &Value) -> Value {
        let mut layers: Vec<(&str, &Value)> = vec![(kernel::LAYER_DIRECT, direct)];
        if let Some(ov) = overlay {
            layers.push((kernel::LAYER_OVERLAY, ov));
        }
        layers.push((kernel::LAYER_BASE, base));
        let merged = kernel::merge_layers(&layers).expect("合并成功");
        serde_json::from_str(&merged).expect("合法 JSON")
    }

    /// 域名与 IP 节点混用时，00-direct 必须拆成两条独立规则并共同排在最前，
    /// 避免合并成一个对象后因 sing-box AND 语义导致裸 IP 与域名双双失配。
    #[test]
    fn node_direct_rules_split_domain_and_ip_in_merged_config() {
        let payload = Payload {
            subs: vec![],
            nodes: vec![
                "hy2://pass@node.invalid:8388#dom".into(),
                "anytls://pass@192.0.2.1:8443#ip".into(),
            ],
            overlay: None,
            template_url: None,
        };
        let (base, direct_layer, _) =
            assemble_base(&payload, TEST_UPSTREAM_TIMEOUT).expect("装配失败");
        let direct = direct_layer.expect("应生成反回环层");
        let merged = merge_layers_for_test(&direct, None, &base);
        assemble::validate_no_implicit_and_rules(&merged).expect("合并产物不得含隐式 AND");

        let rules = merged["route"]["rules"].as_array().expect("rules 为数组");
        assert_eq!(rules[0]["outbound"], json!("direct"));
        assert_eq!(rules[0]["domain"], json!("node.invalid"));
        assert!(rules[0].get("ip_cidr").is_none());

        assert_eq!(rules[1]["outbound"], json!("direct"));
        assert_eq!(rules[1]["ip_cidr"], json!("192.0.2.1/32"));
        assert!(rules[1].get("domain").is_none());
    }

    /// 域名节点只生成 domain 规则，避免为解析出的地址创建直连规则。
    #[test]
    fn node_direct_rule_for_domain_does_not_add_resolved_ip() {
        let payload = Payload {
            subs: vec![],
            nodes: vec!["hy2://pass@localhost:8388#dom".into()],
            overlay: None,
            template_url: None,
        };
        let (_, direct_layer, _) =
            assemble_base(&payload, TEST_UPSTREAM_TIMEOUT).expect("装配失败");
        let rule = &direct_layer.expect("应生成反回环层")["route"]["rules"][0];

        assert_eq!(rule["outbound"], json!("direct"));
        assert_eq!(rule["domain"], json!(["localhost"]));
        assert!(rule.get("ip_cidr").is_none());
    }

    /// 无 overlay 时 merge 仍须产出配置；overlay 存在时覆盖底模同名标量。
    /// 这两条是「提交了 overlay 却没生效」与「没提交 overlay 就失败」两类事故的分界。
    #[test]
    fn overlay_overrides_base_after_merge() {
        let Some(reason) = kernel_unavailable_reason() else {
            return run_overlay_overrides();
        };
        eprintln!("skip: {reason}");
    }

    fn run_overlay_overrides() {
        let (sk_hex, pk_hex) = crypto::generate_keypair_hex();
        let sk = crypto::parse_private_key_hex(&sk_hex).unwrap();
        let pk = crypto::parse_public_key_hex(&pk_hex).unwrap();

        // 无 overlay：merge 结果仍须是合法 JSON 且带 outbounds
        let no_overlay = json!({
            "subs": [],
            "nodes": ["hy2://pass@192.0.2.1:8388#a"],
        });
        let ct = crypto::encrypt_payload(&pk, &serde_json::to_vec(&no_overlay).unwrap()).unwrap();
        let (merged, _) = handle_sub(&sk, &ct, TEST_UPSTREAM_TIMEOUT).expect("无 overlay 应成功");
        let v: Value = serde_json::from_str(&merged).unwrap();
        assert!(v["outbounds"].is_array(), "应产出 outbounds");

        // 有 overlay：log.level 被覆盖，且底模的入站结构保留（overlay 是叠加不是替换）
        let with_overlay = json!({
            "subs": [],
            "nodes": ["hy2://pass@192.0.2.1:8388#a"],
            "overlay": {"log": {"level": "debug"}},
        });
        let ct2 =
            crypto::encrypt_payload(&pk, &serde_json::to_vec(&with_overlay).unwrap()).unwrap();
        let (merged2, _) = handle_sub(&sk, &ct2, TEST_UPSTREAM_TIMEOUT).expect("有 overlay 应成功");
        let v2: Value = serde_json::from_str(&merged2).unwrap();
        assert_eq!(v2["log"]["level"], json!("debug"));
        assert!(v2["inbounds"].is_array(), "底模入站不应被 overlay 抹掉");
    }

    #[test]
    fn parse_payload_rejects_overlay_forbidden_path_fields_and_bad_subs() {
        for overlay in [
            json!({"outbounds": [{"type": "ssh", "tag": "x", "private_key_path": "/etc/passwd"}]}),
            json!({"inbounds": [{"type": "http", "tls": {"certificate_path": "/etc/passwd"}}]}),
            json!({"outbounds": [{"type": "anytls", "tls": {"ech": {"config_path": "/etc/passwd"}}}]}),
        ] {
            let payload = json!({
                "subs": [],
                "nodes": ["hy2://pass@192.0.2.1:8388#a"],
                "overlay": overlay,
            });
            let err = parse_payload(&serde_json::to_vec(&payload).unwrap())
                .expect_err("服务端必须拒绝含路径字段的 overlay");
            assert!(err.contains("禁用字段"), "实际: {err}");
        }

        let bad_sub = json!({
            "subs": ["file:///etc/passwd"],
            "nodes": [],
        });
        let err = parse_payload(&serde_json::to_vec(&bad_sub).unwrap())
            .expect_err("服务端必须拒绝非 http(s) 订阅 URL");
        assert!(err.contains("http"), "实际: {err}");

        let non_str = json!({
            "subs": [],
            "nodes": [123],
        });
        let err = parse_payload(&serde_json::to_vec(&non_str).unwrap())
            .expect_err("nodes 含非字符串项必须报错");
        assert!(err.contains("nodes"), "实际: {err}");
    }

    #[test]
    fn node_tag_with_pipe_survives_server_assembly() {
        let payload = Payload {
            subs: vec![],
            nodes: vec!["hy2://pass@192.0.2.1:8388#香港|IEPL".into()],
            overlay: None,
            template_url: None,
        };
        let (base, _, _) =
            assemble_base(&payload, TEST_UPSTREAM_TIMEOUT).expect("含竖线的节点标签不应被截断");
        let tags: Vec<&str> = base["outbounds"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|o| o["tag"].as_str())
            .collect();
        assert!(tags.contains(&"香港|IEPL"), "实际 tags: {tags:?}");
    }
}
