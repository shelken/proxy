import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import vm from "node:vm";
import { buildBundles } from "./build.ts";
import { ARGUMENTS } from "./src/arguments.mjs";
import { bytesToBase64 } from "./src/bytes.mjs";
import { ENTRY_PATH, IMAGE_HOST, IMAGE_PATH, OAUTH_HOST, PATTERNS, SIRI_HOST } from "./src/constants.mjs";
import { renderLoon } from "./src/lpx.mjs";

const ROOT = dirname(fileURLToPath(import.meta.url));
const DIST = join(ROOT, "dist");
const SIRI_URL = `https://${SIRI_HOST}/v1/sessions/responses`;
const ACCOUNT_URL = `https://${OAUTH_HOST}/gateway/oauth2/me`;
const ENTRY_URL = `https://${OAUTH_HOST}${ENTRY_PATH}`;
const PANEL_URL = `https://${OAUTH_HOST}/siri-llm/`;

const bundles = await buildBundles({ write: false });

function fakePng(width = 64, height = 48) {
	const bytes = new Uint8Array(64);
	bytes.set([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13, 0x49, 0x48, 0x44, 0x52]);
	const view = new DataView(bytes.buffer);
	view.setUint32(16, width);
	view.setUint32(20, height);
	return bytes;
}

function parseSseFrames(text) {
	return text
		.trim()
		.split(/\n\n+/)
		.map(block => {
			const event = /^event:\s*(.+)$/m.exec(block)?.[1] ?? "";
			const dataLine = /^data:\s*(.+)$/m.exec(block)?.[1] ?? "{}";
			return { event, data: JSON.parse(dataLine) };
		});
}

function joinSseJson(text) {
	const frames = parseSseFrames(text);
	const raw = frames
		.filter(f => f.event === "session.response.choices[].items[].message.content[].text.value.delta")
		.map(f => f.data[f.event].delta)
		.join("");
	return { frames, json: JSON.parse(raw) };
}

function createLoonEnv(routeUrl) {
	const store = new Map();
	const httpCalls = [];
	const notifications = [];
	const logs = [];

	const makeClient = method => (opts, cb) => {
		const options = typeof opts === "string" ? { url: opts } : { ...opts };
		httpCalls.push({ method, ...options });
		const target = routeUrl(options.url);
		if (!/^http:\/\/127\.0\.0\.1[:/]/.test(target)) {
			cb(`测试沙盒禁止访问外网：${options.url}`);
			return;
		}
		const hasBody = method !== "get" && method !== "head";
		fetch(target, {
			method: method.toUpperCase(),
			headers: options.headers,
			body: hasBody ? options.body : undefined,
			signal: AbortSignal.timeout(options.timeout ?? 5000),
		})
			.then(async res => {
				const headers = Object.fromEntries(res.headers);
				const data = options["binary-mode"] ? new Uint8Array(await res.arrayBuffer()) : await res.text();
				cb(null, { status: res.status, headers }, data);
			})
			.catch(err => cb(String(err?.message ?? err)));
	};

	const $httpClient = {};
	for (const method of ["get", "post", "put", "delete", "head", "options", "patch"]) {
		$httpClient[method] = makeClient(method);
	}

	function run(file, { url = SIRI_URL, method = "POST", headers = {}, body, argument } = {}) {
		const doneCalls = [];
		let resolveDone;
		const promise = new Promise(resolve => {
			resolveDone = resolve;
		});
		const sandbox = {
			$loon: "iPhone16,1; iOS 18.2; 3.5.1(978)",
			$script: { name: file, type: "http-request", startTime: new Date() },
			$argument: argument,
			$request: {
				url,
				method,
				headers,
				body: body === undefined || typeof body === "string" ? body : JSON.stringify(body),
			},
			$persistentStore: {
				read: key => store.get(key) ?? null,
				write: (value, key) => {
					if (value === undefined || value === null) store.delete(key);
					else store.set(key, value);
					return true;
				},
			},
			$httpClient,
			$notification: {
				post: (title, subtitle, content) => notifications.push({ title, subtitle, content }),
			},
			$done: payload => {
				doneCalls.push(payload);
				resolveDone(payload);
			},
			console: { log: (...args) => logs.push(args.join(" ")) },
			setTimeout,
			clearTimeout,
			crypto: globalThis.crypto,
		};
		vm.createContext(sandbox);
		vm.runInContext(bundles[file], sandbox, { filename: file });
		return promise.then(out => ({ out, doneCount: doneCalls.length }));
	}

	return { store, httpCalls, notifications, logs, run };
}

let server;
let baseUrl = "";
let upstreamRequests = [];
let upstreamHandler = null;

beforeAll(() => {
	server = Bun.serve({
		port: 0,
		hostname: "127.0.0.1",
		async fetch(req) {
			const url = new URL(req.url);
			const text = req.method === "POST" ? await req.text() : "";
			let json = null;
			try {
				json = text ? JSON.parse(text) : null;
			} catch {}
			upstreamRequests.push({
				method: req.method,
				path: url.pathname,
				headers: Object.fromEntries(req.headers),
				body: json ?? text,
			});
			return upstreamHandler(url.pathname, { method: req.method, headers: req.headers, body: json ?? text });
		},
	});
	baseUrl = `http://127.0.0.1:${server.port}`;
});

afterAll(() => {
	server?.stop(true);
});

const siriPayload = (text, extra = {}) => ({
	configuration: { response_configuration_group_id: "siri.multimodal.noRTI" },
	input: [{ type: "message", message: { role: "user", content: [{ type: "text", text }] } }],
	response_format: { type: "json_schema", json_schema: { content_property: "content" } },
	...extra,
});

describe("构建产物与 .lpx 一致性", () => {
	test("dist 产物与源码构建完全一致且仅包含 4 个 Loon 脚本", () => {
		expect(Object.keys(bundles).sort()).toEqual([
			"SiriLLM.account.js",
			"SiriLLM.image.js",
			"SiriLLM.request.js",
			"SiriLLM.web.js",
		]);
		for (const [file, code] of Object.entries(bundles)) {
			const disk = readFileSync(join(DIST, file), "utf8");
			expect(disk).toBe(code);
			expect(code.startsWith('"use strict";')).toBe(true);
			expect(/\brequire\(/.test(code)).toBe(false);
			expect(/^\s*(import|export)\s/m.test(code)).toBe(false);
			expect(/\bprocess\./.test(code)).toBe(false);
		}
	});

	test("siri-llm.lpx 符合 Loon 规范且域名与脚本正则一一对应", () => {
		const lpx = readFileSync(join(ROOT, "siri-llm.lpx"), "utf8");
		const expected = renderLoon({ date: "2026-12-15 00:00:00" });
		const stripDate = s => s.replace(/^#!date=.*$/m, "#!date=FIXED");
		expect(stripDate(lpx)).toBe(stripDate(expected));
		expect(lpx).toContain("#!author=baby");
		expect(lpx).toContain("https://raw.githubusercontent.com/shelken/proxy/main/config/loon/plugins/siri-llm/dist/SiriLLM.request.js");
		expect(lpx).toContain("enable={EnableImageServe}");
		expect(lpx).toContain("enable={EnableWebPanel}");
		expect(lpx).toContain(`hostname = ${SIRI_HOST}, ${OAUTH_HOST}, ${IMAGE_HOST}`);
		for (const pattern of Object.values(PATTERNS)) {
			expect(lpx).toContain(pattern);
			expect(() => new RegExp(pattern)).not.toThrow();
		}
		for (const { name } of ARGUMENTS) {
			expect(lpx).toContain(`${name} = `);
		}
	});
});

describe("Loon 全链路集成测试", () => {
	test("Siri 对话：清洗唤起词、映射 ms 超时与 node 策略、返回千问 SSE", async () => {
		upstreamRequests = [];
		upstreamHandler = () =>
			Response.json({ choices: [{ message: { content: "今天晴转多云，22 度。" } }] });

		const env = createLoonEnv(url => url);
		const argument = {
			Provider: "relay",
			RelayURL: `${baseUrl}/v1`,
			RelayKey: "sk-test-1234567890",
			RelayModel: "gpt-test",
			Timeout: 45,
			Policy: "ProxyGroup",
			EnableChat: "1",
			LogLevel: "WARN",
		};
		const { out, doneCount } = await env.run("SiriLLM.request.js", {
			headers: { "User-Agent": "Siri (iPhone - Version 27.3.0)" },
			body: siriPayload("嘿 Siri，帮我问千问今天天气怎么样"),
			argument,
		});

		expect(doneCount).toBe(1);
		expect(out.response.status).toBe(200);
		expect(out.response.headers["Content-Type"]).toContain("text/event-stream");
		const { json } = joinSseJson(out.response.body);
		expect(json.content).toBe("今天晴转多云，22 度。");
		expect(json.summary).toBe("今天天气怎么样");
		expect(upstreamRequests[0].body.messages[1].content).toBe("今天天气怎么样");
		expect(env.httpCalls[0].timeout).toBe(45000);
		expect(env.httpCalls[0].node).toBe("ProxyGroup");
		expect(env.logs.join("\n")).not.toContain("sk-test-1234567890");
	});

	test("写作工具撰写：返回 { body, refinements }", async () => {
		upstreamHandler = () =>
			Response.json({ choices: [{ message: { content: "第一段正文\n第二段正文\n@@@\n精简一点\n正式一些\n分点列出来" } }] });

		const env = createLoonEnv(url => url);
		const { out } = await env.run("SiriLLM.request.js", {
			headers: { "User-Agent": "WritingTools (iPhone - Version 27.3.0)" },
			body: {
				configuration: { response_configuration_group_id: "compose_none" },
				input: [{ type: "message", message: { role: "user", content: [{ type: "text", text: "写个请假条" }] } }],
				response_format: { type: "json_schema", json_schema: { content_property: "body" } },
			},
			argument: { Provider: "relay", RelayURL: `${baseUrl}/v1`, RelayModel: "m", EnableCompose: "1" },
		});

		const { json } = joinSseJson(out.response.body);
		expect(json).toEqual({ body: "第一段正文\n第二段正文", refinements: ["精简一点", "正式一些", "分点列出来"] });
	});

	test("视觉智能：多模态请求附带图片，不支持识图时直接提示", async () => {
		upstreamRequests = [];
		upstreamHandler = () => Response.json({ choices: [{ message: { content: "这是一只橘猫。" } }] });

		const env = createLoonEnv(url => url);
		const visionBody = {
			configuration: { response_configuration_group_id: "siri.visualIntelligenceCamera" },
			input: [
				{
					type: "message",
					message: {
						role: "user",
						content: [{ type: "image_url", image_url: { url: "data:image/jpeg;base64,/9j/4AAQ" } }],
					},
				},
			],
		};

		const okRes = await env.run("SiriLLM.request.js", {
			headers: { "User-Agent": "VisualIntelligence (iPhone - Version 27.3.0)" },
			body: visionBody,
			argument: { Provider: "relay", RelayURL: `${baseUrl}/v1`, RelayModel: "m", EnableVision: "1" },
		});
		const { frames, json } = joinSseJson(okRes.out.response.body);
		expect(json.content).toBe("这是一只橘猫。");
		expect(frames.at(-1).data["session.response.done"].model).toBe("qwenapp-apple-vqa-siri");
		expect(upstreamRequests[0].body.messages[1].content[0].type).toBe("image_url");

		upstreamRequests = [];
		const noVisionRes = await env.run("SiriLLM.request.js", {
			headers: { "User-Agent": "VisualIntelligence (iPhone - Version 27.3.0)" },
			body: visionBody,
			argument: { Provider: "deepseek", DeepSeekKey: "sk-ds", EnableVision: "1" },
		});
		expect(upstreamRequests).toHaveLength(0);
		expect(joinSseJson(noVisionRes.out.response.body).json.content).toContain("当前的模型不能识图");
	});

	test("画图闭环：生成图片存 $persistentStore，再由 SiriLLM.image.js 返回原始字节并支持超限淘汰", async () => {
		const png = fakePng(320, 240);
		upstreamHandler = path => {
			if (path.endsWith("/chat/completions")) {
				return Response.json({
					choices: [
						{
							message: {
								content: null,
								tool_calls: [
									{
										type: "function",
										function: {
											name: "generate_image",
											arguments: JSON.stringify({ prompt: "a penguin", caption: "画好了一只企鹅" }),
										},
									},
								],
							},
						},
					],
				});
			}
			return Response.json({ data: [{ b64_json: bytesToBase64(png) }] });
		};

		const env = createLoonEnv(url => url);
		const argument = {
			Provider: "relay",
			RelayURL: `${baseUrl}/v1`,
			RelayModel: "m",
			ImageProvider: "relay",
			ImageModel: "img-1",
		};

		let lastUrl = "";
		for (let i = 0; i < 6; i++) {
			const res = await env.run("SiriLLM.request.js", {
				body: siriPayload(`嘿Siri帮我画图${i}`),
				argument,
			});
			const frames = parseSseFrames(res.out.response.body);
			const added = frames.find(f => f.event === "session.response.choices[].items[].image_generator_call.images[].added");
			lastUrl = added.data[added.event].image.url;
			expect(lastUrl.startsWith(`https://${IMAGE_HOST}${IMAGE_PATH}`)).toBe(true);
		}

		// 最多保留 5 张图，第 1 张被 Loon write(undefined, key) 删除
		const imgKeys = [...env.store.keys()].filter(k => k.startsWith("SiriLLMImage_"));
		expect(imgKeys).toHaveLength(5);

		const served = await env.run("SiriLLM.image.js", { url: lastUrl, method: "GET", argument: { LogLevel: "WARN" } });
		expect(served.out.response.status).toBe(200);
		expect(served.out.response.headers["Content-Type"]).toBe("image/png");
		expect(Buffer.from(served.out.response.body)).toEqual(Buffer.from(png));
	});

	test("开关关闭与格式异常：均原样 $done({}) 放行", async () => {
		upstreamRequests = [];
		const env = createLoonEnv(url => url);
		const disabled = await env.run("SiriLLM.request.js", {
			body: siriPayload("你好"),
			argument: { Provider: "relay", RelayURL: `${baseUrl}/v1`, RelayModel: "m", EnableChat: "0" },
		});
		expect(disabled.out).toEqual({});
		expect(upstreamRequests).toHaveLength(0);

		const badBody = await env.run("SiriLLM.request.js", {
			body: "{not-siri}",
			argument: { Provider: "relay", RelayURL: `${baseUrl}/v1`, RelayModel: "m" },
		});
		expect(badBody.out).toEqual({});
		expect(env.notifications).toHaveLength(1);
	});

	test("账号页接管：提取 JWT sub 并查询 DeepSeek 余额，关闭时放行", async () => {
		upstreamHandler = path => {
			if (path === "/user/balance") {
				return Response.json({ is_available: true, balance_infos: [{ currency: "CNY", total_balance: "88.50" }] });
			}
			return new Response("not found", { status: 404 });
		};
		const env = createLoonEnv(url => url.replace("https://api.deepseek.com", baseUrl));
		const jwtPayload = bytesToBase64(new TextEncoder().encode(JSON.stringify({ sub: "uid-9527" })));
		const jwt = `aaa.${jwtPayload}.bbb`;
		const argument = { Provider: "deepseek", DeepSeekKey: "sk-ds-1234567890123", AccountText: "{model} · {balance}" };

		const res = await env.run("SiriLLM.account.js", {
			url: ACCOUNT_URL,
			method: "GET",
			headers: { Authorization: `Bearer ${jwt}` },
			argument,
		});
		expect(res.out.response.status).toBe(200);
		expect(JSON.parse(res.out.response.body)).toEqual({ id: "uid-9527", name: "deepseek-chat · ¥88.50" });

		const off = await env.run("SiriLLM.account.js", {
			url: ACCOUNT_URL,
			method: "GET",
			argument: { ...argument, EnableAccount: "0" },
		});
		expect(off.out).toEqual({});
	});

	test("设置面板：302 跳转、CSP/Loon 页面、前端脚本隔离编译、接口鉴权与密钥脱敏", async () => {
		upstreamHandler = path => {
			if (path.endsWith("/models")) return Response.json({ data: [{ id: "m1" }, { id: "dall-e-3" }] });
			return Response.json({ choices: [{ message: { content: "pong" } }] });
		};

		const env = createLoonEnv(url => url);
		const entry = await env.run("SiriLLM.web.js", { url: ENTRY_URL, method: "GET" });
		expect(entry.out.response.status).toBe(302);
		const token = new URL(entry.out.response.headers.Location).searchParams.get("t");
		expect(token).toMatch(/^[0-9a-f]{32}$/);

		const page = await env.run("SiriLLM.web.js", { url: `${PANEL_URL}?t=${token}`, method: "GET" });
		expect(page.out.response.status).toBe(200);
		expect(page.out.response.headers["Content-Security-Policy"]).toContain("frame-ancestors 'none'");
		const html = page.out.response.body;
		expect(html).toContain('"app":"Loon"');

		// 校验内嵌脚本在隔离环境下语法正确且不引用外部作用域变量
		const scripts = [...html.matchAll(/<script nonce="[^"]+">([\s\S]*?)<\/script>/g)].map(m => m[1]);
		expect(scripts).toHaveLength(2);
		for (const code of scripts) {
			expect(code).not.toContain("</script");
			expect(code).not.toContain("<!--");
		}
		let fetchedApiUrl = "";
		const fakeEl = () => ({
			className: "",
			textContent: "",
			classList: { toggle() {}, add() {}, remove() {} },
			style: { setProperty() {} },
			addEventListener() {},
			setAttribute() {},
			append() {},
			replaceChildren() {},
			querySelector: () => null,
			children: [],
		});
		const domStub = {
			document: {
				getElementById: () => fakeEl(),
				createElement: () => fakeEl(),
				createElementNS: () => fakeEl(),
				body: {},
				documentElement: {},
				hidden: true,
				addEventListener() {},
			},
			window: { addEventListener() {} },
			matchMedia: () => ({ matches: false, addEventListener() {} }),
			localStorage: { getItem: () => null, setItem() {}, removeItem() {} },
			fetch: url => {
				fetchedApiUrl = url;
				return Promise.resolve({ status: 200, json: async () => ({ ok: false, error: "done" }) });
			},
			MutationObserver: class {
				observe() {}
			},
			setTimeout: () => 0,
			clearTimeout() {},
			requestAnimationFrame: () => 0,
			cancelAnimationFrame() {},
			performance: { now: () => 0 },
		};
		vm.createContext(domStub);
		expect(() => vm.runInContext(scripts[0], domStub)).not.toThrow();
		expect(() => vm.runInContext(scripts[1], domStub)).not.toThrow();
		expect(fetchedApiUrl).toBe("api/state");

		// 跨站与未鉴权拦截
		const crossOrigin = await env.run("SiriLLM.web.js", {
			url: `${PANEL_URL}api/state`,
			method: "POST",
			headers: { "sec-fetch-site": "cross-site", "x-siri-token": token },
			body: "{}",
		});
		expect(crossOrigin.out.response.status).toBe(403);

		const badToken = await env.run("SiriLLM.web.js", {
			url: `${PANEL_URL}api/state`,
			method: "POST",
			headers: { "sec-fetch-site": "same-origin", "x-siri-token": "0".repeat(32) },
			body: "{}",
		});
		expect(badToken.out.response.status).toBe(401);

		const callApi = (action, body = {}) =>
			env
				.run("SiriLLM.web.js", {
					url: `${PANEL_URL}api/${action}`,
					method: "POST",
					headers: { "sec-fetch-site": "same-origin", "x-siri-token": token },
					body,
				})
				.then(r => ({ status: r.out.response.status, data: JSON.parse(r.out.response.body) }));

		const secretKey = "sk-very-secret-key-9999";
		const saved = await callApi("save", {
			set: { Provider: "relay", RelayURL: `${baseUrl}/v1`, RelayModel: "m1", RelayKey: secretKey },
		});
		expect(saved.status).toBe(200);
		expect(saved.data.ok).toBe(true);
		expect(JSON.stringify(saved.data)).not.toContain(secretKey);
		expect(saved.data.secrets.RelayKey.hint).toBe("sk-v…9999");

		// 原型污染键拦截
		const protoBad = await callApi("save", {
			set: { CustomIds: "abc", Custom_abc_Name: "x", Custom_abc_URL: `${baseUrl}/v1`, Custom_abc_Model: "m", Custom_abc_Body: '{"__proto__":{}}' },
		});
		expect(protoBad.status).toBe(400);

		const tested = await callApi("test", { values: {}, prompt: "hi" });
		expect(tested.data.ok).toBe(true);
		expect(tested.data.reply).toBe("pong");

		const listed = await callApi("models", { values: {}, target: "chat" });
		expect(listed.data.models).toEqual(["m1"]);
		expect(listed.data.hidden).toEqual(["dall-e-3"]);

		const reset = await callApi("reset");
		expect(reset.data.ok).toBe(true);
		expect(env.store.has("SiriLLMSettings")).toBe(false);
	});
});
