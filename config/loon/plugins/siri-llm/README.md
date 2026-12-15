# Siri 大模型（siri-llm）

将 iOS「Siri 对话」「写作工具撰写」「视觉智能」与设置页千问账号显示接管为你自己的大模型，全程通过 Loon MITM 本地伪响应实现，无需自建服务器。迁移自 [githubdulong/Script](https://github.com/githubdulong/Script/tree/master/BabyBackup/siri-llm) 并裁剪为纯 Loon 实现（移除 Surge / Stash / Quantumult X 与 `@nsnanocat/util` 依赖）。

## 配置

在 Loon 主配置 `[Plugin]` 区块添加（推送到仓库 `main` 分支后生效）：

```ini
[Plugin]
https://raw.githubusercontent.com/shelken/proxy/main/config/loon/plugins/siri-llm/siri-llm.lpx, enabled=true
```

或一键添加：[Siri 大模型](https://www.nsloon.com/openloon/import?plugin=https%3A%2F%2Fraw.githubusercontent.com%2Fshelken%2Fproxy%2Frefs%2Fheads%2Fmain%2Fconfig%2Floon%2Fplugins%2Fsiri-llm%2Fsiri-llm.lpx)

## 使用

1. 在 Loon 开启 MITM 并信任证书（插件已精确声明 3 个千问相关域名）
2. 在插件参数填入服务商与密钥，或前往「iOS 设置 → 千问 → 反馈与申诉」打开本地网页设置面板
3. 支持 Grok / Claude / GPT / Gemini / DeepSeek / OpenAI 或 Claude 兼容中转及自定义服务商；关闭任意接管开关后原样放行给千问

## 目录与构建

- `siri-llm.lpx`：Loon 插件声明，脚本开关与参数定义见 [lpx.mjs](./src/lpx.mjs) 与 [arguments.mjs](./src/arguments.mjs)
- `src/`：纯 Loon 模块源码，适配层见 [deps.mjs](./src/deps.mjs)
- `dist/`：打包后的 4 个单文件产物，重建命令如下

```bash
bun run config/loon/plugins/siri-llm/build.ts
```

## 测试

```bash
just run-test siri-llm
```
