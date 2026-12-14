// @author kongweiguang
// P13d 回归夹具：显式导入并渲染 nsh/base 的 Toast/ToastStack/Select/Editor 完整组件导出。
import { mount, Text, View } from "nsh";
import { Editor, Select, Toast, ToastStack } from "nsh/base";

/** 最小界面：挂载完整 nsh/base 组件即可证明宿主 UI 集注册包含非 core 部分。 */
function App() {
  return (
    <View style={{ flex: 1, flexDirection: "column", gap: 8, padding: 12 }}>
      <Text>base-ui-ok</Text>
      <Select items={[{ value: "a", label: "A" }]} defaultValue="a" />
      <Editor defaultValue="hello" />
      <ToastStack>
        <Toast>
          <Text>base-toast</Text>
        </Toast>
      </ToastStack>
    </View>
  );
}

mount(App);
