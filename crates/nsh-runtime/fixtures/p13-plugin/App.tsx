// @author kongweiguang
// Runba P13 外置 TSX 夹具：由 NSH 0.9.0 CLI 编译为 dist/main.js，宿主只从磁盘读取 JS。
import { Clipboard, host, mount, signal, Text, View, token } from "nsh";
import { Input } from "nsh/base";

type HostParams = {
  requestId?: string;
  instanceId?: string;
  generation?: number;
};

type HostEnvelope = {
  schemaVersion: 1;
  type: "host-call";
  callId: string;
  requestId: string;
  instanceId: string;
  generation: number;
  method: string;
  args: Record<string, unknown>;
};

type HostResult = {
  status?: string;
  code?: string;
  result?: Record<string, unknown>;
  error?: { code?: string; message?: string };
};

const params = host.params as HostParams;
const requestId = String(params.requestId ?? "00000000-0000-4000-8000-000000000001");
const instanceId = String(params.instanceId ?? "00000000-0000-4000-8000-000000000002");
const generation = Number(params.generation ?? 1);
const draft = signal("");
const status = signal("booting");
let callCounter = 0;
let inputRef!: InputRef;

/** 构造合法的小写 UUID v4，供每次受控 host.call 唯一关联。 */
function nextCallId(): string {
  callCounter += 1;
  return `4c000000-0000-4000-8000-${callCounter.toString(16).padStart(12, "0")}`;
}

/** 把 JS 异常折成可记录的稳定字段，避免报告丢原因。 */
function describe(error: unknown): { code: string; message: string } {
  const value = error as { code?: unknown; message?: unknown };
  return {
    code: typeof value?.code === "string" ? value.code : "ERR_UNKNOWN",
    message: typeof value?.message === "string" ? value.message : String(error),
  };
}

/** 按 v1 HostCall 信封调用宿主唯一开放的 runba.host 通道。 */
async function callHost(method: string, args: Record<string, unknown> = {}) {
  const envelope: HostEnvelope = {
    schemaVersion: 1,
    type: "host-call",
    callId: nextCallId(),
    requestId,
    instanceId,
    generation,
    method,
    args,
  };
  return (await host.call("runba.host", envelope)) as HostResult;
}

/** 以无权限要求的 logger 通道回报探针结果，测试从宿主日志缓冲区读取。 */
async function report(message: string) {
  await callHost("logger.log", { level: "info", message });
}

host.on("runba.event", (payload) => {
  const event = payload as { kind?: string; dark?: boolean };
  void report(`event:${String(event?.kind)}:${String(event?.dark)}`);
});

host.on("p13.ping", () => {
  void report(`pong:${generation}`);
});

host.on("p13.probe", async () => {
  try {
    const info = await callHost("app.info");
    const context = await callHost("context.current");
    const theme = await callHost("theme.current");
    await report(
      `probe:${JSON.stringify({
        info,
        context,
        theme,
        primary: String(token("primary")),
      })}`,
    );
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
      sensitive: false,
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
    const result = (await host.call(
      "runba.host",
      {
        schemaVersion: 1,
        type: "host-call",
        callId: nextCallId(),
        requestId,
        instanceId,
        generation,
        method: "dialog.confirm",
        args: { title: "hold", message: "wait" },
      } satisfies HostEnvelope,
      { timeout: 0 },
    )) as HostResult;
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
  while (true) {}
});

host.on("p13.throw", () => {
  throw new Error("p13 uncaught");
});

host.on("p13.set-draft", (payload) => {
  const text = String((payload as { text?: unknown } | null)?.text ?? "");
  draft.set(text);
  status.set(`draft:${text}`);
});

host.on("p13.focus-input", () => {
  inputRef.focus();
});

/** 渲染最小面板：保留输入文本与状态，验收焦点恢复和隐藏后状态。 */
function App() {
  return (
    <View style={{ flex: 1, flexDirection: "column", gap: 8, padding: 12 }}>
      <Text>{`P13 ${instanceId}/${generation}`}</Text>
      <Input
        ref={inputRef}
        autoFocus
        value={draft()}
        placeholder="P13 输入"
        onChange={({ value }) => draft.set(value)}
        onSubmit={({ text }) => {
          void (async () => {
            await callHost("storage.set", { key: "draft", value: text });
            await report(`submit:${text}`);
          })();
        }}
        onFocus={() => {
          void report("input.focus");
        }}
      />
      <Text>{status()}</Text>
    </View>
  );
}

void report("ready");
mount(App);
