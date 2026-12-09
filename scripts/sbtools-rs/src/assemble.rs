//! 装配：源列表 → 完整 sing-box 配置（订阅解析 + 标签唯一化 + 策略组填充 + local 覆盖）。
//! 语义对齐旧 endpoint.ts 的 buildConfig / mergeLocalConfig。

use std::collections::BTreeMap;

use serde_json::{Value, json};

/// 保留标签 = 底模 outbounds 与 endpoints 的标签；两者与节点共用一个 tag 命名空间，
/// 节点名撞上时必须让位，否则内核报 duplicate outbound/endpoint tag。
pub fn reserved_tags(template: &Value) -> Vec<String> {
    ["outbounds", "endpoints"]
        .iter()
        .filter_map(|k| template[*k].as_array())
        .flatten()
        .filter_map(|o| o["tag"].as_str())
        .map(str::to_string)
        .collect()
}

/// 订阅原文 → 节点数组。base64 整段或纯 URI 列表均可；坏行带行号报错。
pub fn parse_subscription_body(
    body: &str,
    unsupported_queries: &mut BTreeMap<String, usize>,
) -> Result<Vec<Value>, String> {
    let mut decoded = body.trim().to_string();
    if !decoded.contains("://") {
        let normalized: String = decoded.chars().filter(|c| !c.is_whitespace()).collect();
        decoded = base64::Engine::decode(
            &base64::engine::general_purpose::STANDARD,
            normalized.as_bytes(),
        )
        .ok()
        .and_then(|b| String::from_utf8(b).ok())
        .ok_or("订阅内容 base64 解码失败")?;
    }
    let lines: Vec<&str> = decoded
        .split('\n')
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.is_empty() {
        return Err("订阅内容为空".into());
    }
    lines
        .iter()
        .enumerate()
        .map(|(i, line)| {
            crate::node::parse_node_uri(line, unsupported_queries)
                .map_err(|e| format!("订阅第 {} 行解析失败：{e}", i + 1))
        })
        .collect()
}

/// 节点标签唯一化：避开保留标签与彼此重名。
fn assign_tags(nodes: &mut [Value], reserved: &[String]) {
    let mut taken: std::collections::HashSet<String> = reserved.iter().cloned().collect();
    for (index, node) in nodes.iter_mut().enumerate() {
        let base = node["tag"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or_else(|| format!("node-{}", index + 1), str::to_string);
        let mut tag = base.clone();
        if taken.contains(&tag) {
            tag = format!("{base}-node");
            let mut suffix = 2;
            while taken.contains(&tag) {
                tag = format!("{base}-node-{suffix}");
                suffix += 1;
            }
        }
        node["tag"] = json!(tag);
        taken.insert(tag);
    }
}

/// 节点是否经上游出站二跳拨号（带非空 detour）。
/// 二跳节点不直接连物理网卡，也不属于一跳基础节点通配池。
fn is_detoured_node(node: &Value) -> bool {
    node.get("detour")
        .and_then(Value::as_str)
        .is_some_and(|d| !d.is_empty())
}

/// sing-box 单条非 logical 规则里彼此为独立目标匹配器的字段：
/// 同一对象出现两个及以上即形成隐式 AND（如 `domain` + `ip_cidr`），通常属于误用。
const TARGET_MATCH_KEYS: &[&str] = &[
    "domain",
    "domain_suffix",
    "domain_keyword",
    "domain_regex",
    "ip_cidr",
    "ip_is_private",
    "rule_set",
    "process_name",
    "process_path",
    "process_path_regex",
    "package_name",
];

fn validate_rule_list(rules: &[Value], section: &str) -> Result<(), String> {
    for (idx, rule) in rules.iter().enumerate() {
        let Some(obj) = rule.as_object() else {
            continue;
        };
        if obj.get("type").and_then(Value::as_str) == Some("logical") {
            if let Some(children) = obj.get("rules").and_then(Value::as_array) {
                validate_rule_list(children, &format!("{section}[{idx}].rules"))?;
            }
            continue;
        }
        let hits: Vec<&str> = TARGET_MATCH_KEYS
            .iter()
            .copied()
            .filter(|k| obj.contains_key(*k))
            .collect();
        if hits.len() >= 2 {
            return Err(format!(
                "{section}[{idx}] 同对象并列了多个目标匹配字段 {hits:?}（sing-box 中为 AND 而非 OR），请拆成多条规则或显式使用 logical 规则"
            ));
        }
    }
    Ok(())
}

/// 校验配置内 `route.rules` / `dns.rules` 不含隐式多目标 AND 规则。
pub fn validate_no_implicit_and_rules(config: &Value) -> Result<(), String> {
    for (top, label) in [("route", "route.rules"), ("dns", "dns.rules")] {
        if let Some(rules) = config
            .get(top)
            .and_then(|s| s.get("rules"))
            .and_then(Value::as_array)
        {
            validate_rule_list(rules, label)?;
        }
    }
    Ok(())
}

/// 节点全集 + 底模直连出站标签 → 反回环直连规则列表：
/// `domain` 与 `ip_cidr` 必须拆成独立规则，避免同对象触发 sing-box 的 AND 语义。
/// 带 detour 的二跳节点通过上游代理拨号，跳过直连规则，避免把中继服务器强制直连。
pub fn generate_node_direct_rules(nodes: &[Value], outbound_tag: &str) -> Vec<Value> {
    let mut domains: Vec<String> = Vec::new();
    let mut cidrs: Vec<String> = Vec::new();
    for node in nodes {
        if is_detoured_node(node) {
            continue;
        }
        let Some(server) = node["server"].as_str() else {
            continue;
        };
        // url crate 的 host_str() 对 IPv6 返回 "[2001:db8::1]"，剥括号
        let server = server.trim().trim_start_matches('[').trim_end_matches(']');
        if server.is_empty() {
            continue;
        }
        if let Ok(ip) = server.parse::<std::net::IpAddr>() {
            let cidr = if ip.is_ipv6() {
                format!("{server}/128")
            } else {
                format!("{server}/32")
            };
            if !cidrs.contains(&cidr) {
                cidrs.push(cidr);
            }
        } else {
            if domains.iter().any(|d| d == server) {
                continue;
            }
            domains.push(server.to_string());
        }
    }
    let mut rules = Vec::new();
    if !domains.is_empty() {
        rules.push(json!({
            "domain": domains,
            "outbound": outbound_tag,
        }));
    }
    if !cidrs.is_empty() {
        rules.push(json!({
            "ip_cidr": cidrs,
            "outbound": outbound_tag,
        }));
    }
    rules
}

fn is_policy_group(ob: &Value) -> bool {
    matches!(ob["type"].as_str(), Some("selector" | "urltest"))
}

/// 底模直连出站标签：优先 `tag == "direct"` 的 `direct` 出站，否则取首个 `type == "direct"` 的非空标签。
pub fn direct_outbound_tag(template: &Value) -> Option<&str> {
    let outbounds = template["outbounds"].as_array()?;
    let mut first = None;
    for tag in outbounds
        .iter()
        .filter(|o| o["type"].as_str() == Some("direct"))
        .filter_map(|o| o["tag"].as_str().filter(|t| !t.is_empty()))
    {
        if tag == "direct" {
            return Some(tag);
        }
        first.get_or_insert(tag);
    }
    first
}

/// 正则字符串 → regex（TS 版 (?i) 前缀语义对齐）。非法正则必须报错：
/// 静默跳过会让过滤条件悄悄失效，策略组混进本该被滤掉的节点。
fn compile_pattern(item: &str) -> Result<regex::Regex, String> {
    // strip 后必须重新拼回 (?i)：直接用剥掉前缀的 pat 编译会变成大小写敏感，
    // 节点名的小写国家后缀（hk-01 等）全部漏匹配。
    match item.strip_prefix("(?i)") {
        Some(rest) => regex::Regex::new(&format!("(?i){rest}")),
        None => regex::Regex::new(item),
    }
    .map_err(|e| format!("策略组过滤模式 '{item}' 不是合法正则: {e}"))
}

/// 展开单个策略组的占位成员列表：静态出站/endpoint、组引用与精确节点 tag 原样保留，正则仅匹配一跳节点。
fn expand_selector_pool(
    sel: &Value,
    direct_tags: &[&str],
    static_tags: &std::collections::HashSet<&str>,
    all_node_tags: &std::collections::HashSet<&str>,
    group_tags: &std::collections::HashSet<&str>,
) -> Result<(String, Vec<String>), String> {
    let self_tag = sel["tag"].as_str().unwrap_or("");
    let mut expanded: Vec<String> = Vec::new();
    for item in sel["outbounds"].as_array().into_iter().flatten() {
        let Some(item_str) = item.as_str() else {
            continue;
        };
        if static_tags.contains(item_str)
            || all_node_tags.contains(item_str)
            || group_tags.contains(item_str)
        {
            expanded.push(item_str.to_string());
            continue;
        }
        let re = compile_pattern(item_str)?;
        expanded.extend(
            direct_tags
                .iter()
                .filter(|t| re.is_match(t))
                .map(|t| (*t).to_string()),
        );
    }
    let mut seen = std::collections::HashSet::new();
    expanded.retain(|t| t != self_tag && seen.insert(t.clone()));
    Ok((self_tag.to_string(), expanded))
}

/// 策略组填充：底模声明 selector/urltest 的 outbounds 占位项展开为真实节点标签。
///
/// 组之间可以互相引用（如 anthropic → openai）。订阅里没有某个组对应的节点时该组会被
/// 剔除，此时任何引用它的组都必须同步剪掉这个引用，否则产物留下悬空 tag，
/// 内核启动直接 FATAL `dependency[xxx] not found`。
///
/// 一跳节点参与正则展开（如 `.*`、地区正则）与精确引用；二跳节点（带 `detour`）
/// 仅能通过精确 tag 显式引入，避免被 `.*` 拉进通用出口或上游分组造成成环。
///
/// 判活是「能否传递地落到具体节点/静态出站/endpoint」：迭代到最小不动点，
/// 保证剔除空组后不留悬空引用；其余字段原样透传底模，服务端绝不回填或改写策略开关。
fn populate_selectors(template: &Value, nodes: &[Value]) -> Result<Vec<Value>, String> {
    let declared: Vec<&Value> = template["outbounds"]
        .as_array()
        .map_or_default(|a| a.iter().filter(|o| is_policy_group(o)).collect());
    let static_tags: std::collections::HashSet<&str> = template["outbounds"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|o| !is_policy_group(o))
        .chain(template["endpoints"].as_array().into_iter().flatten())
        .filter_map(|o| o["tag"].as_str())
        .collect();
    let all_node_tags: std::collections::HashSet<&str> =
        nodes.iter().filter_map(|n| n["tag"].as_str()).collect();
    let direct_tags: Vec<&str> = nodes
        .iter()
        .filter(|n| !is_detoured_node(n))
        .filter_map(|n| n["tag"].as_str())
        .collect();
    let is_terminal = |item: &str| static_tags.contains(item) || all_node_tags.contains(item);
    let group_tags: std::collections::HashSet<&str> =
        declared.iter().filter_map(|s| s["tag"].as_str()).collect();

    let pools: Vec<(String, Vec<String>)> = declared
        .iter()
        .map(|sel| {
            expand_selector_pool(sel, &direct_tags, &static_tags, &all_node_tags, &group_tags)
        })
        .collect::<Result<Vec<_>, String>>()?;

    let mut alive: std::collections::HashSet<String> = std::collections::HashSet::new();
    loop {
        let mut changed = false;
        for (tag, refs) in &pools {
            if alive.contains(tag) {
                continue;
            }
            if refs.iter().any(|r| is_terminal(r) || alive.contains(r)) {
                alive.insert(tag.clone());
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    let declared_result: Vec<Value> = declared
        .iter()
        .filter_map(|sel| {
            let tag = sel["tag"].as_str().unwrap_or("");
            let kept: Vec<String> =
                pools
                    .iter()
                    .find(|(t, _)| t == tag)
                    .map_or_default(|(_, refs)| {
                        refs.iter()
                            .filter(|r| is_terminal(r) || alive.contains(*r))
                            .cloned()
                            .collect()
                    });
            if kept.is_empty() {
                crate::logging::warn(&format!(
                    "策略组 '{tag}' 无匹配节点,已跳过(订阅缺少该地区节点或模式失效)"
                ));
                return None;
            }
            let mut out = (*sel).clone();
            out["outbounds"] = json!(kept);
            if let Some(default) = out.get("default").and_then(|d| d.as_str())
                && !kept.iter().any(|k| k == default)
                && let Some(obj) = out.as_object_mut()
            {
                obj.remove("default");
            }
            Some(out)
        })
        .collect::<Vec<Value>>();
    Ok(declared_result)
}

/// 1024proxy 底模占位出站中的用户名、密码与自动会话 ID 占位符。
pub const PLACEHOLDER_1024_USER: &str = "${1024_USER}";
pub const PLACEHOLDER_1024_PASS: &str = "${1024_PASS}";
pub const PLACEHOLDER_1024_SID: &str = "${1024_SID}";

/// 源列表解析结果：普通节点全集 + 可选的 1024proxy 模板凭据。
#[derive(Debug, Clone)]
pub struct CollectedSources {
    pub nodes: Vec<Value>,
    pub proxy1024: Option<crate::node::Proxy1024Credentials>,
}

/// 结构化源列表 → 节点全集与可选 1024proxy 模板凭据（私有节点保序前插，机场订阅原序追加）。
pub fn collect_sources<F>(
    subs: &[String],
    node_uris: &[String],
    mut fetch_subscription: F,
) -> Result<CollectedSources, String>
where
    F: FnMut(&str) -> Result<String, String>,
{
    let mut private_nodes: Vec<Value> = Vec::with_capacity(node_uris.len());
    let mut airport_nodes: Vec<Value> = Vec::new();
    let mut proxy1024: Option<crate::node::Proxy1024Credentials> = None;
    let mut unsupported_queries = BTreeMap::new();

    for uri in node_uris.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
        if crate::node::is_1024proxy_uri(uri) {
            if proxy1024.is_some() {
                return Err("nodes 中只能配置一条 1024proxy:// 凭据".into());
            }
            proxy1024 = Some(crate::node::parse_1024proxy_uri(
                uri,
                &mut unsupported_queries,
            )?);
            continue;
        }
        private_nodes.push(crate::node::parse_node_uri(uri, &mut unsupported_queries)?);
    }
    for url in subs.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
        let body = fetch_subscription(url)?;
        airport_nodes.extend(parse_subscription_body(&body, &mut unsupported_queries)?);
    }

    let mut nodes = private_nodes;
    nodes.extend(airport_nodes);
    if nodes.is_empty() {
        return Err("未解析出任何节点：请检查源列表内容".into());
    }
    for (name, count) in unsupported_queries {
        crate::logging::warn(&format!("节点 URL 参数 {name} 未应用（{count} 个节点）"));
    }
    Ok(CollectedSources { nodes, proxy1024 })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum VisitState {
    Visiting,
    Visited,
}

fn dfs_outbound_cycle<'a>(
    node: &'a str,
    edges: &std::collections::HashMap<&'a str, Vec<&'a str>>,
    state: &mut std::collections::HashMap<&'a str, VisitState>,
    stack: &mut Vec<&'a str>,
) -> Result<(), String> {
    state.insert(node, VisitState::Visiting);
    stack.push(node);
    if let Some(deps) = edges.get(node) {
        for &next in deps {
            match state.get(next) {
                Some(VisitState::Visiting) => {
                    let start = stack.iter().position(|&n| n == next).unwrap_or(0);
                    let mut cycle: Vec<&str> = stack[start..].to_vec();
                    cycle.push(next);
                    return Err(format!("出站依赖成环: {}", cycle.join(" -> ")));
                }
                Some(VisitState::Visited) => {}
                None => dfs_outbound_cycle(next, edges, state, stack)?,
            }
        }
    }
    stack.pop();
    state.insert(node, VisitState::Visited);
    Ok(())
}

/// 校验所有出站与 endpoint 的 `detour` 目标存在且整个出站依赖图无环。
fn validate_outbound_graph(
    outbounds: &[Value],
    endpoints: &[Value],
    available: &std::collections::HashSet<String>,
) -> Result<(), String> {
    let mut edges: std::collections::HashMap<&str, Vec<&str>> = std::collections::HashMap::new();
    for ob in outbounds.iter().chain(endpoints.iter()) {
        let Some(tag) = ob["tag"].as_str() else {
            continue;
        };
        let deps = edges.entry(tag).or_default();
        if let Some(detour) = ob.get("detour").and_then(Value::as_str)
            && !detour.is_empty()
        {
            if !available.contains(detour) {
                return Err(format!("出站 '{tag}' 的 detour 目标 '{detour}' 不存在"));
            }
            deps.push(detour);
        }
        if is_policy_group(ob)
            && let Some(members) = ob["outbounds"].as_array()
        {
            for member in members.iter().filter_map(Value::as_str) {
                deps.push(member);
            }
        }
    }

    let mut state = std::collections::HashMap::new();
    let mut stack = Vec::new();
    let mut roots: Vec<&str> = edges.keys().copied().collect();
    roots.sort_unstable();
    for root in roots {
        if !state.contains_key(root) {
            dfs_outbound_cycle(root, &edges, &mut state, &mut stack)?;
        }
    }
    Ok(())
}

fn rewrite_dangling_ref(
    slot: &mut Value,
    available: &std::collections::HashSet<String>,
    fallback: &str,
    desc: &str,
) {
    if let Some(orig) = slot.as_str()
        && !orig.is_empty()
        && !available.contains(orig)
    {
        let orig = orig.to_string();
        crate::logging::warn(&format!(
            "{desc} '{orig}' 指向的组无节点已剔除，回退 '{fallback}'（不改写内核会 FATAL）"
        ));
        *slot = Value::from(fallback);
    }
}

fn rewrite_dangling_outbound_refs(
    template: &mut Value,
    available: &std::collections::HashSet<String>,
    fallback: &str,
) {
    for server in template["dns"]["servers"]
        .as_array_mut()
        .into_iter()
        .flatten()
    {
        let tag = server["tag"].as_str().unwrap_or("?").to_string();
        if let Some(detour) = server.get_mut("detour") {
            rewrite_dangling_ref(
                detour,
                available,
                fallback,
                &format!("dns server '{tag}' 的 detour"),
            );
        }
    }
    for client in template["http_clients"]
        .as_array_mut()
        .into_iter()
        .flatten()
    {
        let tag = client["tag"].as_str().unwrap_or("?").to_string();
        if let Some(detour) = client.get_mut("detour") {
            rewrite_dangling_ref(
                detour,
                available,
                fallback,
                &format!("http_client '{tag}' 的 detour"),
            );
        }
    }
    if let Some(detour) = template
        .get_mut("ntp")
        .and_then(|ntp| ntp.get_mut("detour"))
    {
        rewrite_dangling_ref(detour, available, fallback, "ntp 的 detour");
    }
    if let Some(detour) = template
        .get_mut("experimental")
        .and_then(|exp| exp.get_mut("clash_api"))
        .and_then(|api| api.get_mut("external_ui_download_detour"))
    {
        rewrite_dangling_ref(
            detour,
            available,
            fallback,
            "clash_api 的 external_ui_download_detour",
        );
    }
    if let Some(route) = template.get_mut("route") {
        if let Some(final_tag) = route.get_mut("final") {
            rewrite_dangling_ref(final_tag, available, fallback, "route.final");
        }
        for rule_set in route["rule_set"].as_array_mut().into_iter().flatten() {
            let tag = rule_set["tag"].as_str().unwrap_or("?").to_string();
            if let Some(detour) = rule_set.get_mut("download_detour") {
                rewrite_dangling_ref(
                    detour,
                    available,
                    fallback,
                    &format!("rule_set '{tag}' 的 download_detour"),
                );
            }
        }
        for rule in route["rules"].as_array_mut().into_iter().flatten() {
            if let Some(outbound) = rule.get_mut("outbound") {
                rewrite_dangling_ref(outbound, available, fallback, "路由规则的出站");
            }
        }
    }
}

fn is_1024_template_outbound(ob: &Value) -> bool {
    if is_policy_group(ob) {
        return false;
    }
    let has_user = ob
        .get("username")
        .and_then(Value::as_str)
        .is_some_and(|s| s.contains(PLACEHOLDER_1024_USER));
    let has_pass = ob
        .get("password")
        .and_then(Value::as_str)
        .is_some_and(|s| s.contains(PLACEHOLDER_1024_PASS));
    has_user || has_pass
}

/// 渲染或裁剪底模里的 1024proxy 占位出站，并拦截任何将 1024 节点放入 `urltest` 的配置。
fn resolve_1024_templates(
    template: &mut Value,
    proxy1024: Option<&crate::node::Proxy1024Credentials>,
) -> Result<(), String> {
    let Some(outbounds) = template.get_mut("outbounds").and_then(Value::as_array_mut) else {
        return Err("底模缺少 outbounds 数组".into());
    };

    let template_tags: std::collections::HashSet<String> = outbounds
        .iter()
        .filter(|o| is_1024_template_outbound(o))
        .filter_map(|o| o["tag"].as_str())
        .map(str::to_string)
        .collect();

    if template_tags.is_empty() {
        return Ok(());
    }

    for ob in outbounds.iter() {
        if ob["type"].as_str() != Some("urltest") {
            continue;
        }
        let group_tag = ob["tag"].as_str().unwrap_or("?");
        for member in ob["outbounds"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            if template_tags.contains(member) {
                return Err(format!(
                    "urltest 分组 '{group_tag}' 禁止包含 1024proxy 节点 '{member}'（测速会消耗住宅流量）"
                ));
            }
        }
    }

    let Some(creds) = proxy1024 else {
        outbounds.retain(|o| !is_1024_template_outbound(o));
        return Ok(());
    };

    for ob in outbounds.iter_mut() {
        if !is_1024_template_outbound(ob) {
            continue;
        }
        let Some(obj) = ob.as_object_mut() else {
            continue;
        };
        if let Some(username) = obj.get("username").and_then(Value::as_str) {
            let mut rendered = username.replace(PLACEHOLDER_1024_USER, &creds.username);
            if rendered.contains(PLACEHOLDER_1024_SID) {
                let sid = hex::encode(rand::random::<[u8; 4]>());
                rendered = rendered.replace(PLACEHOLDER_1024_SID, &sid);
            }
            obj.insert("username".into(), Value::String(rendered));
        }
        if let Some(password) = obj.get("password").and_then(Value::as_str) {
            let rendered = password.replace(PLACEHOLDER_1024_PASS, &creds.password);
            obj.insert("password".into(), Value::String(rendered));
        }
        if let Some(server) = &creds.server {
            obj.insert("server".into(), Value::String(server.clone()));
        }
        if let Some(port) = creds.server_port {
            obj.insert("server_port".into(), json!(port));
        }
        if let Some(detour) = &creds.detour {
            obj.insert("detour".into(), Value::String(detour.clone()));
        }
    }
    Ok(())
}

/// 节点全集 + 底模 + 可选 1024proxy 凭据 → 填充完 outbounds 的完整配置（纯内存，零网络）。
pub fn finalize(
    template: &mut Value,
    nodes: Vec<Value>,
    proxy1024: Option<&crate::node::Proxy1024Credentials>,
) -> Result<(), String> {
    resolve_1024_templates(template, proxy1024)?;

    let Some(raw_outbounds) = template["outbounds"].as_array() else {
        return Err("底模缺少 outbounds 数组".into());
    };
    let direct_tag = direct_outbound_tag(template)
        .ok_or("底模缺少 type 为 direct 的直连出站")?
        .to_string();
    let static_outbounds: Vec<Value> = raw_outbounds
        .iter()
        .filter(|o| !is_policy_group(o))
        .cloned()
        .collect();

    let reserved = reserved_tags(template);
    let mut nodes = nodes;
    assign_tags(&mut nodes, &reserved);

    let selectors = populate_selectors(template, &nodes)?;

    let mut outbounds = static_outbounds;
    outbounds.extend(nodes);
    outbounds.extend(selectors);
    template["outbounds"] = Value::Array(outbounds);

    let available: std::collections::HashSet<String> = ["outbounds", "endpoints"]
        .iter()
        .filter_map(|k| template[*k].as_array())
        .flatten()
        .filter_map(|o| o["tag"].as_str())
        .map(str::to_string)
        .collect();
    let endpoints = template["endpoints"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    if let Some(all_outbounds) = template["outbounds"].as_array() {
        validate_outbound_graph(all_outbounds, endpoints, &available)?;
    }

    let fallback = template["route"]["final"]
        .as_str()
        .filter(|t| available.contains(*t))
        .or_else(|| available.contains("proxy").then_some("proxy"))
        .unwrap_or(&direct_tag)
        .to_string();
    rewrite_dangling_outbound_refs(template, &available, &fallback);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    type SubscriptionFetcher = Box<dyn Fn(&str) -> Result<String, String>>;

    struct AssembleInput {
        sources: String,
        fetch_subscription: Option<SubscriptionFetcher>,
    }

    fn finalize(template: &mut Value, nodes: Vec<Value>) -> Result<(), String> {
        super::finalize(template, nodes, None)
    }

    fn collect_nodes(sources: &str, input: &AssembleInput) -> Result<Vec<Value>, String> {
        let mut subs = Vec::new();
        let mut node_uris = Vec::new();
        for source in sources.split('|').map(str::trim).filter(|s| !s.is_empty()) {
            if source.starts_with("http://") || source.starts_with("https://") {
                subs.push(source.to_string());
            } else {
                node_uris.push(source.to_string());
            }
        }
        Ok(
            super::collect_sources(&subs, &node_uris, |url| match &input.fetch_subscription {
                Some(f) => f(url),
                None => crate::template::http_get(url),
            })?
            .nodes,
        )
    }

    /// 回归：(?i) 前缀必须保留大小写不敏感语义。
    /// 修复前 strip 掉前缀后直接编译，小写节点名（hk-02 等）全部漏匹配。
    #[test]
    fn case_insensitive_prefix_is_preserved() {
        let re = compile_pattern("(?i)(港|HK|Hong)").expect("编译失败");
        assert!(re.is_match("HK-01"));
        assert!(re.is_match("hk-02"));
        assert!(re.is_match("HkNode"));
        assert!(!re.is_match("JP-01"));

        let re2 =
            compile_pattern("(?i)(日本|川日|东京|大阪|泉日|埼玉|沪日|深日|JP|Japan)").unwrap();
        assert!(re2.is_match("jp-osaka-01"));
        assert!(re2.is_match("JP-01"));

        // 无前缀的模式保持原语义（大小写敏感）
        let re3 = compile_pattern("HK").unwrap();
        assert!(re3.is_match("HK-01"));
        assert!(!re3.is_match("hk-02"));
    }

    /// 回归：非法正则必须让装配失败，静默跳过会让过滤条件悄悄失效。
    #[test]
    fn invalid_pattern_fails_the_assembly() {
        let err = compile_pattern("([unclosed").expect_err("非法正则必须 Err");
        assert!(err.contains("不是合法正则"), "实际: {err}");
        // 模板里挂着非法过滤模式的组，整条 finalize 必须报错而不是悄悄少过滤
        let mut tpl = crate::template::embedded_template().expect("内嵌底模");
        tpl["outbounds"]
            .as_array_mut()
            .expect("outbounds 为数组")
            .push(json!({
                "type": "selector",
                "tag": "broken-filter",
                "outbounds": ["([unclosed", "direct"]
            }));
        let err = finalize(&mut tpl, Vec::new()).expect_err("非法过滤模式必须失败");
        assert!(err.contains("不是合法正则"), "实际: {err}");
    }

    /// 回归:订阅无匹配节点时空 urltest 组会被 sing-box 拒绝(missing tags),
    /// 装配器必须跳过该组而不是产出空 outbounds。
    #[test]
    fn empty_group_is_skipped() {
        let mut tpl = crate::template::embedded_template().expect("内嵌底模");
        let input = AssembleInput {
            // 仅一个日本节点:kr/sg/tw/us/hk 等组展开为空,应整体消失
            sources: "hy2://pass@192.0.2.1:8388#jp-osaka-01".into(),
            fetch_subscription: Some(Box::new(|_| Ok(String::new()))),
        };
        let nodes = collect_nodes(&input.sources, &input).expect("节点解析");
        finalize(&mut tpl, nodes).expect("装配");
        let groups: Vec<&Value> = tpl["outbounds"]
            .as_array()
            .expect("outbounds 为数组")
            .iter()
            .filter(|o| o["type"] == "selector" || o["type"] == "urltest")
            .collect();
        assert!(
            groups
                .iter()
                .all(|g| !g["outbounds"].as_array().is_some_and(Vec::is_empty)),
            "任何策略组都不应为空: {groups:?}"
        );
        let selectors: Vec<&&Value> = groups.iter().filter(|g| g["type"] == "selector").collect();
        let urltests: Vec<&&Value> = groups.iter().filter(|g| g["type"] == "urltest").collect();
        assert!(!selectors.is_empty(), "应至少装配出一个 selector 策略组");
        assert!(!urltests.is_empty(), "应至少装配出一个 urltest 策略组");
        assert!(
            selectors
                .iter()
                .all(|g| g["interrupt_exist_connections"] == true),
            "所有 selector 策略组都必须具备 interrupt_exist_connections: true: {selectors:?}"
        );
        assert!(
            urltests
                .iter()
                .all(|g| g.get("interrupt_exist_connections") != Some(&json!(true))),
            "urltest 自动测速组不得开启 interrupt_exist_connections: {urltests:?}"
        );
        assert!(
            groups.iter().any(|g| g["tag"] == "jp"),
            "jp 组应保留(有匹配节点)"
        );
        assert!(
            !groups.iter().any(|g| g["tag"] == "kr"),
            "kr 组应被跳过(无匹配节点)"
        );
    }

    /// 回归：订阅无 selfhost 节点时，组被剔除后任何指向它的引用都必须同步剪掉。
    ///
    /// 内核在启动阶段就检查 outbound 依赖，悬空 tag 会直接
    /// FATAL `dependency[xxx] not found`，整份配置起不来（不是单组失效）。
    /// 未剪引用前该场景由 `proxy.default = selfhost` 触发。
    #[test]
    fn dangling_group_refs_are_pruned() {
        let mut tpl = crate::template::embedded_template().expect("内嵌底模");
        let input = AssembleInput {
            // 只有日本/新加坡节点：selfhost 组展开为空被剔除
            sources: "hy2://pass@192.0.2.1:8388#jp-osaka-01|\
                      hy2://pass@192.0.2.2:8388#sg-singapore-01"
                .into(),
            fetch_subscription: Some(Box::new(|_| Ok(String::new()))),
        };
        let nodes = collect_nodes(&input.sources, &input).expect("节点解析");
        finalize(&mut tpl, nodes).expect("装配");

        let outbounds = tpl["outbounds"].as_array().expect("outbounds 为数组");
        let defined: std::collections::HashSet<&str> =
            outbounds.iter().filter_map(|o| o["tag"].as_str()).collect();

        // 不变量：任何组引用的 tag 都必须真实存在（除 direct 外）
        for group in outbounds
            .iter()
            .filter(|o| o["type"] == "selector" || o["type"] == "urltest")
        {
            for member in group["outbounds"].as_array().expect("组内为数组") {
                let member = member.as_str().unwrap_or("");
                assert!(
                    member == "direct" || defined.contains(member),
                    "组 {} 引用了不存在的 tag {member}，全部定义: {defined:?}",
                    group["tag"]
                );
            }
            // default 也必须指向组内成员
            if let Some(default) = group.get("default").and_then(|d| d.as_str()) {
                assert!(
                    group["outbounds"]
                        .as_array()
                        .is_some_and(|m| m.iter().any(|t| t == default)),
                    "组 {} 的 default={default} 不在成员内",
                    group["tag"]
                );
            }
        }

        // 该场景的具体形态：proxy 只剩节点，openai 退化为引用 proxy，anthropic 仍可达
        let group = |tag: &str| {
            outbounds
                .iter()
                .find(|o| o["tag"] == tag)
                .unwrap_or_else(|| panic!("{tag} 组缺失"))
        };
        assert!(
            group("proxy")["outbounds"]
                .as_array()
                .is_some_and(|m| !m.iter().any(|t| t == "selfhost")),
            "proxy 不应再引用被剔除的 selfhost"
        );
        assert_eq!(group("anthropic")["default"], json!("openai"));
    }

    /// 回归：分组填充端到端——底模 HK 组 (?i) 模式应命中小写节点。
    #[test]
    fn hk_group_matches_lowercase_tags() {
        let mut tpl = crate::template::embedded_template().expect("内嵌底模");
        let input = AssembleInput {
            sources: "hy2://pass@192.0.2.1:8388#hk-02".into(),
            fetch_subscription: Some(Box::new(|_| Ok(String::new()))),
        };
        let nodes = collect_nodes(&input.sources, &input).expect("节点解析");
        finalize(&mut tpl, nodes).expect("装配");
        let hk = tpl["outbounds"]
            .as_array()
            .expect("outbounds 为数组")
            .iter()
            .find(|o| o["tag"] == "hk")
            .expect("hk 组缺失");
        let expanded = hk["outbounds"].as_array().expect("组内为数组");
        assert!(
            expanded.iter().any(|t| t == "hk-02"),
            "hk 组应包含小写节点 hk-02，实际: {expanded:?}"
        );
    }

    /// 节点全集确定后生成域名和 IP 字面量的直连规则。
    #[test]
    fn node_direct_rule_generated_after_collect() {
        let input = AssembleInput {
            sources: "hy2://pass@192.0.2.1:8388#selfhost|hy2://pass@node.invalid:8388#dom|anytls://pass@[2001:db8::1]:8443#v6".into(),
            fetch_subscription: Some(Box::new(|_| Ok(String::new()))),
        };

        let nodes = collect_nodes(&input.sources, &input).expect("节点解析");
        let rules = generate_node_direct_rules(&nodes, "direct");
        assert_eq!(rules.len(), 2, "域名与 IP 必须拆成两条独立规则: {rules:?}");
        validate_no_implicit_and_rules(&json!({"route": {"rules": rules}}))
            .expect("拆分后不得含隐式 AND");

        let domain_rule = &rules[0];
        let ip_rule = &rules[1];
        assert_eq!(domain_rule["outbound"], "direct");
        assert_eq!(domain_rule["domain"], json!(["node.invalid"]));
        assert!(domain_rule.get("ip_cidr").is_none());

        assert_eq!(ip_rule["outbound"], "direct");
        assert!(ip_rule.get("domain").is_none());
        let cidrs = ip_rule["ip_cidr"].as_array().expect("应含 ip_cidr");
        for expected in ["192.0.2.1/32", "2001:db8::1/128"] {
            assert!(
                cidrs.iter().any(|c| c == expected),
                "ip_cidr 应含 {expected}，实际: {cidrs:?}"
            );
        }

        let custom = generate_node_direct_rules(&nodes, "direct-wan");
        assert!(custom.iter().all(|r| r["outbound"] == "direct-wan"));
    }

    #[test]
    fn validate_rejects_implicit_and_rules() {
        let bad = json!({
            "route": {
                "rules": [
                    {"domain": ["node.invalid"], "ip_cidr": ["192.0.2.1/32"], "outbound": "direct"}
                ]
            }
        });
        let err = validate_no_implicit_and_rules(&bad).expect_err("应拦截 domain + ip_cidr");
        assert!(
            err.contains("domain") && err.contains("ip_cidr"),
            "实际: {err}"
        );

        let ok = json!({
            "route": {
                "rules": [
                    {"network": "udp", "port": [443], "rule_set": ["MyProxy"], "action": "reject"},
                    {
                        "type": "logical",
                        "mode": "and",
                        "rules": [{"domain_suffix": ["example.com"]}, {"ip_cidr": ["192.0.2.0/24"]}],
                        "outbound": "direct"
                    }
                ]
            }
        });
        validate_no_implicit_and_rules(&ok).expect("限定字段组合与显式 logical 应放行");
    }

    /// 路由规则直指的组（如 MySelfhost→selfhost）在订阅无匹配节点时会被整组跳过，
    /// 规则里的 outbound 必须仍然存在，否则内核 FATAL。
    #[test]
    fn route_rules_never_point_to_skipped_groups() {
        let mut tpl = crate::template::embedded_template().expect("内嵌底模");
        let input = input_with_fetcher(
            "hy2://pass@192.0.2.2:8388#hk-01|hy2://pass@192.0.2.3:8388#jp-01",
            "",
        );
        let nodes = collect_nodes(&input.sources, &input).expect("节点解析");
        finalize(&mut tpl, nodes).expect("装配");

        let tags: std::collections::HashSet<&str> = tpl["outbounds"]
            .as_array()
            .expect("outbounds")
            .iter()
            .filter_map(|o| o["tag"].as_str())
            .collect();
        let dangling: Vec<&str> = tpl["route"]["rules"]
            .as_array()
            .expect("rules")
            .iter()
            .filter_map(|r| r["outbound"].as_str())
            .filter(|t| !tags.contains(t))
            .collect();
        assert!(
            dangling.is_empty(),
            "路由规则指向不存在的出站: {dangling:?}"
        );
    }

    /// finalize 的前置校验：底模缺 outbounds 时直接报错，不静默产出空策略组配置。
    #[test]
    fn finalize_rejects_template_without_outbounds() {
        let mut tpl = json!({"route": {"rules": []}});
        let input = AssembleInput {
            sources: "hy2://pass@192.0.2.1:8388#a".into(),
            fetch_subscription: Some(Box::new(|_| Ok(String::new()))),
        };
        let nodes = collect_nodes(&input.sources, &input).expect("节点解析");
        let err = finalize(&mut tpl, nodes).expect_err("应拒绝缺 outbounds 的底模");
        assert!(err.contains("outbounds"), "实际: {err}");
    }

    /// 同一 server 出现多次时不得产生重复 cidr（重复项会被 sing-box 拒）。
    #[test]
    fn node_direct_rule_deduplicates() {
        let input = AssembleInput {
            sources: "hy2://pass@192.0.2.1:8388#a|hy2://pass@192.0.2.1:8443#b|\
                      anytls://pass@[2001:db8::1]:8443#c|anytls://pass@[2001:db8::1]:9443#d"
                .into(),
            fetch_subscription: Some(Box::new(|_| Ok(String::new()))),
        };
        let nodes = collect_nodes(&input.sources, &input).expect("节点解析");
        let rules = generate_node_direct_rules(&nodes, "direct");
        assert_eq!(rules.len(), 1);
        let rule = &rules[0];
        let cidrs = rule["ip_cidr"].as_array().expect("应含 ip_cidr");
        assert_eq!(
            cidrs.len(),
            2,
            "两个不同 server 各留一个 cidr，实际: {cidrs:?}"
        );
        for expected in ["192.0.2.1/32", "2001:db8::1/128"] {
            assert!(
                cidrs.iter().any(|c| c == expected),
                "ip_cidr 应含 {expected}，实际: {cidrs:?}"
            );
        }
        assert_eq!(
            cidrs.iter().filter(|c| *c == "192.0.2.1/32").count(),
            1,
            "同 IP 只留一个"
        );
    }

    /// 模拟机场订阅响应体：base64(URI 列表)，两行 ss URI（SIP002）。
    /// 与旧 endpoint.test.ts 的 AIRPORT_BODY 同构，保证两端期望值可比对。
    fn airport_body() -> String {
        use base64::Engine;
        let userinfo = base64::engine::general_purpose::STANDARD.encode("aes-128-gcm:fx");
        let plain =
            format!("ss://{userinfo}@192.0.2.10:8388#HK-01\nss://{userinfo}@192.0.2.11:8388#JP-01");
        base64::engine::general_purpose::STANDARD.encode(plain)
    }

    fn input_with_fetcher(sources: &str, body: &str) -> AssembleInput {
        let owned = body.to_string();
        AssembleInput {
            sources: sources.into(),
            fetch_subscription: Some(Box::new(move |_| Ok(owned.clone()))),
        }
    }

    /// 订阅正文 base64 解码后逐行解析，保持原行序。
    /// 顺序错了会让节点入池顺序变，进而影响策略组候选池。
    #[test]
    fn subscription_body_decodes_lines_in_order() {
        let nodes =
            parse_subscription_body(&airport_body(), &mut BTreeMap::new()).expect("订阅解析失败");
        let tags: Vec<String> = nodes
            .iter()
            .filter_map(|n| n["tag"].as_str().map(str::to_string))
            .collect();
        assert_eq!(tags, vec!["HK-01", "JP-01"]);
    }

    /// 坏行报错必须带行号：订阅动辄上百行，没有行号无从定位。
    /// 首行坏、末行坏都要报出正确行号（差一错误会让人找到相邻的正确行）。
    #[test]
    fn subscription_body_reports_line_number_on_bad_line() {
        use base64::Engine;
        let bad_first = base64::engine::general_purpose::STANDARD
            .encode("vmess://broken\nss://YWVzLTEyOC1nY206Zng=@192.0.2.11:8388#JP-01");
        let err =
            parse_subscription_body(&bad_first, &mut BTreeMap::new()).expect_err("首行坏应报错");
        assert!(err.contains("订阅第 1 行"), "实际: {err}");

        let userinfo = base64::engine::general_purpose::STANDARD.encode("aes-128-gcm:fx");
        let bad_last = base64::engine::general_purpose::STANDARD
            .encode(format!("ss://{userinfo}@192.0.2.10:8388#HK-01\ntrojan://x"));
        let err2 =
            parse_subscription_body(&bad_last, &mut BTreeMap::new()).expect_err("末行坏应报错");
        assert!(err2.contains("订阅第 2 行"), "实际: {err2}");
    }

    /// 空订阅正文直接报错，不产出空节点列表（否则下游会产出空策略组）。
    #[test]
    fn subscription_body_rejects_empty() {
        let err = parse_subscription_body("   ", &mut BTreeMap::new()).expect_err("空订阅应报错");
        assert!(err.contains("订阅内容"), "实际: {err}");
    }

    /// 标签唯一化：节点名撞上保留标签（底模 outbounds 的 tag）时必须让位，
    /// 否则同 tag 重复出站会被 sing-box 拒绝。
    /// selfhost 是底模 urltest 组保留 tag，同名的 hy2 节点让位为 selfhost-node。
    #[test]
    fn node_tag_yields_to_reserved_template_tags() {
        let mut tpl = crate::template::embedded_template().expect("内嵌底模");
        let input = input_with_fetcher(
            "hy2://pass@192.0.2.1:8388#selfhost|anytls://pass@192.0.2.2:8443#AnyNode",
            "",
        );
        let nodes = collect_nodes(&input.sources, &input).expect("节点解析");
        finalize(&mut tpl, nodes).expect("装配");

        let tags: Vec<&str> = tpl["outbounds"]
            .as_array()
            .expect("outbounds 为数组")
            .iter()
            .filter(|o| o["type"] != "selector" && o["type"] != "urltest")
            .filter(|o| o["type"] != "direct")
            .filter_map(|o| o["tag"].as_str())
            .collect();
        assert_eq!(
            tags,
            vec!["selfhost-node", "AnyNode"],
            "撞保留标签的节点须改名，未撞的保持原名"
        );
    }

    /// 节点重名时的让位链：第二个同名节点加 -node 后缀，第三个再叠加序号，
    /// 且节点互相之间也必须唯一（保留标签之外的第二层冲突）。
    #[test]
    fn duplicate_node_tags_get_unique_suffixes() {
        let mut tpl = crate::template::embedded_template().expect("内嵌底模");
        let input = input_with_fetcher(
            "hy2://pass@192.0.2.1:8388#dup|hy2://pass@192.0.2.2:8388#dup|hy2://pass@192.0.2.3:8388#dup",
            "",
        );
        let nodes = collect_nodes(&input.sources, &input).expect("节点解析");
        finalize(&mut tpl, nodes).expect("装配");

        let mut tags: Vec<&str> = tpl["outbounds"]
            .as_array()
            .expect("outbounds 为数组")
            .iter()
            .filter(|o| o["type"] == "hysteria2")
            .filter_map(|o| o["tag"].as_str())
            .collect();
        tags.sort_unstable();
        assert_eq!(tags, vec!["dup", "dup-node", "dup-node-2"]);
    }

    /// 节点顺序：私有 URI 保序前插，机场节点按订阅原序追加。
    /// 源列表里机场写在最前也一样，私有节点优先是刻意约定。
    #[test]
    fn private_nodes_precede_airport_nodes_in_order() {
        let input = input_with_fetcher(
            "https://airport.example/sub|hy2://pass@192.0.2.1:8388#selfhost|anytls://pass@192.0.2.2:8443#AnyNode",
            &airport_body(),
        );
        let nodes = collect_nodes(&input.sources, &input).expect("节点解析");
        let tags: Vec<&str> = nodes.iter().filter_map(|n| n["tag"].as_str()).collect();
        assert_eq!(
            tags,
            vec!["selfhost", "AnyNode", "HK-01", "JP-01"],
            "私有节点按源列表顺序在前，机场节点按订阅行序在后"
        );
    }

    /// 策略组候选池展开的完整契约：
    /// - 全部 selector 按底模顺序保留（跳过无节点的组）
    /// - proxy 组池 = selfhost 组引用 + 让位节点 + 机场节点，默认 selfhost
    /// - 组内引用先于节点，去重且不包含自身
    #[test]
    fn policy_groups_expand_candidates_in_template_order() {
        let mut tpl = crate::template::embedded_template().expect("内嵌底模");
        // 期望顺序从底模自身推导：写死快照会在调整模块布局时误报，而真正要守的不变量
        // 是「装配后仍按底模顺序」。
        let expected: Vec<String> = tpl["outbounds"]
            .as_array()
            .expect("outbounds 为数组")
            .iter()
            .filter(|o| o["type"] == "selector")
            .filter_map(|s| s["tag"].as_str().map(str::to_string))
            .collect();
        let input = input_with_fetcher(
            "hy2://pass@192.0.2.1:8388#selfhost|https://airport.example/sub",
            &airport_body(),
        );
        let nodes = collect_nodes(&input.sources, &input).expect("节点解析");
        finalize(&mut tpl, nodes).expect("装配");

        let outbounds = tpl["outbounds"].as_array().expect("outbounds 为数组");
        let selectors: Vec<&Value> = outbounds
            .iter()
            .filter(|o| o["type"] == "selector")
            .collect();

        // 底模的 selector 顺序：proxy 在首位，其余依次
        let selector_tags: Vec<String> = selectors
            .iter()
            .filter_map(|s| s["tag"].as_str().map(str::to_string))
            .collect();
        assert_eq!(selector_tags, expected, "selector 组集合与底模顺序");

        let proxy = selectors
            .iter()
            .find(|s| s["tag"] == "proxy")
            .expect("proxy 组缺失");
        // selfhost 是 urltest 组引用（先于节点），"selfhost" 节点已让位为 selfhost-node，
        // 由 .* 模式展开在尾部
        assert_eq!(
            proxy["outbounds"],
            json!(["selfhost", "selfhost-node", "HK-01", "JP-01"]),
            "proxy 池：组引用在前，节点按入池顺序在后"
        );
        assert_eq!(proxy["default"], json!("selfhost"));
    }

    /// 真实装配产物上的策略组可达性（第 4 项）与 tailscale 引用完整性（第 5 项）。
    ///
    /// 此前这两项的结论只来自对 template.json 的静态阅读；这里从内嵌底模走真实
    /// `finalize`，在产物的策略组图上判定，而不是复述模板字段。
    #[test]
    fn assembled_groups_isolate_region_urltest_and_drop_tailscale() {
        let mut tpl = crate::template::embedded_template().expect("内嵌底模");
        let input = input_with_fetcher(
            "hy2://pass@192.0.2.1:8388#selfhost|hy2://pass@192.0.2.2:8388#hk-01|\
             hy2://pass@192.0.2.3:8388#jp-01|hy2://pass@192.0.2.4:8388#us-01",
            "",
        );
        let nodes = collect_nodes(&input.sources, &input).expect("节点解析");
        finalize(&mut tpl, nodes).expect("装配");

        let outbounds = tpl["outbounds"].as_array().expect("outbounds 为数组");
        let tag_of = |o: &Value| o["tag"].as_str().unwrap_or("").to_string();

        // 第 5 项：tailscale selector 已从底模移除，产物中不得再出现
        assert!(
            !outbounds.iter().any(|o| tag_of(o) == "tailscale"),
            "tailscale 组不应出现在装配产物中"
        );

        let urltest_tags: Vec<String> = outbounds
            .iter()
            .filter(|o| o["type"] == "urltest")
            .map(&tag_of)
            .collect();
        assert!(
            urltest_tags.iter().any(|t| t == "hk"),
            "hk 测速组应有节点支撑，实际: {urltest_tags:?}"
        );

        // 第 4 项：业务 selector 的候选池不引用地区测速组
        for group_tag in ["proxy", "openai", "anthropic", "gemini", "dev"] {
            let Some(group) = outbounds
                .iter()
                .find(|o| o["type"] == "selector" && tag_of(o) == group_tag)
            else {
                continue;
            };
            let pool: Vec<String> = group["outbounds"]
                .as_array()
                .expect("候选池为数组")
                .iter()
                .filter_map(|v| v.as_str())
                .map(str::to_string)
                .collect();
            let borrowed: Vec<&String> = pool
                .iter()
                .filter(|m| urltest_tags.iter().any(|u| u == *m))
                .collect();
            assert!(
                borrowed.is_empty(),
                "{group_tag} 候选池不应引用地区测速组，实际引用了 {borrowed:?}"
            );
        }
    }

    /// dns detour 引用的组被跳过时回退 proxy；组存在时保持原样（双向）。
    #[test]
    fn dns_detour_falls_back_when_group_skipped() {
        let mutate = |tpl: &mut Value| {
            tpl["dns"]["servers"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .find(|s| s["tag"] == "dns-proxy")
                .expect("dns-proxy 存在")["detour"] = json!("hk");
        };
        // hk 组消失（仅日本节点）：悬空引用必须被改写为 proxy
        let mut tpl = crate::template::embedded_template().expect("内嵌底模");
        mutate(&mut tpl);
        let input = input_with_fetcher("hy2://pass@192.0.2.1:8388#jp-osaka-01", "");
        let nodes = collect_nodes(&input.sources, &input).expect("节点解析");
        finalize(&mut tpl, nodes).expect("装配");
        let detour = tpl["dns"]["servers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["tag"] == "dns-proxy")
            .unwrap()["detour"]
            .as_str()
            .unwrap();
        assert_eq!(detour, "proxy", "悬空 detour 应回退 proxy");

        // hk 组存在：detour 保持 hk，不被误改
        let mut tpl = crate::template::embedded_template().expect("内嵌底模");
        mutate(&mut tpl);
        let input = input_with_fetcher(
            "hy2://pass@192.0.2.1:8388#hk-01|hy2://pass@192.0.2.2:8388#jp-01",
            "",
        );
        let nodes = collect_nodes(&input.sources, &input).expect("节点解析");
        finalize(&mut tpl, nodes).expect("装配");
        let detour = tpl["dns"]["servers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["tag"] == "dns-proxy")
            .unwrap()["detour"]
            .as_str()
            .unwrap();
        assert_eq!(detour, "hk", "组存在时不得误改 detour");
    }

    /// selector 与 urltest 组按模式命中对应节点。
    #[test]
    fn groups_are_populated() {
        let mut tpl = crate::template::embedded_template().expect("内嵌底模");
        let input = input_with_fetcher(
            "hy2://pass@192.0.2.1:8388#selfhost|hy2://pass@192.0.2.2:8388#hk-02",
            "",
        );
        let nodes = collect_nodes(&input.sources, &input).expect("节点解析");
        finalize(&mut tpl, nodes).expect("装配");

        let outbounds = tpl["outbounds"].as_array().expect("outbounds 为数组");
        let selfhost = outbounds
            .iter()
            .find(|o| o["type"] == "selector" && o["tag"] == "selfhost")
            .expect("selfhost selector 组缺失");
        assert_eq!(
            selfhost["outbounds"],
            json!(["selfhost-node"]),
            "selfhost 组模式 (?i)(vps|hy2|selfhost) 应命中让位后的 selfhost-node"
        );

        let hk = outbounds
            .iter()
            .find(|o| o["type"] == "urltest" && o["tag"] == "hk")
            .expect("hk urltest 组缺失");
        assert_eq!(
            hk["outbounds"],
            json!(["hk-02"]),
            "hk urltest 组应命中 hk-02 节点"
        );
    }

    /// 保留标签表 = 底模 outbounds 的全部 tag，与底模契约一致。
    /// 这张表决定节点改名，漂移会让节点与策略组引用对不上。
    #[test]
    fn reserved_tags_match_template_outbound_tags() {
        let tpl = crate::template::embedded_template().expect("内嵌底模");
        let expected: Vec<String> = tpl["outbounds"]
            .as_array()
            .expect("outbounds 为数组")
            .iter()
            .filter_map(|o| o["tag"].as_str().map(str::to_string))
            .collect();
        assert_eq!(reserved_tags(&tpl), expected);
        assert!(
            expected.contains(&"selfhost".to_string()),
            "selfhost 应在保留表内（节点名撞上须让位）"
        );
    }

    /// 解析不出节点时当场失败，不产出空配置。
    #[test]
    fn empty_sources_fail_fast() {
        let input = input_with_fetcher("", "");
        let err = collect_nodes(&input.sources, &input).expect_err("空源应报错");
        assert!(err.contains("未解析出任何节点"), "实际: {err}");
    }

    /// 公共底模不得含私有 DNS 与内网直连规则：
    /// 这些是设备本地专有内容，混进公共产物会泄露内网拓扑。
    #[test]
    fn public_template_has_no_private_dns_or_zone_rules() {
        let tpl = crate::template::embedded_template().expect("内嵌底模");
        let dns_tags: Vec<&str> = tpl["dns"]["servers"]
            .as_array()
            .map_or_default(|a| a.iter().filter_map(|s| s["tag"].as_str()).collect());
        assert!(
            !dns_tags.contains(&"dns-internal"),
            "公共底模不应含 dns-internal，实际: {dns_tags:?}"
        );

        let rule_set_tags: Vec<&str> = tpl["route"]["rule_set"]
            .as_array()
            .map_or_default(|a| a.iter().filter_map(|s| s["tag"].as_str()).collect());
        assert!(
            !rule_set_tags.contains(&"zone-internal"),
            "公共底模不应含 zone-internal"
        );
    }

    /// 二跳节点（带 detour）：不进 00-direct 反回环、不被 .* 通配吸入、仅由精确 tag 绑定。
    #[test]
    fn detoured_node_skips_direct_rule_and_wildcard_expansion() {
        let mut tpl = crate::template::embedded_template().expect("内嵌底模");
        let input = AssembleInput {
            sources: "hy2://pass@192.0.2.1:8388#us-01|\
                      socks://user:pass@socks.example.invalid:3000?detour=1024proxy#1024-tr"
                .into(),
            fetch_subscription: Some(Box::new(|_| Ok(String::new()))),
        };
        let nodes = collect_nodes(&input.sources, &input).expect("节点解析");

        let direct_rules = generate_node_direct_rules(&nodes, "direct");
        assert_eq!(direct_rules.len(), 1, "仅一跳 IP 节点应生成一条反回环规则");
        let direct_rule = &direct_rules[0];
        assert!(
            direct_rule.get("domain").is_none(),
            "带 detour 的节点域名不得进 00-direct，实际: {direct_rule}"
        );
        assert_eq!(direct_rule["ip_cidr"], json!(["192.0.2.1/32"]));

        finalize(&mut tpl, nodes).expect("装配");
        let outbounds = tpl["outbounds"].as_array().expect("outbounds");
        let members = |tag: &str| -> Vec<String> {
            outbounds
                .iter()
                .find(|o| o["tag"] == tag)
                .unwrap_or_else(|| panic!("{tag} 缺失"))["outbounds"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        };

        assert!(members("tr").contains(&"1024-tr".to_string()));
        assert!(members("proxy").contains(&"1024-tr".to_string()));
        assert!(!members("1024proxy").contains(&"1024-tr".to_string()));
        assert!(!members("download").contains(&"1024-tr".to_string()));
        assert!(!members("opencode").contains(&"1024-tr".to_string()));
    }

    /// 不含 1024-tr 节点（如 Mac/Router）时，tr 分组自动省略该成员且保留 selfhost/proxy。
    #[test]
    fn tr_group_omits_absent_1024_tr_node() {
        let mut tpl = crate::template::embedded_template().expect("内嵌底模");
        let input = input_with_fetcher(
            "hy2://pass@192.0.2.1:8388#vps-01|hy2://pass@192.0.2.2:8388#hk-01",
            "",
        );
        let nodes = collect_nodes(&input.sources, &input).expect("节点解析");
        finalize(&mut tpl, nodes).expect("装配");
        let tr = tpl["outbounds"]
            .as_array()
            .unwrap()
            .iter()
            .find(|o| o["tag"] == "tr")
            .expect("tr 组缺失");
        assert_eq!(tr["outbounds"], json!(["selfhost", "proxy"]));
        assert_eq!(tr["default"], json!("proxy"));
    }

    /// 缺失 detour 目标或组与 node.detour 形成环路时，finalize 必须 fail-fast。
    #[test]
    fn finalize_rejects_missing_detour_and_dependency_cycles() {
        let mut tpl = crate::template::embedded_template().expect("内嵌底模");
        let input = input_with_fetcher(
            "hy2://pass@192.0.2.1:8388#hk-01|\
             socks://u:p@socks.example.invalid:3000?detour=missing-group#1024-tr",
            "",
        );
        let nodes = collect_nodes(&input.sources, &input).expect("节点解析");
        let err = finalize(&mut tpl, nodes).expect_err("缺失 detour 必须报错");
        assert!(err.contains("missing-group"), "实际: {err}");

        let mut cycle_tpl = json!({
            "outbounds": [
                {"type": "direct", "tag": "direct"},
                {"type": "selector", "tag": "upstream", "outbounds": ["1024-tr"]},
            ],
            "dns": {"servers": []},
            "route": {"rules": []}
        });
        let cycle_input = input_with_fetcher(
            "socks://u:p@socks.example.invalid:3000?detour=upstream#1024-tr",
            "",
        );
        let cycle_nodes = collect_nodes(&cycle_input.sources, &cycle_input).expect("节点解析");
        let err = finalize(&mut cycle_tpl, cycle_nodes).expect_err("依赖成环必须报错");
        assert!(err.contains("出站依赖成环"), "实际: {err}");
    }

    #[test]
    fn selector_without_interrupt_is_not_mutated() {
        let mut tpl = json!({
            "outbounds": [
                {"type": "direct", "tag": "direct"},
                {"type": "selector", "tag": "keep-true", "outbounds": [".*"], "interrupt_exist_connections": true},
                {"type": "selector", "tag": "no-interrupt", "outbounds": [".*"]},
                {"type": "urltest", "tag": "auto", "outbounds": [".*"]}
            ],
            "dns": {"servers": []},
            "route": {"rules": []}
        });
        let input = input_with_fetcher("hy2://pass@192.0.2.1:8388#hk-01", "");
        let nodes = collect_nodes(&input.sources, &input).expect("节点解析");
        finalize(&mut tpl, nodes).expect("装配");

        let outbounds = tpl["outbounds"].as_array().unwrap();
        let find = |tag: &str| outbounds.iter().find(|o| o["tag"] == tag).unwrap();
        assert_eq!(
            find("keep-true")["interrupt_exist_connections"],
            json!(true)
        );
        assert!(
            find("no-interrupt")
                .get("interrupt_exist_connections")
                .is_none(),
            "服务端不得向未声明 interrupt_exist_connections 的 selector 回填字段"
        );
        assert!(
            find("auto").get("interrupt_exist_connections").is_none(),
            "urltest 不得被回填 interrupt_exist_connections"
        );
    }

    #[test]
    fn static_outbounds_and_endpoints_are_preserved_in_finalize_and_selectors() {
        let mut tpl = json!({
            "endpoints": [{"type": "tailscale", "tag": "ts-ep"}],
            "outbounds": [
                {"type": "direct", "tag": "direct", "routing_mark": 255},
                {"type": "direct", "tag": "direct-wan", "bind_interface": "eth0"},
                {"type": "selector", "tag": "corp", "outbounds": ["ts-ep", "direct-wan", "direct"]}
            ],
            "dns": {"servers": []},
            "route": {"rules": []}
        });
        let input = input_with_fetcher("hy2://pass@192.0.2.1:8388#hk-01", "");
        let nodes = collect_nodes(&input.sources, &input).expect("节点解析");
        finalize(&mut tpl, nodes).expect("装配");

        let outbounds = tpl["outbounds"].as_array().unwrap();
        let find = |tag: &str| outbounds.iter().find(|o| o["tag"] == tag);
        assert_eq!(
            find("direct").expect("direct 应保留")["routing_mark"],
            json!(255),
            "底模 direct 的自定义字段不得被抹除"
        );
        assert_eq!(
            find("direct-wan").expect("额外静态出站 direct-wan 应保留")["bind_interface"],
            json!("eth0")
        );
        assert_eq!(
            find("corp").expect("corp 组应保留")["outbounds"],
            json!(["ts-ep", "direct-wan", "direct"])
        );

        let mut no_direct = json!({
            "outbounds": [{"type": "selector", "tag": "proxy", "outbounds": [".*"]}],
            "dns": {"servers": []},
            "route": {"rules": []}
        });
        let nodes2 = collect_nodes(&input.sources, &input).expect("节点解析");
        let err = finalize(&mut no_direct, nodes2).expect_err("缺少 direct 出站的底模必须报错");
        assert!(err.contains("direct"), "实际: {err}");
    }

    #[test]
    fn dangling_refs_fallback_covers_all_fields_and_respects_route_final() {
        let mut tpl = json!({
            "outbounds": [
                {"type": "direct", "tag": "direct-wan"},
                {"type": "selector", "tag": "main-out", "outbounds": [".*"]},
                {"type": "urltest", "tag": "empty-group", "outbounds": ["^NOMATCH$"]}
            ],
            "dns": {"servers": [{"type": "https", "tag": "dns-p", "detour": "empty-group"}]},
            "http_clients": [{"tag": "rs-dl", "detour": "empty-group"}],
            "ntp": {"enabled": true, "server": "time.apple.com", "detour": "empty-group"},
            "experimental": {"clash_api": {"external_ui_download_detour": "empty-group"}},
            "route": {
                "final": "main-out",
                "rule_set": [{"type": "remote", "tag": "rs", "url": "https://example.com/a.srs", "download_detour": "empty-group"}],
                "rules": [{"domain": ["example.com"], "outbound": "empty-group"}]
            }
        });
        let input = input_with_fetcher("hy2://pass@192.0.2.1:8388#hk-01", "");
        let nodes = collect_nodes(&input.sources, &input).expect("节点解析");
        finalize(&mut tpl, nodes).expect("装配");

        assert_eq!(tpl["dns"]["servers"][0]["detour"], json!("main-out"));
        assert_eq!(tpl["http_clients"][0]["detour"], json!("main-out"));
        assert_eq!(tpl["ntp"]["detour"], json!("main-out"));
        assert_eq!(
            tpl["experimental"]["clash_api"]["external_ui_download_detour"],
            json!("main-out")
        );
        assert_eq!(
            tpl["route"]["rule_set"][0]["download_detour"],
            json!("main-out")
        );
        assert_eq!(tpl["route"]["rules"][0]["outbound"], json!("main-out"));

        let mut dangling_final = json!({
            "outbounds": [
                {"type": "direct", "tag": "direct-wan"},
                {"type": "urltest", "tag": "empty-final", "outbounds": ["^NOMATCH$"]}
            ],
            "dns": {"servers": []},
            "route": {"final": "empty-final", "rules": []}
        });
        let nodes2 = collect_nodes(&input.sources, &input).expect("节点解析");
        finalize(&mut dangling_final, nodes2).expect("装配");
        assert_eq!(dangling_final["route"]["final"], json!("direct-wan"));

        let mut ep_bad_detour = json!({
            "endpoints": [{"type": "wireguard", "tag": "wg-ep", "detour": "empty-group"}],
            "outbounds": [
                {"type": "direct", "tag": "direct"},
                {"type": "urltest", "tag": "empty-group", "outbounds": ["^NOMATCH$"]}
            ],
            "dns": {"servers": []},
            "route": {"rules": []}
        });
        let nodes3 = collect_nodes(&input.sources, &input).expect("节点解析");
        let err = finalize(&mut ep_bad_detour, nodes3).expect_err("endpoint 缺失 detour 必须报错");
        assert!(err.contains("empty-group"), "实际: {err}");
    }

    fn proxy1024_fixture_template() -> Value {
        json!({
            "outbounds": [
                {"type": "direct", "tag": "direct"},
                {
                    "type": "socks",
                    "tag": "1024-us",
                    "server": "hk.1024proxy.io",
                    "server_port": 3000,
                    "version": "5",
                    "username": "${1024_USER}-region-US",
                    "password": "${1024_PASS}",
                    "detour": "1024proxy"
                },
                {
                    "type": "socks",
                    "tag": "1024-us-sticky",
                    "server": "hk.1024proxy.io",
                    "server_port": 3000,
                    "version": "5",
                    "username": "${1024_USER}-region-US-sid-${1024_SID}-t-30",
                    "password": "${1024_PASS}",
                    "detour": "1024proxy"
                },
                {"type": "selector", "tag": "selfhost", "outbounds": ["(?i)vps"]},
                {"type": "urltest", "tag": "us", "outbounds": ["(?i)us"]},
                {"type": "selector", "tag": "1024proxy", "outbounds": ["selfhost", ".*"], "default": "selfhost"},
                {"type": "selector", "tag": "proxy", "outbounds": ["selfhost", ".*", "1024-us", "1024-us-sticky"], "default": "selfhost"},
                {"type": "selector", "tag": "gemini", "outbounds": ["proxy", "1024-us", "1024-us-sticky"], "default": "proxy"}
            ],
            "dns": {"servers": []},
            "route": {"final": "proxy", "rules": []}
        })
    }

    #[test]
    fn proxy1024_renders_placeholders_and_keeps_out_of_urltest_and_direct_rules() {
        let uris = vec![
            "hy2://pass@192.0.2.1:8388#vps-01".to_string(),
            "hy2://pass@192.0.2.2:8388#US-Airport".to_string(),
            "1024proxy://myacct:mypw@us.1024proxy.io:3000?detour=1024proxy".to_string(),
        ];
        let sources = super::collect_sources(&[], &uris, |_| Ok(String::new())).expect("解析源");
        assert!(sources.proxy1024.is_some());
        assert_eq!(sources.nodes.len(), 2);
        let direct_rules = generate_node_direct_rules(&sources.nodes, "direct");
        assert!(
            !serde_json::to_string(&direct_rules)
                .unwrap()
                .contains("1024proxy.io")
        );

        let mut tpl = proxy1024_fixture_template();
        super::finalize(&mut tpl, sources.nodes, sources.proxy1024.as_ref())
            .expect("带凭据装配成功");
        let obs = tpl["outbounds"].as_array().unwrap();
        let n_us = obs.iter().find(|o| o["tag"] == "1024-us").unwrap();
        assert_eq!(n_us["username"], json!("myacct-region-US"));
        assert_eq!(n_us["password"], json!("mypw"));
        assert_eq!(n_us["server"], json!("us.1024proxy.io"));

        let sticky_user = obs.iter().find(|o| o["tag"] == "1024-us-sticky").unwrap()["username"]
            .as_str()
            .unwrap();
        assert!(sticky_user.starts_with("myacct-region-US-sid-"));
        assert!(sticky_user.ends_with("-t-30"));
        assert!(!sticky_user.contains("${1024_SID}"));

        let proxy_members: Vec<&str> =
            obs.iter().find(|o| o["tag"] == "proxy").unwrap()["outbounds"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(Value::as_str)
                .collect();
        assert_eq!(
            &proxy_members[proxy_members.len() - 2..],
            &["1024-us", "1024-us-sticky"]
        );

        let us_urltest: Vec<&str> = obs.iter().find(|o| o["tag"] == "us").unwrap()["outbounds"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert_eq!(us_urltest, vec!["US-Airport"]);
    }

    #[test]
    fn proxy1024_prunes_when_absent_and_rejects_urltest_or_duplicate_creds() {
        let uris = vec!["hy2://pass@192.0.2.1:8388#vps-01".to_string()];
        let sources = super::collect_sources(&[], &uris, |_| Ok(String::new())).expect("解析源");

        let mut tpl = proxy1024_fixture_template();
        super::finalize(&mut tpl, sources.nodes.clone(), None).expect("无凭据裁剪成功");
        let obs = tpl["outbounds"].as_array().unwrap();
        assert!(!obs.iter().any(|o| o["tag"] == "1024-us"));
        let gemini_members: Vec<&str> =
            obs.iter().find(|o| o["tag"] == "gemini").unwrap()["outbounds"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(Value::as_str)
                .collect();
        assert_eq!(gemini_members, vec!["proxy"]);

        let mut bad_tpl = proxy1024_fixture_template();
        bad_tpl["outbounds"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|o| o["tag"] == "us")
            .unwrap()["outbounds"] = json!(["(?i)us", "1024-us"]);
        let err = super::finalize(&mut bad_tpl, sources.nodes, None)
            .expect_err("urltest 含 1024 必须报错");
        assert!(err.contains("urltest"), "实际: {err}");

        let dup = super::collect_sources(
            &[],
            &[
                "hy2://pass@192.0.2.1:8388#v".to_string(),
                "1024proxy://a:b".to_string(),
                "1024proxy://c:d".to_string(),
            ],
            |_| Ok(String::new()),
        )
        .expect_err("重复 1024proxy 应报错");
        assert!(dup.contains("只能配置一条"), "实际: {dup}");
    }
}
