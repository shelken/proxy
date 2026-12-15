#!/usr/bin/env bun
import { mkdirSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { renderLoon } from "./src/lpx.mjs";

export const VERSION = "1.6.0-loon";
export const ENTRIES = {
	request: "src/request.entry.mjs",
	account: "src/account.entry.mjs",
	image: "src/image.entry.mjs",
	web: "src/web.entry.mjs",
};

const ROOT = dirname(fileURLToPath(import.meta.url));
const DIST = join(ROOT, "dist");

export async function buildBundles({ write = true } = {}) {
	if (write) mkdirSync(DIST, { recursive: true });
	const outputs: Record<string, string> = {};
	for (const [name, entry] of Object.entries(ENTRIES)) {
		const res = await Bun.build({
			entrypoints: [join(ROOT, entry)],
			format: "iife",
			target: "browser",
			minify: true,
			banner: '"use strict";',
			define: { __SIRI_LLM_VERSION__: JSON.stringify(VERSION) },
		});
		if (!res.success) {
			const msg = res.logs.map(log => log.message).join("\n");
			throw new Error(`构建 ${name} 失败：${msg}`);
		}
		const code = await res.outputs[0].text();
		const filename = `SiriLLM.${name}.js`;
		outputs[filename] = code;
		if (write) writeFileSync(join(DIST, filename), code);
	}
	return outputs;
}

function formatDate(now = new Date()) {
	const pad = (n: number) => String(n).padStart(2, "0");
	return `${now.getFullYear()}-${pad(now.getMonth() + 1)}-${pad(now.getDate())} ${pad(now.getHours())}:${pad(now.getMinutes())}:${pad(now.getSeconds())}`;
}

if (import.meta.main) {
	const outputs = await buildBundles({ write: true });
	const lpx = renderLoon({ date: formatDate(), scriptBase: process.env.SCRIPT_BASE });
	writeFileSync(join(ROOT, "siri-llm.lpx"), lpx);
	console.log(`已构建 ${Object.keys(outputs).join("、")} 与 siri-llm.lpx`);
}
