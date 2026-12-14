// @author kongweiguang
// 布局与反馈夹具：Page/Detail/Form/ActionPanel/EmptyState/ErrorState/LoadingState/Button/Badge/Card/Kbd。
import { mount, signal, Text, View } from "nsh";
import { token } from "nsh";
import {
  ActionPanel,
  Badge,
  Button,
  Card,
  Detail,
  EmptyState,
  ErrorState,
  Form,
  FormField,
  Kbd,
  LoadingState,
  Page,
  TextField,
  applyRunbaTheme,
} from "@runba/ui";

applyRunbaTheme();

/** 根组件：输出所有回调计数与错误/状态，供 headless 断言真实交互。 */
function App() {
  const back = signal(0);
  const header = signal(0);
  const copied = signal("none");
  const submits = signal(0);
  const resets = signal(0);
  const field = signal("v");
  const formError = signal<string | null>(null);
  const formStatus = signal("等待提交");
  const action = signal("none");
  const emptyAction = signal(0);
  const emptySecondary = signal(0);
  const retries = signal(0);
  const secondary = signal(0);
  const busy = signal(false);

  return (
    <Page
      testID="page"
      title="布局演示"
      subtitle="页面外壳、表单与反馈"
      eyebrow="页面"
      status={`状态:${busy() ? "忙碌" : "空闲"}`}
      busy={busy()}
      onBack={() => back.update((n) => n + 1)}
      headerActions={
        <Button testID="header-action" size="sm" onPress={() => header.update((n) => n + 1)}>
          <Text>头部操作</Text>
        </Button>
      }
      footer={<Text testID="page-footer">底部操作区</Text>}
    >
      <Text testID="back-echo">{`back:${back()}`}</Text>
      <Text testID="header-echo">{`header:${header()}`}</Text>
      <Text testID="copied-echo">{`copied:${copied()}`}</Text>
      <Text testID="submit-echo">{`submits:${submits()} resets:${resets()}`}</Text>
      <Text testID="action-echo">{`action:${action()}`}</Text>
      <Text testID="empty-echo">{`empty:${emptyAction()} secondary:${emptySecondary()}`}</Text>
      <Text testID="error-echo">{`retries:${retries()} secondary:${secondary()}`}</Text>
      <Text testID="theme-echo">{`theme:${String(token("background")).toLowerCase()}`}</Text>

      <Card title="卡片标题" description="卡片说明" actions={<Badge label="徽标" tone="success" />}>
        <Kbd label="Enter" />
        <View class="flex-row gap-2">
          <Button
            testID="busy-btn"
            size="sm"
            variant="outline"
            loading={busy()}
            onPress={() => busy.set(!busy())}
          >
            <Text>{busy() ? "停止" : "忙碌"}</Text>
          </Button>
        </View>
      </Card>

      <Form
        testID="form"
        title="表单标题"
        description="表单说明"
        onSubmit={() => {
          submits.update((n) => n + 1);
          formStatus.set("已提交");
        }}
        onReset={() => {
          resets.update((n) => n + 1);
          field.set("v");
          formStatus.set("已重置");
        }}
        submitLabel="保存"
        resetLabel="重置"
        error={formError()}
        status={formStatus()}
      >
        <FormField label="必填字段" hint="输入提示" error={formError() ?? undefined} required>
          <TextField
            inputTestID="form-input"
            value={field()}
            onChange={(value) => field.set(value)}
          />
        </FormField>
        <View class="flex-row gap-2">
          <Button testID="form-error-btn" size="sm" onPress={() => formError.set("字段不合法")}>
            <Text>设置错误</Text>
          </Button>
          <Button testID="form-clear-btn" size="sm" onPress={() => formError.set(null)}>
            <Text>清除错误</Text>
          </Button>
        </View>
      </Form>

      <Detail
        title="详情标题"
        description="详情说明"
        items={[
          { id: "id", label: "ID", value: "runba.demo", mono: true, copyable: true },
          { id: "empty", label: "空值", value: "" },
        ]}
        onCopy={(text) => copied.set(text)}
      />

      <Detail title="空详情" items={[]} emptyTitle="没有可显示的详情" emptyDescription="选择条目查看" />

      <ActionPanel
        title="操作面板"
        actions={[
          { id: "primary", label: "主操作", kind: "primary" },
          { id: "danger", label: "删除", kind: "danger" },
          { id: "busy", label: "处理中", kind: "secondary", busy: true },
          { id: "disabled", label: "不可用", kind: "outline", disabled: true },
        ]}
        onAction={(item) => action.set(item.id)}
      />

      <EmptyState
        title="暂无历史"
        description="生成后会显示在这里"
        actionLabel="生成"
        onAction={() => emptyAction.update((n) => n + 1)}
        secondaryLabel="了解"
        onSecondary={() => emptySecondary.update((n) => n + 1)}
      />

      <ErrorState
        title="读取失败"
        message="无法解析文件"
        code="E_PARSE"
        details="第 2 行：缺少右括号"
        retryLabel="再试一次"
        onRetry={() => retries.update((n) => n + 1)}
        secondaryLabel="重新加载"
        onSecondary={() => secondary.update((n) => n + 1)}
      />

      <LoadingState label="处理中…" />
    </Page>
  );
}

mount(App);
