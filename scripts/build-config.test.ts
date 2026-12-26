#!/usr/bin/env bun
// 底模生成器的集成测试：走真实规范化输入（settings.ts）、assemble 与官方 merge。

import { afterEach, describe, expect, test } from "bun:test";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import {
  assemble,
  assertNoEmptyDirectDetour,
  assertNoImplicitAndRules,
  mergeTo,
  type PlatformDiff,
  type Role,
} from "./build-config.ts";
import { artifactName, loadSettings, singBoxCommand, type Settings } from "./settings.ts";
import { buildOne } from "./rules-compile.ts";
import {
  assertAllRuleSetsDeclared,
  assertLanBeforeBroadDirect,
  assertMyDirectAndProxyBeforeServices,
  assertQuicBlocked,
  assertRejectBeforeClashMode,
} from "../config/sing-box/tests/lib/contracts.ts";

const CONFIG = resolve(import.meta.dir, "../config/sing-box");
const FIXTURES = resolve(import.meta.dir, "fixtures");
const fixtureSettings = join(FIXTURES, "settings.yaml");
const settingsFile = readFileSync(fixtureSettings, "utf8");
const platforms = Object.fromEntries(
  (["mac", "ios", "router"] as const).map((role) => [
    role,
    Bun.YAML.parse(readFileSync(join(CONFIG, "platforms", `${role}.yaml`), "utf8")) as PlatformDiff,
  ]),
) as Record<Role, PlatformDiff>;
const defaults = loadSettings(fixtureSettings);

const tempDirs: string[] = [];
afterEach(() => {
  for (const dir of tempDirs.splice(0)) rmSync(dir, { recursive: true, force: true });
});
function tempDir(prefix: string): string {
  const dir = mkdtempSync(join(tmpdir(), prefix));
  tempDirs.push(dir);
  return dir;
}

/** 固定场景来自独立夹具，避免用户删规则后回归输入也消失。 */
function tempSettings(mutate: (doc: any) => void = () => {}): string {
  const doc = Bun.YAML.parse(settingsFile) as any;
  for (const rule of doc.rules) {
    if (typeof rule.source === "string" && rule.source.startsWith(".")) {
      rule.source = resolve(FIXTURES, rule.source);
    }
  }
  mutate(doc);
  const path = join(tempDir("settings-"), "settings.yaml");
  writeFileSync(path, JSON.stringify(doc, null, 2));
  return path;
}
const localSource = join(FIXTURES, "domains.yaml");
const ruleSet = (cfg: any, tag: string) => cfg.route.rule_set.find((rs: any) => rs.tag === tag);
const withRule = (cfg: any, tag: string) => cfg.route.rules.filter((r: any) => [r.rule_set].flat().includes(tag));

/** 走真实 merge 产出终态配置（mac/ios/router 任一）。 */
async function merged(settings: Settings, role: Role = "mac") {
  const target = join(tempDir("merged-"), "template.json");
  await mergeTo(target, platforms[role], settings);
  return JSON.parse(readFileSync(target, "utf8"));
}

const policy = (settings: Settings, role: Role = "mac") => {
  const d = assemble(settings, platforms[role]);
  return {
    dns: { rules: d.dns.rules as Array<Record<string, any>> },
    route: { rules: d.route.rules as Array<Record<string, any>>, rule_set: d.route.rule_set as Array<Record<string, any>> },
  };
};

function hostSingBox(): string {
  const cmd = singBoxCommand();
  return cmd.length === 1 && existsSync(cmd[0]) ? cmd[0] : "";
}

async function runAsync(cmd: string[], cwd: string, env: Record<string, string | undefined>) {
  const proc = Bun.spawn(cmd, { cwd, env, stdin: "ignore", stdout: "pipe", stderr: "pipe" });
  const [exitCode, stdout, stderr] = await Promise.all([
    proc.exited,
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
  ]);
  return { exitCode, stdout, stderr };
}

describe("默认设置：生成结构与所见即所得顺序", () => {
  test("outbounds = base.outbounds + settings 分组", async () => {
    const cfg = await merged(defaults);
    expect(cfg.outbounds.map((o: any) => o.tag)).toEqual([
      ...defaults.base.outbounds.map((o) => o.tag),
      ...Object.keys(defaults.groups),
    ]);
    for (const [name, group] of Object.entries(defaults.groups)) {
      expect(cfg.outbounds.find((o: any) => o.tag === name)?.default).toBe(group.default);
    }
  });

  test("声明唯一，每个规则集都有声明，非规则集声明都是 -dns 伴生", () => {
    const tags = policy(defaults).route.rule_set.map((rs) => rs.tag);
    expect(new Set(tags).size).toBe(tags.length);
    const names = new Set(defaults.rules.map((r) => r.name));
    for (const rule of defaults.rules) expect(tags).toContain(rule.name);
    for (const tag of tags) if (!names.has(tag)) expect(names.has(tag.replace(/-dns$/, ""))).toBe(true);
  });

  test("三端共享同一组语义守卫", async () => {
    const configs = await Promise.all((["mac", "ios", "router"] as const).map((role) => merged(defaults, role)));
    for (const cfg of configs) {
      assertRejectBeforeClashMode(cfg.route.rules);
      assertMyDirectAndProxyBeforeServices(cfg.route.rules, cfg.outbounds);
      assertQuicBlocked(cfg.route.rules);
      assertLanBeforeBroadDirect(cfg.route.rules);
      assertAllRuleSetsDeclared(cfg.route);
    }
  });
});

describe("显式顺序、内联规则与 real_ip 白名单", () => {
  const mutate = (fn: (doc: any) => void) => loadSettings(tempSettings(fn));

  test("内联规则保持书写位置：写在 sniff 之前就排在 sniff 之前", () => {
    const p = policy(
      mutate((d) => {
        d.rules.unshift({ domain_suffix: ["custom-hop.example"], to: "proxy" });
      }),
    );
    const hopIdx = p.route.rules.findIndex((r) => r.domain_suffix?.includes("custom-hop.example"));
    const sniffIdx = p.route.rules.findIndex((r) => r.action === "sniff");
    expect(hopIdx).toBe(0);
    expect(hopIdx).toBeLessThan(sniffIdx);
    expect(p.route.rules[hopIdx].outbound).toBe("proxy");
  });

  test("内联规则写 to: reject 展开为 action: reject，不生成 rule_set 声明", () => {
    const p = policy(
      mutate((d) => {
        const idx = d.rules.findIndex((r: any) => r.name === "Advertising");
        d.rules.splice(idx, 0, { domain_suffix: ["ads.example"], to: "reject" });
      }),
    );
    const rule = p.route.rules.find((r) => r.domain_suffix?.includes("ads.example"));
    expect(rule).toEqual({ domain_suffix: ["ads.example"], action: "reject" });
    expect(p.route.rule_set.some((rs) => rs.tag === "ads.example")).toBe(false);
  });

  test("dns.real_ip 展开成 dns-lan 规则，排在 Lan-dns、clash_mode 和 dns-fakeip 之前", () => {
    const p = policy(
      mutate((d) => {
        d.dns.real_ip.push("real.example.com");
      }),
    );
    const realIdx = p.dns.rules.findIndex((r) => r.domain_suffix?.includes("real.example.com"));
    const lanIdx = p.dns.rules.findIndex((r) => [r.rule_set].flat().includes("Lan-dns"));
    const directIdx = p.dns.rules.findIndex((r) => r.clash_mode === "direct");
    const fakeipIdx = p.dns.rules.findIndex((r) => r.server === "dns-fakeip");
    expect(realIdx).toBeGreaterThan(-1);
    expect(p.dns.rules[realIdx].server).toBe("dns-lan");
    expect(p.dns.rules[realIdx].disable_optimistic_cache).toBe(true);
    expect(realIdx).toBeLessThan(lanIdx);
    expect(realIdx).toBeLessThan(directIdx);
    expect(realIdx).toBeLessThan(fakeipIdx);
  });

  test("DNS 引用的规则集被删除或无伴生：构建报错并点名", () => {
    for (const name of ["Lan", "MyReject", "OculusTelemetry"]) {
      expect(() => policy(mutate((d) => { d.rules = d.rules.filter((r: any) => r.name !== name); }))).toThrow(
        new RegExp(`${name}-dns`),
      );
    }
    expect(() =>
      policy(mutate((d) => { d.rules.find((r: any) => r.name === "Lan").source = "geoip:cn"; })),
    ).toThrow(/Lan-dns/);
  });

  test("logical DNS 规则里的 -dns 伴生也被自动声明与校验", () => {
    const ok = policy(
      mutate((d) => {
        d.dns.rules.unshift({
          type: "logical",
          mode: "and",
          rules: [{ rule_set: ["Privacy-dns"] }, { query_type: ["A"] }],
          action: "reject",
        });
      }),
    );
    expect(ok.route.rule_set.map((r) => r.tag)).toContain("Privacy-dns");

    expect(() =>
      policy(
        mutate((d) => {
          d.dns.rules.unshift({
            type: "logical",
            mode: "and",
            rules: [{ rule_set: ["Nope-dns"] }],
            action: "reject",
          });
        }),
      ),
    ).toThrow(/Nope-dns/);
  });
});

describe("名称与来源校验", () => {
  test("外部规则名以 -dns 结尾仍用用户 URL", () => {
    const path = tempSettings((d) => {
      const idx = d.rules.findIndex((r: any) => r.name === "Advertising");
      d.rules.splice(idx, 0, { name: "tracking-dns", source: "https://example.com/tracking.srs", to: "reject" });
    });
    const p = policy(loadSettings(path));
    expect(p.route.rule_set.find((r) => r.tag === "tracking-dns")?.url).toBe("https://example.com/tracking.srs");
    expect(p.route.rule_set.filter((r) => r.tag === "tracking-dns")).toHaveLength(1);
  });

  test("远程名撞已有伴生 tag 或产物名撞车被拒绝", () => {
    const remote = tempSettings((d) => {
      d.rules.push({ name: "MyDirect-dns", source: "https://example.com/x.srs", to: "proxy" });
    });
    expect(() => loadSettings(remote)).toThrow(/tag 冲突: MyDirect-dns/);
    const file = tempSettings((d) => {
      d.rules.push(
        { name: "A B", source: localSource, to: "proxy" },
        { name: "A/B", source: localSource, to: "proxy" },
      );
    });
    expect(() => loadSettings(file)).toThrow(/产物名冲突/);
  });

  test("中文名：本地规则内联且三端编译产物文件名归一化，远端 geosite URL 与产物名同源", () => {
    const settings = loadSettings(
      tempSettings((d) => {
        d.rules.push(
          { name: "小米追踪", source: localSource, to: "proxy" },
          { name: "海外媒体", source: ["geosite:facebook", "geosite:youtube"], to: "proxy" },
        );
      }),
    );
    const p = policy(settings);
    const localRs = p.route.rule_set.find((r) => r.tag === "小米追踪");
    expect(localRs?.type).toBe("inline");
    expect(localRs?.url).toBeUndefined();
    expect(Array.isArray(localRs?.rules) && localRs!.rules.length > 0).toBe(true);

    const remoteRs = p.route.rule_set.find((r) => r.tag === "海外媒体");
    expect(remoteRs?.type).toBe("remote");
    expect(remoteRs?.url.endsWith(`/${artifactName("海外媒体")}.srs`)).toBe(true);

    const outDir = tempDir("generated-");
    const built = buildOne(settings.byName.get("小米追踪")!, singBoxCommand(), outDir);
    const srs = built.find((b) => b.client === "singbox")!;
    expect(srs.path).toBe(join(outDir, "singbox", `${artifactName("小米追踪")}.json`));
    expect(existsSync(srs.path.replace(/\.json$/, ".srs"))).toBe(true);
  });

  test("本地 YAML 与其 -dns 伴生内联进底模，空内联规则集构建期拒绝", () => {
    const p = policy(defaults);
    const myReject = p.route.rule_set.find((r) => r.tag === "MyReject");
    const myRejectDns = p.route.rule_set.find((r) => r.tag === "MyReject-dns");
    expect(myReject?.type).toBe("inline");
    expect(myRejectDns?.type).toBe("inline");

    const ipOnly = join(tempDir("ip-only-"), "ip.yaml");
    writeFileSync(ipOnly, "rules:\n  - ip_cidr:\n      - 192.0.2.0/24\n");
    const settingsWithEmptyDns = loadSettings(
      tempSettings((d) => {
        d.rules.push({ name: "IpOnly", source: ipOnly, to: "direct" });
        d.dns.rules.unshift({ rule_set: ["IpOnly-dns"], action: "reject" });
      }),
    );
    expect(() => policy(settingsWithEmptyDns)).toThrow(/内联后为空/);
  });

  test("多源聚合仅允许非空、无重复的同类型 geosite/geoip 数组", () => {
    const ok = loadSettings(
      tempSettings((d) => {
        d.rules.push({ name: "Bundle", source: ["geosite:facebook", "geosite:youtube"], to: "proxy" });
      }),
    );
    const bundle = ok.byName.get("Bundle")!;
    expect(bundle.kind).toBe("geosite");
    expect(bundle.sources).toEqual(["geosite:facebook", "geosite:youtube"]);
    expect(bundle.companion).toBe(true);

    const bad = (src: unknown) => () =>
      loadSettings(
        tempSettings((d) => {
          d.rules.push({ name: "BadBundle", source: src, to: "proxy" });
        }),
      );
    expect(bad([])).toThrow(/不能为空/);
    expect(bad(["geosite:facebook", "geosite:facebook"])).toThrow(/重复来源/);
    expect(bad(["geosite:facebook", "geoip:cn"])).toThrow(/不能混用/);
    expect(bad([localSource])).toThrow(/仅支持 geosite:x 或 geoip:x/);

    const okLegacy = loadSettings(
      tempSettings((d) => {
        d.rules.push({
          name: "BundleLegacy",
          source: ["geosite:facebook", "geosite:youtube"],
          legacy_names: ["LegacyFB", "LegacyYT"],
          to: "proxy",
        });
      }),
    );
    expect(okLegacy.byName.get("BundleLegacy")!.legacyArtifacts).toEqual(["LegacyFB", "LegacyYT"]);

    expect(() =>
      loadSettings(
        tempSettings((d) => {
          d.rules.push({
            name: "BadLegacyLen",
            source: ["geosite:facebook", "geosite:youtube"],
            legacy_names: ["OnlyOne"],
            to: "proxy",
          });
        }),
      ),
    ).toThrow(/legacy_names 长度/);

    expect(() =>
      loadSettings(
        tempSettings((d) => {
          d.rules.push({
            name: "BadLegacyClash",
            source: ["geosite:facebook", "geosite:youtube"],
            legacy_names: ["Facebook", "LegacyYT"],
            to: "proxy",
          });
        }),
      ),
    ).toThrow(/兼容产物名冲突: Facebook/);
  });

  test("来源格式与规则校验在唯一入口报错", () => {
    const bad = (mutate: (doc: any) => void) => () => loadSettings(tempSettings(mutate));
    expect(bad((d) => { d.rules.push({ name: "X", source: "geosite:bad/name", to: "proxy" }); })).toThrow(/规则 X/);
    expect(bad((d) => { d.rules.push({ name: "X", source: "geoip:bad/name", to: "proxy" }); })).toThrow(/规则 X/);
    expect(bad((d) => { d.rules.push({ name: "X", source: "https://example.com/rules.txt", to: "proxy" }); })).toThrow(/规则 X/);
    expect(bad((d) => { d.rules.push({ name: "X", source: "https://e.com/x.srs", to: "nowhere" }); })).toThrow(/去向 nowhere 无效/);
    expect(bad((d) => { d.rules.push({ name: "MyDirect", source: localSource, to: "direct" }); })).toThrow(/规则名重复: MyDirect/);
    expect(bad((d) => { d.rules.push({ name: "X", source: "./missing.yaml", to: "direct" }); })).toThrow(/来源不存在/);
    expect(bad((d) => { d.rules.push({ domain_suffix: ["a.com"], to: "proxy", action: "reject" }); })).toThrow(/不能同时写 to 与 action/);
    expect(bad((d) => { d.groups.g = { options: ["proxy"], default: "direct" }; })).toThrow(/default direct 不在 options 里/);
    expect(bad((d) => { d.groups.direct = { options: ["proxy"], default: "proxy" }; })).toThrow(/与 base.outbounds 已有出站同名/);

    const ok = tempSettings((d) => {
      d.rules.push({ name: "X", source: "https://example.com/x.srs?foo=1", to: "proxy" });
    });
    expect(loadSettings(ok).byName.get("X")!.kind).toBe("url");
  });
});

describe("新增远程 .srs（小米）：三端一致", () => {
  const url = "https://cdn.jsdelivr.net/gh/razaxq/dns-blocklists-sing-box@rule-set/hagezi-tracker-xiaomi.srs";
  for (const role of ["mac", "ios", "router"] as const) {
    test(`${role}：有且仅有一次正确 URL，按书写位置进入拦截`, async () => {
      const path = tempSettings((d) => {
        const idx = d.rules.findIndex((r: any) => r.name === "Advertising");
        d.rules.splice(idx, 0, { name: "小米追踪", source: url, to: "reject" });
      });
      const cfg = await merged(loadSettings(path), role);
      expect(JSON.stringify(cfg).split(url).length - 1).toBe(1);
      expect(ruleSet(cfg, "小米追踪").url).toBe(url);
      expect(withRule(cfg, "小米追踪").some((r) => r.action === "reject")).toBe(true);
    });
  }
});

describe("改 settings → 重建三端 → 完整门禁", () => {
  test("真实 CLI 重建 + 完整三平台门禁", async () => {
    const sb = hostSingBox();
    if (!sb) {
      console.warn("SKIP: 宿主找不到 sing-box，无法跑真实门禁");
      return;
    }
    const repo = resolve(import.meta.dir, "..");
    const env = { ...process.env, SING_BOX: sb };
    const original = Bun.YAML.parse(settingsFile) as any;
    for (const rule of original.rules) {
      if (typeof rule.source === "string" && rule.source.startsWith(".")) {
        rule.source = resolve(FIXTURES, rule.source);
      }
    }
    const insertBeforeAdvertising = (doc: any, entry: any) => {
      const idx = doc.rules.findIndex((r: any) => r.name === "Advertising");
      doc.rules.splice(idx, 0, entry);
    };
    const cases: Array<[string, (doc: any) => void]> = [
      ...["Facebook", "Gemini", "Adult"].map((tag): [string, (doc: any) => void] => [
        `删除 ${tag}`,
        (doc) => { doc.rules = doc.rules.filter((rule: any) => rule.name !== tag); },
      ]),
      ["MyDirect 改 proxy", (doc) => { doc.rules.find((rule: any) => rule.name === "MyDirect").to = "proxy"; }],
      ["Facebook 改 hk", (doc) => { doc.rules.find((rule: any) => rule.name === "Facebook").to = "hk"; }],
      ["新增远程 .srs 进拦截", (doc) => insertBeforeAdvertising(doc, { name: "tracking", source: "https://example.com/tracking.srs", to: "reject" })],
      ["新增内联跳过 sniff 规则", (doc) => { doc.rules.unshift({ domain_suffix: ["socks.example.com"], to: "proxy" }); }],
      ["追加中文名规则", (doc) => { doc.rules.push({ name: "小米追踪", source: localSource, to: "proxy" }); }],
    ];

    const runCase = async ([name, mutate]: [string, (doc: any) => void]) => {
      const root = tempDir("gate-");
      mkdirSync(join(root, "config"), { recursive: true });
      mkdirSync(join(root, "scripts"), { recursive: true });
      for (const rel of ["config/sing-box", "config/rules"]) {
        const r = await runAsync(["cp", "-R", join(repo, rel), join(root, rel)], repo, env);
        if (r.exitCode !== 0) throw new Error(`复制 ${rel} 失败`);
      }
      for (const file of ["settings.ts", "rules-compile.ts", "build-config.ts"]) {
        const r = await runAsync(["cp", join(repo, "scripts", file), join(root, "scripts", file)], repo, env);
        if (r.exitCode !== 0) throw new Error(`复制 ${file} 失败`);
      }
      const doc = structuredClone(original);
      mutate(doc);
      expect(doc, `${name} 必须实际改变设置`).not.toEqual(original);
      writeFileSync(join(root, "config/sing-box/settings.yaml"), Bun.YAML.stringify(doc));
      const build = await runAsync([process.execPath, "run", "scripts/build-config.ts"], root, env);
      expect(build.exitCode, `${name} build:\n${build.stdout}${build.stderr}`).toBe(0);
      const gate = await runAsync(
        [
          process.execPath,
          "test",
          "config/sing-box/tests/template.test.ts",
          "config/sing-box/tests/ios-template.test.ts",
          "config/sing-box/tests/router-template.test.ts",
        ],
        root,
        env,
      );
      expect(gate.exitCode, `${name} gate:\n${gate.stdout}${gate.stderr}`).toBe(0);
    };

    const queue = [...cases];
    const workers = Array.from({ length: Math.min(5, queue.length) }, async () => {
      while (queue.length > 0) await runCase(queue.shift()!);
    });
    await Promise.all(workers);
  }, 60000);
});

describe("变异验证与防御守卫", () => {
  test("把拦截规则移到 clash_mode 之后 → assertRejectBeforeClashMode 必须失败", () => {
    const p = policy(defaults);
    const rules = [...p.route.rules];
    const at = rules.findIndex((r) => r.action === "reject");
    const [reject] = rules.splice(at, 1);
    rules.splice(rules.findIndex((r) => r.clash_mode === "global") + 1, 0, reject);
    expect(() => assertRejectBeforeClashMode(rules)).toThrow();
  });

  test("显式关闭 selector 的 interrupt_exist_connections 不被默认覆盖", () => {
    const path = tempSettings((d) => {
      d.groups.selfhost.interrupt_exist_connections = false;
    });
    const doc = assemble(loadSettings(path), platforms.mac);
    expect(doc.outbounds.find((o: any) => o.tag === "selfhost").interrupt_exist_connections).toBe(false);
    expect(doc.outbounds.find((o: any) => o.tag === "proxy").interrupt_exist_connections).toBe(true);
  });

  test("单条非 logical 规则并列多个目标匹配字段 → assertNoImplicitAndRules 必须拒绝", () => {
    expect(() =>
      assertNoImplicitAndRules({
        route: { rules: [{ domain: ["a.test"], ip_cidr: ["192.0.2.1/32"], outbound: "direct" }] },
      }),
    ).toThrow(/domain, ip_cidr/);
    expect(() =>
      assertNoImplicitAndRules({
        dns: { rules: [{ domain: ["a.test"], domain_suffix: ["b.test"], server: "dns-lan" }] },
      }),
    ).toThrow(/domain, domain_suffix/);
    expect(() =>
      assertNoImplicitAndRules({
        route: {
          rules: [
            { network: "udp", port: [443, 80], rule_set: ["MyProxy"], action: "reject" },
            {
              type: "logical",
              mode: "and",
              rules: [{ domain_suffix: ["example.com"] }, { ip_cidr: ["192.0.2.0/24"] }],
              outbound: "direct",
            },
          ],
        },
      }),
    ).not.toThrow();
  });

  test("DNS server 或 outbound 的 detour 指向空 direct 出站 → assertNoEmptyDirectDetour 必须拒绝", () => {
    expect(() =>
      assertNoEmptyDirectDetour({
        outbounds: [{ type: "direct", tag: "direct" }],
        dns: { servers: [{ type: "udp", tag: "dns-cn", server: "223.5.5.5", detour: "direct" }] },
      }),
    ).toThrow(/empty direct outbound/);
    expect(() =>
      assertNoEmptyDirectDetour({
        outbounds: [
          { type: "direct", tag: "direct-cn", domain_resolver: "dns-direct-cn" },
          { type: "socks", tag: "bad-socks", server: "192.0.2.1", server_port: 1080, detour: "direct-cn" },
        ],
      }),
    ).toThrow(/empty direct outbound/);
    // 指向非空 direct（如绑定了出口网卡）或指向代理分组则放行
    expect(() =>
      assertNoEmptyDirectDetour({
        outbounds: [
          { type: "direct", tag: "direct-wan", bind_interface: "eth0" },
          { type: "selector", tag: "proxy", outbounds: ["direct-wan"] },
        ],
        dns: {
          servers: [
            { type: "https", tag: "dns-wan", server: "223.5.5.5", detour: "direct-wan" },
            { type: "https", tag: "dns-proxy", server: "1.1.1.1", detour: "proxy" },
          ],
        },
      }),
    ).not.toThrow();
  });

  test("proxy1024 生成随机与粘性占位出站，附加到指定分组末尾，并禁止 urltest 与前置跳板组", () => {
    const ok = loadSettings(
      tempSettings((d) => {
        d.groups["1024proxy"] = { options: ["selfhost", ".*"], default: "selfhost" };
        d.proxy1024 = {
          detour: "1024proxy",
          server: "hk.1024proxy.io",
          port: 3000,
          sticky: { sid: "auto", time: 45 },
          attach_groups: ["gemini", "proxy"],
          profiles: [
            { region: "US", modes: ["random", "sticky"] },
            { region: "HK", state: "HK", modes: ["random"] },
          ],
        };
      }),
    );
    const doc = assemble(ok, platforms.mac);
    const us = doc.outbounds.find((o: any) => o.tag === "1024-us");
    const usSticky = doc.outbounds.find((o: any) => o.tag === "1024-us-sticky");
    const hk = doc.outbounds.find((o: any) => o.tag === "1024-hk");
    expect(us).toMatchObject({ type: "socks", username: "${1024_USER}-region-US", password: "${1024_PASS}", detour: "1024proxy" });
    expect(usSticky.username).toBe("${1024_USER}-region-US-sid-${1024_SID}-t-45");
    expect(hk.username).toBe("${1024_USER}-region-HK-st-HK");

    const gemini = doc.outbounds.find((o: any) => o.tag === "gemini");
    expect(gemini.outbounds.slice(-3)).toEqual(["1024-us", "1024-us-sticky", "1024-hk"]);
    const openai = doc.outbounds.find((o: any) => o.tag === "openai");
    expect(openai.outbounds).not.toContain("1024-us");

    expect(() =>
      loadSettings(
        tempSettings((d) => {
          d.proxy1024 = {
            detour: "1024proxy",
            attach_groups: ["us"],
            profiles: [{ region: "US", modes: ["random"] }],
          };
        }),
      ),
    ).toThrow(/urltest/);

    expect(() =>
      loadSettings(
        tempSettings((d) => {
          d.proxy1024 = {
            detour: "1024proxy",
            attach_groups: ["1024proxy"],
            profiles: [{ region: "US", modes: ["random"] }],
          };
        }),
      ),
    ).toThrow(/成环/);
  });
});
