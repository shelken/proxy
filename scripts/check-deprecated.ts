#!/usr/bin/env bun
// 废弃写法与终态结构检查：内核对废弃字段只报 WARN 不失败，这里把 WARN 升级为失败。
// 本地 macOS 遇到 Linux 专属项（如 router 的 auto_redirect）直接跳过，由 Linux CI（ubuntu）原生覆盖；
// 需在 macOS 手动验证 Linux 专属项时运行 `just kernel-check-linux <variant>`。

import { existsSync } from "node:fs";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { stubGroupPlaceholders } from "../config/sing-box/tests/lib/stub-placeholders.ts";
import { singBoxCommand } from "./settings.ts";

const ROOT = resolve(import.meta.dir, "..");
const VARIANTS = ["mac", "ios", "router"] as const;
type Variant = (typeof VARIANTS)[number];

async function runCmd(cmd: string[]) {
  const proc = Bun.spawn(cmd, { stdin: "ignore", stdout: "pipe", stderr: "pipe" });
  const [exitCode, stdout, stderr] = await Promise.all([
    proc.exited,
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
  ]);
  return { exitCode, out: (stdout + stderr).trim() };
}

async function materialize(variant: Variant, workDir: string, sbCmd: string[]): Promise<string> {
  const base = resolve(
    ROOT,
    variant === "mac" ? "config/sing-box/template.json" : `config/sing-box/template-${variant}.json`,
  );
  if (!existsSync(base)) throw new Error(`缺少底模: ${base}`);

  const fixture = resolve(ROOT, `config/sing-box/tests/fixtures/${variant}-overlay.json`);
  const out = join(workDir, `template-${variant}.json`);

  let rawText: string;
  if (!existsSync(fixture)) {
    rawText = await Bun.file(base).text();
  } else {
    const mergeDir = join(workDir, `merge-${variant}`);
    await Bun.write(join(mergeDir, "00-overlay.json"), Bun.file(fixture));
    await Bun.write(join(mergeDir, "01-base.json"), Bun.file(base));
    const merged = join(mergeDir, "merged.json");
    const res = await runCmd([
      ...sbCmd,
      "merge",
      merged,
      "-c",
      join(mergeDir, "00-overlay.json"),
      "-c",
      join(mergeDir, "01-base.json"),
    ]);
    if (res.exitCode !== 0) {
      throw new Error(`merge ${variant} 失败 (exit ${res.exitCode}):\n${res.out}`);
    }
    rawText = await Bun.file(merged).text();
  }

  const stubbed = stubGroupPlaceholders(JSON.parse(rawText));
  await writeFile(out, JSON.stringify(stubbed, null, 2) + "\n");
  return out;
}

if (import.meta.main) {
  const sbCmd = singBoxCommand();
  const work = await mkdtemp(join(tmpdir(), "sing-box-deprecated-"));
  try {
    const results = await Promise.all(
      VARIANTS.map(async (variant) => {
        const file = await materialize(variant, work, sbCmd);
        const res = await runCmd([...sbCmd, "check", "-D", work, "-c", file]);
        return { variant, file, ...res };
      }),
    );

    let failed = false;
    for (const r of results) {
      if (r.exitCode !== 0 && process.platform !== "linux" && r.out.includes("only supported on Linux")) {
        console.log(
          `⚠️  跳过 ${r.variant}（含 Linux 专属项，由 Linux CI 校验；本地可运行 just kernel-check-linux ${r.variant}）`,
        );
        continue;
      }
      if (r.out) console.log(r.out);
      if (r.exitCode !== 0) {
        failed = true;
        continue;
      }
      if (/deprecated/i.test(r.out)) {
        console.error(`❌ ${r.variant} 存在废弃写法（见上方 WARN）`);
        failed = true;
      }
    }
    if (failed) process.exit(1);
  } finally {
    await rm(work, { recursive: true, force: true });
  }
}
