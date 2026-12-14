// @author kongweiguang
// P13d 额外 UI 集回归夹具：由宿主 register_nsh_ui_set 合并的 p13/extra 必须与完整
// nsh/base 集并存，否则导入 nextTick 会在加载阶段失败。
import { mount } from "nsh";
import { append, element, insert, prop, setup } from "nsh:rt";
import { nextTick } from "p13/extra";

setup(
  null,
  null,
  null,
  null,
  "{\"id\":\"dev.runba.p13.fixture\",\"name\":\"Runba P13 Extra UI Fixture\",\"version\":\"1.0.0\",\"build\":1,\"development\":true}",
);
nextTick(() => {});

function App() {
  const root = element("view");
  prop(root, "style", { flex: 1, flexDirection: "column", padding: 12 });
  const text = element("text");
  insert(text, "extra-ui-ok");
  append(root, text);
  return root;
}

mount(App);
