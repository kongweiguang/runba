<!-- @author kongweiguang -->

# P24k/P24k2 正式市场构建信任、隔离测试来源与目录缓存恢复

2026-12-15 · [主仓入口](../README.md) · [实施计划](../../../docs/实施计划.md) · [实施进度](../../../docs/实施进度.md) · [P03 契约 v1](契约v1.md) · [P16 插件中心](P16.md) · [P15 签名契约](../../runba-market/docs/signature.md)

本文件记录 P24k–P24k4 落地正式构建期信任配置、显式隔离快照测试来源、纯离线本地传输、版本化目录缓存恢复、持久隔离来源身份与清除数据二次确认的实现、接口契约、验证证据和未覆盖范围。P24k4 仅写入主仓 `crates/plugin-center/`（未改 `production_config.rs`）、`crates/plugin-manager` 来源记录与重解析点必要代码及本文档；未编辑根清单、`Cargo.lock`、共享文档或其他仓库，未提交、推送、发布、提权、使用真实桌面或用户数据，也未触碰 `target/soak`。

## 一、正式市场构建期信任契约

### 1. 编译期三项配置

正式市场只接受以下三个**编译期**环境变量，由 `build.rs` 读取并校验，通过后生成 `OUT_DIR/production_market.rs` 常量嵌入库。三者必须同时配置或同时留空：

| 变量 | 含义与校验 |
|---|---|
| `RUNBA_MARKET_URL` | 正式市场 HTTPS 基础地址；不得带凭据、查询串或片段；禁止测试/保留/本地主机（`.test`、`.invalid`、`.example`、`example.com/net/org`、`localhost`、回环/私有/链路本地 IP）；最大 2048 字符 |
| `RUNBA_MARKET_PUBLIC_KEY` | Minisign 兼容 Ed25519 公钥文本（两行 `.pub` 或单行裸 Base64 块）；按 P03m 严格解析并核对 key id；**拒绝 `packaging/test-key-fingerprints.txt` 中全部公开测试公钥** |
| `RUNBA_MARKET_PUBLIC_KEY_SHA256` | **独立受保护发布渠道**显式提供的公钥指纹固定值，64 位十六进制；必须与 `RUNBA_MARKET_PUBLIC_KEY` 实际公钥材料一致 |

规则：

- 三项都缺失或都为空白：允许构建，正式配置明确为未配置，不能依赖随包测试公钥或运行时输入冒充正式配置。
- 只设置其中任意一部分（包括旧的两项配置而缺少独立指纹固定值）：`build.rs` 直接失败，退出非零。
- 已知测试公钥（即使同时提供了匹配的指纹固定值）、测试源域名、非 HTTPS、非法公钥、指纹格式错误或指纹不一致：`build.rs` 直接失败。
- `build.rs` 输出 `cargo:rerun-if-env-changed` 覆盖三个变量及 `cargo:rerun-if-changed=src/production_config.rs`，配置变化会重新生成常量。
- 库运行时只读编译期常量，**不读取同名运行时环境变量**；目录响应、缓存文件、界面输入、随包公钥或隔离快照公钥都不能补充或自证正式信任。

### 2. 公钥指纹口径

```
public_key_fingerprint_sha256 =
  lowercase_hex(SHA-256(Minisign public key block 中最后 32 字节 Ed25519 原始公钥))
```

- 不包含 `untrusted comment`，不包含 `Ed` 算法标签和 8 字节 key id，也不使用仅 8 字节的 key id 代替完整指纹。
- 构建期使用内嵌的固定单块 SHA-256 压缩校验 32 字节公钥材料，避免为构建脚本新增哈希依赖而改动根锁；结果由单元测试中的多条公开指纹向量核对。
- 公开测试公钥拒绝清单唯一来源为 P24u2 `packaging/test-key-fingerprints.txt`（`include_str!` 编译嵌入；清单格式非法/为空则失败关闭），不再在 plugin-center 硬编码第二份名单。清单包含插件中心/官方验收种子 16、插件管理器种子 11/12/21/31、市场签名公开向量 A/B/C、更新测试种子 `0x11/0x22/0x24/0x25/0x41/0x42/0x43` 及公开材料夹具；所有行均被拒绝。
- `build.rs` 增加 `cargo:rerun-if-changed=../../packaging/test-key-fingerprints.txt`，清单更新会触发重新校验。
- 正向夹具为 `crates/plugin-center/tests/fixtures/formal-config-public-only.pub` 与同名 `.sha256`：仅含一个生成后已丢弃私钥的公钥材料与指纹，不在共享公开测试清单中；用于真实正向构建验证，不包含任何公开/私有种子。
- 本地地址检查覆盖 IPv4 回环/私网/链路本地/保留/组播，以及 IPv6 回环/未指定/唯一本地(`fc00::/7`)/链路本地(`fe80::/10`)/站点本地/组播与 IPv4-mapped（`::ffff:127.0.0.1`、`::ffff:10.x` 等）和 IPv4-compatible 内嵌本地地址；`.local`、`.test`、`.invalid`、`.example`、localhost 等域名同样拒绝。

### 3. 可核验的公开接口

现有接口保持兼容，并新增发行门禁可直接调用的信任摘要接口（从 `runba_plugin_center` 根导出）：

```rust
pub const PRODUCTION_MARKET_BASE_URL: Option<&str>;
pub const PRODUCTION_MARKET_PUBLIC_KEY: Option<&str>;
pub const PRODUCTION_MARKET_PUBLIC_KEY_SHA256: Option<&str>;

pub fn production_market_base_url() -> Option<String>;
pub fn production_keyring() -> Option<KeyRing>;
pub fn production_market_key_fingerprint() -> Option<String>;
pub fn production_market_key_id_hex() -> Option<String>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProductionMarketTrust {
    pub base_url: String,
    pub source_host: String,
    pub key_id_hex: String,
    pub key_fingerprint_sha256: String,
}

pub fn production_market_trust() -> Option<ProductionMarketTrust>;
pub struct ProductionMarket { /* 原字段 + trust() 方法 */ }
```

**发行门禁接口约定**：

1. 未配置构建：`production_market_base_url()`、`production_keyring()`、`production_market_key_fingerprint()`、`production_market_key_id_hex()`、`production_market_trust()` 全部返回 `None`；`ProductionMarket::current().configured() == false`。
2. 已配置正式构建：以上全部为 `Some`，`production_market_trust()` 返回的 `key_fingerprint_sha256` 必须与受保护发布清单登记的固定指纹逐字一致，`source_host` 不得为测试/保留/本地主机；`production_keyring()` 只包含该单一 active 公钥。
3. 部分、非法、已知测试公钥或测试源在编译期即失败，不会生成带有 `Some` 错误信任的产物；门禁仍应独立回读 `production_market_trust()` 并断言指纹固定值与配置状态，而不是只看构建成功。
4. `production_market_key_fingerprint()` 会核对生成常量与运行时密钥环公钥材料一致，不一致时返回 `None`（失败关闭）。

## 二、显式隔离快照与测试来源可见性

### 1. 接口与布局

```rust
impl MarketConfig {
    pub fn isolated_snapshot(
        cache_dir: &std::path::Path,
        snapshot_dir: &std::path::Path,
    ) -> Result<Self, CenterError>;

    pub fn source_kind(&self) -> MarketSourceKind;
    pub fn is_isolated_snapshot(&self) -> bool;
}

pub enum MarketSourceKind {
    Production,
    Configured,
    IsolatedSnapshot,
}
```

`snapshot_dir` 是临时测试市场根：

```text
<snapshot_dir>/
  catalog.json               真实四行 Minisign 签名目录原始字节（保持 P03 v1 原 ID/原签名）
  catalog.json.minisig       目录分离签名
  public-key.txt             测试公钥文本（两行 .pub 或单行 Base64 块）
  artifacts/
    runba.calculator-1.0.0.runba
    ...                      目录引用的 .runba 包
```

构造校验布局、公钥、符号链接/重解析点与缓存目录不重叠；错误码为 `snapshot-invalid`（布局/公钥/越界/重解析/重叠）与 `snapshot-io`（非缺失类 IO 故障）。返回的仍是真实 `MarketConfig`：目录走完整 P03 验签、序号防回退、目录契约校验，下载按可信目录大小/SHA-256 复核，保留 P03 v1 原 ID 与原签名，只是传输为纯离线本地实现。

### 2. 测试来源固定标记与界面可见

隔离快照不是正式发布来源，插件中心按以下边界强制投影，不能用原目录 `publisher.id="runba"` 冒充已发布官方来源：

- `MarketStatusView.source_kind = MarketSourceKind::IsolatedSnapshot`，`is_isolated_snapshot()` 为真。
- `prepare_market_install` 对隔离配置构造 `PackageSource::market_test`，预检报告来源固定为 `SourceKind::MarketTest`、`source.official = false`，并追加固定警告“隔离测试快照来源（非正式发布）…”。
- `confirm_preflight` 回执与 P11 持久化注册记录：来源恒为 `SourceKind::MarketTest` / `official = false`；该身份随注册表跨重启保存，之后即使不带隔离市场重启也不会恢复成官方状态。
- 控制器 `PluginEntryView.test_source = true` 且 `official = false`（由当前隔离配置或已持久化的 `MarketTest` 来源派生）；`local_only()` 仅对真正 `SourceKind::Local` 为真。
- P03 v1 原官方 ID、版本、权限与签名校验路径完全保留；`MarketTest` 可安装原官方 ID，但 P11 `check_source_authority` 禁止隔离测试源替代已安装的正式官方来源，也保持本地包不得接管官方保留 ID 的权限边界。
- 正式市场继续使用 `PackageSource::market` -> `SourceKind::Market`，`official` 规则及 P17 真实市场路径不变。
- 界面在多个实际位置持续展示测试来源，不出现“官方插件/官方市场/已发布”措辞：
  - 顶栏副标题“隔离测试快照（非正式发布）· 序号 N”；
  - 列表状态提示条与导航底栏“隔离测试快照（非正式发布）/非正式发布”；
  - 列表行徽标“测试快照”、详情 Hero“测试快照（非正式发布）”；
  - 详情来源区与隔离提示框“隔离测试快照不是已发布市场…”；
  - 安装/更新确认弹层来源标签“隔离测试快照 · 非正式发布 · 目录序号 N”与测试来源警告；
  - 详情底栏“隔离测试快照（非正式发布）· 安装时重新校验 SHA-256”。

### 3. 纯离线本地传输

`src/isolated_snapshot.rs` 只允许：

1. 虚拟主机 `https://snapshot.runba.invalid` 上的固定 `/catalog.json`、`/catalog.json.minisig`；
2. HTTPS URL 路径 `/packages/<安全文件名>.runba` 映射到 `artifacts/<安全文件名>`。

拒绝非 HTTPS、凭据、查询串/片段、直接读取 `public-key.txt`、`artifacts/...` URL、路径穿越/编码穿越/盘符/分隔符、非 `.runba`、目录外文件；每次读取重新检查根/artifacts/目标不是符号链接或重解析点（Windows 检查 `FILE_ATTRIBUTE_REPARSE_POINT`），规范路径必须留在允许目录；检查长度上限与每块取消令牌。`cache_dir` 与 `snapshot_dir` 规范化后不得相同或互为祖先/后代。

## 三、最后有效目录缓存的整代提交与恢复

### 1. 缓存布局与提交顺序

```text
<cache_dir>/
  catalog.json                 根镜像（兼容旧读取与测试检查）
  catalog.json.minisig         根镜像
  state.json                   原子提交指针：原字段 + cacheGeneration
  generations/
    seq-<N>-<digest12>-<pid>-<seq>/
      catalog.json
      catalog.json.minisig
      state.json
  downloads/<临时>.runba
```

`persist_cache` 顺序：

1. 在一代唯一新目录内完整写入并 `sync_all` 目录、签名和状态三件；任一写入失败删除新代且不触碰根/旧代。
2. 将目录与签名写入根镜像（同目录临时文件 + sync + 原子改名）。
3. 最后原子替换根 `state.json` 提交指针（含 `cacheGeneration`）。
4. 失败时尽力从上一代/旧根恢复根镜像并删除未提交新代，旧指针保持；进程在任一步中断时，重启按旧指针读取上一代完整目录。
5. 成功后只保留当前代与上一代目录，避免无限增长；回退恢复后下一次提交以内存记录的有效旧代作为保留依据，清理掉损坏的目标代，确保连续两次当前代损坏后仍有最后有效可用代。
6. 旧格式（无 `cacheGeneration`）刷新前先把根三件完整迁移成一代并原子更新根 `state.json` 指针，再开始覆盖根镜像：即使进程在覆盖新目录/签名/状态之间被强杀，旧指针仍指向完整旧代，不会因“新目录 + 旧无指针状态”丢失最后有效目录。

### 2. 启动加载与恢复

- 根 `state.json` 可解析且含 `cacheGeneration`：先校验该代内三件完整、与指针序号/摘要一致且通过 Ed25519/目录契约/序号检查；成功则加载并记录该有效代。
- 所指代数不可用时：扫描历史代数，在序号不超过最后提交状态且同序摘要一致（或更低序号）的有效代中选择最新一代恢复，同时保留最后提交的单调状态防回退，并通过 `cache_error` 给出可见恢复提示；若根镜像恰好是完整匹配组合也可恢复。
- **根 `state.json` 损坏、缺失、版本不支持或指针非法**：不再直接当首次使用丢弃防回滚下限，而是扫描所有缓存代与根镜像，用 Ed25519/P03 契约无状态验签选择最高序号的最后可验签目录，恢复其 `CatalogState` 作为防回滚下限，同时保留目录/签名数据并在 `cache_error` 给出“恢复防回滚下限（序号 N）”提示；之后较低序号的合法旧目录会被拒绝，较高序号可正常刷新并清掉提示。同序号不同摘要视为冲突并失败关闭。
- 若状态文件仍可解析但根目录/签名校验失败或缓存不完整，仍把最后已知 `CatalogState` 保留在运行时作为防回滚下限，并在恢复提示中标注序号。
- 若根状态损坏且找不到任何可验签缓存（或状态有效但没有任何可用目录），无法建立下限时置 `cache_recovery_blocked`：刷新在联网前失败关闭并返回 `cache-invalid`，绝不按首次安装接受目录；原始损坏文件保留不删除。
- 旧版无 `cacheGeneration` 的根三件缓存继续按兼容路径读取；根状态损坏时同样走上述可验签恢复/失败关闭路径。

### 3. 清除插件数据二次确认、点击阻断与重解析点边界

- 插件中心所有“清除数据”入口（保留数据列表与已禁用/Failed 插件详情）只打开明确的二次确认弹层，展示插件名称、ID 与“不可恢复、插件本体/权限/其他数据不变”的影响说明；仅“确认清除数据”按钮才调用后台删除，“取消”/Esc 关闭且不调用后台、不触碰任何数据。
- 清除数据弹层与安装/更新确认弹层背景根元素都带 `.id(...).occlude()` 命中层，点击遮罩或卡片空白不再穿透到底层列表行、详情按钮或提示动作；快捷键在模态期间只保留 Esc 取消/关闭，Enter/方向键/输入等被阻断。
- 两层约束防替换待确认目标：控制器 `request_clear_data_confirmation` 拒绝在已有安装确认/清除确认或任务运行时覆盖原目标；`apply_prepare_success` 也拒绝覆盖已有确认弹层；视图对安装/本地导入/拖放/管理动作/提示动作在存在模态时提前拒绝，确保先打开 A 的确认后不会被底层 B 的清除数据替换。
- 控制器保存一次性 `ClearDataConfirmation`；取消清空确认状态并保持已安装/保留列表不变，确认取出一次后只清目标插件数据；其他插件数据经真实窗口验收核验保持不变。
- P11 `remove_dir_if_exists`、递归复制/摘要遍历、插件目录/数据目录预检与 GC 均检查符号链接及 Windows `FILE_ATTRIBUTE_REPARSE_POINT`（含目录联接）；数据路径是联接时失败关闭，不越界删除外部目标。

## 四、验证命令与实测证据

环境：Windows 11 x64，PowerShell 7，Rust 1.100.0，全部 Cargo 命令使用 `--locked`，未清理缓存、未做大构建。P24k2 写入 `crates/plugin-center/` 与本文档；P24k3 返工写入 `crates/plugin-center/tests/` 与本文档；P24k4 写入 `crates/plugin-center/`（未改 `production_config.rs`）、`crates/plugin-manager` 来源记录与重解析点必要代码及本文档；P24k5/P24k6 只写入 `crates/plugin-center/` 与本文档。未编辑根锁文件、共享文档或桌面。

### 单仓默认可运行测试（不依赖 sibling 仓）

```powershell
cargo fmt -p runba-plugin-center -p runba-plugin-manager -- --check
cargo clippy --locked -p runba-plugin-center --all-targets -- -D warnings
cargo clippy --locked -p runba-plugin-manager --lib --tests -- -D warnings
cargo test --locked -p runba-plugin-center --lib --tests
cargo test --locked -p runba-plugin-manager --test p11_market
cargo run --locked -p runba-plugin-center --example p16_acceptance -- --report <临时报告>.json --screenshots <临时目录>
```

P24k5 严格 clippy 同时修复了 P23l5 指出的 `view.rs` `WorkerEvent` 大枚举变体问题：预检/确认/管理结果与失败快照统一装箱，避免跨线程事件通道按最大变体分配栈空间。

`tests/p24_market.rs` 完全使用本仓可构造的本地测试快照夹具（自建 Ed25519 测试密钥、`catalog.json`/签名、`public-key.txt`、真实 NSH `.runba` 包），覆盖隔离传输、完整验签、测试来源投影、坏签名/降序/错误摘要、缓存整代提交失败/重启恢复/历史代回退与旧根缓存兼容；单独检出主仓时普通测试自给自足。

### 真实跨仓产物显式验收

```powershell
cargo test --locked -p runba-plugin-center --test p24_market_cross_repo -- --ignored
```

`tests/p24_market_cross_repo.rs` 中两个用例均标记 `#[ignore]`，默认普通测试显示为 `ignored` 且不访问 sibling 仓；只有显式 `-- --ignored` 才读取 `../runba-plugins/dist/reports/official-market` 与 `../runba-plugins/dist/artifacts`。可用 `RUNBA_OFFICIAL_MARKET_REPORT_DIR` / `RUNBA_OFFICIAL_MARKET_ARTIFACTS_DIR` 显式指定参考目录；目录缺失、固定文件缺失或六包数量不足时以中文断言失败并返回非零退出码，不静默跳过。

构建期环境变量负测（仅测试进程设置，未写入源码或正式配置）：

```powershell
# 合法非测试夹具三项：编译通过并执行 production_market_configuration_is_all_or_nothing -> 通过
# 缺 RUNBA_MARKET_PUBLIC_KEY_SHA256 -> cargo check --locked ... 退出 101
# 合法 HTTPS 域名 + 公开测试公钥 + 匹配指纹 -> 退出 101，拒绝测试公钥
# https://market.runba.test + 合法非测试夹具公钥 -> 退出 101，拒绝测试源
```

### 实测结果

| 验证 | 结果 |
|---|---|
| `cargo fmt -p runba-plugin-center -- --check` | 通过 |
| `cargo clippy --locked -p runba-plugin-center --lib --tests -- -D warnings` / `-p runba-plugin-manager --lib --tests -- -D warnings` | 通过，0 警告；`p16_acceptance` 示例检查通过 |
| 单仓 `cargo test --locked -p runba-plugin-center --lib --tests` | **lib 13 项、p16_backend 7 项、p24_market 9 项全部通过，0 失败；p24_market_cross_repo 2 项 ignored 且未访问 sibling** |
| `cargo clippy --locked -p runba-plugin-center --all-targets -- -D warnings` | 全部 target 严格 clippy 通过，0 警告（含 P23l5 `WorkerEvent` 大枚举变体修复） |
| `cargo test --locked -p runba-plugin-manager --test p11_market` | **3 项通过，0 失败**（正式市场来源与官方 ID 边界保持） |
| 显式真实产物 `cargo test --locked -p runba-plugin-center --test p24_market_cross_repo -- --ignored` | **2 项通过，0 失败**（本机存在真实 `official-market` 与六包产物） |
| 缺失真实产物负测 | 将 `RUNBA_OFFICIAL_MARKET_REPORT_DIR` 指向不存在目录显式运行时明确报“缺少官方市场参考目录”，退出码 101 |
| 正向无私钥夹具三项配置 | `cargo test --locked -p runba-plugin-center --lib production_market_configuration_is_all_or_nothing` 退出码 0，信任摘要可回读且指纹一致 |
| 真实公开测试密钥负测（种子 0x42/0x24/0x25、旧 plugin-center 夹具） | 均通过 `cargo check --locked -p runba-plugin-center --lib` 退出码 101，报“拒绝使用测试密钥” |
| 真实 IPv6/映射地址负测（`[::ffff:127.0.0.1]`、`[fe80::1]`、`[fc00::1]`） | 均退出码 101，报“不得指向测试、保留或本地主机” |
| 缺独立指纹 / 测试公钥 / 测试源 | 均退出码 101 拒绝构建 |
| 私有桌面 `p16_acceptance`（临时报告/截图目录，不覆盖 `design/native-center`） | **25/25 checks 通过，12 screenshots**；`clear_data_confirmation_cancel_lossless_and_confirm_deletes` 覆盖点击取消无损、遮罩穿透点击被阻断、待确认目标不可被程序化替换、确认后仅清目标且另一插件数据文件保持；`install_confirmation_blocks_underlying_click` 验证安装确认弹层同样阻断底层点击；原有检查全部保持通过 |

新增覆盖：

- 正式构建配置单元测试：未配置/成对校验、部分配置、非 HTTPS/凭据/查询串/片段、测试源与保留域、已知公开测试公钥、非法公钥、指纹格式/不匹配、指纹大小写规范化。
- 默认本地快照夹具回归（`p24_market`）：使用本仓真实 NSH 包与自建签名快照验证离线刷新、两插件安装、预检/回执/已安装/控制器非官方测试来源投影、快照根指纹只读；坏签名拒绝、合法 seq=2 后降序拒绝、同长度篡改包 `package-digest-mismatch` 与恢复后重新预检；根签名镜像失败保留旧代/重启恢复/重试成功、当前代损坏回退上一代并带提示、修复后重启读取新代、连续两次当前代损坏仍回退最后有效旧代并修复；旧版无 `cacheGeneration` 根三件缓存兼容加载及旧格式升级刷新失败时先迁移旧代/重启保留旧目录/重试成功；根状态损坏/缺失/仅剩根镜像时恢复最后可验签目录与防回滚下限并拒绝低序号、无任何可验签数据时刷新失败关闭而非首次安装；隔离安装后以非隔离市场重启仍保持 `MarketTest` 非官方、原官方 ID 与本地接管边界不变；Windows 目录联接数据目录清除被拒且外部哨兵文件不被删除。
- 显式真实跨仓回归（`p24_market_cross_repo -- --ignored`）：读取真实 `official-market` 报告与六款真实包，复核 `expected.json` 序号/摘要/key id，安装六包且全部非官方测试来源，坏签名/降序/错误摘要仍拒绝并保留最后有效目录，安装前后快照目录指纹不变。
- 视图/控制器单元测试：隔离测试快照状态提示条与底栏包含“隔离测试快照/非正式发布/不是已发布市场”；清除数据二次确认进入、取消无损、确认一次性取出、已有确认不可被另一插件替换。

## 五、风险与缺口

- **真实产物验收需显式触发**：默认测试不读取 sibling 仓产物；跨仓六包验收必须显式运行 `p24_market_cross_repo -- --ignored`，缺失参考目录/文件会直接失败而不是自动跳过。
- **正式公钥/站点未提供**：本轮未写入正式可信公钥、未连接真实公网市场；正式发布必须由受保护渠道同时注入三变量并在发行门禁回读 `production_market_trust()` 核对发布清单固定指纹。
- **门禁脚本不在本轮范围**：当前未修改 `packaging/` 发布脚本；发行流水线需接入上述公开接口断言，并明确未配置构建不得作为正式市场发布。
- **隔离来源持久化格式**：隔离测试安装持久化为 `SourceKind::MarketTest`（序列化 `"market-test"`）且 `official=false`；正式市场继续使用 `SourceKind::Market`。旧版只识别 `local/market` 的宿主不会读取新写入的 `market-test` 记录，升级后新记录不会被误当正式官方来源；P03 v1 原 ID 与签名不变。
- **Windows 符号链接/重解析点负测**：当前主机无创建符号链接权限（`os error 1314`），运行期替换符号链接用例按条件跳过；但已用 `mklink /J` 创建目录联接验证清除数据被 `FILE_ATTRIBUTE_REPARSE_POINT` 拒绝且外部哨兵文件保持不变，其他布局/越界/重叠负测已执行。P24k4 清除数据二次确认界面逻辑已通过控制器状态与示例路径校验，未运行真实桌面窗口截图。
- **未覆盖平台**：未在 macOS/Linux 实机复跑；缓存多文件故障注入通过真实目录阻塞根镜像替换与当前代破坏覆盖，未对操作系统级断电/文件系统损坏做真机测试。
