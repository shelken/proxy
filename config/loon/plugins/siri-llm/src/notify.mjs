import { log } from "./log.mjs";

export function notify(title, subtitle, body) {
	try {
		globalThis.$notification?.post(title, subtitle, body);
	} catch (error) {
		log.warn(`通知没发出去：${error?.message ?? error}`);
	}
}
