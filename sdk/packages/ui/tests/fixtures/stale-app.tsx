// @author kongweiguang
// 选中项消失夹具：验证列表数据刷新后清空选择，回车不会误启动其他条目。
import { mount, signal, Text, View } from "nsh";
import { Button, List } from "@runba/ui";

type Row = { id: string; label: string };
const rows: Row[] = [
  { id: "a", label: "Alpha" },
  { id: "b", label: "Beta" },
];

/** 根组件：通过按钮删除当前选中项，并输出选择/激活事件。 */
function App() {
  const items = signal<Row[]>(rows);
  const selected = signal<string | null>("a");
  const activated = signal("none");
  return (
    <View style={{ flex: 1, height: 240 }}>
      <Text testID="selected">{`selected:${selected() ?? "none"}`}</Text>
      <Text testID="activated">{`activated:${activated()}`}</Text>
      <Button
        testID="remove"
        onPress={() => items.set(items().filter((item) => item.id !== "a"))}
      >
        <Text>Remove Alpha</Text>
      </Button>
      <View style={{ flex: 1 }}>
        <List
          testID="list"
          items={items()}
          selectedKey={selected()}
          keyboard
          estimatedItemSize={40}
          onSelectedKeyChange={(key) => selected.set(key)}
          onActivate={(item) => activated.set(item.label)}
          itemTestID={(item) => `row-${item.id}`}
          renderItem={(item) => (
            <View style={{ height: 40 }} class="justify-center px-2">
              <Text class="text-sm">{item.label}</Text>
            </View>
          )}
        />
      </View>
    </View>
  );
}

mount(App);
