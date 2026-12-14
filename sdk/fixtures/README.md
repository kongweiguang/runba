<!-- @author kongweiguang -->

# 共享协议样例

`sdk/fixtures/index.json` 是 Rust 与 TypeScript 测试共同读取的唯一清单。每个条目声明：

| 字段 | 含义 |
|---|---|
| `name` | 唯一用例名 |
| `validator` | `manifest`、`catalog`、`context`、`request`、`response`、`cancel`、`result-set`、`host-call`、`host-call-result`、`event`、`event-instance`、`catalog-manifest`、`exchange`、`cancel-exchange` |
| `file` | 相对本目录的文件；交换类用例中作为请求 |
| `valid` | 期望通过或拒绝 |
| `code` | 拒绝时至少出现的一个稳定错误码 |
| `grants` | `host-call` 的已授予权限 |
| `response` | 交换类用例的响应/取消文件 |
| `call` | `host-call-result` 的调用文件 |
| `request` | `host-call` / `host-call-result` 绑定的请求文件 |
| `manifest` | `catalog-manifest` 的包内清单文件 |
| `pluginId` / `version` | `catalog-manifest` 要查找的目录条目 |
| `instanceId` / `generation` | `event-instance` 的期望活实例和代次 |

- 当前 **278 条（78 有效、200 无效）**；同一文件可被多条用例复用（例如请求、事件和宿主调用结果）。
- 正例还会被解码为生成类型、序列化并再次严格解码，验证 serde 改名和可选字段。
- 反例尽量只触犯一条规则；确实同时触发安全与参数错误时，`code` 只要求出现在错误码集合中。
- 新增 schema 规则时同步增加正例和反例，运行 `cd sdk && npm run check && npm test` 与 `cargo test -p runba-contracts --locked`。
