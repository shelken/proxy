//! iOS 底模走真实装配（节点注入、策略组展开、保留标签）后必须仍被内核接受（ADR-0010）。
//! 底模含 `endpoints` 与指向 endpoint 的路由目标，这里锁住装配不丢 endpoint、节点不与其撞名。

use sbtools::assemble::finalize;
use sbtools::config::reject_path_fields;
use sbtools::kernel::resolve_singbox_binary;
use serde_json::{Value, json};

fn kernel_available() -> bool {
    let explicit = std::env::var_os("SING_BOX").is_some_and(|v| !v.is_empty());
    let ok = std::process::Command::new(resolve_singbox_binary())
        .arg("version")
        .output()
        .is_ok_and(|o| o.status.success());
    // 显式指定内核却不可用是环境错误，不能静默跳过
    assert!(ok || !explicit, "SING_BOX 已设置但内核不可用");
    ok
}

fn ss(tag: &str, server: &str) -> Value {
    json!({
        "type": "shadowsocks", "tag": tag, "server": server, "server_port": 8388,
        "method": "aes-128-gcm", "password": "pw"
    })
}

#[test]
fn ios_template_assembles_and_passes_kernel_check() {
    if !kernel_available() {
        eprintln!("跳过：内核不可用");
        return;
    }
    let mut tpl: Value =
        serde_json::from_str(include_str!("../../../config/sing-box/template-ios.json"))
            .expect("iOS 底模应为合法 JSON");
    // 客户端走 template_url 下载底模时同样要过这一关，state_directory 不在禁用字段内
    reject_path_fields(&tpl).expect("iOS 底模应通过远程底模的路径字段校验");
    let nodes = vec![ss("HK-01", "192.0.2.10"), ss("JP-01", "192.0.2.11")];
    finalize(&mut tpl, nodes, None).expect("装配应成功");
    assert_eq!(
        tpl["endpoints"][0]["tag"], "ts-ep",
        "装配不应丢失 endpoints"
    );

    let dir = std::env::temp_dir().join(format!("sbtools-ios-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("临时目录");
    let path = dir.join("assembled.json");
    std::fs::write(&path, serde_json::to_vec(&tpl).expect("序列化")).expect("写候选配置");
    let out = std::process::Command::new(resolve_singbox_binary())
        .args(["check", "-D"])
        .arg(&dir)
        .arg("-c")
        .arg(&path)
        .output()
        .expect("启动内核");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        out.status.success(),
        "装配后的 iOS 配置应通过内核 check，实际: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// endpoint 标签与 outbound 共用一个命名空间，订阅节点撞上 `ts-ep` 必须让位，
/// 否则内核报重复 tag，整份配置起不来。
#[test]
fn node_named_like_endpoint_is_renamed() {
    if !kernel_available() {
        eprintln!("跳过：内核不可用");
        return;
    }
    let mut tpl: Value =
        serde_json::from_str(include_str!("../../../config/sing-box/template-ios.json"))
            .expect("iOS 底模应为合法 JSON");
    finalize(&mut tpl, vec![ss("ts-ep", "192.0.2.10")], None).expect("装配应成功");

    let dir = std::env::temp_dir().join(format!("sbtools-ios-dup-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("临时目录");
    let path = dir.join("assembled.json");
    std::fs::write(&path, serde_json::to_vec(&tpl).expect("序列化")).expect("写候选配置");
    let out = std::process::Command::new(resolve_singbox_binary())
        .args(["check", "-D"])
        .arg(&dir)
        .arg("-c")
        .arg(&path)
        .output()
        .expect("启动内核");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        out.status.success(),
        "节点名撞 endpoint 标签后内核应仍接受，实际: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// `ts-ep` 是底模自带的 Tailscale endpoint，不是订阅节点：
/// 指向它的路由规则不得被当成「无节点的分组」剔除并改写成 `proxy`。
#[test]
fn route_rule_to_endpoint_is_kept() {
    let mut tpl: Value =
        serde_json::from_str(include_str!("../../../config/sing-box/template-ios.json"))
            .expect("iOS 底模应为合法 JSON");
    finalize(&mut tpl, vec![ss("HK-01", "192.0.2.10")], None).expect("装配应成功");
    let rules = tpl["route"]["rules"].as_array().expect("rules 为数组");
    assert!(
        rules
            .iter()
            .any(|r| r["preferred_by"] == json!("ts-ep") && r["outbound"] == json!("ts-ep")),
        "preferred_by → ts-ep 应保持原样，实际: {rules:?}"
    );
}
