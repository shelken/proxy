# Claude 设备检查拦截（claude-device-check）

拒绝 Claude 的设备指纹检查请求：

```text
POST claude.ai/api/organizations/<org>/device_check_token  ->  reject
```

该接口是 Umber Finch（2026-12-15 至 27 日的隐藏设备检查，已关停）与 Glistening Summit 共用的 device-check 路由，远程开关随时可再启用。域名级规则无法按路径拦截，故用 Loon Rewrite + MITM 实现，MITM 范围仅 `claude.ai` 一个精确域名。

Sift 指纹脚本与 beacon（`s-cdn.anthropic.com` 等）已在 MyReject 规则集域名级拦截，不依赖本插件。

需要 Loon 开启 MITM 并信任证书。注意：MITM claude.ai 意味着 Loon 可解密该域名全部流量（含对话与 cookie），介意者勿启用。

## 配置

```ini
[Plugin]
https://raw.githubusercontent.com/shelken/proxy/main/config/loon/plugins/claude-device-check/claude-device-check.lpx
```

或一键添加：[Claude 设备检查拦截](https://www.nsloon.com/openloon/import?plugin=https%3A%2F%2Fraw.githubusercontent.com%2Fshelken%2Fproxy%2Frefs%2Fheads%2Fmain%2Fconfig%2Floon%2Fplugins%2Fclaude-device-check%2Fclaude-device-check.lpx)
