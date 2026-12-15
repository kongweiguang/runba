<!-- @author kongweiguang -->

# Runba 离线测试市场快照（测试专用，非正式）

本目录是 P24d 离线验证用的**已签名测试市场快照**，不是正式市场，不包含正式私钥，也不得作为正式来源发布、推送或预装到用户环境。

## 内容

```text
catalog.json            本次测试目录（schemaVersion 1，sequence 2，六款插件 1.0.1）
catalog.json.minisig    四行纯 Ed25519（minisign 兼容 Ed 标签）分离签名
public-key.txt          公开测试公钥（untrusted comment: Runba official plugins acceptance test key）
expected.json           期望摘要、版本与探针数据；仅将本地 artifact 路径适配为 artifacts/ 布局
test-market.json        本离线包的测试标识、签名摘要、布局约定与六包摘要清单
artifacts/*.runba       六款官方插件 1.0.1 的原始产物字节（未改动、未重打包）
```

## 明确边界

- ZIP 名称 `runba-offline-test-market-1.0.0.zip` 使用开发套件版本；其中的市场序号与插件版本独立，本次分别为 `2` 和 `1.0.1`。已有序号 `1`、插件 `1.0.0` 的隔离试用用户可刷新并确认更新，插件数据由宿主保留。
- 如果已分发的试用目录存在，打包时拒绝序号回退和同序号不同目录摘要；目录原始字节完全相同的同序号重打可通过。目录内容变化后必须递增序号，且插件包内容变化应使用新的插件版本。
- 目录中的下载地址使用保留测试域 `https://cdn.runba.test/packages/...`，仅用于测试；不是可解析的正式 CDN 地址。按 P24k 宿主隔离快照约定，`catalog.json`、`catalog.json.minisig`、`public-key.txt` 位于根目录，六包放在 `artifacts/`，宿主把签名目录 URL 的 `/packages/<文件名>` 映射到本地 `artifacts/<文件名>`；签名目录与六包字节均未改动。
- 签名公钥来自官方插件验收的**公开测试密钥**，不是正式发布公钥；宿主若用正式密钥环验签会拒绝它，这是预期行为。
- 六款插件仅作为离线六包交付，**不会自动安装**。安装必须由用户在测试宿主或插件中心显式选择并确认；正式环境不要导入本测试快照。
- 六包字节与 `../runba-plugins/dist/artifacts` 相同，目录、签名、包内清单的 ID/版本/运行时/权限与 SHA-256 已交叉核对；不要修改包或重新序列化 `catalog.json`，否则签名立即失效。
- 本快照不包含任何私钥、种子或密钥材料；请勿尝试从 `expected.json` 或测试公钥推导私钥。
