// Mac、iOS 与路由器底模共用同一份 settings.yaml，各端都必须满足的顺序契约集中在这里，
// 由三份结构测试复用，变异验证也直接打这些函数，避免三处各写一份后口径漂移。
import { expect } from "bun:test";

type Rule = Record<string, any>;

// 内核 merge 的输出会把单元素数组写成标量，断言要对两种形态都成立。
export const asArray = <T>(v: T | T[] | undefined): T[] =>
  v === undefined ? [] : Array.isArray(v) ? v : [v];

// ADR-0008：clash_mode 只能决定业务走哪条线路，不能顺手放行广告、黑名单与 QUIC 兜底。
export const assertRejectBeforeClashMode = (rules: Rule[]) => {
  const firstClashMode = rules.findIndex((r) => r.clash_mode !== undefined);
  expect(firstClashMode).toBeGreaterThan(-1);
  expect(rules.some((r) => r.action === "reject")).toBe(true);
  rules.forEach((r, i) => {
    if (r.action === "reject") expect(i).toBeLessThan(firstClashMode);
  });
};

// ADR-0007：分流类自有清单排在所有服务规则之前。
export const assertMyDirectAndProxyBeforeServices = (
  rules: Rule[],
  outbounds: Array<{ tag: string; type: string }>,
) => {
  const serviceOutbounds = new Set(
    outbounds
      .filter((o) => o.type === "selector" || o.type === "urltest")
      .map((o) => o.tag),
  );
  for (const generic of ["direct", "proxy", "selfhost", "torrent", "download", "ts-ep"])
    serviceOutbounds.delete(generic);
  const myDirect = rules.findIndex(
    (r) => r.outbound === "direct" && asArray(r.rule_set).includes("MyDirect"),
  );
  const myProxy = rules.findIndex(
    (r) => r.outbound === "proxy" && asArray(r.rule_set).includes("MyProxy"),
  );
  const mySelfhost = rules.findIndex(
    (r) => r.outbound === "selfhost" && asArray(r.rule_set).includes("MySelfhost"),
  );
  const sniffIndex = rules.findIndex((r) => r.action === "sniff");
  const start = sniffIndex >= 0 ? sniffIndex + 1 : 0;
  const firstService = rules.findIndex(
    (r, i) => i >= start && r.outbound !== undefined && serviceOutbounds.has(r.outbound),
  );
  expect(firstService).toBeGreaterThan(-1);
  // 各自独立判定：删掉一个自有清单不应放过另一个的顺序约束
  if (myDirect >= 0) expect(myDirect).toBeLessThan(firstService);
  if (myProxy >= 0) expect(myProxy).toBeLessThan(firstService);
  if (mySelfhost >= 0) expect(mySelfhost).toBeLessThan(firstService);
  // 固定走自建的清单必须先于 MyProxy，否则重叠域名会被 MyProxy 抢走
  if (mySelfhost >= 0 && myProxy >= 0) expect(mySelfhost).toBeLessThan(myProxy);
};

// ADR-0017：TLD 级兜底（MyCatchAll）排在所有服务规则之后，具体规则先命中。
export const assertCatchAllAfterServices = (
  rules: Rule[],
  outbounds: Array<{ tag: string; type: string }>,
) => {
  const serviceOutbounds = new Set(
    outbounds
      .filter((o) => o.type === "selector" || o.type === "urltest")
      .map((o) => o.tag),
  );
  for (const generic of ["direct", "proxy", "selfhost", "torrent", "download", "ts-ep"])
    serviceOutbounds.delete(generic);
  const catchAll = rules.findIndex(
    (r) =>
      (r.outbound === "direct" || r.outbound === "direct-cn") &&
      asArray(r.rule_set).includes("MyCatchAll"),
  );
  if (catchAll < 0) return;
  rules.forEach((r, i) => {
    if (r.outbound !== undefined && serviceOutbounds.has(r.outbound))
      expect(catchAll).toBeGreaterThan(i);
  });
};

// Lan 是具体内网清单（tplogin.cn 等），必须排在 .cn / geosite:cn 兜底之前。
// 否则 mixed-in 直接带域名时，重叠域名被 direct-cn 的 DoH 解析，路由器管理地址可能失效。
export const assertLanBeforeBroadDirect = (rules: Rule[]) => {
  const idx = (tag: string) => rules.findIndex((r) => asArray(r.rule_set).includes(tag));
  const lan = idx("Lan");
  expect(lan).toBeGreaterThan(-1);
  for (const tag of ["MyCatchAll", "ChinaMax"]) {
    expect(idx(tag)).toBeGreaterThan(lan);
  }
};

// QUIC 443/80 一律 reject，不设国内直连豁免（ADR-0008）。
// 豁免会让宽泛清单（如 ChinaMax 的 +.cn）截走具体服务域名。
export const assertQuicBlocked = (rules: Rule[]) => {
  const quic = rules.filter((r) => r.network === "udp" && asArray(r.port).includes(443));
  const blanket = quic.find((r) => r.action === "reject" && r.rule_set === undefined);
  expect(blanket).toBeDefined();
  expect(blanket?.no_drop).toBe(true);
  expect(quic.filter((r) => r.outbound !== undefined)).toEqual([]);
};

// 规则引用的 rule_set tag 必须已声明。内核对未声明的 tag 只在运行期静默不命中，
// check 与 merge 都退出码 0（实测）。产物侧由这里拦，
// 生成侧的 settings↔底模契约由 scripts/build-config.test.ts 与 template.test.ts 守。
export const assertAllRuleSetsDeclared = (route: {
  rules?: Rule[];
  rule_set?: Array<{ tag: string }>;
}) => {
  const declared = new Set((route.rule_set ?? []).map((rs) => rs.tag));
  const used = new Set((route.rules ?? []).flatMap((r) => asArray(r.rule_set)));
  expect([...used].filter((tag) => !declared.has(tag))).toEqual([]);
};

const ipv4Range = (cidr: string): [number, number] => {
  const [ip, rawBits] = cidr.split("/");
  const bits = rawBits === undefined ? 32 : Number(rawBits);
  const addr = ip.split(".").reduce((acc, o) => ((acc << 8) | Number(o)) >>> 0, 0);
  const mask = bits === 0 ? 0 : (0xffffffff << (32 - bits)) >>> 0;
  const start = (addr & mask) >>> 0;
  const end = (start | (~mask >>> 0)) >>> 0;
  return [start, end];
};

// TUN IPv4 网段必须与 route_exclude_address 和 FakeIP 池互斥：
// 落入排除段会导致系统劫持 DNS 绕过 TUN 形成解析黑洞，落入 FakeIP 池会与顺序分配的假 IP 冲突。
export const assertTunDisjointFromExcludeAndFakeip = (
  inbounds: Rule[],
  dns?: { servers?: Rule[] },
) => {
  const tun = inbounds.find((i) => i.type === "tun");
  expect(tun).toBeDefined();
  const tunV4 = asArray<string>(tun?.address).filter((cidr) => !cidr.includes(":"));
  expect(tunV4.length).toBeGreaterThan(0);

  const excludedV4 = asArray<string>(tun?.route_exclude_address).filter((cidr) => !cidr.includes(":"));
  const fakeipV4 = (dns?.servers ?? [])
    .filter((s) => s.type === "fakeip" && typeof s.inet4_range === "string")
    .map((s) => s.inet4_range as string);

  for (const tunCidr of tunV4) {
    const [ts, te] = ipv4Range(tunCidr);
    for (const exCidr of excludedV4) {
      const [es, ee] = ipv4Range(exCidr);
      expect(te < es || ts > ee, `TUN ${tunCidr} 与排除段 ${exCidr} 重叠`).toBe(true);
    }
    for (const poolCidr of fakeipV4) {
      const [ps, pe] = ipv4Range(poolCidr);
      expect(te < ps || ts > pe, `TUN ${tunCidr} 与 FakeIP 池 ${poolCidr} 重叠`).toBe(true);
    }
  }
};
