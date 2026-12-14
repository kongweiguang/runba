// @author kongweiguang
// 消费者示例：只通过包名 `@runba/ui` 导入，验证 npm 包入口、exports 与真实 NSH 构建。
import { mount, signal, Text, View } from "nsh";
import {
  Button,
  List,
  Page,
  ToastHost,
  applyRunbaTheme,
  createToastController,
} from "@runba/ui";

applyRunbaTheme();

type Entry = { id: string; label: string };
const entries: Entry[] = [
  { id: "a", label: "Consumer Alpha" },
  { id: "b", label: "Consumer Beta" },
];

/** 消费者根组件：最小化使用主题、Page、List、Button 与 ToastHost。 */
function App() {
  const toasts = createToastController();
  const selected = signal<string | null>(null);
  return (
    <Page title="Runba UI 消费者" subtitle="按包名导入 @runba/ui">
      <Text testID="selected">{`selected:${selected() ?? "none"}`}</Text>
      <Button
        testID="toast-button"
        onPress={() => toasts.success("消费者提示", "来自打包后的 @runba/ui")}
      >
        <Text>显示提示</Text>
      </Button>
      <View style={{ flex: 1, height: 220 }}>
        <List
          items={entries}
          selectedKey={selected()}
          onSelectedKeyChange={(key) => selected.set(key)}
          renderItem={(entry) => (
            <View class="px-3 py-2">
              <Text class="text-sm text-foreground">{entry.label}</Text>
            </View>
          )}
        />
      </View>
      <ToastHost controller={toasts} />
    </Page>
  );
}

mount(App);
