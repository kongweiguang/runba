// @author kongweiguang
// 网格夹具：验证二维方向键保持列、末行就近、Home/End 与激活。
import { mount, signal, Text, View } from "nsh";
import { Grid } from "@runba/ui";

const items = [
  { id: "a", label: "A" },
  { id: "b", label: "B" },
  { id: "c", label: "C" },
  { id: "d", label: "D" },
  { id: "e", label: "E" },
];

/** 根组件：固定三列五格，输出选中键与激活日志。 */
function App() {
  const selected = signal<string | null>(null);
  const activated = signal("none");
  return (
    <View style={{ flex: 1, height: 300 }}>
      <Text testID="selected">{`selected:${selected() ?? "none"}`}</Text>
      <Text testID="activated">{`activated:${activated()}`}</Text>
      <View style={{ flex: 1 }}>
        <Grid
          testID="grid"
          items={items}
          columns={3}
          gap={6}
          selectedKey={selected()}
          autoSelect
          estimatedItemSize={80}
          itemTestID={(item) => `cell-${item.id}`}
          onSelectedKeyChange={(key) => selected.set(key)}
          onActivate={(item) => activated.set(item.label)}
          renderItem={(item) => (
            <View class="items-center justify-center p-2" style={{ height: 72 }}>
              <Text class="text-sm text-foreground">{item.label}</Text>
            </View>
          )}
        />
      </View>
    </View>
  );
}

mount(App);
