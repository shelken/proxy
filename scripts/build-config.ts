#!/usr/bin/env bun
// 三份底模装配：主配置 settings.yaml + 极薄平台差异 platforms/*.yaml → 官方 sing-box merge 写出 JSON。
// 零 $include、零隐式认领：settings.yaml 里的 rules 顺序就是最终路由顺序。

import { readFileSync } from "node:fs";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { singboxInlineRules } from "./rules-compile.ts";
import { loadSettings, RULES_URL, singBoxCommand, type Settings } from "./settings.ts";

const CONFIG = join(import.meta.dir, "../config/sing-box");
const OUTPUTS: Record<string, string> = {
  mac: "template.json",
  ios: "template-ios.json",
  router: "template-router.json",
};

export type Role = keyof typeof OUTPUTS;
type Rec = Record<string, any>;
export type Doc = Rec;

export interface PlatformDiff {
  inbounds: Rec[];
  endpoints?: Rec[];
  dns?: {
    servers_prepend?: Rec[];
    rules_prepend?: Rec[];
  };
  route?: {
    rules_prepend?: Rec[];
    rules_after_hijack_dns?: Rec[];
  };
  experimental?: Rec;
}

const rulesUrl = (artifact: string) => `${RULES_URL}/${artifact}.srs`;
const ruleSetBlock = (tag: string, url: string) => ({
  type: "remote",
  tag,
  format: "binary",
  url,
  update_interval: "1d",
});

function inlineRuleSetBlock(tag: string, filePath: string, dnsOnly: boolean): Rec {
  const rules = singboxInlineRules(readFileSync(filePath, "utf8"), dnsOnly);
  if (rules.length === 0) {
    throw new Error(`规则集 ${tag} 内联后为空（sing-box 启动会拒绝空的 inline rule_set）`);
  }
  return { type: "inline", tag, rules };
}

const isObject = (x: unknown): x is Rec => typeof x === "object" && x !== null && !Array.isArray(x);

const mergeObjects = (base: Rec, overrides?: Rec): Rec => {
  if (!overrides) return { ...base };
  return Object.fromEntries(
    [...new Set([...Object.keys(base), ...Object.keys(overrides)])].map((k) => [
      k,
      isObject(base[k]) && isObject(overrides[k]) ? mergeObjects(base[k], overrides[k]) : (overrides[k] ?? base[k]),
    ]),
  );
};

const TARGET_MATCH_KEYS = [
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
] as const;

function checkRuleListNoImplicitAnd(rules: unknown, section: string): void {
  if (!Array.isArray(rules)) return;
  for (let i = 0; i < rules.length; i++) {
    const rule = rules[i];
    if (!isObject(rule)) continue;
    if (rule.type === "logical") {
      checkRuleListNoImplicitAnd(rule.rules, `${section}[${i}].rules`);
      continue;
    }
    const hits = TARGET_MATCH_KEYS.filter((k) => rule[k] !== undefined);
    if (hits.length >= 2) {
      throw new Error(
        `${section}[${i}] 同对象并列了多个目标匹配字段 [${hits.join(", ")}]（sing-box 中为 AND 而非 OR），请拆成多条规则或显式使用 logical 规则`,
      );
    }
  }
}

/** 校验 sing-box 配置（route.rules / dns.rules）或规则集（rules）不含隐式多目标 AND 规则。 */
export function assertNoImplicitAndRules(doc: Doc): void {
  checkRuleListNoImplicitAnd(doc.route?.rules, "route.rules");
  checkRuleListNoImplicitAnd(doc.dns?.rules, "dns.rules");
  checkRuleListNoImplicitAnd(doc.rules, "rules");
}

/** 校验 dns.servers / outbounds / endpoints 的 detour 不指向空 direct 出站（check 放过，运行期启动失败）。 */
export function assertNoEmptyDirectDetour(doc: Doc): void {
  const emptyDirectTags = new Set<string>();
  for (const ob of Array.isArray(doc.outbounds) ? doc.outbounds : []) {
    if (!isObject(ob) || ob.type !== "direct" || typeof ob.tag !== "string") continue;
    const extraKeys = Object.keys(ob).filter((k) => k !== "type" && k !== "tag" && k !== "domain_resolver");
    if (extraKeys.length === 0) emptyDirectTags.add(ob.tag);
  }
  if (emptyDirectTags.size === 0) return;

  const inspect = (items: unknown, section: string) => {
    if (!Array.isArray(items)) return;
    for (const [i, item] of items.entries()) {
      if (!isObject(item) || typeof item.detour !== "string") continue;
      if (emptyDirectTags.has(item.detour)) {
        const label = typeof item.tag === "string" ? `${section}[${item.tag}]` : `${section}[${i}]`;
        throw new Error(
          `${label}.detour 指向空 direct 出站 "${item.detour}"（sing-box 运行期启动会报错: detour to an empty direct outbound makes no sense）`,
        );
      }
    }
  };

  inspect(doc.dns?.servers, "dns.servers");
  inspect(doc.outbounds, "outbounds");
  inspect(doc.endpoints, "endpoints");
}

/** 校验并收集 DNS 规则中引用的 rule_set（含 `-dns` 域名版伴生）。 */
function collectDnsRuleSets(rules: Rec[], settings: Settings, companions: Set<string>): void {
  for (const rule of rules) {
    if (Array.isArray(rule.rules)) collectDnsRuleSets(rule.rules, settings, companions);
    if (rule.rule_set === undefined) continue;
    for (const tag of [rule.rule_set].flat() as string[]) {
      if (settings.byName.has(tag)) continue;
      if (tag.endsWith("-dns")) {
        const baseName = tag.slice(0, -4);
        if (settings.byName.get(baseName)?.companion) {
          companions.add(baseName);
          continue;
        }
      }
      throw new Error(`dns.rules 引用的 rule_set "${tag}" 未在 settings.yaml 的 rules 中登记`);
    }
  }
}

/** 将 settings.dns.real_ip 展开成规则，插在 Lan-dns / clash_mode / dns-fakeip 之前。 */
function expandRealIpRules(dnsRules: Rec[], realIp: string[]): Rec[] {
  const out = dnsRules.map((r) => ({ ...r }));
  if (realIp.length === 0) return out;
  const realIpRule = {
    domain_suffix: [...realIp],
    server: "dns-lan",
    disable_optimistic_cache: true,
  };
  let insertAt = out.findIndex((r) => [r.rule_set].flat().includes("Lan-dns"));
  if (insertAt < 0) insertAt = out.findIndex((r) => r.clash_mode !== undefined);
  if (insertAt < 0) insertAt = out.findIndex((r) => r.server === "dns-fakeip");
  if (insertAt < 0) out.push(realIpRule);
  else out.splice(insertAt, 0, realIpRule);
  return out;
}

/** 将主配置 settings.yaml 与平台差异叠合成完整的 sing-box 配置对象。 */
export function assemble(settings: Settings, platform: PlatformDiff): Doc {
  const companions = new Set<string>();
  const dnsRules = [
    ...(platform.dns?.rules_prepend ?? []),
    ...expandRealIpRules(settings.dns.rules, settings.dns.real_ip),
  ];
  collectDnsRuleSets(dnsRules, settings, companions);

  const routeRules = [...settings.routeRules];
  const afterHijack = platform.route?.rules_after_hijack_dns ?? [];
  if (afterHijack.length > 0) {
    let lastHijack = -1;
    for (let i = 0; i < routeRules.length; i++) {
      if (routeRules[i].action === "hijack-dns") lastHijack = i;
    }
    if (lastHijack < 0) throw new Error("settings.yaml 的 rules 缺少 hijack-dns 规则，无法插入 rules_after_hijack_dns");
    routeRules.splice(lastHijack + 1, 0, ...afterHijack);
  }
  const finalRouteRules = [...(platform.route?.rules_prepend ?? []), ...routeRules];

  const proxy1024Tags = settings.proxy1024?.tags ?? [];
  const proxy1024Attach = settings.proxy1024?.attachGroups ?? new Set<string>();

  const groups = Object.entries(settings.groups).map(([tag, { options, ...native }]) => {
    const type = native.type ?? "selector";
    const outbounds = proxy1024Attach.has(tag)
      ? [...options, ...proxy1024Tags.filter((t) => !options.includes(t))]
      : options;
    return {
      type,
      tag,
      outbounds,
      ...(type === "selector" ? { interrupt_exist_connections: true } : {}),
      ...native,
    };
  });

  const ruleSet = [
    ...[...companions].map((n) => {
      const r = settings.byName.get(n)!;
      return r.kind === "local"
        ? inlineRuleSetBlock(`${n}-dns`, r.path!, true)
        : ruleSetBlock(`${n}-dns`, rulesUrl(`${r.artifact}-dns`));
    }),
    ...settings.rules.map((r) =>
      r.kind === "local"
        ? inlineRuleSetBlock(r.name, r.path!, false)
        : ruleSetBlock(r.name, r.kind === "url" ? r.source : rulesUrl(r.artifact)),
    ),
  ];

  const doc: Doc = {
    log: settings.base.log,
    inbounds: platform.inbounds,
    ...(platform.endpoints ? { endpoints: platform.endpoints } : {}),
    dns: {
      servers: [...(platform.dns?.servers_prepend ?? []), ...settings.dns.servers],
      rules: dnsRules,
      final: settings.dns.final,
      ...(settings.dns.strategy !== undefined ? { strategy: settings.dns.strategy } : {}),
      ...(settings.dns.optimistic !== undefined ? { optimistic: settings.dns.optimistic } : {}),
    },
    http_clients: settings.base.http_clients,
    experimental: mergeObjects(settings.base.experimental, platform.experimental),
    outbounds: [...settings.base.outbounds, ...(settings.proxy1024?.outbounds ?? []), ...groups],
    route: {
      ...settings.base.route,
      rules: finalRouteRules,
      rule_set: ruleSet,
    },
  };

  assertNoImplicitAndRules(doc);
  assertNoEmptyDirectDetour(doc);
  return doc;
}

/** 装配后交给官方 sing-box merge 规范化并写出 target。 */
export async function mergeTo(target: string, platform: PlatformDiff, settings: Settings): Promise<void> {
  const dir = await mkdtemp(join(tmpdir(), "sing-box-input-"));
  try {
    await writeFile(join(dir, "00-template.json"), JSON.stringify(assemble(settings, platform), null, 2) + "\n");
    const proc = Bun.spawn([...singBoxCommand(), "merge", target, "-C", dir], {
      stdin: "ignore",
      stdout: "ignore",
      stderr: "pipe",
    });
    const [exitCode, stderr] = await Promise.all([proc.exited, new Response(proc.stderr).text()]);
    if (exitCode !== 0) throw new Error(`sing-box merge 失败: exit ${exitCode}\n${stderr}`);
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
}

export const readPlatform = async (role: Role) =>
  Bun.YAML.parse(await Bun.file(join(CONFIG, "platforms", `${role}.yaml`)).text()) as PlatformDiff;

function firstDiff(a: Uint8Array, b: Uint8Array): string | null {
  if (a.length === b.length && a.every((v, i) => v === b[i])) return null;
  let i = 0;
  while (i < Math.min(a.length, b.length) && a[i] === b[i]) i++;
  const ctx = (buf: Uint8Array) =>
    JSON.stringify(new TextDecoder().decode(buf.subarray(Math.max(0, i - 30), i + 30)));
  return `字节 ${i}: 磁盘 ${ctx(b)} != 重算 ${ctx(a)}`;
}

if (import.meta.main) {
  const settings = loadSettings();
  const check = Bun.argv.includes("--check");

  const results = await Promise.all(
    (Object.keys(OUTPUTS) as Role[]).map(async (role) => {
      const platform = await readPlatform(role);
      const work = await mkdtemp(join(tmpdir(), "sing-box-build-"));
      const target = check ? join(work, "template.json") : join(CONFIG, OUTPUTS[role]);
      try {
        await mergeTo(target, platform, settings);
        if (!check) return { role, failed: false, line: `${OUTPUTS[role]}: 已生成` };
        const diff = firstDiff(await Bun.file(target).bytes(), await Bun.file(join(CONFIG, OUTPUTS[role])).bytes());
        return diff
          ? { role, failed: true, line: `${OUTPUTS[role]}: 与重算结果不一致 — ${diff}` }
          : { role, failed: false, line: `${OUTPUTS[role]}: OK` };
      } finally {
        await rm(work, { recursive: true, force: true });
      }
    }),
  );

  let failed = false;
  for (const r of results) {
    if (r.failed) {
      failed = true;
      console.error(r.line);
    } else {
      console.log(r.line);
    }
  }
  if (failed) process.exit(1);
}
