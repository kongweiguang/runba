// @author kongweiguang
import { Clipboard, host, mount, signal, Text, View, token } from "nsh";
import { Input } from "nsh/base";

/** 第二版夹具的启动参数；与 v1 共用宿主，但行为可区分。 */
type Params = { instance?: string; generation?: number };

const params = host.params as Params;
const instance = String(params.instance ?? "unknown");
const generation = Number(params.generation ?? 0);
const variant = "v2";
const draft = signal("");
const status = signal("ready v2");
let inputRef!: InputRef;

/** 把 JS 异常折成 JSON，保留 code 供宿主断言。 */
function describe(error: unknown): { code: string; message: string } {
  const value = error as { code?: unknown; message?: unknown };
  return {
    code: typeof value?.code === "string" ? value.code : "ERR_UNKNOWN",
    message: typeof value?.message === "string" ? value.message : String(error),
  };
}

host.on("ping", () => {
  host.post("pong", { instance, generation, variant });
});

host.on("read-theme", () => {
  host.post("theme", { instance, generation, variant, primary: String(token("primary")) });
});

host.on("clipboard.write", async () => {
  try {
    const result = await Clipboard.writeText("runba-p01-clipboard-v2");
    host.post("clipboard.ok", { instance, generation, variant, result });
  } catch (error) {
    host.post("clipboard.denied", { instance, generation, variant, ...describe(error) });
  }
});

host.on("burn", () => {
  // v2 同样永不返回，验证新版本仍受同一调用预算约束。
  while (true) {}
});

host.on("hold", async (payload) => {
  const token = String((payload as { token?: unknown } | null)?.token ?? "");
  try {
    const reply = await host.call("hold", { instance, generation, variant, token }, { timeout: 0 });
    host.post("held", { instance, generation, variant, token, reply });
  } catch (error) {
    host.post("held", { instance, generation, variant, token, ...describe(error) });
  }
});

host.on("focus-input", () => {
  inputRef.focus();
});

/** 渲染 P01 夹具的根视图；输入框用 ref 让宿主可以显式恢复焦点。 */
function App() {
  return (
    <View style={{ flex: 1, flexDirection: "column", gap: 8, padding: 12 }}>
      <Text>{`P01 ${instance}/${generation} ${variant}`}</Text>
      <Input
        ref={inputRef}
        autoFocus
        value={draft()}
        placeholder="v2 输入中文后回车"
        onChange={({ value }) => draft.set(value)}
        onSubmit={({ text }) => host.post("submit", { instance, generation, variant, text: `v2:${text}` })}
        onFocus={() => host.post("input.focus", { instance, generation, variant })}
        onBlur={() => host.post("input.blur", { instance, generation, variant })}
        onKeyPress={({ key }) => host.post("input.key", { instance, generation, variant, key })}
      />
      <Text>{status()}</Text>
    </View>
  );
}

host.post("ready", {
  instance,
  generation,
  variant,
  primary: String(token("primary")),
});
mount(App);
