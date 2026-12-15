// @author kongweiguang
// P25 本地第三方夹具 v1：只通过公开宿主存储方法写入 seed，不访问真实系统能力。
globalThis.runbaMain = async function (request) {
  var text = String(request.context && request.context.text ? request.context.text : "");
  var prev = await globalThis.runbaHost.call("storage.get", { key: "seed" });
  await globalThis.runbaHost.call("storage.set", { key: "seed", value: "v1" });
  return {
    kind: "text",
    text: "P25:v1:" + text + ":" + String(prev && prev.value ? prev.value : "-"),
  };
};
