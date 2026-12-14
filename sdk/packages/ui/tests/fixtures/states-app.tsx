// @author kongweiguang
// 列表/网格状态的夹具：覆盖加载、空态、结构化错误与重试恢复。
import { mount, signal, Text, View } from "nsh";
import { Button, List, type ErrorInput } from "@runba/ui";

type Row = { id: string; label: string };
const rows: Row[] = [
  { id: "a", label: "Alpha" },
  { id: "b", label: "Beta" },
];

/** 根组件：通过按钮在正常/错误/加载/空态之间切换并输出回调计数。 */
function App() {
  const items = signal<Row[]>(rows);
  const loading = signal(false);
  const error = signal<ErrorInput | null>(null);
  const retries = signal(0);
  const emptyActions = signal(0);
  const selected = signal<string | null>(null);

  return (
    <View style={{ flex: 1, height: 360 }}>
      <Text testID="retries">{`retries:${retries()}`}</Text>
      <Text testID="empty-actions">{`emptyActions:${emptyActions()}`}</Text>
      <Text testID="selected">{`selected:${selected() ?? "none"}`}</Text>
      <View class="flex-row flex-wrap gap-2" style={{ height: 36 }}>
        <Button testID="set-error" size="sm" onPress={() => error.set({
          title: "列表读取失败",
          message: "数据源暂不可用",
          code: "E_LIST",
          details: "隔离测试错误",
          retryLabel: "重试读取",
        })}>
          <Text>Set Error</Text>
        </Button>
        <Button testID="set-loading" size="sm" onPress={() => {
          items.set([]);
          loading.set(true);
        }}>
          <Text>Set Loading</Text>
        </Button>
        <Button testID="set-empty" size="sm" onPress={() => {
          items.set([]);
          loading.set(false);
        }}>
          <Text>Set Empty</Text>
        </Button>
        <Button testID="set-rows" size="sm" onPress={() => {
          items.set(rows);
          loading.set(false);
          error.set(null);
        }}>
          <Text>Set Rows</Text>
        </Button>
      </View>
      <View style={{ flex: 1 }}>
        <List
          testID="states-list"
          items={items()}
          loading={loading()}
          loadingLabel="列表加载中"
          error={error()}
          retryLabel="重试"
          onRetry={() => {
            retries.update((n) => n + 1);
            error.set(null);
            items.set(rows);
          }}
          emptyTitle="列表为空"
          emptyDescription="可恢复示例数据"
          emptyActionLabel="恢复"
          onEmptyAction={() => {
            emptyActions.update((n) => n + 1);
            items.set(rows);
          }}
          selectedKey={selected()}
          onSelectedKeyChange={(key) => selected.set(key)}
          renderItem={(item) => (
            <View style={{ height: 36 }} class="justify-center px-2">
              <Text class="text-sm">{item.label}</Text>
            </View>
          )}
        />
      </View>
    </View>
  );
}

mount(App);
