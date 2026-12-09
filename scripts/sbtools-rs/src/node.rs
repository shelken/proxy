//! 节点 URI 解析：hysteria2 / hy2、anytls、shadowsocks（SIP002 + legacy）、socks5。
//! 无法识别或非法的参数 fail-fast。

use std::collections::{BTreeMap, HashSet};

use base64::Engine;
use serde_json::{Map, Value, json};

fn parse_url(raw: &str) -> Result<url::Url, String> {
    url::Url::parse(raw).map_err(|e| format!("URI 解析失败: {e}"))
}

fn percent_decode(s: &str) -> String {
    percent_encoding::percent_decode_str(s)
        .decode_utf8_lossy()
        .into_owned()
}

fn query_get(url: &url::Url, key: &str) -> Option<String> {
    url.query_pairs()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.into_owned())
}

fn query_get_any(url: &url::Url, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| query_get(url, k))
}

fn extract_unsupported_query_names(query: &str, supported: &[&str]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut names = Vec::new();
    for (key, _) in url::form_urlencoded::parse(query.as_bytes()) {
        if key.is_empty() || supported.contains(&key.as_ref()) {
            continue;
        }
        let name = if key.len() <= 64
            && key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            key.into_owned()
        } else {
            "<无法显示>".to_string()
        };
        if seen.insert(name.clone()) {
            names.push(name);
        }
    }
    names
}

fn record_unsupported_queries(
    query: &str,
    supported: &[&str],
    unsupported_queries: &mut BTreeMap<String, usize>,
) {
    for name in extract_unsupported_query_names(query, supported) {
        *unsupported_queries.entry(name).or_default() += 1;
    }
}

fn tag_from_hash(url: &url::Url, default: &str) -> String {
    match url.fragment() {
        Some(f) if !f.is_empty() => percent_decode(f),
        _ => default.to_string(),
    }
}

/// hysteria2 与 anytls 的 userinfo 既可能是单密码（pass@ / :pass@），也可能是 user:pass@。
fn decode_userinfo_auth(u: &url::Url) -> String {
    let user = percent_decode(u.username());
    let pass = u.password().map(percent_decode);
    match (user.is_empty(), pass) {
        (false, Some(p)) => format!("{user}:{p}"),
        (false, None) => user,
        (true, Some(p)) => p,
        (true, None) => String::new(),
    }
}

fn extract_host(u: &url::Url, proto: &str, raw: &str) -> Result<String, String> {
    u.host_str()
        .map(|h| h.trim_start_matches('[').trim_end_matches(']'))
        .filter(|h| !h.is_empty())
        .map(str::to_string)
        .ok_or_else(|| format!("{proto} URI 缺少服务器地址：{raw}"))
}

fn parse_bool_flag(raw: &str, key: &str, proto: &str) -> Result<bool, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" => Ok(true),
        "0" | "false" => Ok(false),
        other => Err(format!(
            "{proto} URI 非法 {key} 参数 '{other}'（仅支持 0/1/true/false）"
        )),
    }
}

fn parse_network(raw: &str, proto: &str) -> Result<&'static str, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "tcp" => Ok("tcp"),
        "udp" => Ok("udp"),
        other => Err(format!(
            "{proto} URI 非法 network 参数 '{other}'（仅支持 tcp/udp）"
        )),
    }
}

fn parse_alpn(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

fn parse_mbps(raw: &str, key: &str) -> Result<u64, String> {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    let num_str = lower.strip_suffix("mbps").unwrap_or(&lower).trim();
    let value: u64 = num_str
        .parse()
        .map_err(|_| format!("hysteria2 URI 非法 {key} 参数 '{trimmed}'（需为正整数 Mbps）"))?;
    if value == 0 {
        return Err(format!(
            "hysteria2 URI 非法 {key} 参数 '{trimmed}'（需大于 0）"
        ));
    }
    Ok(value)
}

fn decode_sha256_to_base64(token: &str) -> Result<String, String> {
    let trimmed = token.trim();
    let hex_candidate: String = trimmed.chars().filter(|c| *c != ':').collect();
    if hex_candidate.len() == 64 && hex_candidate.bytes().all(|b| b.is_ascii_hexdigit()) {
        let bytes = hex::decode(&hex_candidate)
            .map_err(|e| format!("pin-pubkey-sha256 hex 解码失败：{e}"))?;
        return Ok(base64::engine::general_purpose::STANDARD.encode(bytes));
    }
    let normalized = trimmed.replace('-', "+").replace('_', "/");
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(normalized.as_bytes())
        .or_else(|_| {
            base64::engine::general_purpose::STANDARD_NO_PAD
                .decode(normalized.trim_end_matches('=').as_bytes())
        })
        .map_err(|_| {
            format!("非法 pin-pubkey-sha256 值（需为 32 字节 SHA-256 的 hex 或 base64）：{trimmed}")
        })?;
    if bytes.len() != 32 {
        return Err(format!(
            "非法 pin-pubkey-sha256 长度（期望 32 字节，实际 {} 字节）：{trimmed}",
            bytes.len()
        ));
    }
    Ok(base64::engine::general_purpose::STANDARD.encode(bytes))
}

fn parse_sha256_pins(raw: &str) -> Result<Vec<String>, String> {
    let mut pins = Vec::new();
    for part in raw.split(',') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        pins.push(decode_sha256_to_base64(trimmed)?);
    }
    if pins.is_empty() {
        return Err("pin-pubkey-sha256 参数不能为空".into());
    }
    Ok(pins)
}

fn apply_tls_pubkey_pin(u: &url::Url, tls: &mut Map<String, Value>) -> Result<(), String> {
    if query_get(u, "pinSHA256").is_some() {
        return Err(
            "不支持 pinSHA256（官方语义为整证书 DER 指纹，sing-box 1.14 仅支持公钥 SPKI 钉扎）；请改用 pin-pubkey-sha256"
                .into(),
        );
    }
    if let Some(pin) = query_get(u, "pin-pubkey-sha256") {
        tls.insert(
            "certificate_public_key_sha256".into(),
            json!(parse_sha256_pins(&pin)?),
        );
    }
    Ok(())
}

fn parse_port_value(raw: &str) -> Result<u16, String> {
    let port: u16 = raw
        .trim()
        .parse()
        .map_err(|_| format!("hysteria2 URI 非法端口 '{raw}'"))?;
    if port == 0 {
        return Err("hysteria2 URI 端口不能为 0".into());
    }
    Ok(port)
}

fn parse_port_specs(raw: &str) -> Result<Vec<String>, String> {
    let mut ports = Vec::new();
    for part in raw.split(',') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            return Err(format!("hysteria2 URI 包含空端口段：{raw}"));
        }
        if let Some((a, b)) = trimmed.split_once('-').or_else(|| trimmed.split_once(':')) {
            let start = parse_port_value(a)?;
            let end = parse_port_value(b)?;
            if start > end {
                return Err(format!("hysteria2 URI 端口范围起始大于结束：{trimmed}"));
            }
            ports.push(format!("{start}:{end}"));
        } else {
            let p = parse_port_value(trimmed)?;
            ports.push(format!("{p}:{p}"));
        }
    }
    if ports.is_empty() {
        return Err("hysteria2 URI 端口列表不能为空".into());
    }
    Ok(ports)
}

/// 若 authority 端口段包含多端口/范围（如 `:123,5000-6000`），先剥离出来再交给 `url::Url` 解析。
fn split_authority_multiport(raw: &str) -> (String, Option<String>) {
    let Some(scheme_end) = raw.find("://") else {
        return (raw.to_string(), None);
    };
    let auth_start = scheme_end + 3;
    let rest = &raw[auth_start..];
    let auth_end_rel = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..auth_end_rel];
    let host_offset = authority.rfind('@').map_or(0, |i| i + 1);
    let host_port = &authority[host_offset..];

    let port_colon_rel = if host_port.starts_with('[') {
        host_port
            .find(']')
            .and_then(|close| host_port[close + 1..].starts_with(':').then_some(close + 1))
    } else {
        host_port.find(':')
    };
    let Some(colon) = port_colon_rel else {
        return (raw.to_string(), None);
    };
    let port_spec = &host_port[colon + 1..];
    if !port_spec.contains([',', '-']) {
        return (raw.to_string(), None);
    }

    let cut_start = auth_start + host_offset + colon;
    let cut_end = auth_start + auth_end_rel;
    let mut normalized = String::with_capacity(raw.len());
    normalized.push_str(&raw[..cut_start]);
    normalized.push_str(&raw[cut_end..]);
    (normalized, Some(port_spec.to_string()))
}

fn apply_common_dial_fields(
    u: &url::Url,
    outbound: &mut Map<String, Value>,
    proto: &str,
    allow_network: bool,
) -> Result<(), String> {
    if let Some(detour) = query_get(u, "detour").filter(|d| !d.is_empty()) {
        outbound.insert("detour".into(), json!(detour));
    }
    if allow_network && let Some(network) = query_get(u, "network") {
        outbound.insert("network".into(), json!(parse_network(&network, proto)?));
    }
    if let Some(delay) =
        query_get_any(u, &["fallback-delay", "fallback_delay"]).filter(|d| !d.is_empty())
    {
        outbound.insert("fallback_delay".into(), json!(delay));
    }
    Ok(())
}

/// hysteria2:// 或 hy2:// → sing-box hysteria2 出站。
pub fn parse_hysteria2(
    raw: &str,
    unsupported_queries: &mut BTreeMap<String, usize>,
) -> Result<Value, String> {
    let (normalized, auth_multiport) = split_authority_multiport(raw);
    let u = parse_url(&normalized)?;
    record_unsupported_queries(
        u.query().unwrap_or(""),
        &[
            "sni",
            "insecure",
            "alpn",
            "pin-pubkey-sha256",
            "obfs",
            "obfs-password",
            "mport",
            "hop-interval",
            "hop_interval",
            "up",
            "upmbps",
            "down",
            "downmbps",
            "network",
            "detour",
            "fallback-delay",
            "fallback_delay",
        ],
        unsupported_queries,
    );
    let host = extract_host(&u, "hysteria2", raw)?;
    let auth = decode_userinfo_auth(&u);
    if auth.is_empty() {
        return Err(format!("hysteria2 URI 缺少密码：{raw}"));
    }

    let mut multiports = Vec::new();
    if let Some(spec) = auth_multiport {
        multiports.extend(parse_port_specs(&spec)?);
    }
    if let Some(mport) = query_get(&u, "mport").filter(|v| !v.is_empty()) {
        multiports.extend(parse_port_specs(&mport)?);
    }

    let single_port: u16 = u.port().unwrap_or(443);
    let default_tag = if multiports.is_empty() {
        format!("Hysteria2 {host}:{single_port}")
    } else {
        format!("Hysteria2 {host}:{}", multiports[0])
    };
    let tag = tag_from_hash(&u, &default_tag);

    let mut tls = Map::new();
    tls.insert("enabled".into(), json!(true));
    let sni = query_get(&u, "sni")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| host.clone());
    tls.insert("server_name".into(), json!(sni));
    let insecure = match query_get(&u, "insecure") {
        Some(v) => parse_bool_flag(&v, "insecure", "hysteria2")?,
        None => false,
    };
    tls.insert("insecure".into(), json!(insecure));
    if let Some(alpn) = query_get(&u, "alpn") {
        let list = parse_alpn(&alpn);
        if !list.is_empty() {
            tls.insert("alpn".into(), json!(list));
        }
    }
    apply_tls_pubkey_pin(&u, &mut tls)?;

    let mut outbound = Map::new();
    outbound.insert("type".into(), json!("hysteria2"));
    outbound.insert("tag".into(), json!(tag));
    outbound.insert("server".into(), json!(host));
    if multiports.is_empty() {
        outbound.insert("server_port".into(), json!(single_port));
    } else {
        outbound.insert("server_ports".into(), json!(multiports));
    }
    if let Some(hop) =
        query_get_any(&u, &["hop-interval", "hop_interval"]).filter(|v| !v.is_empty())
    {
        outbound.insert("hop_interval".into(), json!(hop));
    }
    if let Some(up) = query_get_any(&u, &["up", "upmbps"]).filter(|v| !v.is_empty()) {
        outbound.insert("up_mbps".into(), json!(parse_mbps(&up, "up")?));
    }
    if let Some(down) = query_get_any(&u, &["down", "downmbps"]).filter(|v| !v.is_empty()) {
        outbound.insert("down_mbps".into(), json!(parse_mbps(&down, "down")?));
    }
    outbound.insert("password".into(), json!(auth));
    outbound.insert("tls".into(), Value::Object(tls));
    if let Some(obfs_type) = query_get(&u, "obfs").filter(|v| !v.is_empty()) {
        outbound.insert(
            "obfs".into(),
            json!({
                "type": obfs_type,
                "password": query_get(&u, "obfs-password").unwrap_or_default(),
            }),
        );
    }
    apply_common_dial_fields(&u, &mut outbound, "hysteria2", true)?;
    Ok(Value::Object(outbound))
}

/// anytls:// → sing-box anytls 出站（字段语义按官方 anytls.md）。
pub fn parse_anytls(
    raw: &str,
    unsupported_queries: &mut BTreeMap<String, usize>,
) -> Result<Value, String> {
    let u = parse_url(raw)?;
    record_unsupported_queries(
        u.query().unwrap_or(""),
        &[
            "sni",
            "insecure",
            "alpn",
            "fp",
            "pin-pubkey-sha256",
            "idle-session-check-interval",
            "idle-session-timeout",
            "min-idle-session",
            "detour",
            "fallback-delay",
            "fallback_delay",
        ],
        unsupported_queries,
    );
    let host = extract_host(&u, "anytls", raw)?;
    let port: u16 = u.port().unwrap_or(443);
    let default_tag = format!("AnyTLS {host}:{port}");
    let tag = tag_from_hash(&u, &default_tag);
    let password = decode_userinfo_auth(&u);
    if password.is_empty() {
        return Err(format!("anytls URI 缺少密码：{raw}"));
    }

    let mut tls = Map::new();
    tls.insert("enabled".into(), json!(true));
    if let Some(sni) = query_get(&u, "sni").filter(|s| !s.is_empty()) {
        tls.insert("server_name".into(), json!(sni));
    }
    if let Some(insecure) = query_get(&u, "insecure") {
        tls.insert(
            "insecure".into(),
            json!(parse_bool_flag(&insecure, "insecure", "anytls")?),
        );
    }
    if let Some(alpn) = query_get(&u, "alpn") {
        let list = parse_alpn(&alpn);
        if !list.is_empty() {
            tls.insert("alpn".into(), json!(list));
        }
    }
    if let Some(fp) = query_get(&u, "fp").filter(|s| !s.is_empty()) {
        tls.insert("utls".into(), json!({"enabled": true, "fingerprint": fp}));
    }
    apply_tls_pubkey_pin(&u, &mut tls)?;

    let mut outbound = Map::new();
    outbound.insert("type".into(), json!("anytls"));
    outbound.insert("tag".into(), json!(tag));
    outbound.insert("server".into(), json!(host));
    outbound.insert("server_port".into(), json!(port));
    outbound.insert("password".into(), json!(password));
    outbound.insert("tls".into(), Value::Object(tls));
    for (src, dst) in [
        ("idle-session-check-interval", "idle_session_check_interval"),
        ("idle-session-timeout", "idle_session_timeout"),
    ] {
        if let Some(v) = query_get(&u, src).filter(|s| !s.is_empty()) {
            outbound.insert(dst.into(), json!(v));
        }
    }
    if let Some(v) = query_get(&u, "min-idle-session").filter(|s| !s.is_empty()) {
        let count: u64 = v
            .trim()
            .parse()
            .map_err(|_| format!("anytls URI 非法 min-idle-session 参数 '{v}'（需为非负整数）"))?;
        outbound.insert("min_idle_session".into(), json!(count));
    }
    apply_common_dial_fields(&u, &mut outbound, "anytls", false)?;
    Ok(Value::Object(outbound))
}

fn apply_shadowsocks_queries(
    query_str: &str,
    outbound: &mut Map<String, Value>,
) -> Result<(), String> {
    for (k, v) in url::form_urlencoded::parse(query_str.as_bytes()) {
        match k.as_ref() {
            "plugin" if !v.is_empty() => {
                if let Some((name, opts)) = v.split_once(';') {
                    if !name.is_empty() {
                        outbound.insert("plugin".into(), json!(name));
                        if !opts.is_empty() {
                            outbound.insert("plugin_opts".into(), json!(opts));
                        }
                    }
                } else {
                    outbound.insert("plugin".into(), json!(v));
                }
            }
            "network" => {
                outbound.insert("network".into(), json!(parse_network(&v, "ss")?));
            }
            "detour" if !v.is_empty() => {
                outbound.insert("detour".into(), json!(v));
            }
            "fallback-delay" | "fallback_delay" if !v.is_empty() => {
                outbound.insert("fallback_delay".into(), json!(v));
            }
            _ => {}
        }
    }
    Ok(())
}

/// shadowsocks URI（SIP002 及 legacy base64 整段格式）→ sing-box 出站。
pub fn parse_shadowsocks(
    raw: &str,
    unsupported_queries: &mut BTreeMap<String, usize>,
) -> Result<Value, String> {
    let (tag, main_all) = match raw.find('#') {
        Some(i) => (percent_decode(&raw[i + 1..]), &raw[..i]),
        None => ("Shadowsocks".to_string(), raw),
    };
    let mut main_part = main_all
        .strip_prefix("ss://")
        .unwrap_or(main_all)
        .to_string();
    let query_str = if let Some(q) = main_part.find('?') {
        let qs = main_part[q + 1..].to_string();
        main_part.truncate(q);
        qs
    } else {
        String::new()
    };
    if !query_str.is_empty() {
        record_unsupported_queries(
            &query_str,
            &[
                "plugin",
                "network",
                "detour",
                "fallback-delay",
                "fallback_delay",
            ],
            unsupported_queries,
        );
    }

    let decode_std = |s: &str| -> Option<String> {
        let normalized = s.replace('-', "+").replace('_', "/");
        base64::engine::general_purpose::STANDARD
            .decode(normalized.as_bytes())
            .or_else(|_| {
                base64::engine::general_purpose::STANDARD_NO_PAD
                    .decode(normalized.trim_end_matches('=').as_bytes())
            })
            .ok()
            .and_then(|b| String::from_utf8(b).ok())
    };

    let cred_and_host: (String, String) = if let Some(at) = main_part.rfind('@') {
        let userinfo = &main_part[..at];
        let host = main_part[at + 1..].to_string();
        let decoded = decode_std(userinfo).unwrap_or_else(|| percent_decode(userinfo));
        (decoded, host)
    } else {
        let decoded =
            decode_std(&main_part).ok_or("无法解析 ss URI：既无 @ 分隔也不是合法 legacy 格式")?;
        let at = decoded
            .rfind('@')
            .ok_or("无法解析 ss URI：既无 @ 分隔也不是合法 legacy 格式")?;
        (decoded[..at].to_string(), decoded[at + 1..].to_string())
    };

    let (cred, host_part) = cred_and_host;
    let sep = cred
        .find(':')
        .ok_or("ss URI userinfo 缺少 method:password 分隔")?;
    let method = &cred[..sep];
    let password = &cred[sep + 1..];

    let (server, server_port): (&str, u16) = if host_part.starts_with('[') {
        let close = host_part
            .find(']')
            .ok_or(format!("无法解析 ss 服务器地址：{host_part}"))?;
        let port = host_part[close + 1..]
            .strip_prefix(':')
            .and_then(|p| p.parse().ok())
            .ok_or(format!("无法解析 ss 服务器地址：{host_part}"))?;
        (&host_part[1..close], port)
    } else {
        let sep = host_part
            .rfind(':')
            .ok_or(format!("无法解析 ss 服务器地址：{host_part}"))?;
        let port = host_part[sep + 1..]
            .parse()
            .map_err(|_| format!("无法解析 ss 服务器地址：{host_part}"))?;
        (&host_part[..sep], port)
    };
    if method.is_empty() || password.is_empty() || server.is_empty() {
        return Err("ss URI 字段不完整（method/password/server/port）".into());
    }

    let mut outbound = Map::new();
    outbound.insert("type".into(), json!("shadowsocks"));
    outbound.insert("tag".into(), json!(tag));
    outbound.insert("server".into(), json!(server));
    outbound.insert("server_port".into(), json!(server_port));
    outbound.insert("method".into(), json!(method));
    outbound.insert("password".into(), json!(password));

    if !query_str.is_empty() {
        apply_shadowsocks_queries(&query_str, &mut outbound)?;
    }

    Ok(Value::Object(outbound))
}

/// socks:// 或 socks5:// → sing-box socks5 出站。
pub fn parse_socks(
    raw: &str,
    unsupported_queries: &mut BTreeMap<String, usize>,
) -> Result<Value, String> {
    let u = parse_url(raw)?;
    record_unsupported_queries(
        u.query().unwrap_or(""),
        &["detour", "network", "fallback-delay", "fallback_delay"],
        unsupported_queries,
    );
    let host = extract_host(&u, "socks", raw)?;
    let port: u16 = u.port().unwrap_or(1080);
    let default_tag = format!("SOCKS {host}:{port}");
    let tag = tag_from_hash(&u, &default_tag);

    let mut outbound = Map::new();
    outbound.insert("type".into(), json!("socks"));
    outbound.insert("tag".into(), json!(tag));
    outbound.insert("server".into(), json!(host));
    outbound.insert("server_port".into(), json!(port));
    outbound.insert("version".into(), json!("5"));
    if !u.username().is_empty() {
        outbound.insert("username".into(), json!(percent_decode(u.username())));
    }
    if let Some(password) = u.password() {
        outbound.insert("password".into(), json!(percent_decode(password)));
    }
    apply_common_dial_fields(&u, &mut outbound, "socks", true)?;
    Ok(Value::Object(outbound))
}

/// `1024proxy://` 模板凭据：由客户端单条节点传入，服务端用于渲染底模中的 1024proxy 占位出站。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proxy1024Credentials {
    pub username: String,
    pub password: String,
    pub server: Option<String>,
    pub server_port: Option<u16>,
    pub detour: Option<String>,
}

/// 判断 URI 是否为 1024proxy 模板凭据声明（规范写法 `proxy1024://`，兼容 `1024proxy://`）。
#[must_use]
pub fn is_1024proxy_uri(uri: &str) -> bool {
    let trimmed = uri.trim();
    trimmed.starts_with("proxy1024://") || trimmed.starts_with("1024proxy://")
}

/// `proxy1024://user:pass[@host[:port]][?detour=...]`（兼容 `1024proxy://`）→ 模板凭据。
///
/// 不带 `@host` 时仅提供账号密码，网关、端口与 detour 使用底模默认值；
/// 带 `@host` / `:port` / `?detour=` 时覆盖底模对应字段。
pub fn parse_1024proxy_uri(
    raw: &str,
    unsupported_queries: &mut BTreeMap<String, usize>,
) -> Result<Proxy1024Credentials, String> {
    let trimmed = raw.trim();
    let rest = trimmed
        .strip_prefix("proxy1024://")
        .or_else(|| trimmed.strip_prefix("1024proxy://"))
        .ok_or_else(|| "1024proxy URI 必须以 proxy1024:// 或 1024proxy:// 开头".to_string())?;
    let authority_end = rest.find(['?', '#']).unwrap_or(rest.len());
    let has_host = rest[..authority_end].contains('@');
    let normalized = if has_host {
        format!("socks5://{rest}")
    } else {
        format!(
            "socks5://{}@placeholder.invalid{}",
            &rest[..authority_end],
            &rest[authority_end..]
        )
    };
    let u = url::Url::parse(&normalized).map_err(|_| "1024proxy URI 格式非法".to_string())?;
    record_unsupported_queries(u.query().unwrap_or(""), &["detour"], unsupported_queries);

    let username = percent_decode(u.username());
    if username.is_empty() {
        return Err("1024proxy URI 缺少用户名（格式：proxy1024://user:pass[@host:port]）".into());
    }
    let password = u
        .password()
        .map(percent_decode)
        .filter(|p| !p.is_empty())
        .ok_or_else(|| {
            "1024proxy URI 缺少密码（格式：proxy1024://user:pass[@host:port]）".to_string()
        })?;

    let server = if has_host {
        let host = u
            .host_str()
            .map(|h| h.trim_start_matches('[').trim_end_matches(']'))
            .filter(|h| !h.is_empty())
            .ok_or_else(|| "1024proxy URI 缺少服务器地址".to_string())?;
        Some(host.to_string())
    } else {
        None
    };
    let server_port = if has_host { u.port() } else { None };
    let detour = match query_get(&u, "detour") {
        Some(d) => {
            let trimmed_d = d.trim();
            if trimmed_d.is_empty() {
                return Err("1024proxy URI 的 detour 参数不能为空".into());
            }
            Some(trimmed_d.to_string())
        }
        None => None,
    };

    Ok(Proxy1024Credentials {
        username,
        password,
        server,
        server_port,
        detour,
    })
}

/// 入口分发：按 scheme 分派到具体解析器。
pub fn parse_node_uri(
    uri: &str,
    unsupported_queries: &mut BTreeMap<String, usize>,
) -> Result<Value, String> {
    let trimmed = uri.trim();
    if trimmed.starts_with("hysteria2://") || trimmed.starts_with("hy2://") {
        return parse_hysteria2(trimmed, unsupported_queries);
    }
    if trimmed.starts_with("anytls://") {
        return parse_anytls(trimmed, unsupported_queries);
    }
    if trimmed.starts_with("ss://") {
        return parse_shadowsocks(trimmed, unsupported_queries);
    }
    if trimmed.starts_with("socks://") || trimmed.starts_with("socks5://") {
        return parse_socks(trimmed, unsupported_queries);
    }
    let scheme = trimmed.split("://").next().unwrap_or(trimmed);
    Err(format!(
        "不支持的节点协议：{scheme}（只支持 ss/hysteria2/hy2/anytls/socks/socks5）"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const HY2_URI: &str = "hy2://pass@192.0.2.1:8388?sni=example.com#selfhost";
    const ANYTLS_URI: &str = "anytls://pass2@192.0.2.2:8443?sni=cdn.example.net#AnyNode";

    fn ss_sip002_uri() -> String {
        let userinfo = base64::engine::general_purpose::STANDARD.encode("aes-128-gcm:fx");
        format!("ss://{userinfo}@192.0.2.10:8388#HK-01")
    }

    #[test]
    fn hy2_uri_maps_to_hysteria2_outbound() {
        let node = parse_node_uri(HY2_URI, &mut BTreeMap::new()).expect("hy2 解析失败");
        assert_eq!(node["type"], json!("hysteria2"));
        assert_eq!(node["tag"], json!("selfhost"));
        assert_eq!(node["server"], json!("192.0.2.1"));
        assert_eq!(node["server_port"], json!(8388));
        assert_eq!(node["password"], json!("pass"));
        assert_eq!(node["tls"]["enabled"], json!(true));
        assert_eq!(node["tls"]["server_name"], json!("example.com"));
        assert_eq!(node["tls"]["insecure"], json!(false));
    }

    #[test]
    fn hy2_defaults_when_uri_omits_port_and_tag() {
        let node = parse_node_uri("hysteria2://pass@192.0.2.9", &mut BTreeMap::new())
            .expect("hy2 解析失败");
        assert_eq!(node["server_port"], json!(443));
        assert_eq!(node["tag"], json!("Hysteria2 192.0.2.9:443"));
        assert_eq!(node["tls"]["server_name"], json!("192.0.2.9"));

        let v6 = parse_node_uri("hy2://pass@[2001:db8::1]:8388#v6", &mut BTreeMap::new())
            .expect("hy2 IPv6 解析失败");
        assert_eq!(v6["server"], json!("2001:db8::1"));
        assert_eq!(v6["tls"]["server_name"], json!("2001:db8::1"));

        let err_pw = parse_node_uri("hy2://@192.0.2.9:443#t", &mut BTreeMap::new())
            .expect_err("hy2 缺密码应报错");
        assert!(err_pw.contains("密码"), "实际: {err_pw}");

        let anytls_v6 = parse_node_uri("anytls://pass@[2001:db8::2]:8443#v6", &mut BTreeMap::new())
            .expect("anytls IPv6 解析失败");
        assert_eq!(anytls_v6["server"], json!("2001:db8::2"));
    }

    #[test]
    fn hy2_full_official_params_pin_multiport_userpass_and_bandwidth() {
        let pin_hex = "00:11:22:33:44:55:66:77:88:99:aa:bb:cc:dd:ee:ff:00:11:22:33:44:55:66:77:88:99:aa:bb:cc:dd:ee:ff";
        let expected_b64 = base64::engine::general_purpose::STANDARD.encode(
            hex::decode("00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff")
                .unwrap(),
        );
        let uri = format!(
            "hysteria2://alice:s3cr3t@example.com:123,5000-6000/?sni=real.example.com&insecure=0&alpn=h3,h3-29&pin-pubkey-sha256={pin_hex}&obfs=salamander&obfs-password=obfs1&hop-interval=45s&up=100mbps&down=200&network=udp#oc-jp"
        );
        let mut unsupported = BTreeMap::new();
        let node = parse_node_uri(&uri, &mut unsupported).expect("hy2 完整参数解析失败");
        assert!(unsupported.is_empty(), "不应有未识别参数: {unsupported:?}");
        assert_eq!(node["password"], json!("alice:s3cr3t"));
        assert!(node.get("server_port").is_none());
        assert_eq!(node["server_ports"], json!(["123:123", "5000:6000"]));
        assert_eq!(node["hop_interval"], json!("45s"));
        assert_eq!(node["up_mbps"], json!(100));
        assert_eq!(node["down_mbps"], json!(200));
        assert_eq!(node["network"], json!("udp"));
        assert_eq!(
            node["obfs"],
            json!({"type": "salamander", "password": "obfs1"})
        );
        assert_eq!(node["tls"]["alpn"], json!(["h3", "h3-29"]));
        assert_eq!(
            node["tls"]["certificate_public_key_sha256"],
            json!([expected_b64])
        );
    }

    #[test]
    fn hy2_mport_query_and_base64_pin_and_rejects_bad_pin() {
        let pin_b64 = base64::engine::general_purpose::STANDARD.encode([0xABu8; 32]);
        let uri = format!(
            "hy2://pass@[2001:db8::1]:10357?mport=20000-20010,30000&pin-pubkey-sha256={pin_b64}#hop"
        );
        let node = parse_node_uri(&uri, &mut BTreeMap::new()).expect("mport+base64 解析失败");
        assert_eq!(node["server"], json!("2001:db8::1"));
        assert!(node.get("server_port").is_none());
        assert_eq!(node["server_ports"], json!(["20000:20010", "30000:30000"]));
        assert_eq!(
            node["tls"]["certificate_public_key_sha256"],
            json!([pin_b64])
        );

        let bad_pin = parse_node_uri(
            "hy2://pass@192.0.2.1:443?pin-pubkey-sha256=deadbeef",
            &mut BTreeMap::new(),
        )
        .expect_err("短 pin-pubkey-sha256 必须报错");
        assert!(bad_pin.contains("pin-pubkey-sha256"), "实际: {bad_pin}");

        let bad_range = parse_node_uri("hy2://pass@192.0.2.1:6000-5000", &mut BTreeMap::new())
            .expect_err("倒序端口段必须报错");
        assert!(bad_range.contains("端口"), "实际: {bad_range}");
    }

    #[test]
    fn anytls_uri_maps_fields_and_requires_password() {
        let node = parse_node_uri(ANYTLS_URI, &mut BTreeMap::new()).expect("anytls 解析失败");
        assert_eq!(node["type"], json!("anytls"));
        assert_eq!(node["tag"], json!("AnyNode"));
        assert_eq!(node["server"], json!("192.0.2.2"));
        assert_eq!(node["server_port"], json!(8443));
        assert_eq!(node["password"], json!("pass2"));
        assert_eq!(node["tls"]["enabled"], json!(true));
        assert_eq!(node["tls"]["server_name"], json!("cdn.example.net"));

        let err = parse_node_uri("anytls://@192.0.2.2:8443#t", &mut BTreeMap::new())
            .expect_err("缺密码应报错");
        assert!(err.contains("anytls"), "实际: {err}");
    }

    #[test]
    fn anytls_parses_min_idle_session_as_integer_and_pin_and_fallback_delay() {
        let pin_b64 = base64::engine::general_purpose::STANDARD.encode([0xCDu8; 32]);
        let uri = format!(
            "anytls://p@example.com:5444?sni=example.com&pin-pubkey-sha256={pin_b64}&min-idle-session=2&idle-session-check-interval=30s&idle-session-timeout=30s&fallback-delay=300ms#a"
        );
        let mut unsupported = BTreeMap::new();
        let node = parse_node_uri(&uri, &mut unsupported).expect("anytls 完整参数解析失败");
        assert!(unsupported.is_empty(), "不应有未识别参数: {unsupported:?}");
        assert_eq!(node["min_idle_session"], json!(2));
        assert_eq!(node["idle_session_check_interval"], json!("30s"));
        assert_eq!(node["idle_session_timeout"], json!("30s"));
        assert_eq!(node["fallback_delay"], json!("300ms"));
        assert_eq!(
            node["tls"]["certificate_public_key_sha256"],
            json!([pin_b64])
        );

        let err = parse_node_uri(
            "anytls://p@example.com:5444?min-idle-session=abc",
            &mut BTreeMap::new(),
        )
        .expect_err("非数字 min-idle-session 必须报错");
        assert!(err.contains("min-idle-session"), "实际: {err}");
    }

    #[test]
    fn anytls_default_tag_uses_host_and_port() {
        let node = parse_node_uri("anytls://pass@192.0.2.7", &mut BTreeMap::new())
            .expect("anytls 解析失败");
        assert_eq!(node["tag"], json!("AnyTLS 192.0.2.7:443"));
    }

    #[test]
    fn ss_sip002_uri_decodes_base64_userinfo_and_plugin() {
        let node =
            parse_node_uri(&ss_sip002_uri(), &mut BTreeMap::new()).expect("ss SIP002 解析失败");
        assert_eq!(node["type"], json!("shadowsocks"));
        assert_eq!(node["tag"], json!("HK-01"));
        assert_eq!(node["server"], json!("192.0.2.10"));
        assert_eq!(node["server_port"], json!(8388));
        assert_eq!(node["method"], json!("aes-128-gcm"));
        assert_eq!(node["password"], json!("fx"));

        let with_plugin = parse_node_uri(
            "ss://YWVzLTEyOC1nY206Zng=@192.0.2.10:8388?plugin=obfs-local%3Bobfs%3Dhttp%3Bobfs-host%3Dexample.com&fallback-delay=300ms#p",
            &mut BTreeMap::new(),
        )
        .expect("ss plugin 解析失败");
        assert_eq!(with_plugin["plugin"], json!("obfs-local"));
        assert_eq!(
            with_plugin["plugin_opts"],
            json!("obfs=http;obfs-host=example.com")
        );
        assert_eq!(with_plugin["fallback_delay"], json!("300ms"));
    }

    #[test]
    fn ss_legacy_uri_decodes_whole_payload() {
        let inner =
            base64::engine::general_purpose::STANDARD.encode("aes-128-gcm:fx@192.0.2.11:8388");
        let node = parse_node_uri(&format!("ss://{inner}#JP-01"), &mut BTreeMap::new())
            .expect("ss legacy 解析失败");
        assert_eq!(node["type"], json!("shadowsocks"));
        assert_eq!(node["tag"], json!("JP-01"));
        assert_eq!(node["server"], json!("192.0.2.11"));
        assert_eq!(node["server_port"], json!(8388));
        assert_eq!(node["method"], json!("aes-128-gcm"));
    }

    #[test]
    fn ss_uri_parses_ipv6_literal_host() {
        let userinfo = base64::engine::general_purpose::STANDARD.encode("aes-128-gcm:fx");
        let node = parse_node_uri(
            &format!("ss://{userinfo}@[2001:db8::10]:8388#v6"),
            &mut BTreeMap::new(),
        )
        .expect("ss IPv6 解析失败");
        assert_eq!(node["server"], json!("2001:db8::10"));
        assert_eq!(node["server_port"], json!(8388));
    }

    #[test]
    fn unsupported_scheme_reports_scheme_name() {
        let err = parse_node_uri("vmess://xxx", &mut BTreeMap::new()).expect_err("vmess 应被拒绝");
        assert!(err.contains("vmess"), "实际: {err}");

        let err2 = parse_node_uri("trojan://pass@a.example:443", &mut BTreeMap::new())
            .expect_err("trojan 应被拒绝");
        assert!(err2.contains("trojan"), "实际: {err2}");
    }

    #[test]
    fn query_names_filters_supported_and_deduplicates() {
        let query = "sni=a.com&insecure=1&foo=1&bar=2&foo=3";
        let unsupported = extract_unsupported_query_names(query, &["sni", "insecure"]);
        assert_eq!(unsupported, vec!["foo", "bar"]);
    }

    #[test]
    fn query_names_masks_invalid_characters_and_overlong() {
        let overlong_key = "a".repeat(65);
        let query = format!("normal-key=1&bad%key=2&{overlong_key}=3");
        let unsupported = extract_unsupported_query_names(&query, &[]);
        assert_eq!(unsupported, vec!["normal-key", "<无法显示>"]);
    }

    #[test]
    fn hy2_and_anytls_and_ss_with_unknown_params_still_parse() {
        let hy2 = "hy2://pass@192.0.2.1:8388?sni=example.com&unknown_opt=1#tag1";
        let node = parse_node_uri(hy2, &mut BTreeMap::new()).expect("hy2 解析应该成功");
        assert_eq!(node["type"], json!("hysteria2"));

        let anytls = "anytls://pass@192.0.2.2:8443?sni=example.com&custom=val#tag2";
        let node2 = parse_node_uri(anytls, &mut BTreeMap::new()).expect("anytls 解析应该成功");
        assert_eq!(node2["type"], json!("anytls"));

        let ss = "ss://YWVzLTEyOC1nY206Zng=@192.0.2.10:8388?plugin=obfs#tag3";
        let node3 = parse_node_uri(ss, &mut BTreeMap::new()).expect("ss 解析应该成功");
        assert_eq!(node3["type"], json!("shadowsocks"));
    }

    #[test]
    fn socks_uri_maps_credentials_detour_and_network() {
        let uri = "socks://acct-region-TR:p%40ss%3A1@socks.example.invalid:3000?detour=1024proxy&network=tcp#1024-tr";
        let node = parse_node_uri(uri, &mut BTreeMap::new()).expect("socks 解析失败");
        assert_eq!(node["type"], json!("socks"));
        assert_eq!(node["version"], json!("5"));
        assert_eq!(node["tag"], json!("1024-tr"));
        assert_eq!(node["server"], json!("socks.example.invalid"));
        assert_eq!(node["server_port"], json!(3000));
        assert_eq!(node["username"], json!("acct-region-TR"));
        assert_eq!(node["password"], json!("p@ss:1"));
        assert_eq!(node["detour"], json!("1024proxy"));
        assert_eq!(node["network"], json!("tcp"));
    }

    #[test]
    fn socks5_defaults_and_rejects_invalid_inputs() {
        let node = parse_node_uri("socks5://[2001:db8::5]", &mut BTreeMap::new())
            .expect("无认证 socks5 IPv6 解析失败");
        assert_eq!(node["server"], json!("2001:db8::5"));
        assert_eq!(node["server_port"], json!(1080));
        assert_eq!(node["tag"], json!("SOCKS 2001:db8::5:1080"));
        assert!(node.get("username").is_none());
        assert!(node.get("password").is_none());
        assert!(node.get("detour").is_none());

        let err_net = parse_node_uri("socks://192.0.2.1:1080?network=quic", &mut BTreeMap::new())
            .expect_err("非法 network 应报错");
        assert!(err_net.contains("network"), "实际: {err_net}");

        let err_host =
            parse_node_uri("socks://:1080", &mut BTreeMap::new()).expect_err("缺少主机名应报错");
        assert!(
            err_host.contains("empty host") || err_host.contains("缺少服务器地址"),
            "实际: {err_host}"
        );
    }

    #[test]
    fn rejects_official_pin_sha256_to_prevent_spki_mismatch() {
        let cert_hash = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";
        let hy2_err = parse_node_uri(
            &format!("hy2://pass@example.com:443?insecure=1&pinSHA256={cert_hash}#hy2"),
            &mut BTreeMap::new(),
        )
        .expect_err("hy2 传入官方 pinSHA256 必须报错");
        assert!(hy2_err.contains("pinSHA256"), "实际: {hy2_err}");
        assert!(hy2_err.contains("pin-pubkey-sha256"), "实际: {hy2_err}");

        let pin_b64 = base64::engine::general_purpose::STANDARD.encode([0x42u8; 32]);
        let anytls_err = parse_node_uri(
            &format!("anytls://pass@example.com:443?pinSHA256={pin_b64}#anytls"),
            &mut BTreeMap::new(),
        )
        .expect_err("anytls 传入 pinSHA256 必须报错");
        assert!(anytls_err.contains("pinSHA256"), "实际: {anytls_err}");
        assert!(
            anytls_err.contains("pin-pubkey-sha256"),
            "实际: {anytls_err}"
        );
    }

    #[test]
    fn parsed_outbounds_pass_sing_box_check() {
        let pin_b64 = base64::engine::general_purpose::STANDARD.encode([0x42u8; 32]);
        let hy2 = parse_node_uri(
            &format!(
                "hysteria2://user:pass@example.com:10357,20000-20010/?sni=example.com&alpn=h3&pin-pubkey-sha256={pin_b64}&obfs=salamander&obfs-password=obfs&hop-interval=30s&up=100&down=100#hy2"
            ),
            &mut BTreeMap::new(),
        )
        .expect("hy2 解析失败");
        let anytls = parse_node_uri(
            &format!(
                "anytls://pass@example.com:5444?sni=example.com&pin-pubkey-sha256={pin_b64}&min-idle-session=2&idle-session-check-interval=30s&idle-session-timeout=30s&fallback-delay=300ms#anytls"
            ),
            &mut BTreeMap::new(),
        )
        .expect("anytls 解析失败");
        let cfg = json!({ "outbounds": [hy2, anytls] });
        crate::kernel::kernel_check(&cfg)
            .expect("生成的 hysteria2 / anytls 出站必须通过 sing-box check");
    }

    #[test]
    fn proxy1024_uri_parses_minimal_and_full_forms() {
        let mut unsupported = BTreeMap::new();
        let minimal = parse_1024proxy_uri("proxy1024://acct:p%40ss", &mut unsupported)
            .expect("最简 proxy1024 URI 解析失败");
        assert!(unsupported.is_empty());
        assert_eq!(minimal.username, "acct");
        assert_eq!(minimal.password, "p@ss");
        assert_eq!(minimal.server, None);
        assert_eq!(minimal.server_port, None);
        assert_eq!(minimal.detour, None);

        let full = parse_1024proxy_uri(
            "1024proxy://acct:secret@us.1024proxy.io:3000?detour=1024proxy#1024",
            &mut unsupported,
        )
        .expect("完整 1024proxy URI 解析失败");
        assert_eq!(full.username, "acct");
        assert_eq!(full.password, "secret");
        assert_eq!(full.server.as_deref(), Some("us.1024proxy.io"));
        assert_eq!(full.server_port, Some(3000));
        assert_eq!(full.detour.as_deref(), Some("1024proxy"));

        let err_pw = parse_1024proxy_uri("proxy1024://acct@us.1024proxy.io:3000", &mut unsupported)
            .expect_err("缺密码应报错");
        assert!(err_pw.contains("密码"), "实际: {err_pw}");

        let err_user = parse_1024proxy_uri("proxy1024://:secret", &mut unsupported)
            .expect_err("缺用户名应报错");
        assert!(err_user.contains("用户名"), "实际: {err_user}");
        assert!(!err_user.contains("secret"), "错误消息不得回显密码");
    }
}
