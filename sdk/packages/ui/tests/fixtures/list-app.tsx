// @author kongweiguang
// 列表夹具：验证真实虚拟化、键值选择、键盘导航、激活与滚动跳转。
import { mount, signal, Text, View } from "nsh";
import type { ListRef } from "nsh";
import { Button, List } from "@runba/ui";

export type Row = { id: string; label: string };
export const manyRows: Row[] = Array.from({ length: 200 }, (_, index) => ({
  id: `id-${index + 1}`,
  label: `Item ${index + 1}`,
}));

/** 根组件：输出选中/激活/虚拟化状态，并提供跳转与替换按钮供测试驱动。 */
function App() {
  const items = signal<Row[]>(manyRows);
  const selected = signal<string | null>(null);
  const activated = signal("none");
  let listRef: ListRef | undefined;

  return (
    <View style={{ flex: 1, height: 420 }}>
      <Text testID="selected">{`selected:${selected() ?? "none"}`}</Text>
      <Text testID="activated">{`activated:${activated()}`}</Text>
      <Text testID="count">{`count:${items().length}`}</Text>
      <View class="flex-row gap-2" style={{ height: 32 }}>
        <Button
          testID="jump"
          size="sm"
          onPress={() => listRef?.scrollToIndex({ index: 199, animated: false })}
        >
          <Text>Jump</Text>
        </Button>
        <Button testID="clear" size="sm" onPress={() => items.set([])}>
          <Text>Clear</Text>
        </Button>
        <Button
          testID="restore"
          size="sm"
          onPress={() => items.set(manyRows.slice(0, 4))}
        >
          <Text>Restore</Text>
        </Button>
      </View>
      <View style={{ flex: 1 }}>
        <List
          testID="list"
          items={items()}
          selectedKey={selected()}
          autoSelect
          estimatedItemSize={40}
          listRef={(ref) => {
            listRef = ref;
          }}
          onSelectedKeyChange={(key) => selected.set(key)}
          onActivate={(item) => activated.set(item.label)}
          itemTestID={(item) => `row-${item.id}`}
          renderItem={(item, _index, state) => (
            <View style={{ height: 40 }} class="flex-row items-center justify-between px-2">
              <Text class="text-sm text-foreground">{item.label}</Text>
              <If when={state.selected}>
                <Text class="text-xs text-primary">selected</Text>
              </If>
            </View>
          )}
        />
      </View>
    </View>
  );
}

mount(App);
