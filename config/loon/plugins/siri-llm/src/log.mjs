import { Console, done } from "./deps.mjs";

const RANK = { OFF: 0, ERROR: 1, WARN: 2, INFO: 3, DEBUG: 4, ALL: 5 };

const write = (level, parts) => {
	if (RANK[Console.logLevel] >= RANK[level]) Console.log(`[${level}]`, ...parts);
};

export const log = {
	error: (...parts) => write("ERROR", parts),
	warn: (...parts) => write("WARN", parts),
	info: (...parts) => write("INFO", parts),
	debug: (...parts) => write("DEBUG", parts),
};

export function setLogLevel(level) {
	if (level) Console.logLevel = level;
}

export function complete(payload) {
	Console.logLevel = "OFF";
	done(payload);
}
