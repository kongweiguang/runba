import * as rt from "nsh:rt";
import { append, bindProp, element, insert, prop, ref, setup } from "nsh:rt";
import { Clipboard, host, mount, signal, token } from "nsh";

//#region \0nsh-app
(0, rt.target)?.("0.9.0");
setup(null, null, null, null, "{\"id\":\"dev.runba.p01.fixture\",\"name\":\"Runba P01 Fixture\",\"version\":\"1.0.0\",\"build\":1,\"development\":true}");

//#endregion
//#region App.tsx
const params = host.params;
const instance = String(params.instance ?? "unknown");
const generation = Number(params.generation ?? 0);
const draft = signal("");
const status = signal("ready");
let inputRef;
/** 把 JS 里的异常折成可经 host.post 传回宿主的 JSON，避免丢字段。 */
function describe(error) {
	const value = error;
	return {
		code: typeof value?.code === "string" ? value.code : "ERR_UNKNOWN",
		message: typeof value?.message === "string" ? value.message : String(error)
	};
}
host.on("ping", () => {
	host.post("pong", {
		instance,
		generation
	});
});
host.on("read-theme", () => {
	host.post("theme", {
		instance,
		generation,
		primary: String(token("primary"))
	});
});
host.on("clipboard.write", async () => {
	try {
		const result = await Clipboard.writeText("runba-p01-clipboard");
		host.post("clipboard.ok", {
			instance,
			generation,
			result
		});
	} catch (error) {
		host.post("clipboard.denied", {
			instance,
			generation,
			...describe(error)
		});
	}
});
host.on("burn", () => {
	while (true);
});
host.on("hold", async (payload) => {
	const token = String(payload?.token ?? "");
	try {
		const reply = await host.call("hold", {
			instance,
			generation,
			variant: "v1",
			token
		}, { timeout: 0 });
		host.post("held", {
			instance,
			generation,
			variant: "v1",
			token,
			reply
		});
	} catch (error) {
		host.post("held", {
			instance,
			generation,
			variant: "v1",
			token,
			...describe(error)
		});
	}
});
host.on("throw", () => {
	throw new Error("p01 uncaught");
});
host.on("focus-input", () => {
	inputRef.focus();
});
host.on("host-denied", async () => {
	try {
		await host.call("not.granted");
		host.post("host-denied.result", { ok: true });
	} catch (error) {
		host.post("host-denied.result", {
			ok: false,
			...describe(error)
		});
	}
});
/** 渲染 P01 夹具的根视图；输入框用 ref 让宿主可以显式恢复焦点。 */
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
		insert(__nsh_hv1, `P01 ${instance}/${generation}`);
		const __nsh_hv2 = element("input");
		ref(inputRef, __nsh_hv2) || (inputRef = __nsh_hv2);
		prop(__nsh_hv2, "autoFocus", true);
		bindProp(__nsh_hv2, "value", () => draft());
		prop(__nsh_hv2, "placeholder", "输入中文后回车");
		prop(__nsh_hv2, "onChange", ({ value }) => draft.set(value));
		prop(__nsh_hv2, "onSubmit", ({ text }) => host.post("submit", {
			instance,
			generation,
			text
		}));
		prop(__nsh_hv2, "onFocus", () => host.post("input.focus", {
			instance,
			generation
		}));
		prop(__nsh_hv2, "onBlur", () => host.post("input.blur", {
			instance,
			generation
		}));
		prop(__nsh_hv2, "onKeyPress", ({ key }) => host.post("input.key", {
			instance,
			generation,
			key
		}));
		const __nsh_hv3 = element("text");
		insert(__nsh_hv3, () => status());
		append(__nsh_hv0, __nsh_hv1);
		append(__nsh_hv0, __nsh_hv2);
		append(__nsh_hv0, __nsh_hv3);
		return __nsh_hv0;
	})();
}
host.post("ready", {
	instance,
	generation,
	variant: "v1",
	primary: String(token("primary"))
});
mount(App);

//#endregion