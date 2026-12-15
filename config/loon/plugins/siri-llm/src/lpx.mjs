import { ARGUMENTS } from "./arguments.mjs";
import { IMAGE_HOST, OAUTH_HOST, PATTERNS, SIRI_HOST } from "./constants.mjs";

const NAME = "Siri 大模型";
const AUTHOR = "baby";
const HOMEPAGE = "https://github.com/shelken/proxy/blob/main/config/loon/plugins/siri-llm/README.md";
const ICON = "https://raw.githubusercontent.com/githubdulong/Script/master/BabyBackup/icons/siri-llm.png";
const DEFAULT_SCRIPT_BASE = "https://raw.githubusercontent.com/shelken/proxy/main/config/loon/plugins/siri-llm/dist";
const HOSTS = [SIRI_HOST, OAUTH_HOST, IMAGE_HOST];

const HOOKS = [
	{ name: "request", pattern: PATTERNS.request, body: true, timeout: 120, tag: "Siri 对话" },
	{ name: "account", pattern: PATTERNS.account, timeout: 30, tag: "账号名" },
	{ name: "image", pattern: PATTERNS.image, binary: true, timeout: 30, enable: "EnableImageServe", logOnly: true, tag: "本地图片" },
	{ name: "web", pattern: PATTERNS.web, body: true, timeout: 70, enable: "EnableWebPanel", tag: "设置面板" },
];

const EXTRA_SWITCHES = [
	"EnableImageServe = switch,true,tag=[开关] 本地图片回传,desc=关闭后不再响应本地生成图片地址（关闭后无法在 Siri 显示生成的图片）",
	"EnableWebPanel = switch,true,tag=[开关] 网页设置面板,desc=关闭后不再劫持「反馈与申诉」打开网页面板",
];

const loonText = text => text.replaceAll(",", "，");

const loonNote = lines =>
	lines
		.map(line => line.replace(/^\s*[├└]\s*/, ""))
		.reduce((text, line) => text + (text && !/[。！？；]$/.test(text) ? "；" : "") + line, "");

function loonArgument({ name, value, options, desc }) {
	const control = options ? `select,${[value, ...options.filter(option => option !== value)].map(option => `"${option}"`).join(",")}` : `input,"${value}"`;
	const note = loonNote(desc.slice(1));
	return `${name} = ${control},tag=${loonText(desc[0])}${note ? `,desc=${loonText(note)}` : ""}`;
}

export function renderLoon({ date, scriptBase = DEFAULT_SCRIPT_BASE }) {
	const base = scriptBase.replace(/\/+$/, "");
	const names = ARGUMENTS.map(({ name }) => name);
	const scripts = HOOKS.map(({ name, pattern, body, binary, timeout, enable, logOnly, tag }) => {
		const options = [
			`script-path=${base}/SiriLLM.${name}.js`,
			...(body ? ["requires-body=true"] : []),
			...(binary ? ["binary-body-mode=true"] : []),
			`timeout=${timeout}`,
			...(enable ? [`enable={${enable}}`] : []),
			`tag=${tag}`,
			`argument={${logOnly ? "LogLevel" : names.join(",")}}`,
		];
		return `http-request ${pattern} ${options.join(", ")}`;
	});
	return [
		`#!name=${NAME}`,
		"#!desc=把 Siri 的通用问答和画图改成用你自己的大模型，写作工具和视觉智能也一并接管，每一项都能单独开关。支持 Grok / Claude / GPT / Gemini / DeepSeek 和 OpenAI 兼容中转，设置面板里还能添加自己的服务商。密钥和模型名可以在插件参数里填，也可以在设置面板里改：iOS 设置 > 千问 > 反馈与申诉。",
		`#!author=${AUTHOR}`,
		"#!tag=AI",
		"#!system=ios",
		"#!loon_version=3.5.1(978)",
		`#!homepage=${HOMEPAGE}`,
		`#!icon=${ICON}`,
		`#!date=${date}`,
		"",
		"[Argument]",
		...ARGUMENTS.map(loonArgument),
		...EXTRA_SWITCHES,
		"",
		"[Script]",
		...scripts,
		"",
		"[MitM]",
		`hostname = ${HOSTS.join(", ")}`,
		"",
	].join("\n");
}
