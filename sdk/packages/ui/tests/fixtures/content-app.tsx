// @author kongweiguang
// 内容组件夹具：表格、树、Markdown、图片失败重试、拖放区与命中高亮。
import { mount, signal, Text, View } from "nsh";
import {
  Badge,
  Button,
  DropZone,
  HighlightText,
  Image,
  LoadingState,
  Markdown,
  Table,
  TreeView,
} from "@runba/ui";

type Row = { id: string; name: string; runtime: string; status: string };
const rows: Row[] = [
  { id: "r1", name: "JSON 编辑器", runtime: "nsh", status: "已启用" },
  { id: "r2", name: "计算稿纸", runtime: "script", status: "已启用" },
  { id: "r3", name: "剪贴板历史", runtime: "nsh", status: "未授权" },
];

const treeItems = [
  {
    id: "root",
    label: "result",
    children: [
      { id: "root/a", label: "\"ok\": true" },
      { id: "root/b", label: "\"count\": 3" },
    ],
  },
];

/** 根组件：集中驱动内容组件状态与回调回显。 */
function App() {
  const tableKey = signal<string | null>(null);
  const tableSelected = signal("none");
  const tableActivated = signal("none");
  const tableError = signal<string | null>(null);
  const tableRetries = signal(0);
  const treeSelected = signal("none");
  const treeExpanded = signal<string[]>(["root"]);
  const link = signal("none");
  const imageErrors = signal(0);
  const drop = signal("none");
  const dropAction = signal(0);

  return (
    <View style={{ flex: 1, height: 1100 }} class="p-3 gap-2">
      <Text testID="table-selected">{`tableSelected:${tableSelected()}`}</Text>
      <Text testID="table-activated">{`tableActivated:${tableActivated()}`}</Text>
      <Text testID="table-error-echo">{`tableError:${tableError() ?? "none"}`}</Text>
      <Text testID="table-retries">{`tableRetries:${tableRetries()}`}</Text>
      <Text testID="tree-selected">{`treeSelected:${treeSelected()}`}</Text>
      <Text testID="tree-expanded">{`treeExpanded:${treeExpanded().join(",")}`}</Text>
      <Text testID="link-echo">{`link:${link()}`}</Text>
      <Text testID="image-errors">{`imageErrors:${imageErrors()}`}</Text>
      <Text testID="drop-echo">{`drop:${drop()}`}</Text>
      <Text testID="drop-action">{`dropAction:${dropAction()}`}</Text>

      <View class="flex-row gap-2">
        <Button
          testID="table-error-btn"
          size="sm"
          onPress={() => tableError.set("表格读取失败")}
        >
          <Text>Set Table Error</Text>
        </Button>
        <Button
          testID="table-clear-error"
          size="sm"
          onPress={() => tableError.set(null)}
        >
          <Text>Clear Table Error</Text>
        </Button>
      </View>

      <View style={{ height: 180 }}>
        <Table
          testID="table"
          rows={rows}
          columns={[
            { key: "name", title: "名称", grow: 2 },
            { key: "runtime", title: "运行时", width: 90 },
            {
              key: "status",
              title: "状态",
              width: 100,
              render: (row) => (
                <Badge
                  label={row.status}
                  tone={row.status === "已启用" ? "success" : "warning"}
                />
              ),
            },
          ]}
          rowKey={(row) => row.id}
          selectedKey={tableKey()}
          error={tableError()}
          onRetry={() => {
            tableRetries.update((n) => n + 1);
            tableError.set(null);
          }}
          onSelectedKeyChange={(key) => {
            tableKey.set(key);
            tableSelected.set(key ?? "none");
          }}
          onActivate={(row) => tableActivated.set(`${row.id}:${row.name}`)}
          dense
          striped
        />
      </View>

      <HighlightText
        testID="highlight"
        text="Kerminal 控制面板"
        ranges={[
          { start: 0, end: 1 },
          { start: 9, end: 10 },
        ]}
      />

      <View style={{ height: 160 }}>
        <TreeView
          testID="tree"
          items={treeItems}
          expanded={treeExpanded()}
          onExpandedChange={(expanded) => treeExpanded.set(expanded)}
          onSelectedChange={(selected) => treeSelected.set(selected)}
          onAction={(id) => treeSelected.set(`action:${id}`)}
        />
      </View>

      <Markdown
        testID="markdown"
        markdown={"### Markdown 标题\n\n正文含 **加粗** 与 [帮助链接](https://example.com/help)"}
        onLinkPress={(url) => link.set(url)}
      />

      <View class="flex-row gap-3">
        <Image testID="image-placeholder" alt="未提供图片" width={100} height={100} />
        <Image
          testID="image-broken"
          src="https://example.com/missing.png"
          alt="无法加载的图片"
          width={100}
          height={100}
          onError={() => imageErrors.update((n) => n + 1)}
        />
      </View>

      <View class="flex-row flex-wrap gap-2">
        <DropZone
          testID="dropzone"
          title="拖入文件"
          description="或点击选择"
          actionLabel="选择文件"
          onAction={() => dropAction.update((n) => n + 1)}
          onDrop={(payload) =>
            drop.set(
              `u${payload.uris.length}:l${payload.links.length}:f${payload.files.length}`,
            )
          }
        />
        <LoadingState testID="loading" compact label="加载内容中" />
      </View>
    </View>
  );
}

mount(App);
