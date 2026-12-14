import * as rt from "nsh:rt";
import { append, bindProp, element, insert, prop, ref, setup } from "nsh:rt";
import { Clipboard, host, mount, signal, token } from "nsh";

//#region \0nsh-app
(0, rt.target)?.("0.9.0");
setup(null, null, null, null, "{\"id\":\"dev.runba.p13.fixture\",\"name\":\"Runba P13 Fixture\",\"version\":\"1.0.0\",\"build\":1,\"development\":true}");

//#endregion
//#region App.tsx
const params = host.params;
const requestId = String(params.requestId ?? "00000000-0000-4000-8000-000000000001");
const instanceId = String(params.instanceId ?? "00000000-0000-4000-8000-000000000002");
const generation = Number(params.generation ?? 1);
const draft = signal("");
const status = signal("booting");
let callCounter = 0;
let inputRef;
/** 构造合法的小写 UUID v4，供每次受控 host.call 唯一关联。 */
function nextCallId() {
	callCounter += 1;
	return `4c000000-0000-4000-8000-${callCounter.toString(16).padStart(12, "0")}`;
}
/** 把 JS 异常折成可记录的稳定字段，避免报告丢原因。 */
function describe(error) {
	const value = error;
	return {
		code: typeof value?.code === "string" ? value.code : "ERR_UNKNOWN",
		message: typeof value?.message === "string" ? value.message : String(error)
	};
}
/** 按 v1 HostCall 信封调用宿主唯一开放的 runba.host 通道。 */
async function callHost(method, args = {}) {
	const envelope = {
		schemaVersion: 1,
		type: "host-call",
		callId: nextCallId(),
		requestId,
		instanceId,
		generation,
		method,
		args
	};
	return await host.call("runba.host", envelope);
}
/** 以无权限要求的 logger 通道回报探针结果，测试从宿主日志缓冲区读取。 */
async function report(message) {
	await callHost("logger.log", {
		level: "info",
		message
	});
}
host.on("runba.event", (payload) => {
	const event = payload;
	report(`event:${String(event?.kind)}:${String(event?.dark)}`);
});
host.on("p13.ping", () => {
	report(`pong:${generation}`);
});
host.on("p13.probe", async () => {
	try {
		const info = await callHost("app.info");
		const context = await callHost("context.current");
		const theme = await callHost("theme.current");
		await report(`probe:${JSON.stringify({
			info,
			context,
			theme,
			primary: String(token("primary"))
		})}`);
	} catch (error) {
		await report(`probe-error:${JSON.stringify(describe(error))}`);
	}
});
host.on("p13.context", async () => {
	try {
		const result = await callHost("context.current");
		await report(`context:${JSON.stringify(result)}`);
	} catch (error) {
		await report(`context-error:${JSON.stringify(describe(error))}`);
	}
});
host.on("p13.storage-get", async () => {
	try {
		const result = await callHost("storage.get", { key: "draft" });
		await report(`stored:${JSON.stringify(result)}`);
	} catch (error) {
		await report(`stored-error:${JSON.stringify(describe(error))}`);
	}
});
host.on("p13.clipboard", async () => {
	try {
		const result = await callHost("clipboard.writeText", {
			text: "p13-controlled",
			sensitive: false
		});
		await report(`clipboard:${String(result.status)}:${String(result.error?.code ?? "ok")}`);
	} catch (error) {
		await report(`clipboard-error:${JSON.stringify(describe(error))}`);
	}
});
host.on("p13.native-clipboard", async () => {
	try {
		await Clipboard.writeText("p13-native-should-deny");
		await report("native-clipboard:ok");
	} catch (error) {
		await report(`native-clipboard:${describe(error).code}`);
	}
});
host.on("p13.hold", async () => {
	try {
		const result = await host.call("runba.host", {
			schemaVersion: 1,
			type: "host-call",
			callId: nextCallId(),
			requestId,
			instanceId,
			generation,
			method: "dialog.confirm",
			args: {
				title: "hold",
				message: "wait"
			}
		}, { timeout: 0 });
		await report(`held:${String(result.status)}:${String(result.error?.code ?? "ok")}`);
	} catch (error) {
		await report(`held-error:${describe(error).code}`);
	}
});
host.on("p13.theme-subscribe", async () => {
	try {
		const result = await callHost("theme.subscribe");
		await report(`subscribed:${JSON.stringify(result)}`);
	} catch (error) {
		await report(`subscribed-error:${JSON.stringify(describe(error))}`);
	}
});
host.on("p13.burn", () => {
	while (true);
});
host.on("p13.throw", () => {
	throw new Error("p13 uncaught");
});
host.on("p13.set-draft", (payload) => {
	const text = String(payload?.text ?? "");
	draft.set(text);
	status.set(`draft:${text}`);
});
host.on("p13.focus-input", () => {
	inputRef.focus();
});
/** 渲染最小面板：保留输入文本与状态，验收焦点恢复和隐藏后状态。 */
function App() {
	return (() => {
		const __nsh_hv0 = element("view");
		prop(__nsh_hv0, "style", {
			flex: 1,
			flexDirection: "column",
			gap: 8,
			padding: 12
		});
		const __nsh_hv1 = element("text");
		insert(__nsh_hv1, `P13 ${instanceId}/${generation}`);
		const __nsh_hv2 = element("input");
		ref(inputRef, __nsh_hv2) || (inputRef = __nsh_hv2);
		prop(__nsh_hv2, "autoFocus", true);
		bindProp(__nsh_hv2, "value", () => draft());
		prop(__nsh_hv2, "placeholder", "P13 输入");
		prop(__nsh_hv2, "onChange", ({ value }) => draft.set(value));
		prop(__nsh_hv2, "onSubmit", ({ text }) => {
			(async () => {
				await callHost("storage.set", {
					key: "draft",
					value: text
				});
				await report(`submit:${text}`);
			})();
		});
		prop(__nsh_hv2, "onFocus", () => {
			report("input.focus");
		});
		const __nsh_hv3 = element("text");
		insert(__nsh_hv3, () => status());
		append(__nsh_hv0, __nsh_hv1);
		append(__nsh_hv0, __nsh_hv2);
		append(__nsh_hv0, __nsh_hv3);
		return __nsh_hv0;
	})();
}
report("ready");
mount(App);

//#endregion