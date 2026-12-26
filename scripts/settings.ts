#!/usr/bin/env bun
// settings.yaml 的唯一规范化入口：解析、校验、规则集登记、内联路由归一化与产物碰撞检测。
// build-config（装配三端底模）与 rules-compile（编译规则产物）共用同一份模型。

import { existsSync, readFileSync } from "node:fs";
import { dirname, isAbsolute, join, resolve } from "node:path";

export const CONFIG_DIR = resolve(import.meta.dir, "../config/sing-box");
export const CUSTOM_DIR = resolve(import.meta.dir, "../config/rules/custom");
/** 本仓库发布规则产物的前缀；产物名由 artifactName 归一化。装配器与沙箱消费链共用。 */
export const RULES_URL = "https://raw.githubusercontent.com/shelken/proxy/sing-box-rules/singbox";

type Rec = Record<string, any>;

export type RuleKind = "local" | "geosite" | "geoip" | "url";
export interface Rule {
  name: string;
  source: string;
  /** 规范化后的来源列表：单来源含 1 项，多源聚合（同类型 geosite/geoip）含多项 */
  sources: string[];
  /** 过渡期保留的旧独立产物名（与 sources 一一对应），供未升级底模的旧客户端继续拉取 */
  legacyArtifacts?: string[];
  to: string;
  kind: RuleKind;
  artifact: string;
  /** 本地 YAML 与 geosite 才产出 `-dns` 域名版伴生 */
  companion: boolean;
  /** 本地来源的绝对路径 */
  path?: string;
}

/** 分组：options 是候选，其余字段（type、default、url……）原样写进 sing-box 出站。 */
export interface Group {
  options: string[];
  default?: string;
  [field: string]: unknown;
}

export interface DnsConfig {
  real_ip: string[];
  servers: Rec[];
  rules: Rec[];
  final: string;
  strategy?: string;
  optimistic?: boolean;
}

export interface BaseConfig {
  log: Rec;
  http_clients: Rec[];
  experimental: Rec;
  outbounds: Array<{ tag: string; default?: string } & Rec>;
  route: Rec;
}

export interface Proxy1024Config {
  attachGroups: Set<string>;
  outbounds: Rec[];
  tags: string[];
}

export interface Settings {
  groups: Record<string, Group>;
  /** 所有需要声明/编译的规则集条目（含 name + source） */
  rules: Rule[];
  byName: Map<string, Rule>;
  /** 完整路由规则（按 settings.yaml 原始顺序，含规则集与内联规则） */
  routeRules: Rec[];
  proxy1024?: Proxy1024Config;
  dns: DnsConfig;
  base: BaseConfig;
}

/** 稳定产物名：保留 Unicode 字母数字与 ._-，其余折叠为下划线；空名回退 rule。 */
export function artifactName(tag: string): string {
  return tag.replace(/[^\p{L}\p{N}._-]+/gu, "_").replace(/^_+|_+$/g, "") || "rule";
}

let cachedSingBoxCommand: string[] | undefined;

/** sing-box 命令：SING_BOX 覆盖，缺省一次性解析 mise 安装路径，避免反复触发 mise exec 开销。 */
export function singBoxCommand(env = process.env.SING_BOX): string[] {
  if (env) return env.trim().split(/\s+/);
  if (cachedSingBoxCommand) return cachedSingBoxCommand;

  const fromPath = Bun.which("sing-box");
  if (fromPath && fromPath.includes("/mise/installs/")) {
    cachedSingBoxCommand = [fromPath];
    return cachedSingBoxCommand;
  }
  const mise = Bun.spawnSync(["mise", "which", "sing-box"], {
    cwd: resolve(import.meta.dir, ".."),
    stdout: "pipe",
    stderr: "ignore",
  });
  const resolved = mise.exitCode === 0 ? mise.stdout.toString().trim() : "";
  cachedSingBoxCommand = resolved
    ? [resolved]
    : fromPath
      ? [fromPath]
      : ["mise", "exec", "--", "sing-box"];
  return cachedSingBoxCommand;
}

const GEO_SOURCE = /^(geosite|geoip):([a-z0-9_-]+)$/;

/** geosite:x / geoip:x → { kind, name }；不完整或不合法返回 null。 */
export function geoTarget(source: string): { kind: "geosite" | "geoip"; name: string } | null {
  const m = source.match(GEO_SOURCE);
  return m ? { kind: m[1] as "geosite" | "geoip", name: m[2] } : null;
}

/** 分类来源：本地路径 / geosite:x / geoip:x / 远程 .srs（pathname 以 .srs 结尾，允许 query）。 */
function classify(source: string, at: string): RuleKind {
  if (/^https?:\/\//.test(source)) {
    let url: URL;
    try {
      url = new URL(source);
    } catch {
      throw new Error(`settings.yaml: ${at} 的来源不是合法 URL: ${source}`);
    }
    if (!url.pathname.endsWith(".srs")) {
      throw new Error(`settings.yaml: ${at} 的远程来源必须是 .srs: ${source}`);
    }
    return "url";
  }
  const geo = geoTarget(source);
  if (geo) return geo.kind;
  if (/^geo(site|ip):/.test(source)) {
    throw new Error(`settings.yaml: ${at} 的来源格式无效（geosite:x / geoip:x）: ${source}`);
  }
  return "local";
}

function parseProxy1024(
  raw: any,
  groups: Record<string, Group>,
  baseOutbounds: Array<{ tag: string; type?: string; outbounds?: unknown } & Rec>,
): Proxy1024Config | undefined {
  if (raw === undefined || raw === null) return undefined;
  if (typeof raw !== "object" || Array.isArray(raw)) {
    throw new Error("settings.yaml: proxy1024 必须是对象");
  }
  const baseTags = new Set(baseOutbounds.map((o) => o.tag));
  const detour = raw.detour;
  if (typeof detour !== "string" || !detour || (!baseTags.has(detour) && !(detour in groups))) {
    throw new Error(`settings.yaml: proxy1024.detour "${detour}" 必须是已声明的出站或分组`);
  }
  const defaultServer = raw.server ?? "hk.1024proxy.io";
  if (typeof defaultServer !== "string" || !defaultServer) {
    throw new Error("settings.yaml: proxy1024.server 必须是非空字符串");
  }
  const defaultPort = raw.port ?? 3000;
  if (!Number.isInteger(defaultPort) || defaultPort < 1 || defaultPort > 65535) {
    throw new Error(`settings.yaml: proxy1024.port 非法: ${defaultPort}`);
  }
  const defaultSid = raw.sticky?.sid ?? "sticky";
  if (typeof defaultSid !== "string" || !defaultSid) {
    throw new Error("settings.yaml: proxy1024.sticky.sid 必须是非空字符串");
  }
  const defaultTime = raw.sticky?.time ?? 30;
  if (!Number.isInteger(defaultTime) || defaultTime < 1 || defaultTime > 120) {
    throw new Error(`settings.yaml: proxy1024.sticky.time 必须是 1-120 的整数，当前: ${defaultTime}`);
  }

  const attachList = raw.attach_groups ?? [];
  if (!Array.isArray(attachList)) {
    throw new Error("settings.yaml: proxy1024.attach_groups 必须是数组");
  }
  const attachGroups = new Set<string>();
  for (const g of attachList) {
    if (typeof g !== "string" || !(g in groups)) {
      throw new Error(`settings.yaml: proxy1024.attach_groups 含未定义分组 "${g}"`);
    }
    const groupType = groups[g].type ?? "selector";
    if (groupType === "urltest") {
      throw new Error(`settings.yaml: proxy1024.attach_groups 禁止包含 urltest 分组 "${g}"（测速会消耗住宅流量）`);
    }
    if (g === detour || g === "selfhost") {
      throw new Error(`settings.yaml: proxy1024.attach_groups 禁止包含前置跳板组 "${g}"（会造成依赖成环）`);
    }
    attachGroups.add(g);
  }

  if (!Array.isArray(raw.profiles) || raw.profiles.length === 0) {
    throw new Error("settings.yaml: proxy1024.profiles 必须是非空数组");
  }

  const outbounds: Rec[] = [];
  const tags: string[] = [];
  const seenTags = new Set<string>([...baseTags, ...Object.keys(groups)]);

  for (const [i, p] of raw.profiles.entries()) {
    const at = `proxy1024.profiles[${i}]`;
    if (!p || typeof p !== "object" || Array.isArray(p)) {
      throw new Error(`settings.yaml: ${at} 必须是对象`);
    }
    if (typeof p.region !== "string" || !/^[A-Za-z]{2}$/.test(p.region)) {
      throw new Error(`settings.yaml: ${at}.region 必须是两位国家码（如 US/JP/HK），当前: ${p.region}`);
    }
    const regionUpper = p.region.toUpperCase();
    const regionLower = p.region.toLowerCase();
    const modes: string[] = p.modes ?? ["random"];
    if (!Array.isArray(modes) || modes.length === 0) {
      throw new Error(`settings.yaml: ${at}.modes 必须是非空数组`);
    }
    if (p.tag !== undefined && modes.length > 1) {
      throw new Error(`settings.yaml: ${at} 指定了多个 modes，不能同时固定单个 tag`);
    }

    const server = p.server ?? defaultServer;
    const port = p.port ?? defaultPort;
    const nodeDetour = p.detour ?? detour;
    if (typeof server !== "string" || !server) throw new Error(`settings.yaml: ${at}.server 非法`);
    if (!Number.isInteger(port) || port < 1 || port > 65535) throw new Error(`settings.yaml: ${at}.port 非法`);
    if (typeof nodeDetour !== "string" || (!baseTags.has(nodeDetour) && !(nodeDetour in groups))) {
      throw new Error(`settings.yaml: ${at}.detour "${nodeDetour}" 无效`);
    }

    const seenModes = new Set<string>();
    for (const mode of modes) {
      if (mode !== "random" && mode !== "sticky") {
        throw new Error(`settings.yaml: ${at}.modes 仅支持 random 或 sticky，当前: ${mode}`);
      }
      if (seenModes.has(mode)) {
        throw new Error(`settings.yaml: ${at}.modes 含重复项: ${mode}`);
      }
      seenModes.add(mode);

      const tag = p.tag ?? (mode === "sticky" ? `1024-${regionLower}-sticky` : `1024-${regionLower}`);
      if (seenTags.has(tag)) {
        throw new Error(`settings.yaml: proxy1024 生成的节点 tag 冲突: ${tag}`);
      }
      seenTags.add(tag);

      let username = `\${1024_USER}-region-${regionUpper}`;
      if (typeof p.state === "string" && p.state) username += `-st-${p.state}`;
      if (typeof p.city === "string" && p.city) username += `-city-${p.city}`;
      if (mode === "sticky") {
        const sidRaw = p.sid ?? defaultSid;
        const timeVal = p.time ?? defaultTime;
        if (typeof sidRaw !== "string" || !sidRaw) throw new Error(`settings.yaml: ${at}.sid 非法`);
        if (!Number.isInteger(timeVal) || timeVal < 1 || timeVal > 120) {
          throw new Error(`settings.yaml: ${at}.time 必须是 1-120 的整数`);
        }
        const sidToken = sidRaw === "auto" ? "${1024_SID}" : sidRaw;
        username += `-sid-${sidToken}-t-${timeVal}`;
      }

      tags.push(tag);
      outbounds.push({
        type: "socks",
        tag,
        server,
        server_port: port,
        version: "5",
        username,
        password: "${1024_PASS}",
        detour: nodeDetour,
      });
    }
  }

  const tagSet = new Set(tags);
  for (const [gName, g] of Object.entries(groups)) {
    if (g.type === "urltest" && g.options.some((o) => tagSet.has(o))) {
      throw new Error(`settings.yaml: urltest 分组 "${gName}" 禁止引用 1024proxy 节点`);
    }
  }
  for (const ob of baseOutbounds) {
    if (ob.type === "urltest" && Array.isArray(ob.outbounds) && ob.outbounds.some((o) => typeof o === "string" && tagSet.has(o))) {
      throw new Error(`settings.yaml: urltest 出站 "${ob.tag}" 禁止引用 1024proxy 节点`);
    }
  }

  return { attachGroups, outbounds, tags };
}

function toRouteAction(to: string): Rec {
  return to === "reject" ? { action: "reject" } : { action: "route", outbound: to };
}

/** 解析并校验唯一主配置 settings.yaml；本地规则路径在此解析为绝对路径。 */
export function loadSettings(path = join(CONFIG_DIR, "settings.yaml")): Settings {
  const parsed = Bun.YAML.parse(readFileSync(path, "utf8")) as any;
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
    throw new Error("settings.yaml: 顶层必须是对象（包含 rules、groups、dns、base）");
  }

  const baseRaw = parsed.base;
  if (!baseRaw || typeof baseRaw !== "object" || Array.isArray(baseRaw)) {
    throw new Error("settings.yaml: 缺少 base 段");
  }
  if (!Array.isArray(baseRaw.outbounds)) {
    throw new Error("settings.yaml: base.outbounds 必须是数组");
  }
  const baseOutbounds = baseRaw.outbounds as Array<{ tag: string; default?: string } & Rec>;
  const baseTags = new Set<string>();
  for (const ob of baseOutbounds) {
    if (typeof ob?.tag !== "string" || !ob.tag) {
      throw new Error("settings.yaml: base.outbounds 每一项都必须有非空 tag");
    }
    if (baseTags.has(ob.tag)) {
      throw new Error(`settings.yaml: base.outbounds tag 重复: ${ob.tag}`);
    }
    baseTags.add(ob.tag);
  }

  const groups: Record<string, Group> = {};
  for (const [name, value] of Object.entries<any>(parsed.groups ?? {})) {
    if (!Array.isArray(value?.options)) throw new Error(`settings.yaml: 分组 ${name} 需要 options 数组`);
    if (!value.options.every((o: unknown) => typeof o === "string" && o)) {
      throw new Error(`settings.yaml: 分组 ${name} 的 options 只能是非空字符串`);
    }
    if (value.default !== undefined && !value.options.includes(value.default)) {
      throw new Error(`settings.yaml: 分组 ${name} 的 default ${value.default} 不在 options 里`);
    }
    if (baseTags.has(name)) {
      throw new Error(`settings.yaml: 分组 ${name} 与 base.outbounds 已有出站同名`);
    }
    groups[name] = value;
  }

  const proxy1024 = parseProxy1024(parsed.proxy1024, groups, baseOutbounds);
  const dests = new Set<string>(["reject", ...baseTags, ...Object.keys(groups), ...(proxy1024?.tags ?? [])]);

  const dnsRaw = parsed.dns;
  if (!dnsRaw || typeof dnsRaw !== "object" || Array.isArray(dnsRaw)) {
    throw new Error("settings.yaml: 缺少 dns 段");
  }
  const realIp = dnsRaw.real_ip ?? [];
  if (!Array.isArray(realIp) || !realIp.every((d: unknown) => typeof d === "string" && d.length > 0)) {
    throw new Error("settings.yaml: dns.real_ip 必须是非空字符串数组");
  }
  if (!Array.isArray(dnsRaw.servers) || !Array.isArray(dnsRaw.rules)) {
    throw new Error("settings.yaml: dns.servers 与 dns.rules 必须是数组");
  }
  if (typeof dnsRaw.final !== "string" || !dnsRaw.final) {
    throw new Error("settings.yaml: dns.final 必须是非空字符串");
  }

  if (!Array.isArray(parsed.rules)) {
    throw new Error("settings.yaml: rules 必须是数组");
  }

  const rules: Rule[] = [];
  const routeRules: Rec[] = [];
  const seen = new Set<string>();

  for (const [i, raw] of parsed.rules.entries()) {
    if (!raw || typeof raw !== "object" || Array.isArray(raw)) {
      throw new Error(`settings.yaml: 第 ${i + 1} 条规则必须是对象`);
    }
    const entry = raw as Rec;
    const isRuleSet = entry.name !== undefined || entry.source !== undefined;

    if (isRuleSet) {
      const at = entry.name ? `规则 ${entry.name}` : `第 ${i + 1} 条规则`;
      if (typeof entry.name !== "string" || !entry.name) throw new Error(`settings.yaml: ${at} 缺少 name`);
      if (seen.has(entry.name)) throw new Error(`settings.yaml: 规则名重复: ${entry.name}`);
      if (typeof entry.to !== "string" || !entry.to) throw new Error(`settings.yaml: ${at} 缺少 to`);
      if (entry.action !== undefined) {
        throw new Error(`settings.yaml: ${at} 是规则集条目，请只写 to（不要同时写 action）`);
      }
      if (!dests.has(entry.to)) {
        throw new Error(`settings.yaml: ${at} 的去向 ${entry.to} 无效（可用: ${[...dests].join(", ")}）`);
      }

      let sources: string[];
      let kind: RuleKind;
      let localPath: string | undefined;
      if (typeof entry.source === "string") {
        if (!entry.source) throw new Error(`settings.yaml: ${at} 缺少 source`);
        sources = [entry.source];
        kind = classify(entry.source, at);
        localPath =
          kind === "local" ? (isAbsolute(entry.source) ? entry.source : resolve(dirname(path), entry.source)) : undefined;
        if (localPath && !existsSync(localPath)) {
          throw new Error(`settings.yaml: ${at} 的来源不存在: ${entry.source}`);
        }
      } else if (Array.isArray(entry.source)) {
        if (entry.source.length === 0) throw new Error(`settings.yaml: ${at} 的 source 数组不能为空`);
        const uniq = new Set<string>();
        const kinds = new Set<RuleKind>();
        sources = [];
        for (const item of entry.source) {
          if (typeof item !== "string" || !item) {
            throw new Error(`settings.yaml: ${at} 的 source 数组元素必须是非空字符串`);
          }
          if (uniq.has(item)) throw new Error(`settings.yaml: ${at} 的 source 含重复来源: ${item}`);
          uniq.add(item);
          const itemKind = classify(item, at);
          if (itemKind !== "geosite" && itemKind !== "geoip") {
            throw new Error(`settings.yaml: ${at} 的多源聚合仅支持 geosite:x 或 geoip:x，不支持: ${item}`);
          }
          kinds.add(itemKind);
          sources.push(item);
        }
        if (kinds.size > 1) {
          throw new Error(`settings.yaml: ${at} 的多源聚合不能混用 geosite 与 geoip`);
        }
        kind = [...kinds][0];
      } else {
        throw new Error(`settings.yaml: ${at} 缺少 source`);
      }

      let legacyArtifacts: string[] | undefined;
      if (entry.legacy_names !== undefined) {
        if (sources.length <= 1) {
          throw new Error(`settings.yaml: ${at} 仅多源聚合规则支持 legacy_names`);
        }
        if (!Array.isArray(entry.legacy_names) || entry.legacy_names.length !== sources.length) {
          throw new Error(`settings.yaml: ${at} 的 legacy_names 长度必须与 source 数组一致`);
        }
        legacyArtifacts = entry.legacy_names.map((item: unknown) => {
          if (typeof item !== "string" || !item) {
            throw new Error(`settings.yaml: ${at} 的 legacy_names 元素必须是非空字符串`);
          }
          return artifactName(item);
        });
      }

      seen.add(entry.name);
      rules.push({
        name: entry.name,
        source: sources.length === 1 ? sources[0] : sources.join(", "),
        sources,
        ...(legacyArtifacts ? { legacyArtifacts } : {}),
        to: entry.to,
        kind,
        artifact: artifactName(entry.name),
        companion: kind === "local" || kind === "geosite",
        path: localPath,
      });
      routeRules.push({ rule_set: [entry.name], ...toRouteAction(entry.to) });
      continue;
    }

    const at = `第 ${i + 1} 条内联规则`;
    if (entry.to !== undefined && entry.action !== undefined) {
      throw new Error(`settings.yaml: ${at} 不能同时写 to 与 action`);
    }
    if (entry.to !== undefined) {
      if (typeof entry.to !== "string" || !dests.has(entry.to)) {
        throw new Error(`settings.yaml: ${at} 的去向 ${entry.to} 无效（可用: ${[...dests].join(", ")}）`);
      }
      const { to, ...rest } = entry;
      routeRules.push({ ...rest, ...toRouteAction(to) });
    } else if (entry.action !== undefined || entry.outbound !== undefined) {
      routeRules.push({ ...entry });
    } else {
      throw new Error(`settings.yaml: ${at} 必须写 to 或 action`);
    }
  }

  detectCollisions(rules);

  return {
    groups,
    rules,
    byName: new Map(rules.map((r) => [r.name, r])),
    routeRules,
    ...(proxy1024 ? { proxy1024 } : {}),
    dns: {
      real_ip: realIp,
      servers: dnsRaw.servers,
      rules: dnsRaw.rules,
      final: dnsRaw.final,
      ...(dnsRaw.strategy !== undefined ? { strategy: dnsRaw.strategy } : {}),
      ...(dnsRaw.optimistic !== undefined ? { optimistic: dnsRaw.optimistic } : {}),
    },
    base: {
      log: baseRaw.log ?? { level: "info" },
      http_clients: baseRaw.http_clients ?? [],
      experimental: baseRaw.experimental ?? {},
      outbounds: baseOutbounds,
      route: baseRaw.route ?? {},
    },
  };
}

/** 构建前拒绝重名：tag 命名空间含所有来源（含 `-dns` 伴生），文件命名空间只看真会写盘的产物。 */
function detectCollisions(rules: Rule[]) {
  const claim = (owner: Map<string, string>, key: string, rule: string, label: string) => {
    const prev = owner.get(key);
    if (prev) throw new Error(`settings.yaml: 规则 ${prev} 与规则 ${rule} 的${label}冲突: ${key}`);
    owner.set(key, rule);
  };
  const tags = new Map<string, string>();
  const files = new Map<string, string>();
  for (const rule of rules) {
    claim(tags, rule.name, rule.name, " tag ");
    if (rule.companion) claim(tags, `${rule.name}-dns`, rule.name, " tag ");
    if (rule.kind === "url") continue;
    claim(files, rule.artifact, rule.name, "产物名");
    if (rule.companion) claim(files, `${rule.artifact}-dns`, rule.name, "产物名");
    for (const legacy of rule.legacyArtifacts ?? []) {
      claim(files, legacy, rule.name, "兼容产物名");
      if (rule.companion) claim(files, `${legacy}-dns`, rule.name, "兼容产物名");
    }
  }
}
