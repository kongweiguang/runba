// @author kongweiguang
// P25 本地第三方夹具 v2：不覆盖 seed，仅追加 last，用于验证升级保留旧数据。
globalThis.runbaMain = async function (request) {
  var text = String(request.context && request.context.text ? request.context.text : "");
  var prev = await globalThis.runbaHost.call("storage.get", { key: "seed" });
  await globalThis.runbaHost.call("storage.set", { key: "last", value: text });
  return {
    kind: "text",
    text: "P25:v2:" + String(prev && prev.value ? prev.value : "-") + ":" + text,
  };
};
