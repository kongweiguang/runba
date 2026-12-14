// @author kongweiguang
import { Clipboard, host, mount, signal, Text, View, token } from "nsh";
import { Input } from "nsh/base";

/** 宿主在加载前写入的启动参数；P01 用它区分同一包的不同实例。 */
type Params = { instance?: string; generation?: number };

const params = host.params as Params;
const instance = String(params.instance ?? "unknown");
const generation = Number(params.generation ?? 0);
const draft = signal("");
const status = signal("ready");
let inputRef!: InputRef;

/** 把 JS 里的异常折成可经 host.post 传回宿主的 JSON，避免丢字段。 */
function describe(error: unknown): { code: string; message: string } {
  const value = error as { code?: unknown; message?: unknown };
  return {
    code: typeof value?.code === "string" ? value.code : "ERR_UNKNOWN",
    message: typeof value?.message === "string" ? value.message : String(error),
  };
}

host.on("ping", () => {
  host.post("pong", { instance, generation });
});

host.on("read-theme", () => {
  host.post("theme", { instance, generation, primary: String(token("primary")) });
});

host.on("clipboard.write", async () => {
  try {
    const result = await Clipboard.writeText("runba-p01-clipboard");
    host.post("clipboard.ok", { instance, generation, result });
  } catch (error) {
    host.post("clipboard.denied", { instance, generation, ...describe(error) });
  }
});

host.on("burn", () => {
  // 单次调用永不返回；由 AppView 的 call_budget 中断，验证超时后 VM 仍可继续。
  while (true) {}
});

host.on("hold", async (payload) => {
  const token = String((payload as { token?: unknown } | null)?.token ?? "");
  try {
    const reply = await host.call("hold", { instance, generation, variant: "v1", token }, { timeout: 0 });
    host.post("held", { instance, generation, variant: "v1", token, reply });
  } catch (error) {
    host.post("held", { instance, generation, variant: "v1", token, ...describe(error) });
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
    host.post("host-denied.result", { ok: false, ...describe(error) });
  }
});

/** 渲染 P01 夹具的根视图；输入框用 ref 让宿主可以显式恢复焦点。 */
function App() {
  return (
    <View style={{ flex: 1, flexDirection: "column", gap: 8, padding: 12 }}>
      <Text>{`P01 ${instance}/${generation}`}</Text>
      <Input
        ref={inputRef}
        autoFocus
        value={draft()}
        placeholder="输入中文后回车"
        onChange={({ value }) => draft.set(value)}
        onSubmit={({ text }) => host.post("submit", { instance, generation, text })}
        onFocus={() => host.post("input.focus", { instance, generation })}
        onBlur={() => host.post("input.blur", { instance, generation })}
        onKeyPress={({ key }) => host.post("input.key", { instance, generation, key })}
      />
      <Text>{status()}</Text>
    </View>
  );
}

host.post("ready", {
  instance,
  generation,
  variant: "v1",
  primary: String(token("primary")),
});
mount(App);
