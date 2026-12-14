// @author kongweiguang
// 最小 NSH 插件模板：由真实 nsh build 把 App.tsx 与 SDK/UI 依赖编译为 dist/main.js 纯 JS。

import { createSDK } from "@runba/sdk/nsh";
import { mount, signal } from "nsh";
import {
  Button,
  Page,
  TextField,
  ToastHost,
  applyRunbaTheme,
  createToastController,
} from "@runba/ui";

const sdk = createSDK({ permissions: ["storage", "clipboard.write"] });
applyRunbaTheme();
const draft = signal("");
const status = signal("就绪");
const toasts = createToastController();

/** 校验输入后保存到隔离存储并写入剪贴板；失败由 SDK 转为稳定错误码。 */
async function saveAndCopy() {
  const text = draft();
  if (text.trim() === "") {
    status.set("请输入内容");
    return;
  }
  await sdk.host.storage.set("draft", text);
  await sdk.host.clipboard.writeText(text, { sensitive: false });
  status.set(`已保存并复制 ${Array.from(text).length} 字`);
  toasts.success("已保存并复制");
}

/** 渲染最小面板：输入框、保存复制按钮与状态提示。 */
function App() {
  return (
    <Page title="__PLUGIN_NAME__" subtitle="__PLUGIN_DESCRIPTION__" status={status()}>
      <TextField
        label="内容"
        hint="输入后按回车或点击按钮"
        value={draft()}
        placeholder="输入内容…"
        onChange={(value) => draft.set(value)}
        onSubmit={() => void saveAndCopy()}
      />
      <Button label="保存并复制" onPress={() => void saveAndCopy()} />
      <ToastHost controller={toasts} />
    </Page>
  );
}

mount(App);
