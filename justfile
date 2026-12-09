# 测试运行入口（统一用 bun 执行所有 *.test.js）
# 用法：
#   just test              # 运行全部测试
#   just run-test cmcc     # 运行指定测试（按文件名模糊匹配）
#   just test-sign         # 中国移动签到插件测试（快捷方式）
#
# sing-box 的网络行为测试不在宿主机直接跑。它们在隔离网络命名空间的容器内执行，
# 入口见下方沙箱测试区。它们被排除在宿主机测试之外：那些用例会创建 TUN、改写路由表，
# 在宿主机上跑会破坏正在使用的网络。

# 运行全部测试
test:
    @just run-test test

# 运行指定测试（按关键字过滤，如 just run-test cmcc）
run-test name:
    @bun run scripts/test-by-name.ts {{name}}

# 中国移动签到插件测试
test-sign:
    @just run-test cmcc-sign

# --- 容器沙箱测试（无持久化 VM 状态，按需自动启动 OrbStack）---
# 闭环引导：本地容器增量编译当前工作区 sbtools → 隔离容器内起服务端 → 取回实际响应的配置
# 后处理为可驱动内核的形式并校验（ADR-0003）。
sandbox-loop:
    @bun run scripts/sandbox-loop.ts

# 在沙箱容器内运行全部网络行为测试（先引导，再跑断言，退出自动销毁容器）
test-sandbox:
    @bun run scripts/sandbox-loop.ts --run "bun test /repo/config/sing-box/tests"

# 只跑闭环相关测试
test-loop:
    @bun run scripts/sandbox-loop.ts --run "bun test /repo/config/sing-box/tests/loop.test.ts"

# DNS 对照只依赖合成上游，不经过 sbtools 引导，直接在沙箱容器运行
test-dns name="":
    @bun run scripts/sandbox.ts exec -- bun --no-env-file test /repo/config/sing-box/tests/dns-behavior.test.js --test-name-pattern '{{name}}'

# 内核命令：优先用环境变量 SING_BOX，缺省一次性解析 mise 安装路径，避免子进程反复启动 mise exec
sing_box_cmd := env_var_or_default("SING_BOX", `p=$(command -v sing-box 2>/dev/null || true); case "$p" in */mise/installs/*) printf '%s' "$p" ;; *) mise which sing-box 2>/dev/null || printf '%s' "${p:-mise exec -- sing-box}" ;; esac`)
export SING_BOX := sing_box_cmd


# --- 生产底模装配与校验 ---
# 单入口：一次重建 mac、iOS 与路由器三份底模。
# 日常维护只改 config/sing-box/settings.yaml（分流、分组、DNS 与底座）；
# 各平台差异在 platforms/{mac,ios,router}.yaml，由 scripts/build-config.ts 装配。
# 开发时只跑这一条命令，无需记住各个产物各自怎么生成；
# 结束时报告哪份产物发生了变化。语义校验在 just check-template。
template-build:
    #!/usr/bin/env bash
    set -euo pipefail
    bun scripts/build-config.ts
    # 报告哪份产物变了，方便确认改动范围没超出预期；对比 HEAD，已暂存的改动也算变化
    for t in template.json template-ios.json template-router.json; do
        if git diff --quiet HEAD -- "config/sing-box/$t" 2>/dev/null && git ls-files --error-unmatch "config/sing-box/$t" >/dev/null 2>&1; then
            echo "✅ config/sing-box/$t 未变化"
        else
            echo "📝 config/sing-box/$t 已更新"
        fi
    done

# 校验三份底模与 settings.yaml + platforms/ 一致：重算一遍逐字节比对（CI 同口径）
template-check:
    bun scripts/build-config.ts --check

# 变体底模由 just template-build 一并生成，不单独提供 build 入口

# 内核 check 的 Linux 侧执行：底模里的 auto_redirect 等项只能在 Linux 内核下校验，
# macOS 宿主交给无网络 Linux 容器（镜像对齐 .mise.toml），CI 在 ubuntu 上直接跑同一条 check。
# 路由角色引用不到只有 overlay 才有的 tag，先装配出终态（merge-variant-fixture.sh）再 check。
kernel-check-linux variant:
    #!/usr/bin/env bash
    set -euo pipefail
    W=$(mktemp -d "${TMPDIR:-/tmp}/sing-box-linux-check.XXXXXX")
    trap 'rm -rf "$W"' EXIT
    SING_BOX="{{sing_box_cmd}}" scripts/merge-variant-fixture.sh {{variant}} "$W/final.json" >/dev/null
    bun run scripts/sandbox.ts check "$W/final.json"

# 校验标准生产底模：校验 template.json 包含的完整规则集引用与入站/DNS结构
check-singbox:
    #!/usr/bin/env bash
    set -euo pipefail
    work="$(mktemp -d "${TMPDIR:-/tmp}/sing-box-check.XXXXXX")"
    trap 'rm -rf "$work"' EXIT
    SING_BOX="{{sing_box_cmd}}" scripts/merge-variant-fixture.sh mac "$work/template-mac.json" >/dev/null
    {{sing_box_cmd}} check -D "$work" -c "$work/template-mac.json"

# 废弃写法检查：内核对废弃字段只报 WARN 不失败，这里把 WARN 升级为失败。
# 三份产物补齐变体 overlay 与策略组占位出站后 check；macOS 遇 Linux 专属项直接跳过，
# 由 CI（ubuntu）原生覆盖；本地需手动校验 Linux 专属项时运行 just kernel-check-linux router。
check-deprecated:
    bun scripts/check-deprecated.ts


# --- 规则产物 ---
# 编译全部规则产物（联网拉上游清单，需 sing-box 编译 .srs）
rules-build:
    @bun scripts/rules-compile.ts build --all

# 只构建单条规则（如 just rules-build-one OpenAI）
rules-build-one tag:
    @bun scripts/rules-compile.ts build {{tag}}


# --- 提交前检查：按改动范围分组，prek 用 files 只触发相关那组 ---
check-rust-fast:
    cargo fmt --all --check
    cargo machete
    cargo clippy --workspace --all-targets --locked -- -D warnings

check-rust-test:
    cargo test --workspace --locked

# sing-box 底模：settings.yaml + platforms/ 与三份 template 一致 + 三端内核与废弃写法检查 + 模板测试
check-template: template-check check-deprecated
    bun test config/sing-box/tests/template.test.ts config/sing-box/tests/ios-template.test.ts config/sing-box/tests/router-template.test.ts

# 规则编译器单测（custom/*.yaml 与三端发射）
check-rules-compile:
    bun test scripts/rules-compile.test.ts

# 底模生成器单测（settings 校验、装配契约与三平台门禁）
check-build-config:
    bun test scripts/build-config.test.ts

# 生成器与规则编译器单元测试（合集）
check-rules: check-rules-compile check-build-config

# 全量检查（手动跑 / CI 同口径）
verify: check-rust-fast check-rust-test check-template check-rules


# 在沙箱中全链路追踪指定域名的分流与真实出口节点
# 用法: just trace google.com
#       just trace api.openai.com
#       just trace foo.ooooo.space
trace domain="google.com":
    @bun run scripts/trace-route.ts {{domain}}

# 在沙箱中对真实数据 DNS 拓扑做系统性观测（成功率/延迟/路径判别/出口区域）
# 用法: just dns-observe（报告落 dns-observe-report.json，不入库）
dns-observe:
    @bun run scripts/dns-observe.ts

# 批准由 GITHUB_TOKEN 创建的 release-plz / manual-release 版本 PR 上停在 action_required 的 CI run
# 用法: just release-approve              # 自动定位当前 open 的版本 PR 分支
#       just release-approve <branch>     # 指定分支名
release-approve branch="":
    #!/usr/bin/env bash
    set -euo pipefail
    BRANCH="{{branch}}"
    if [ -z "$BRANCH" ]; then
        BRANCH=$(gh pr list --state open --json headRefName,author \
            --jq '.[] | select(.author.is_bot == true and (.headRefName | test("^(release-plz-|manual-release)"))) | .headRefName' \
            | head -1)
        if [ -z "$BRANCH" ]; then
            echo "未找到 open 的 release-plz / manual-release 版本 PR；可显式传分支名：just release-approve <branch>" >&2
            exit 1
        fi
    fi
    echo "目标分支: $BRANCH"
    IDS=$(gh run list --branch "$BRANCH" --limit 10 --json databaseId,conclusion \
        --jq '.[] | select(.conclusion == "action_required") | .databaseId')
    if [ -z "$IDS" ]; then
        echo "分支 $BRANCH 上没有停在 action_required 的工作流运行"
        exit 0
    fi
    for id in $IDS; do
        gh api -X POST "repos/{owner}/{repo}/actions/runs/${id}/approve" >/dev/null
        echo "✅ 已批准 run ${id}"
    done
