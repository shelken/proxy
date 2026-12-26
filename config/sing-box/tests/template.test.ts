import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { loadSettings, RULES_URL } from "../../../scripts/settings.ts";
import { SING_BOX } from "./lib/sandbox.ts";
import { runSingBoxCheck } from "./lib/stub-placeholders.ts";
import {
  asArray,
  assertAllRuleSetsDeclared,
  assertCatchAllAfterServices,
  assertLanBeforeBroadDirect,
  assertMyDirectAndProxyBeforeServices,
  assertQuicBlocked,
  assertRejectBeforeClashMode,
  assertTunDisjointFromExcludeAndFakeip,
} from "./lib/contracts.ts";

const TEMPLATE_PATH = resolve(import.meta.dir, "../template.json");
const template = JSON.parse(await Bun.file(TEMPLATE_PATH).text());
const CONFIG_DIR = resolve(import.meta.dir, "..");
const PUBLISH_PREFIX = RULES_URL;
const loadedSettings = loadSettings(join(CONFIG_DIR, "settings.yaml"));
const settings = Bun.YAML.parse(readFileSync(join(CONFIG_DIR, "settings.yaml"), "utf8")) as {
  groups: Record<string, { options: string[]; default?: string }>;
  rules: Array<{ name?: string; source?: string | string[]; to?: string }>;
  proxy1024?: { attach_groups?: string[]; profiles?: Array<{ region: string; modes?: string[]; tag?: string }> };
};
const ruleSetEntries = loadedSettings.rules;
const proxy1024Tags = (settings.proxy1024?.profiles ?? []).flatMap((p) => {
  const modes = p.modes ?? ["random"];
  return modes.map((m) => p.tag ?? (m === "sticky" ? `1024-${p.region.toLowerCase()}-sticky` : `1024-${p.region.toLowerCase()}`));
});
const proxy1024Attach = new Set(settings.proxy1024?.attach_groups ?? []);

// 内核 merge 的输出会省略默认值 `action: "route"`、
// 把 default_domain_resolver 收成字符串，断言要对两种形态都成立。
const actionOf = (rule: { action?: string }): string => rule.action ?? "route";
const resolverServer = (v: unknown): string | undefined =>
  typeof v === "string" ? v : (v as { server?: string } | undefined)?.server;

describe("template.json structural verification", () => {
  test("passes sing-box check", () => {
    const proc = runSingBoxCheck(SING_BOX, TEMPLATE_PATH);
    expect(proc.exitCode, proc.stderr).toBe(0);
  });

  test("contains dual inbounds (tun-in and mixed-in 2080)", () => {
    const inbounds = template.inbounds ?? [];
    const tun = inbounds.find((i) => i.type === "tun");
    const mixed = inbounds.find((i) => i.type === "mixed");

    expect(tun).toBeDefined();
    expect(tun.tag).toBe("tun-in");
    expect(tun.auto_route).toBe(true);
    expect(tun.dns_mode).toBe("hijack");

    expect(mixed).toBeDefined();
    expect(mixed.tag).toBe("mixed-in");
    expect(mixed.listen_port).toBe(2080);
  });

  test("excludes private physical LAN from tun to avoid route hijacking on macOS", () => {
    const tun = template.inbounds.find((i) => i.type === "tun");
    const excluded = tun.route_exclude_address ?? [];
    expect(excluded).toContain("10.0.0.0/8");
    expect(excluded).toContain("172.16.0.0/12");
    expect(excluded).toContain("192.168.0.0/16");
    expect(excluded).not.toContain("100.64.0.0/10");
  });

  test("routes private IP addresses to direct outbound", () => {
    const rules = template.route?.rules ?? [];
    const privateRule = rules.find(
      (r) => r.ip_is_private === true && actionOf(r) === "route" && r.outbound === "direct",
    );
    expect(privateRule).toBeDefined();
  });


  test("QUIC 443/80 一律拒绝，不设国内直连豁免", () => {
    const rules = template.route?.rules ?? [];
    assertQuicBlocked(rules);

    // 守卫必须排在 clash_mode 之前：direct/global 两模式下 QUIC 都降级 TCP（ADR-0008 决策 6）。
    const guard = rules.find(
      (r) =>
        r.network === "udp" &&
        asArray(r.port).includes(443) &&
        r.action === "reject" &&
        r.rule_set === undefined,
    );
    const directMode = rules.find((r) => r.clash_mode === "direct");
    expect(guard).toBeDefined();
    expect(directMode).toBeDefined();
    expect(rules.indexOf(guard!)).toBeLessThan(rules.indexOf(directMode!));
  });


  test("configures prefer_ipv4 DNS strategy", () => {
    expect(template.dns?.strategy).toBe("prefer_ipv4");
  });

  test("DNS uses FakeIP for A/AAAA with real-server final", () => {
    const servers = template.dns?.servers ?? [];
    const fakeip = servers.find((s) => s.type === "fakeip");
    expect(fakeip).toBeDefined();
    expect(fakeip.inet4_range).toBe("198.18.0.0/15");
    // final 不能是 fakeip（内核限制），且必须是真实服务器
    expect(template.dns?.final).not.toBe(fakeip?.tag);
    // A/AAAA 查询导流到 fakeip
    const fakeipRule = (template.dns?.rules ?? []).find(
      (r) => r.server === fakeip?.tag && r.query_type,
    );
    expect(fakeipRule?.query_type).toContain("A");
    expect(fakeipRule?.query_type).toContain("AAAA");
    // TUN 网段必须同时避开排除段（防 DNS 黑洞）与 FakeIP 池
    const tun = template.inbounds.find((i) => i.type === "tun");
    expect(tun.address[0]).not.toBe("198.18.0.1/30");
  });

  test("routes Lan and PTR queries to local system DNS", () => {
    const rules = template.dns?.rules ?? [];
    const lanRule = rules.find((r) => r.rule_set?.includes("Lan-dns"));
    // shared.yaml 固定引用 Lan-dns，settings 里没有 Lan 时构建本身就会失败
    expect(lanRule?.server).toBe("dns-lan");

    const ptrRule = rules.find((r) => r.query_type?.includes("PTR"));
    expect(ptrRule).toBeDefined();
    expect(ptrRule.server).toBe("dns-lan");
  });

  test("DDNS 与自建域走系统 DNS 且排在 FakeIP 之前", () => {
    const rules = template.dns?.rules ?? [];
    const zoneRule = rules.find((r) => asArray(r.domain_suffix).includes("ooooo.space"));
    expect(zoneRule).toBeDefined();
    const zoneIndex = rules.indexOf(zoneRule);
    // 必须是 dns-lan：局域网内由路由器应答真实内网 IP，
    // 拿到真实 IP 后出站直连无需再解析，绕开 fakeip → 拨号解析 NXDOMAIN
    expect(zoneRule.server).toBe("dns-lan");
    expect(zoneRule.disable_optimistic_cache).toBe(true);

    // 个人域规则必须排在 clash_mode: direct 之前，确保在 direct 模式下也能禁用乐观缓存
    const directIndex = rules.findIndex((r) => r.clash_mode === "direct");
    expect(directIndex).toBeGreaterThan(-1);
    expect(zoneIndex).toBeLessThan(directIndex);

    // first match wins：命中 fakeip 之前必须已被本条拦下，否则仍会拿到假 IP
    const fakeipIndex = rules.findIndex((r) => r.server === "dns-fakeip");
    expect(fakeipIndex).toBeGreaterThan(-1);
    expect(zoneIndex).toBeLessThan(fakeipIndex);
  });

  test("内部域走路由器 dns-home（192.168.6.1），不硬编码泛解析 IP", () => {
    const servers = template.dns?.servers ?? [];
    const dnsHome = servers.find((s) => s.tag === "dns-home");
    expect(dnsHome).toEqual({
      type: "udp",
      tag: "dns-home",
      server: "192.168.6.1",
    });

    const rules = template.dns?.rules ?? [];
    const intRule = rules.find(
      (r) => asArray(r.domain_suffix).includes("int.ooooo.space"),
    );
    expect(intRule).toBeDefined();
    expect(intRule.server).toBe("dns-home");
    expect(intRule.disable_optimistic_cache).toBe(true);

    // 不得再把 *.int.ooooo.space 硬写成 192.168.69.46，避免误劫持 rustfs 等 bootstrapNames
    const hijackRule = rules.find(
      (r) =>
        r.action === "predefined" &&
        asArray(r.answer).join(" ").includes("192.168.69.46"),
    );
    expect(hijackRule).toBeUndefined();

    const directIndex = rules.findIndex((r) => r.clash_mode === "direct");
    const fakeipIndex = rules.findIndex((r) => r.server === "dns-fakeip");
    expect(rules.indexOf(intRule)).toBeLessThan(directIndex);
    expect(rules.indexOf(intRule)).toBeLessThan(fakeipIndex);
  });

  test("拨号解析：公网直连走阿里 DoH，内网名跟系统 DNS", () => {
    // mixed-in 的 CONNECT 直接带域名，不走 dns.rules；内网名必须留给 dns-lan，
    // 否则 direct 出站会把 nas.lan 发给阿里 DoH。公网直连清单用 direct-cn。
    expect(resolverServer(template.route?.default_domain_resolver)).toBe("dns-lan");
    const directCn = (template.outbounds ?? []).find(
      (o: Record<string, unknown>) => o.tag === "direct-cn",
    );
    expect(resolverServer(directCn?.domain_resolver)).toBe("dns-direct-cn");
    const direct = (template.outbounds ?? []).find(
      (o: Record<string, unknown>) => o.tag === "direct",
    );
    expect(direct?.domain_resolver).toBeUndefined();
    // 指向的 server 必须在 dns.servers 里真实存在，否则内核启动 FATAL
    const tags = (template.dns?.servers ?? []).map((s) => s.tag);
    expect(tags).toContain("dns-direct-cn");
  });

  test("TUN 网段与排除段、FakeIP 池三方互斥", () => {
    assertTunDisjointFromExcludeAndFakeip(template.inbounds ?? [], template.dns);
  });

  test("TUN 落入排除段或 FakeIP 池 → assertTunDisjointFromExcludeAndFakeip 必须失败", () => {
    const overlapExclude = structuredClone(template);
    overlapExclude.inbounds.find((i: any) => i.type === "tun").address = ["172.19.0.1/30"];
    expect(() =>
      assertTunDisjointFromExcludeAndFakeip(overlapExclude.inbounds, overlapExclude.dns),
    ).toThrow();

    const overlapFakeip = structuredClone(template);
    overlapFakeip.inbounds.find((i: any) => i.type === "tun").address = ["198.18.0.1/30"];
    expect(() =>
      assertTunDisjointFromExcludeAndFakeip(overlapFakeip.inbounds, overlapFakeip.dns),
    ).toThrow();
  });



  test("每个路由目标的出站都在 outbounds / endpoints 里声明", () => {
    // 契约：route.rules 里 route 到的出站必须是已声明的出站（selector/urltest/endpoint）。
    // 不手抄组名清单：加一个出站就要改测试，且漏改时子集断言照旧通过（anthropic 踩过）。
    const declared = new Set<string>([
      ...(template.outbounds ?? []).map((o: { tag: string }) => o.tag),
      ...(template.endpoints ?? []).map((e: { tag: string }) => e.tag),
    ]);
    const targets = new Set(
      (template.route?.rules ?? [])
        .map((r: { outbound?: unknown }) => r.outbound)
        .filter((o): o is string => typeof o === "string"),
    );
    expect(targets.size).toBeGreaterThan(0);
    expect([...targets].filter((tag) => !declared.has(tag))).toEqual([]);
  });

  test("仅 selector 组开启 interrupt_exist_connections，urltest 组不开启且测速周期已放宽", () => {
    const outbounds = (template.outbounds ?? []) as Array<Record<string, unknown>>;
    const selectors = outbounds.filter((o) => o.type === "selector");
    const urltests = outbounds.filter((o) => o.type === "urltest");
    expect(selectors.length).toBeGreaterThan(0);
    expect(urltests.length).toBeGreaterThan(0);
    for (const group of selectors) {
      expect(group.interrupt_exist_connections).toBe(true);
    }
    for (const group of urltests) {
      expect(group.interrupt_exist_connections).not.toBe(true);
    }

    const dnsAuto = urltests.find((o) => o.tag === "dns-auto");
    expect(dnsAuto?.interval).toBe("5m0s");
    expect(dnsAuto?.tolerance).toBe(100);

    const ruleSetDl = urltests.find((o) => o.tag === "rule-set-dl-group");
    expect(ruleSetDl?.interval).toBe("30m0s");
  });

  test("dns-direct-cn 使用直连阿里 DoH（不走代理、不走明文 UDP 53）", () => {
    const cn = (template.dns?.servers ?? []).find(
      (s: Record<string, unknown>) => s.tag === "dns-direct-cn",
    );
    expect(cn).toBeDefined();
    expect(cn.type).toBe("https");
    expect(cn.server).toBe("223.5.5.5");
    expect(cn.detour).toBeUndefined();
    expect(cn.tls?.enabled).toBe(true);
    expect(cn.tls?.server_name).toBe("dns.alidns.com");
  });

  test("tun 保持双栈，fakeip 只发 v4（无 inet6_range）", () => {
    const tun = template.inbounds.find((i) => i.type === "tun");
    expect(tun.address.some((addr: string) => addr.includes(":"))).toBe(true);
    expect(tun.route_exclude_address).toContain("fe80::/10");

    const fakeip = (template.dns?.servers ?? []).find((s) => s.type === "fakeip");
    expect(fakeip?.inet4_range).toBe("198.18.0.0/15");
    // 去掉 v6 池后 AAAA 拿不到假地址，应用只会用 v4 连接
    expect(fakeip?.inet6_range).toBeUndefined();
  });

  test("代理流量把域名交给节点解析，路由阶段不做本机解析", () => {
    // 本机 resolve 会让每个新域名多一次经 dns-auto 的 DoH 往返，且解析地区与出口节点不一致
    const rules = template.route?.rules ?? [];
    expect(rules.filter((r: { action?: string }) => r.action === "resolve")).toEqual([]);
  });

  test("拦截规则先于 clash_mode（ADR-0008）", () => {
    // 含 QUIC 兜底：守卫必须在 clash_mode 之前，direct 模式下境外 QUIC 才仍被拒（ADR-0008 决策 6）。
    assertRejectBeforeClashMode(template.route?.rules ?? []);
  });

  test("MyDirect/MyProxy 排在所有服务规则之前（ADR-0007）", () => {
    assertMyDirectAndProxyBeforeServices(template.route?.rules ?? [], template.outbounds ?? []);
  });

  test("宽泛后缀排在服务规则之后（ADR-0017）", () => {
    assertCatchAllAfterServices(template.route?.rules ?? [], template.outbounds ?? []);
  });

  test("Lan 排在 MyCatchAll 与 ChinaMax 之前（tplogin.cn 同时命中）", () => {
    assertLanBeforeBroadDirect(template.route?.rules ?? []);
  });

  test("DNS 层拦截引用的都是 settings 里的规则，且排在 FakeIP 之前", () => {
    const dnsRules = template.dns?.rules ?? [];
    const rejects = dnsRules.filter((r: { action?: string }) => r.action === "reject");
    // 拦截的 -dns 伴生必须对应 settings 里的规则集条目
    for (const rule of rejects) {
      for (const tag of asArray((rule as { rule_set?: string | string[] }).rule_set)) {
        const source = ruleSetEntries.find((r) => r.name === tag.replace(/-dns$/, ""));
        expect(source).toBeDefined();
      }
    }
    const fakeipIndex = dnsRules.findIndex((r: { server?: string }) => r.server === "dns-fakeip");
    expect(fakeipIndex).toBeGreaterThan(-1);
    for (const rule of rejects) expect(dnsRules.indexOf(rule)).toBeLessThan(fakeipIndex);
    // 历史行为守卫：MyReject 是本地拒绝清单（有伴生），DNS 层必须拦住它
    expect(rejects.some((r: { rule_set?: string | string[] }) => asArray(r.rule_set).includes("MyReject-dns"))).toBe(true);
  });

  test("二跳代理 1024proxy.io 排在 sniff 之前，避免内层 Host 覆盖路由", () => {
    const rules = template.route?.rules ?? [];
    const sniffIdx = rules.findIndex((r: { action?: string }) => r.action === "sniff");
    const proxyIdx = rules.findIndex(
      (r: { domain_suffix?: string | string[]; outbound?: string }) =>
        asArray(r.domain_suffix).includes("1024proxy.io") && r.outbound === "1024proxy",
    );
    expect(sniffIdx).toBeGreaterThan(-1);
    expect(proxyIdx).toBeGreaterThan(-1);
    expect(proxyIdx).toBeLessThan(sniffIdx);
  });

  test("BT 仅按协议嗅探分流，默认直连而非固定出站", () => {
    const sniffRule = (template.route?.rules ?? []).find((r: { action?: string }) => r.action === "sniff");
    const sniffer = sniffRule?.sniffer ?? [];
    expect(sniffer).toContain("bittorrent");

    const rules = template.route?.rules ?? [];
    const btRule = rules.find((r) => r.protocol === "bittorrent");
    expect(btRule?.outbound).toBe("torrent");

    // torrent rule_set 已退役（process_name/端口是死代码或误伤，见 PR 评估）：
    // BT 分流只认 protocol: bittorrent，tracker 域名落 final proxy。
    expect((template.route?.rule_set ?? []).map((rs) => rs.tag)).not.toContain("torrent");
    expect(rules.some((r) => asArray(r.rule_set).includes("torrent"))).toBe(false);
    expect((template.route?.rules ?? []).some((r) => asArray(r.rule_set).includes("torrent"))).toBe(false);

    // 组必须存在且默认可直连：候选含 direct，默认值就是 direct。
    // 改成 direct 之外的默认值会让 BT 大流量打进代理节点，这条断言守住它。
    const group = (template.outbounds ?? []).find((o) => o.tag === "torrent");
    expect(group).toBeDefined();
    expect(group?.type).toBe("selector");
    expect(asArray(group?.outbounds)).toContain("direct");
    expect(asArray(group?.outbounds)).toContain("proxy");
    expect(group?.default).toBe("direct");

    // 无 torrent 清单 → 无 torrent-dns 伴生，DNS 侧不得再引用它。
    const dnsRuleSets = (template.dns?.rules ?? []).flatMap((r) => asArray(r.rule_set));
    expect(dnsRuleSets).not.toContain("torrent-dns");
    expect((template.route?.rule_set ?? []).map((rs) => rs.tag)).not.toContain("torrent-dns");
  });
});

// settings.yaml 是底模的唯一主配置：规则声明、路由顺序、分组与 DNS 伴生都从它生成。
// 这里守生成的产物与 settings 一致，以及固定机制（拦截/QUIC）没有被改坏。
describe("settings.yaml → template.json 生成契约", () => {
  test("log 级别为 info", () => {
    expect(template.log).toEqual({ level: "info" });
  });

  test("声明唯一，且每个设置规则都有声明；非规则声明都是 -dns 伴生", () => {
    const declared = template.route.rule_set.map((rs: { tag: string }) => rs.tag);
    expect(new Set(declared).size).toBe(declared.length);
    const names = new Set(ruleSetEntries.map((r) => r.name));
    for (const rule of ruleSetEntries) expect(declared).toContain(rule.name);
    for (const tag of declared) {
      if (names.has(tag)) continue;
      expect(tag.endsWith("-dns")).toBe(true);
      expect(names.has(tag.slice(0, -"-dns".length))).toBe(true);
    }
  });

  test("声明的规则集：本地 YAML 内联进底模，上游与外部 .srs 走 remote 且 URL 合法", () => {
    const byName = new Map(ruleSetEntries.map((r) => [r.name, r]));
    const remoteSets: Array<{ tag: string; url: string }> = [];
    for (const rs of template.route.rule_set as Array<{
      tag: string;
      type: string;
      url?: string;
      rules?: unknown[];
    }>) {
      const baseName = byName.has(rs.tag) ? rs.tag : rs.tag.replace(/-dns$/, "");
      const def = byName.get(baseName);
      expect(def).toBeDefined();

      if (def!.kind === "local") {
        // sing-box merge 规范化时会省略默认值 type: "inline"
        expect(rs.type ?? "inline").toBe("inline");
        expect(rs.url).toBeUndefined();
        expect(Array.isArray(rs.rules) && rs.rules.length > 0).toBe(true);
        continue;
      }

      expect(rs.type).toBe("remote");
      expect(typeof rs.url).toBe("string");
      remoteSets.push({ tag: rs.tag, url: rs.url! });
      const url = new URL(rs.url!);
      expect(["http:", "https:"]).toContain(url.protocol);
      expect(url.pathname.endsWith(".srs")).toBe(true);
      if (def!.kind === "url") {
        expect(rs.url).toBe(def!.source);
        continue;
      }
      expect(rs.url!.startsWith(`${PUBLISH_PREFIX}/`)).toBe(true);
      // 产物名必须已归一化（无空白/路径分隔），不能是原始 tag 直接拼文件名
      const file = decodeURIComponent(url.pathname).split("/").pop() ?? "";
      expect(file).toMatch(/^[\p{L}\p{N}._-]+\.srs$/u);
    }
    const expectedRemoteBase = ruleSetEntries.filter((r) => r.kind !== "local").length;
    expect(remoteSets.length).toBeGreaterThanOrEqual(expectedRemoteBase);
  });

  test("每个分组都生成出站，候选与默认值与 settings 一致（含附加在末尾的 1024 节点）", () => {
    for (const [name, def] of Object.entries(settings.groups)) {
      const group = template.outbounds.find((o: { tag: string }) => o.tag === name);
      const expected = proxy1024Attach.has(name)
        ? [...def.options, ...proxy1024Tags.filter((t) => !def.options.includes(t))]
        : def.options;
      expect(group?.outbounds).toEqual(expected);
      expect(group?.default).toBe(def.default);
    }
  });

  test("1024proxy 占位节点仅追加到 attach_groups 末尾，绝不进入 urltest 且不与 1024proxy 成环", () => {
    if (!settings.proxy1024) return;
    const tagSet = new Set(proxy1024Tags);
    expect(proxy1024Tags.length).toBeGreaterThan(0);
    for (const tag of proxy1024Tags) {
      const ob = template.outbounds.find((o: { tag: string }) => o.tag === tag);
      expect(ob?.type).toBe("socks");
      expect(ob?.detour).toBe("1024proxy");
      expect(String(ob?.username)).toContain("${1024_USER}");
      expect(ob?.password).toBe("${1024_PASS}");
    }
    for (const ob of template.outbounds as Array<{ type: string; tag: string; outbounds?: string[] }>) {
      if (ob.type === "urltest") {
        expect((ob.outbounds ?? []).filter((m) => tagSet.has(m))).toEqual([]);
      }
    }
    const hop = template.outbounds.find((o: { tag: string }) => o.tag === "1024proxy");
    expect(hop?.outbounds ?? []).not.toContain("proxy");
    for (const name of proxy1024Attach) {
      const g = template.outbounds.find((o: { tag: string }) => o.tag === name);
      expect(g?.outbounds.slice(-proxy1024Tags.length)).toEqual(proxy1024Tags);
      expect(tagSet.has(g?.default)).toBe(false);
    }
  });

  test("route.rules 引用的 rule_set 全部已在 route.rule_set 里声明", () => {
    assertAllRuleSetsDeclared(template.route);
  });

  test("删掉一个规则声明 → assertAllRuleSetsDeclared 必须失败", () => {
    const route = JSON.parse(JSON.stringify(template.route));
    route.rule_set = route.rule_set.filter((rs: { tag: string }) => rs.tag !== "Advertising");
    expect(() => assertAllRuleSetsDeclared(route)).toThrow();
  });
});
