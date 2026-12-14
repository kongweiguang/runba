import * as rt from "nsh:rt";
import { append, component, element, insert, prop, setup, text } from "nsh:rt";
import { mount } from "nsh";
import { Editor, Select, Toast, ToastStack } from "nsh/base";

//#region \0nsh-app
(0, rt.target)?.("0.9.0");
setup(null, null, null, null, "{\"id\":\"dev.runba.p13.fixture\",\"name\":\"Runba P13 Base UI Fixture\",\"version\":\"1.0.0\",\"build\":1,\"development\":true}");

//#endregion
//#region App.tsx
/** 最小界面：挂载完整 nsh/base 组件即可证明宿主 UI 集注册包含非 core 部分。 */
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
		const __nsh_hv2 = text("base-ui-ok");
		append(__nsh_hv1, __nsh_hv2);
		append(__nsh_hv0, __nsh_hv1);
		insert(__nsh_hv0, [
			component(Select, {
				items: [{
					value: "a",
					label: "A"
				}],
				defaultValue: "a"
			}),
			component(Editor, { defaultValue: "hello" }),
			component(ToastStack, { get children() {
				return component(Toast, { get children() {
					return (() => {
						const __nsh_hv3 = element("text");
						const __nsh_hv4 = text("base-toast");
						append(__nsh_hv3, __nsh_hv4);
						return __nsh_hv3;
					})();
				} });
			} })
		]);
		return __nsh_hv0;
	})();
}
mount(App);

//#endregion