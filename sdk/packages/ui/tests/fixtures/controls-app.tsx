// @author kongweiguang
// 输入与选择控件夹具：验证受控/非受控、键盘、原生选择器、复制反馈、Toast 与 Dialog。
import { mount, signal, Text, View } from "nsh";
import {
  Button,
  CheckboxField,
  CodeEditor,
  CopyButton,
  CopyField,
  Dialog,
  SearchBar,
  SegmentedControl,
  SelectField,
  SliderField,
  SwitchField,
  Tabs,
  TextArea,
  TextField,
  ToastHost,
  confirmDialog,
  createToastController,
} from "@runba/ui";

/** 根组件：集中承载控件状态，并输出可断言的文本回显。 */
function App() {
  const field = signal("abc");
  const other = signal("");
  const area = signal("第一行");
  const nav = signal("none");
  const segment = signal("enc");
  const tab = signal("one");
  const selectValue = signal<string | null>("a");
  const checked = signal(false);
  const switched = signal(false);
  const slider = signal(16);
  const copied = signal("none");
  const failure = signal("none");
  const code = signal("{\"a\": 1}");
  const dialogOpen = signal(false);
  const dialogClosed = signal(0);
  const confirmResult = signal("none");
  const toastAction = signal("none");
  const toasts = createToastController();

  /** 成功复制回调：只记录文本，不触碰系统剪贴板。 */
  const copyOk = async (text: string) => {
    copied.set(text);
  };
  /** 失败复制回调：用于验证 CopyButton 的真实错误反馈分支。 */
  const copyFail = async () => {
    failure.set("failed");
    throw new Error("simulated failure");
  };

  return (
    <View style={{ flex: 1 }} class="p-3 gap-2">
      <Text testID="field-echo">{`field:${field()}`}</Text>
      <Text testID="area-echo">{`area:${area()}`}</Text>
      <Text testID="nav-echo">{`nav:${nav()}`}</Text>
      <Text testID="segment-echo">{`segment:${segment()}`}</Text>
      <Text testID="tab-echo">{`tab:${tab()}`}</Text>
      <Text testID="select-echo">{`select:${selectValue() ?? "none"}`}</Text>
      <Text testID="check-echo">{`checked:${checked()}`}</Text>
      <Text testID="switch-echo">{`switched:${switched()}`}</Text>
      <Text testID="slider-echo">{`slider:${slider()}`}</Text>
      <Text testID="copied-echo">{`copied:${copied()}`}</Text>
      <Text testID="failure-echo">{`failure:${failure()}`}</Text>
      <Text testID="dialog-echo">{`dialogClosed:${dialogClosed()}`}</Text>
      <Text testID="confirm-echo">{`confirm:${confirmResult()}`}</Text>
      <Text testID="toast-action-echo">{`toastAction:${toastAction()}`}</Text>
      <Text testID="slider-label">{`${slider()} 位`}</Text>

      <View class="flex-row flex-wrap gap-2">
        <SearchBar
          testID="search"
          inputTestID="search-input"
          autoFocus
          onNavigate={(direction) => nav.set(direction)}
          onChange={(value) => other.set(value)}
        />
        <TextField
          label="单行"
          inputTestID="field-input"
          value={field()}
          clearable
          onChange={(value) => field.set(value)}
        />
        <TextField
          label="敏感"
          inputTestID="secret-input"
          value="secret"
          masked
          revealable
          readonly
        />
        <TextField
          label="其他"
          inputTestID="other-input"
          value={other()}
          onChange={(value) => other.set(value)}
        />
        <TextArea
          label="多行"
          inputTestID="area-input"
          value={area()}
          onChange={(value) => area.set(value)}
        />
      </View>

      <View class="flex-row flex-wrap gap-2">
        <SegmentedControl
          testID="segments"
          items={[
            { value: "enc", label: "编码" },
            { value: "dec", label: "解码" },
          ]}
          value={segment()}
          onChange={(value) => segment.set(value)}
        />
        <Tabs
          testID="tabs"
          items={[
            { value: "one", label: "一" },
            { value: "two", label: "二" },
          ]}
          value={tab()}
          onChange={(value) => tab.set(value)}
          variant="pills"
        />
        <SelectField
          testID="select"
          label="编码"
          items={[
            { value: "a", title: "UTF-8" },
            { value: "b", title: "GBK" },
            { value: "c", title: "UTF-16" },
          ]}
          value={selectValue()}
          onChange={(value) => selectValue.set(value)}
        />
      </View>

      <View class="flex-row flex-wrap gap-3">
        <CheckboxField
          testID="check"
          label="排除易混淆"
          checked={checked()}
          onChange={(value) => checked.set(value)}
        />
        <SwitchField
          testID="switch"
          label="自动复制"
          checked={switched()}
          onChange={(value) => switched.set(value)}
        />
        <SliderField
          testID="slider"
          label="长度"
          value={slider()}
          min={8}
          max={64}
          step={1}
          formatValue={(value) => `${value} 位`}
          onChange={(value) => slider.set(value)}
        />
        <Button testID="set-slider" size="sm" onPress={() => slider.set(40)}>
          <Text>Set 40</Text>
        </Button>
      </View>

      <View class="flex-row flex-wrap gap-2">
        <CopyButton testID="copy-ok" text="good" onCopy={copyOk} />
        <CopyButton testID="copy-bad" text="bad" onCopy={copyFail} />
        <CopyField testID="copy-field" value="copy-value" onCopy={copyOk} />
      </View>

      <CodeEditor
        testID="code-field"
        editorTestID="code-editor"
        label="JSON"
        value={code()}
        language="json"
        height={100}
        onChange={(value) => code.set(value)}
      />

      <View class="flex-row flex-wrap gap-2">
        <Button testID="open-dialog" onPress={() => dialogOpen.set(true)}>
          <Text>打开对话框</Text>
        </Button>
        <Button
          testID="ask-confirm"
          onPress={() => {
            void confirmDialog({
              title: "确认继续？",
              description: "仅测试原生确认框",
              confirmLabel: "确定",
              cancelLabel: "取消",
            }).then((ok) => confirmResult.set(String(ok)));
          }}
        >
          <Text>确认框</Text>
        </Button>
        <Button
          testID="show-toast"
          onPress={() =>
            toasts.show({
              title: "保存成功",
              description: "已写入隔离草稿",
              tone: "success",
              duration: 0,
              actionLabel: "撤销",
              onAction: () => toastAction.set("yes"),
            })
          }
        >
          <Text>显示提示</Text>
        </Button>
        <Button
          testID="show-auto-toast"
          onPress={() =>
            toasts.show({
              title: "自动关闭",
              tone: "info",
              duration: 300,
            })
          }
        >
          <Text>自动提示</Text>
        </Button>
      </View>

      <Dialog
        testID="demo-dialog"
        open={dialogOpen()}
        title="示例对话框"
        description="Esc 或关闭按钮可关闭"
        onClose={() => {
          if (dialogOpen()) {
            dialogOpen.set(false);
            dialogClosed.update((count) => count + 1);
          }
        }}
        footer={
          <Button variant="secondary" onPress={() => dialogOpen.set(false)}>
            <Text>取消</Text>
          </Button>
        }
      >
        <Text testID="dialog-body">对话框内容</Text>
      </Dialog>
      <ToastHost controller={toasts} placement="bottomRight" />
    </View>
  );
}

mount(App);
