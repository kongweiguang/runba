<!-- @author kongweiguang -->

# Runba 协议与 SDK 契约

`sdk/` 是 Runba 插件协议 v1 的单一来源和开发入口：JSON Schema、权限/宿主方法目录、Rust/TypeScript 生成类型、两个运行时校验器、共享正反例和测试。协议边界与变更策略见[契约 v1](../docs/契约v1.md)。

**状态**：P03 实现已落盘，待主控从冻结状态复跑验收；运行时、安装事务和签名不在本目录实现。

## 目录

| 路径 | 职责 |
|---|---|
| `schema/v1/runba.schema.json` | 唯一结构来源（JSON Schema 2020-12，内部 `$defs` 引用） |
| `data/v1/permissions.json` | 权限授予时机、执行位置和说明 |
| `data/v1/host-methods.json` | 宿主方法、权限、参数与结果字段 |
| `src/validate/` | 手写语义校验（跨字段、权限、排序、关联） |
| `src/schema-validate.ts` | 直接解释嵌入 schema 的结构校验器 |
| `src/generated/` | 生成文件，禁止手改 |
| `fixtures/` | 278 条共享样例，Rust 与 TS 都读取 |
| `scripts/generate.mjs` | 确定性生成与 `--check` 漂移检查 |
| `test/` | 样例、规则、宿主调用和编译期类型测试 |

## 安装与复跑

需要 Node 24、npm 11 和项目 Rust 工具链（生成器调用 `rustfmt`）。

```powershell
cd C:\kong\personal-projects\runba\code\runba\sdk
npm ci
npm run check       # 重新生成到内存，与磁盘逐字节比较
npm run typecheck
npm test
npm run build       # 输出 dist/，不提交
npm run verify      # 以上四项
```

Rust 侧：

```powershell
cd C:\kong\personal-projects\runba\code\runba
cargo test -p runba-contracts --locked
cargo clippy -p runba-contracts --all-targets --locked -- -D warnings
```

修改 `schema/` 或 `data/` 后必须运行 `npm run generate`，再提交生成文件和样例变更；`npm run check` 失败表示类型或目录已漂移。

## TypeScript 用法

```ts
import {
  validateManifest,
  validateRequest,
  validateHostCallForRequest,
  validateExchange,
  validateHostCallResultForRequest,
  validateEvent,
  validateEventForInstance,
  validateCatalogVersionManifest,
} from "@runba/contracts";

const manifest = validateManifest(JSON.parse(text));
if (!manifest.ok) {
  for (const issue of manifest.issues) {
    console.error(issue.code, issue.path, issue.message);
  }
} else {
  // manifest.value 是生成类型 Manifest
}

const request = validateRequest(JSON.parse(requestText));
if (request.ok) {
  const call = validateHostCallForRequest(JSON.parse(callText), request.value, ["storage"]);
}
// validateResponse / validateRequest 之后再 validateExchange(request, response)
// 事件用 validateEvent / validateEventForInstance；目录版本与包清单用 validateCatalogVersionManifest。
```

- `validateManifest` 等函数接收 `unknown`，结构校验与语义校验都通过才返回 `value`；不要用 `as Manifest` 跳过它们。
- 请求与回执必须成对：`validateExchange(request, response)`、`validateCancelExchange(request, cancel)`；宿主调用用 `validateHostCallForRequest(call, request, grants)` 和 `validateHostCallResultForRequest(call, result, request)` 绑定活请求。
- `context.current` 只返回请求冻结的上下文；结果核验会拒绝与请求上下文不同的值。`HostCall`/`HostCallResult` 都要求 `requestId`，并与实例/代次一致。
- 文件内容走句柄：`files.readText`/`readBytes` 读取，`files.writeText`/`writeBytes` 写入；图片通过 `clipboard.writeImage` 由宿主读取受控句柄。没有路径参数。
- `validateHostCall` 的第二个参数是已授予权限（`string[]`）；未授予的 `network`/`command.invoke` 会返回 `permission-denied`。
- 主题/剪贴板变更用 `validateEvent`；活实例核对用 `validateEventForInstance(event, instanceId, generation)`。事件只带订阅 ID 和最小载荷，不提供完整历史。
- 市场消费方用 `validateCatalogVersionManifest(plugin, version, manifest)` 核对目录与包内清单的 ID、版本、API、运行时、宿主下限、平台和权限。

## Rust 用法

```rust
use runba_contracts::{decode_manifest, decode_host_call, decode_request, validate_host_call_for_request};

let manifest = decode_manifest(bytes)?;             // 解析 + 结构 + 语义
let call = decode_host_call(bytes)?;
let request = decode_request(request_bytes)?;
validate_host_call_for_request(&call, &request, &grants)?; // grants: &[Permission]
```

`decode_*` 在返回生成类型前执行同一份 schema 和语义规则；`validate_*` 适合已经持有类型的宿主代码。错误是 `ValidationError`，`codes()` 返回稳定错误码集合，`issues()` 给出路径和说明。

## 生成与约束

- 生成器只支持受控 JSON Schema 子集；未识别关键字、内联 `pattern`、非判别式 `oneOf` 会直接失败，避免规则被静默忽略。
- 生成文件不含时间戳；Rust 文件经 `rustfmt` 格式化，因此 `npm run check` 同时覆盖生成和格式化漂移。
- 摘要常量覆盖 schema 与两份数据目录；Rust 测试核对嵌入内容，TS 测试核对源文件，Node `--check` 核对全部生成文件。
- 正例还会解码为生成类型、序列化回 JSON、再次严格解码；这能捕获 serde 改名和可选字段丢失。
- 共享样例索引是 `fixtures/index.json`；新增规则时同时加正例/反例和期望错误码，两侧测试会自动对齐。

## 版本与变更

v1 的 `schemaVersion`/`apiVersion` 固定为 `1`。除 `host-call` 参数/结果两个有上限的开放对象外，对象关闭未知字段，因此新增字段、改枚举、放宽权限或方法集合都需要新的协议版本或并行支持；不要在 v1 内悄悄扩展。细节见[契约 v1 第十四节](../docs/契约v1.md#十四变更策略与未决项)。
