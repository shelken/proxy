#!/usr/bin/env bun
// sing-box 1.14.5+ 的 `sing-box check` 要求 selector/urltest 成员必须是已声明的出站 tag。
// 未经 sbtools 装配的底模里这些成员是供运行期展开的正则占位符（如 `(?i)(vps|hy2|selfhost)`、`.*`），
// 校验前仅对这类未声明的策略组成员补临时 direct 占位出站；route/dns/http_clients 等引用若指向无效 tag 仍会失败。

import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

type Doc = Record<string, any>;

export function stubGroupPlaceholders(doc: Doc): Doc {
  const clone = structuredClone(doc);
  const declared = new Set<string>([
    ...(clone.outbounds ?? []).map((o: any) => o?.tag).filter(Boolean),
    ...(clone.endpoints ?? []).map((e: any) => e?.tag).filter(Boolean),
  ]);
  const stubs: Array<{ type: string; tag: string }> = [];
  for (const ob of clone.outbounds ?? []) {
    if (ob?.type !== "selector" && ob?.type !== "urltest") continue;
    for (const member of ob.outbounds ?? []) {
      if (typeof member === "string" && !declared.has(member)) {
        declared.add(member);
        stubs.push({ type: "direct", tag: member });
      }
    }
  }
  if (stubs.length > 0) {
    clone.outbounds = [...(clone.outbounds ?? []), ...stubs];
  }
  return clone;
}

export function runSingBoxCheck(singBox: string, configPath: string, workDir?: string) {
  const dir = mkdtempSync(join(tmpdir(), "sing-box-check-"));
  try {
    const raw = JSON.parse(readFileSync(configPath, "utf8")) as Doc;
    const materialized = join(dir, "config.json");
    writeFileSync(materialized, JSON.stringify(stubGroupPlaceholders(raw), null, 2) + "\n");
    const proc = Bun.spawnSync([singBox, "check", "-D", workDir ?? dir, "-c", materialized]);
    return {
      exitCode: proc.exitCode,
      stdout: proc.stdout.toString(),
      stderr: proc.stderr.toString(),
    };
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

if (import.meta.main) {
  const [input, output] = Bun.argv.slice(2);
  if (!input || !output) {
    console.error("用法: bun stub-placeholders.ts <输入JSON> <输出JSON>");
    process.exit(2);
  }
  const raw = JSON.parse(readFileSync(input, "utf8")) as Doc;
  writeFileSync(output, JSON.stringify(stubGroupPlaceholders(raw), null, 2) + "\n");
}
