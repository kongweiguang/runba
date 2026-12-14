import * as rt from "nsh:rt";
import { append, bindProp, element, insert, prop, ref, setup } from "nsh:rt";
import { Clipboard, host, mount, signal, token } from "nsh";

//#region \0nsh-app
(0, rt.target)?.("0.9.0");
setup(null, null, null, null, "{\"id\":\"dev.runba.p01.fixture\",\"name\":\"Runba P01 Fixture\",\"version\":\"1.0.0\",\"build\":1,\"development\":true}");

//#endregion
//#region App.v2.tsx
const params = host.params;
const instance = String(params.instance ?? "unknown");
const generation = Number(params.generation ?? 0);
const variant = "v2";
const draft = signal("");
const status = signal("ready v2");
let inputRef;
/** 把 JS 异常折成 JSON，保留 code 供宿主断言。 */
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
		generation,
		variant
	});
});
host.on("read-theme", () => {
	host.post("theme", {
		instance,
		generation,
		variant,
		primary: String(token("primary"))
	});
});
host.on("clipboard.write", async () => {
	try {
		const result = await Clipboard.writeText("runba-p01-clipboard-v2");
		host.post("clipboard.ok", {
			instance,
			generation,
			variant,
			result
		});
	} catch (error) {
		host.post("clipboard.denied", {
			instance,
			generation,
			variant,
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
			variant,
			token
		}, { timeout: 0 });
		host.post("held", {
			instance,
			generation,
			variant,
			token,
			reply
		});
	} catch (error) {
		host.post("held", {
			instance,
			generation,
			variant,
			token,
			...describe(error)
		});
	}
});
host.on("focus-input", () => {
	inputRef.focus();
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
		insert(__nsh_hv1, `P01 ${instance}/${generation} ${variant}`);
		const __nsh_hv2 = element("input");
		ref(inputRef, __nsh_hv2) || (inputRef = __nsh_hv2);
		prop(__nsh_hv2, "autoFocus", true);
		bindProp(__nsh_hv2, "value", () => draft());
		prop(__nsh_hv2, "placeholder", "v2 输入中文后回车");
		prop(__nsh_hv2, "onChange", ({ value }) => draft.set(value));
		prop(__nsh_hv2, "onSubmit", ({ text }) => host.post("submit", {
			instance,
			generation,
			variant,
			text: `v2:${text}`
		}));
		prop(__nsh_hv2, "onFocus", () => host.post("input.focus", {
			instance,
			generation,
			variant
		}));
		prop(__nsh_hv2, "onBlur", () => host.post("input.blur", {
			instance,
			generation,
			variant
		}));
		prop(__nsh_hv2, "onKeyPress", ({ key }) => host.post("input.key", {
			instance,
			generation,
			variant,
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
	variant,
	primary: String(token("primary"))
});
mount(App);

//#endregion