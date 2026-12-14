// @author kongweiguang
// @runba/ui 示例画廊：同一页面真实挂载全部公开组件，供 nsh build 编译验证与插件作者查阅组合方式。
import { mount, signal, Text, View } from "nsh";
import {
  ActionPanel,
  Badge,
  Button,
  Card,
  CheckboxField,
  CodeEditor,
  CopyButton,
  CopyField,
  Detail,
  Dialog,
  DropZone,
  EmptyState,
  ErrorState,
  Form,
  FormField,
  Grid,
  HighlightText,
  Image,
  Kbd,
  List,
  LoadingState,
  Markdown,
  Page,
  SearchBar,
  SegmentedControl,
  SelectField,
  SliderField,
  SwitchField,
  Table,
  Tabs,
  TextArea,
  TextField,
  ToastHost,
  TreeView,
  applyRunbaTheme,
  confirmDialog,
  createToastController,
} from "@runba/ui";

applyRunbaTheme();

type DemoItem = { id: string; title: string; hint: string };

const demoItems: DemoItem[] = [
  { id: "format", title: "格式化 JSON", hint: "保留键顺序，2 空格缩进" },
  { id: "minify", title: "压缩 JSON", hint: "移除空白，便于传输" },
  { id: "validate", title: "校验 JSON", hint: "定位行列与错误原因" },
  { id: "escape", title: "转义字符串", hint: "生成可嵌入的 JSON 字符串" },
];

const gridItems = ["计算稿纸", "编码小助手", "随机密码", "JSON 编辑器", "二维码工具", "剪贴板历史"];

const tableRows = [
  { id: "r1", name: "JSON 编辑器", runtime: "nsh", version: "1.0.0", status: "已启用" },
  { id: "r2", name: "计算稿纸", runtime: "script", version: "1.2.0", status: "已启用" },
  { id: "r3", name: "剪贴板历史", runtime: "nsh", version: "0.9.1", status: "未授权" },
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

/** 画廊根组件：只演示组件组合与本地状态，不触碰真实剪贴板、网络或正式数据。 */
function App() {
  const toasts = createToastController();
  const status = signal("就绪");
  const search = signal("");
  const selectedItem = signal<string | null>("format");
  const fieldValue = signal("{\"a\":1}");
  const areaValue = signal("第一行\n第二行");
  const selectValue = signal<string | null>("utf8");
  const segment = signal("encode");
  const tab = signal("preview");
  const checked = signal(true);
  const switched = signal(false);
  const slider = signal(32);
  const code = signal("{\n  \"name\": \"Runba\",\n  \"enabled\": true\n}");
  const dialogOpen = signal(false);
  const dropped = signal("尚未拖入内容");

  /** 画廊里的复制回调只更新本地反馈；真实插件应调用 @runba/sdk 的 clipboard.writeText。 */
  const copyDemo = (text: string) => {
    status.set(`已请求复制 ${text.length} 个字符`);
  };

  return (
    <Page
      title="Runba UI 组件库"
      subtitle="@runba/ui v1.0.0 · 真实 NSH 0.9 TSX 组件画廊"
      eyebrow="P14u 公开 UI SDK"
      status={status()}
      headerActions={<Badge label="NSH 0.9" tone="primary" />}
      footer={
        <View class="flex-row items-center justify-between gap-2">
          <Text class="text-xs text-muted-foreground">Tab 切换焦点，方向键在列表/网格/表单中移动</Text>
          <Kbd label="Esc" />
        </View>
      }
    >
      <Card title="搜索与输入" description="原生 Input 包装：受控/非受控、错误提示、自动增高与代码编辑器">
        <SearchBar
          testID="gallery-search"
          value={search()}
          placeholder="搜索工具或命令…"
          onChange={(value) => search.set(value)}
          onNavigate={(direction) => status.set(`导航：${direction}`)}
          onSubmit={(value) => status.set(`提交搜索：${value}`)}
        />
        <HighlightText
          text="Kerminal 控制面板 开机启动"
          ranges={[
            { start: 0, end: 1 },
            { start: 9, end: 10 },
          ]}
          numberOfLines={1}
          class="text-sm text-foreground"
        />
        <FormField label="JSON 文本" hint="支持粘贴与中文输入" required>
          <TextField
            testID="gallery-field"
            value={fieldValue()}
            clearable
            monospace
            onChange={(value) => fieldValue.set(value)}
            error={fieldValue().length > 80 ? "文本超过 80 字符" : undefined}
          />
        </FormField>
        <TextField
          label="敏感内容"
          value="runba-secret-demo"
          masked
          revealable
          readonly
          monospace
        />
        <TextArea
          label="多行输入"
          value={areaValue()}
          placeholder="输入多行表达式…"
          onChange={(value) => areaValue.set(value)}
        />
        <CodeEditor
          label="代码编辑器"
          value={code()}
          language="json"
          height={160}
          onChange={(value) => code.set(value)}
        />
      </Card>

      <Card title="选择与表单" description="复用 nsh/base 的 Tabs、Select、Checkbox、Switch 与 Slider">
        <SegmentedControl
          items={[
            { value: "encode", label: "编码" },
            { value: "decode", label: "解码" },
          ]}
          value={segment()}
          onChange={(value) => segment.set(value)}
        />
        <Tabs
          items={[
            { value: "preview", label: "预览" },
            { value: "history", label: "历史", badge: "3" },
            { value: "settings", label: "设置" },
          ]}
          value={tab()}
          onChange={(value) => tab.set(value)}
          variant="pills"
        />
        <SelectField
          testID="gallery-select"
          label="字符编码"
          items={[
            { value: "utf8", title: "UTF-8" },
            { value: "gbk", title: "GBK" },
            { value: "utf16", title: "UTF-16" },
          ]}
          value={selectValue()}
          searchable
          onChange={(value) => selectValue.set(value)}
        />
        <View class="flex-row flex-wrap gap-4">
          <CheckboxField
            testID="gallery-checkbox"
            label="排除易混淆字符"
            description="0/O、1/l/I"
            checked={checked()}
            onChange={(value) => checked.set(value)}
          />
          <SwitchField
            testID="gallery-switch"
            label="自动复制结果"
            description="生成后立即复制"
            checked={switched()}
            onChange={(value) => switched.set(value)}
          />
        </View>
        <SliderField
          testID="gallery-slider"
          label="密码长度"
          description="8 到 64 位"
          value={slider()}
          min={8}
          max={64}
          step={1}
          formatValue={(value) => `${value} 位`}
          onChange={(value) => slider.set(value)}
        />
      </Card>

      <Card title="布局与详情" description="Page 内嵌 Card、Detail、Form 与 ActionPanel">
        <Detail
          title="插件信息"
          description="只读键值详情，复制由插件回调提供"
          items={[
            { id: "id", label: "插件 ID", value: "runba.json-editor", mono: true, copyable: true },
            { id: "runtime", label: "运行时", value: "nsh", copyable: true },
            { id: "path", label: "隔离数据目录", value: "data/plugins/runba.json-editor", mono: true },
            { id: "muted", label: "诊断", value: "无错误", muted: true },
          ]}
          onCopy={copyDemo}
        />
        <Form
          title="生成设置"
          description="表单只负责布局与提交状态"
          onSubmit={() => toasts.success("设置已应用")}
          onReset={() => {
            checked.set(true);
            switched.set(false);
            slider.set(32);
            status.set("设置已重置");
          }}
          submitLabel="应用设置"
          status={`当前：${checked() ? "排除易混淆" : "保留全部"} · ${switched() ? "自动复制" : "手动复制"} · ${slider()} 位`}
        >
          <TextField label="输出文件名" defaultValue="password.txt" placeholder="文件名" />
        </Form>
        <ActionPanel
          title="主操作"
          description="按钮忙碌与禁用由动作项控制"
          actions={[
            { id: "primary", label: "生成并复制", kind: "primary", shortcut: "Enter" },
            { id: "dialog", label: "打开对话框", kind: "secondary" },
            { id: "toast", label: "显示提示", kind: "ghost" },
            { id: "disabled", label: "不可用", kind: "outline", disabled: true },
          ]}
          onAction={(action) => {
            if (action.id === "dialog") {
              dialogOpen.set(true);
            } else if (action.id === "toast") {
              toasts.info("已刷新", "这是 ToastHost 的真实提示");
            } else if (action.id === "primary") {
              toasts.success("已生成", "示例未触碰系统剪贴板");
            }
          }}
        />
      </Card>

      <Card title="虚拟列表与网格" description="NSH 原生 List 回收单元，键盘上下与 Enter 激活">
        <View style={{ height: 220 }} class="flex-col">
          <List
            testID="gallery-list"
            items={demoItems}
            selectedKey={selectedItem()}
            autoSelect
            estimatedItemSize={56}
            itemTestID={(item) => `gallery-item-${item.id}`}
            onSelectedKeyChange={(key) => {
              selectedItem.set(key);
              status.set(`已选中：${key ?? "无"}`);
            }}
            onActivate={(item) => toasts.info(`执行：${item.title}`, item.hint)}
            renderItem={(item) => (
              <View class="flex-row items-center justify-between gap-2 px-3 py-2">
                <View class="flex-1 gap-0.5">
                  <Text class="text-sm text-foreground">{item.title}</Text>
                  <Text class="text-xs text-muted-foreground">{item.hint}</Text>
                </View>
                <If when={selectedItem() === item.id}>
                  <Badge label="已选中" tone="primary" />
                </If>
              </View>
            )}
          />
        </View>
        <Grid
          testID="gallery-grid"
          items={gridItems}
          columns={3}
          estimatedItemSize={88}
          keyboard={false}
          renderItem={(name) => (
            <View class="items-center justify-center gap-1 p-3">
              <View class="size-8 items-center justify-center rounded-(--radius) bg-primary/10">
                <Text class="text-xs text-primary">{name.slice(0, 1)}</Text>
              </View>
              <Text class="text-center text-xs text-foreground" style={{ numberOfLines: 2 }}>
                {name}
              </Text>
            </View>
          )}
        />
      </Card>

      <Card title="表格、树与媒体" description="DataTable 虚拟化表格、Tree 树、Image、Markdown 与拖放区">
        <View style={{ height: 190 }} class="flex-col">
          <Table
            testID="gallery-table"
            rows={tableRows}
            columns={[
              { key: "name", title: "名称", grow: 2 },
              { key: "runtime", title: "运行时", width: 90 },
              { key: "version", title: "版本", width: 80 },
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
            dense
            striped
            onActivate={(row) => status.set(`打开表格行：${row.name}`)}
          />
        </View>
        <View style={{ height: 150 }} class="flex-col">
          <TreeView
            testID="gallery-tree"
            items={treeItems}
            defaultExpanded={["root"]}
            onSelectedChange={(id) => status.set(`树选中：${id}`)}
          />
        </View>
        <View class="flex-row flex-wrap gap-3">
          <Image
            alt="二维码预览占位"
            width={120}
            height={120}
            fit="contain"
            radius="md"
          />
          <View class="flex-1 gap-2">
            <Markdown
              markdown={"### Markdown 预览\n\n- 支持 **加粗**、`行内代码` 与表格\n- 链接默认只回报，不直接打开\n"}
            />
            <View class="flex-row flex-wrap gap-2">
              <CopyButton text={'{"a":1}'} onCopy={copyDemo} label="复制结果" />
              <Button
                variant="secondary"
                onPress={() => {
                  void confirmDialog({ title: "确认清理？", description: "示例不会删除真实数据", destructive: true }).then(
                    (ok) => status.set(ok ? "已确认" : "已取消"),
                  );
                }}
              >
                <Text>原生确认框</Text>
              </Button>
            </View>
          </View>
        </View>
        <CopyField
          label="复制字段"
          value={fieldValue()}
          multiline
          mono
          onCopy={copyDemo}
          copyLabel="复制字段"
          hint="只读原生 Input，可选中部分内容"
        />
        <DropZone
          testID="gallery-dropzone"
          title="拖入 JSON 或图片"
          description="真实拖放事件交给插件处理文件句柄"
          acceptHint=".json .png .jpg"
          onDrop={(payload) => {
            dropped.set(
              `收到 ${payload.uris.length} 个文件、${payload.links.length} 个链接、${payload.files.length} 个文件对象`,
            );
          }}
          actionLabel="选择文件"
          onAction={() => status.set("真实插件应调用受控 files.pick / picker")}
        />
        <Text class="text-xs text-muted-foreground">{dropped()}</Text>
      </Card>

      <Card title="状态与反馈" description="空态、错误重试、加载、对话框与 Toast">
        <View class="flex-row flex-wrap gap-3">
          <EmptyState
            compact
            class="flex-1"
            icon="◇"
            title="暂无历史"
            description="生成结果后会出现在这里"
            actionLabel="生成"
            onAction={() => toasts.info("已触发生成")}
          />
          <ErrorState
            compact
            class="flex-1"
            title="读取失败"
            message="无法解析当前输入"
            code="E_PARSE"
            details="第 3 行第 12 列：缺少逗号"
            onRetry={() => toasts.warning("已重试", "示例仍为错误态")}
            secondaryLabel="重新加载"
            onSecondary={() => status.set("请求重新加载")}
          />
        </View>
        <LoadingState compact label="正在计算…" />
        <View class="flex-row items-center gap-2">
          <Kbd label="Enter" />
          <Text class="text-xs text-muted-foreground">执行主操作</Text>
          <Kbd label="Ctrl/⌘ + K" />
          <Text class="text-xs text-muted-foreground">打开操作菜单</Text>
        </View>
      </Card>

      <Dialog
        open={dialogOpen()}
        title="示例对话框"
        description="Esc 或点击遮罩关闭，焦点由 nsh/base Dialog 管理"
        onClose={() => dialogOpen.set(false)}
        footer={
          <>
            <Button variant="secondary" onPress={() => dialogOpen.set(false)}>
              <Text>取消</Text>
            </Button>
            <Button
              variant="primary"
              onPress={() => {
                dialogOpen.set(false);
                toasts.success("已确认");
              }}
            >
              <Text>确定</Text>
            </Button>
          </>
        }
      >
        <Text class="text-sm text-foreground">
          插件可把 JSON 导入预览、权限说明或破坏性操作确认放进这里。
        </Text>
      </Dialog>
      <ToastHost controller={toasts} placement="bottomRight" limit={3} />
    </Page>
  );
}

mount(App);
