//! Mac 与路由器底模走真实装配（路径校验、节点注入、1024proxy 渲染/裁剪、策略组展开）后
//! 必须仍被内核接受；与 `ios_template.rs` 共同构成三端完整装配门禁。

use sbtools::assemble::finalize;
use sbtools::config::reject_path_fields;
use sbtools::kernel::resolve_singbox_binary;
use sbtools::node::Proxy1024Credentials;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static SEQ: AtomicU64 = AtomicU64::new(0);

fn temp_work_dir(prefix: &str) -> PathBuf {
    let id = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("{prefix}-{}-{id}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("创建临时目录");
    dir
}

fn kernel_available() -> bool {
    let explicit = std::env::var_os("SING_BOX").is_some_and(|v| !v.is_empty());
    let ok = std::process::Command::new(resolve_singbox_binary())
        .arg("version")
        .output()
        .is_ok_and(|o| o.status.success());
    assert!(ok || !explicit, "SING_BOX 已设置但内核不可用");
    ok
}

fn sample_nodes() -> Vec<Value> {
    vec![
        json!({
            "type": "shadowsocks", "tag": "vps-hy2-v6", "server": "192.0.2.10", "server_port": 8388,
            "method": "aes-128-gcm", "password": "pw"
        }),
        json!({
            "type": "shadowsocks", "tag": "HK-01", "server": "192.0.2.11", "server_port": 8388,
            "method": "aes-128-gcm", "password": "pw"
        }),
        json!({
            "type": "shadowsocks", "tag": "JP-01", "server": "192.0.2.12", "server_port": 8388,
            "method": "aes-128-gcm", "password": "pw"
        }),
    ]
}

fn sample_proxy1024() -> Proxy1024Credentials {
    Proxy1024Credentials {
        username: "testuser".to_string(),
        password: "testpass".to_string(),
        server: None,
        server_port: None,
        detour: None,
    }
}

fn check_with_kernel(cfg: &Value, prefix: &str, allow_linux_only_skip: bool) {
    let dir = temp_work_dir(prefix);
    let path = dir.join("assembled.json");
    std::fs::write(&path, serde_json::to_vec(cfg).expect("序列化")).expect("写候选配置");
    let out = std::process::Command::new(resolve_singbox_binary())
        .args(["check", "-D"])
        .arg(&dir)
        .arg("-c")
        .arg(&path)
        .output()
        .expect("启动内核");
    let _ = std::fs::remove_dir_all(&dir);
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    if !out.status.success()
        && allow_linux_only_skip
        && !cfg!(target_os = "linux")
        && combined.contains("only supported on Linux")
    {
        return;
    }
    assert!(
        out.status.success(),
        "{prefix} 装配后应通过内核 check，实际: {combined}"
    );
}

fn merge_router_with_overlay(assembled_base: &Value) -> Value {
    let dir = temp_work_dir("sbtools-router-merge");
    let overlay_path = dir.join("00-overlay.json");
    let base_path = dir.join("01-base.json");
    let merged_path = dir.join("merged.json");
    std::fs::write(
        &overlay_path,
        include_str!("../../../config/sing-box/tests/fixtures/router-overlay.json"),
    )
    .expect("写 overlay 夹具");
    std::fs::write(
        &base_path,
        serde_json::to_vec(assembled_base).expect("序列化底模"),
    )
    .expect("写装配底模");
    let out = std::process::Command::new(resolve_singbox_binary())
        .args(["merge"])
        .arg(&merged_path)
        .args(["-c"])
        .arg(&overlay_path)
        .args(["-c"])
        .arg(&base_path)
        .output()
        .expect("调用 sing-box merge");
    assert!(
        out.status.success(),
        "router 底模叠合 overlay 失败: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let merged: Value = serde_json::from_slice(&std::fs::read(&merged_path).expect("读合并结果"))
        .expect("合法 JSON");
    let _ = std::fs::remove_dir_all(&dir);
    merged
}

#[test]
fn mac_template_assembles_with_and_without_proxy1024_and_passes_kernel_check() {
    if !kernel_available() {
        eprintln!("跳过：内核不可用");
        return;
    }
    let raw: Value = serde_json::from_str(include_str!("../../../config/sing-box/template.json"))
        .expect("Mac 底模应为合法 JSON");
    reject_path_fields(&raw).expect("Mac 底模应通过远程底模的路径字段校验");

    // 路径一：无 proxy1024 凭据时占位节点被完整裁剪
    let mut without_1024 = raw.clone();
    finalize(&mut without_1024, sample_nodes(), None).expect("无凭据装配应成功");
    let obs = without_1024["outbounds"]
        .as_array()
        .expect("outbounds 数组");
    assert!(
        !obs.iter()
            .any(|o| o["tag"].as_str().is_some_and(|t| t.starts_with("1024-"))),
        "无凭据时不应残留 1024-* 占位出站"
    );
    check_with_kernel(&without_1024, "sbtools-mac-no1024", false);

    // 路径二：提供 proxy1024 凭据时渲染真实出站并通过内核 check
    let mut with_1024 = raw;
    let creds = sample_proxy1024();
    finalize(&mut with_1024, sample_nodes(), Some(&creds)).expect("带凭据装配应成功");
    let obs = with_1024["outbounds"].as_array().expect("outbounds 数组");
    assert!(
        obs.iter().any(|o| o["tag"] == "1024-us"),
        "带凭据时应渲染出 1024-us 出站"
    );
    check_with_kernel(&with_1024, "sbtools-mac-1024", false);
}

#[test]
fn router_template_assembles_with_overlay_and_passes_kernel_check() {
    if !kernel_available() {
        eprintln!("跳过：内核不可用");
        return;
    }
    let raw: Value = serde_json::from_str(include_str!(
        "../../../config/sing-box/template-router.json"
    ))
    .expect("Router 底模应为合法 JSON");
    reject_path_fields(&raw).expect("Router 底模应通过远程底模的路径字段校验");

    let mut without_1024 = raw.clone();
    finalize(&mut without_1024, sample_nodes(), None).expect("Router 无凭据装配应成功");
    let merged_without = merge_router_with_overlay(&without_1024);
    check_with_kernel(&merged_without, "sbtools-router-no1024", true);

    let mut with_1024 = raw;
    let creds = sample_proxy1024();
    finalize(&mut with_1024, sample_nodes(), Some(&creds)).expect("Router 带凭据装配应成功");
    let merged_with = merge_router_with_overlay(&with_1024);
    check_with_kernel(&merged_with, "sbtools-router-1024", true);
}
