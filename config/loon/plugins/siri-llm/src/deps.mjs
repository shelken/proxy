const LEVELS = ["OFF", "ERROR", "WARN", "INFO", "DEBUG", "ALL"];
const STRIP_HEADERS = new Set(["host", ":authority", "content-length"]);

/**
 * 轻量控制台封装：仅管理日志等级并输出纯文本，不引入外部依赖或 emoji。
 */
export class Console {
	static #level = 3;

	static get logLevel() {
		return LEVELS[Console.#level] ?? "INFO";
	}

	static set logLevel(level) {
		if (typeof level === "number" && Number.isInteger(level) && level >= 0 && level < LEVELS.length) {
			Console.#level = level;
			return;
		}
		const normalized = String(level ?? "").trim().toUpperCase();
		const index = LEVELS.indexOf(normalized === "WARNING" ? "WARN" : normalized);
		Console.#level = index >= 0 ? index : 2;
	}

	static log(...parts) {
		if (Console.#level === 0) return;
		const line = parts
			.map(item => (item !== null && typeof item === "object" ? JSON.stringify(item) : String(item)))
			.join(" ");
		console.log(line);
	}
}

/**
 * Loon `$persistentStore` 持久化包装：显式传 key 以支持多脚本共享；Loon 写入 undefined 即删除。
 */
export class Storage {
	static getItem(keyName, defaultValue = null) {
		const raw = globalThis.$persistentStore?.read(keyName);
		if (raw === undefined || raw === null || raw === "") return defaultValue;
		if (typeof raw !== "string") return raw;
		try {
			const parsed = JSON.parse(raw);
			return parsed ?? defaultValue;
		} catch {
			return raw;
		}
	}

	static setItem(keyName, keyValue) {
		const serialized = typeof keyValue === "object" ? JSON.stringify(keyValue) : String(keyValue);
		return globalThis.$persistentStore?.write(serialized, keyName) ?? false;
	}

	static removeItem(keyName) {
		return globalThis.$persistentStore?.write(undefined, keyName) ?? false;
	}
}

/**
 * 基于 Loon `$httpClient` 的请求封装：秒级 timeout 转为毫秒，policy 映射为 Loon 的 node 参数。
 */
export function fetch(request) {
	const url = String(request?.url ?? "");
	if (!/^https?:\/\//i.test(url)) return Promise.reject(new Error("仅支持 HTTP/HTTPS 请求地址"));

	const method = String(request.method ?? (request.body ? "POST" : "GET")).toLowerCase();
	const client = globalThis.$httpClient?.[method];
	if (typeof client !== "function") return Promise.reject(new Error(`不支持的请求方法：${method}`));

	const headers = {};
	for (const [name, value] of Object.entries(request.headers ?? {})) {
		if (!STRIP_HEADERS.has(name.toLowerCase())) headers[name] = value;
	}

	const rawTimeout = Number.parseInt(request.timeout, 10);
	const seconds = Number.isFinite(rawTimeout) && rawTimeout > 0 ? (rawTimeout > 500 ? Math.round(rawTimeout / 1000) : rawTimeout) : 5;
	const binary = Boolean(request["binary-mode"]);

	const options = {
		url,
		headers,
		timeout: seconds * 1000,
		...(request.body !== undefined && { body: request.body }),
		...(request.policy && { node: request.policy }),
		...(binary && { "binary-mode": true }),
	};

	return new Promise((resolve, reject) => {
		client(options, (error, response, body) => {
			if (error) return reject(error);
			const status = Number(response?.status ?? response?.statusCode ?? 0);
			const resHeaders = response?.headers ?? {};
			let bodyBytes;
			if (binary) {
				if (body instanceof ArrayBuffer) bodyBytes = new Uint8Array(body);
				else if (ArrayBuffer.isView(body)) bodyBytes = new Uint8Array(body.buffer, body.byteOffset, body.byteLength);
			}
			resolve({
				ok: status >= 200 && status < 300,
				status,
				statusCode: status,
				headers: resHeaders,
				body: binary ? bodyBytes : body,
				...(bodyBytes && { bodyBytes }),
			});
		});
	});
}

export function done(payload = {}) {
	globalThis.$done?.(payload);
}

const pad2 = n => String(n).padStart(2, "0");

export function time(format, ts) {
	const date = ts ? new Date(ts) : new Date();
	return String(format)
		.replace("yyyy", String(date.getFullYear()))
		.replace("MM", pad2(date.getMonth() + 1))
		.replace("dd", pad2(date.getDate()))
		.replace("HH", pad2(date.getHours()))
		.replace("mm", pad2(date.getMinutes()))
		.replace("ss", pad2(date.getSeconds()));
}
