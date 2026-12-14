// @author kongweiguang

/**
 * 从 runba-market 的签名字节实现重新生成 tests/support/vectors.rs。
 *
 * 为什么用 Node 侧生成：Rust 库只做验证，若测试也由 Rust 自己签名，“Node 发布侧写出的字节
 * 能被宿主读出”这件事就没有证据。这里的每条向量都由唯一的发布侧实现签名，Rust 只负责验证。
 *
 * 所有种子都是公开测试材料，禁止用于发布。生成结果不含时间戳，重复运行应得到完全相同的文件。
 *
 * 只签规范序号：每条向量的目录字节里，`sequence` 必须是十进制正整数字面量，且与 trusted
 * comment 的序号完全一致。生成器在签名前断言这一点，不依赖签名函数容忍 `8.0`、`8e0`、
 * 字符串或前导零之类的写法；签名函数能签的字节不一定符合发布口径，向量必须按口径生成。
 *
 * 用法（在 crate 根目录）：
 *   node tests/fixtures/generate.mjs [runba-market 目录]
 * 未给参数时读取环境变量 RUNBA_MARKET_DIR，最后回退到同工作区的 ../../../runba-market。
 * 输出写入 tests/support/vectors.rs。
 */

import { mkdirSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const scriptDir = dirname(fileURLToPath(import.meta.url));
const crateDir = resolve(scriptDir, '../..');
const defaultMarketDir = resolve(crateDir, '../../../runba-market');
const marketDir = resolve(process.argv[2] ?? process.env.RUNBA_MARKET_DIR ?? defaultMarketDir);

const { createKeyPairFromSeed, signCatalog } = await import(
  pathToFileURL(join(marketDir, 'scripts', 'signature.mjs')).href
);

// 公开测试种子：A 就是文档第 10 节公开向量的种子，B、C 仅用于轮换与撤销场景。
const SEED_A = Buffer.from('000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f', 'hex');
const SEED_B = Buffer.from('202122232425262728292a2b2c2d2e2f303132333435363738393a3b3c3d3e3f', 'hex');
const SEED_C = Buffer.from('404142434445464748494a4b4c4d4e4f505152535455565758595a5b5c5d5e5f', 'hex');

// 文档第 10 节的公开向量，逐字节钉死；生成器先自检，再写入 Rust。
const DOCUMENTED_PUBLIC_KEY_TEXT =
  'untrusted comment: Runba market key 4C476354A75A4756\n' +
  'RWRWR1qnVGNHTAOhB7/zzhC+HXDdGOdLwJln5NYwm6UNXx3chmQSVTG4\n';
const DOCUMENTED_CATALOG_TEXT = '{\n  "schemaVersion": 1,\n  "sequence": 7,\n  "plugins": []\n}\n';
const DOCUMENTED_SIGNATURE_TEXT =
  'untrusted comment: Runba market catalog signature\n' +
  'RWRWR1qnVGNHTD036LrltsBQELpZjegT69LXjaqNfZYaTkG6VovDn3+XmlEm+q1dg7DsdfmRHCfJ1LsrN4uFhyDHhJVEDp+ikwg=\n' +
  'trusted comment: runba-market catalog sequence=7\n' +
  '5rC+cHIhtXlb1kOcwEhXclAFNbZ3PbBhXt4KaYAfckTVUPJe8FrWo9gdkiChBdswSDL4X3FtMf4Lch7+/0anBA==\n';
const DOCUMENTED_DIGEST_HEX =
  'ebc41671c26f5a53c538851b4cd0850b7ebdd0d8ffb4f32c51eeb7fc87c0fc2f';

const keyA = createKeyPairFromSeed(SEED_A);
const keyB = createKeyPairFromSeed(SEED_B);
const keyC = createKeyPairFromSeed(SEED_C);

/**
 * 只签规范序号：目录里的 `sequence` 必须是十进制正整数字面量，且与签名序号完全一致。
 *
 * 为什么在签名前断言：发布口径是“目录序号 = 注释序号 = 规范十进制”。`8.0`、`8e0`、字符串
 * 和前导零都不是规范字面量；用它们生成向量等于依赖签名函数容忍错误字节，不能证明宿主与
 * 发布侧的判定一致。这里直接看 `"sequence":` 后的原始记号，不经过有损的数值转换。
 */
function assertCanonicalSequence(catalog, sequence) {
  if (!Number.isSafeInteger(sequence) || sequence < 1) {
    throw new Error(`签名序号必须是正的安全整数，实际 ${sequence}`);
  }
  let text;
  try {
    text = new TextDecoder('utf-8', { fatal: true, ignoreBOM: true }).decode(catalog);
  } catch {
    throw new Error('目录字节不是合法 UTF-8，不能作为签名向量');
  }
  if (text.charCodeAt(0) === 0xfeff) {
    throw new Error('目录字节不得包含 BOM');
  }
  const matches = text.match(/"sequence"\s*:/g) ?? [];
  if (matches.length !== 1) {
    throw new Error(`目录必须恰好包含一个 sequence，实际 ${matches.length} 个`);
  }
  const literal = /"sequence"\s*:\s*([0-9]+)(?=[\s,}])/.exec(text);
  if (!literal) {
    throw new Error('目录的 sequence 不是十进制正整数字面量');
  }
  if (literal[1] !== String(sequence)) {
    throw new Error(`目录序号 ${literal[1]} 与签名序号 ${sequence} 不一致`);
  }
}

assertCanonicalSequence(Buffer.from(DOCUMENTED_CATALOG_TEXT, 'utf8'), 7);

if (keyA.publicKeyText !== DOCUMENTED_PUBLIC_KEY_TEXT) {
  throw new Error('公钥文本与文档公开向量不一致');
}
const documented = signCatalog(Buffer.from(DOCUMENTED_CATALOG_TEXT, 'utf8'), keyA.privateKey, {
  sequence: 7,
});
if (documented.signatureText !== DOCUMENTED_SIGNATURE_TEXT) {
  throw new Error('签名文本与文档公开向量不一致');
}
if (documented.digest !== DOCUMENTED_DIGEST_HEX) {
  throw new Error('目录摘要与文档公开向量不一致');
}
if (documented.signatureText.length !== 289) {
  throw new Error(`签名文件应为 289 字节，实际 ${documented.signatureText.length}`);
}

const utf8 = (text) => Buffer.from(text, 'utf8');
const crlf = (text) => text.replace(/\n/g, '\r\n');

const cases = [
  // 正常向量：覆盖文档公开向量、LF/CRLF 差异、两把不同密钥和不同序号。
  ['A7', keyA, 7, utf8(DOCUMENTED_CATALOG_TEXT), '文档公开向量'],
  [
    'A8_LF',
    keyA,
    8,
    utf8(
      '{\n  "schemaVersion": 1,\n  "sequence": 8,\n  "plugins": [\n    { "id": "runba.calculator" }\n  ]\n}\n',
    ),
    '多行 LF 目录',
  ],
  [
    'A9_CRLF',
    keyA,
    9,
    utf8(crlf('{\n  "schemaVersion": 1,\n  "sequence": 9,\n  "plugins": []\n}\n')),
    'CRLF 目录：换行属于被签字节',
  ],
  ['B3', keyB, 3, utf8('{"schemaVersion":1,"sequence":3,"plugins":[]}\n'), '轮换前的旧键'],
  [
    'B20',
    keyB,
    20,
    utf8('{"schemaVersion":1,"sequence":20,"plugins":[{"id":"runba.json-editor"}]}\n'),
    '新键签发的新序号',
  ],
  [
    'B20_ALT',
    keyB,
    20,
    utf8('{"schemaVersion": 1, "sequence": 20, "plugins": [{"id":"runba.json-editor"}]}\n'),
    '同序不同字节：用于冲突检测',
  ],
  ['C40', keyC, 40, utf8('{"schemaVersion":1,"sequence":40,"plugins":[]}\n'), '已撤销的键'],
];

const signatureLines = (text) => text.replace(/\n$/, '').split('\n');
const joinLines = (parts) => `${parts.join('\n')}\n`;
const blobOf = (text) => Buffer.from(signatureLines(text)[1], 'base64');
const replaceBlob = (text, blob) => {
  const parts = signatureLines(text);
  parts[1] = blob.toString('base64');
  return joinLines(parts);
};

/** 把最后一组 Base64 的补齐位改成非零，得到“解码后字节相同但非规范”的文本。 */
function nonCanonicalBase64(blob) {
  const alphabet = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';
  const canonical = blob.toString('base64');
  const chars = [...canonical];
  const dataIndex = chars.lastIndexOf('=') - 1;
  chars[dataIndex] = alphabet[alphabet.indexOf(chars[dataIndex]) + 1];
  const mutated = chars.join('');
  if (!Buffer.from(mutated, 'base64').equals(blob)) {
    throw new Error('非规范 Base64 构造失败：解码字节发生变化');
  }
  if (Buffer.from(mutated, 'base64').toString('base64') === mutated) {
    throw new Error('非规范 Base64 构造失败：重新编码仍然一致');
  }
  return mutated;
}

const vectorBlob = blobOf(DOCUMENTED_SIGNATURE_TEXT);
const prehashedBlob = Buffer.from(vectorBlob);
prehashedBlob[0] = 0x45;
prehashedBlob[1] = 0x44;
const zeroGlobalSignature = Buffer.alloc(64, 0).toString('base64');
const zeroGlobalLines = signatureLines(DOCUMENTED_SIGNATURE_TEXT);
zeroGlobalLines[3] = zeroGlobalSignature;
const zeroGlobalText = joinLines(zeroGlobalLines);
const nonCanonicalLines = signatureLines(DOCUMENTED_SIGNATURE_TEXT);
nonCanonicalLines[1] = nonCanonicalBase64(vectorBlob);
const nonCanonicalText = joinLines(nonCanonicalLines);

const publicKeyBlob = Buffer.from(DOCUMENTED_PUBLIC_KEY_TEXT.split('\n')[1], 'base64');
const prehashedPublicKeyBlob = Buffer.from(publicKeyBlob);
prehashedPublicKeyBlob[0] = 0x45;
prehashedPublicKeyBlob[1] = 0x44;
const badKeyIdBlob = Buffer.from(publicKeyBlob);
badKeyIdBlob[2] ^= 0xff;

/** 转义成 Rust 字符串字面量；签名文本是可打印 ASCII 加 LF/CRLF。 */
function rustString(text) {
  if (/[^\x20-\x7e\n\r]/.test(text)) {
    throw new Error('签名文本包含非预期字符，不能直接生成 Rust 字面量');
  }
  return `"${text
    .replace(/\\/g, '\\\\')
    .replace(/"/g, '\\"')
    .replace(/\r/g, '\\r')
    .replace(/\n/g, '\\n')}"`;
}

const out = [
  '// @author kongweiguang',
  '// 由 tests/fixtures/generate.mjs 从 runba-market/scripts/signature.mjs 生成，勿手改。',
  '// 输入为 P03m 签名字节实现与签名契约文档的公开向量；种子全部是公开测试材料，禁止用于发布。',
  '// 只签规范序号：每条向量的目录 sequence 都是十进制正整数字面量，且与 trusted comment 一致。',
  '// 本文件同时被多个测试目标编译，未用到的向量是预期情况。',
  '#![allow(dead_code)]',
  '',
  '/// 一组“目录原始字节 + 签名文件文本”的测试向量。',
  'pub struct Vector {',
  '    /// `catalog.json` 原始字节的十六进制。',
  "    pub catalog_hex: &'static str,",
  '    /// `catalog.json.minisig` 全文。',
  "    pub signature: &'static str,",
  '    /// 目录 SHA-256 小写十六进制。',
  "    pub digest_hex: &'static str,",
  '    /// trusted comment 中声明的序号。',
  '    pub sequence: u64,',
  '    /// 签发者 key id，展示序。',
  "    pub key_id_hex: &'static str,",
  '}',
  '',
  '/// 公钥 A（文档公开向量的种子），轮换前的主键。',
  `pub const KEY_A_PUBLIC: &str = ${rustString(keyA.publicKeyText)};`,
  '',
  '/// 公钥 A 的单行裸 Base64 形式。',
  `pub const KEY_A_PUBLIC_BARE: &str = ${rustString(keyA.publicKeyText.split('\n')[1])};`,
  '',
  '/// 公钥 A，算法标签被改成预哈希的 `ED`。',
  `pub const KEY_A_PUBLIC_ED_TAG: &str = ${rustString(
    `untrusted comment: Runba market key ${keyA.keyIdHex}\n${prehashedPublicKeyBlob.toString('base64')}\n`,
  )};`,
  '',
  '/// 公钥 A，块内 key id 被改坏，与派生值不符。',
  `pub const KEY_A_PUBLIC_BAD_KEY_ID: &str = ${rustString(
    `untrusted comment: Runba market key ${keyA.keyIdHex}\n${badKeyIdBlob.toString('base64')}\n`,
  )};`,
  '',
  '/// 公钥 B，轮换后的新键。',
  `pub const KEY_B_PUBLIC: &str = ${rustString(keyB.publicKeyText)};`,
  '',
  '/// 公钥 C，已撤销的键。',
  `pub const KEY_C_PUBLIC: &str = ${rustString(keyC.publicKeyText)};`,
  '',
  '/// 文档公开向量的目录字节，便于逐字节核对。',
  `pub const DOCUMENTED_CATALOG_HEX: &str = "${Buffer.from(DOCUMENTED_CATALOG_TEXT, 'utf8').toString('hex')}";`,
  '',
  '/// 文档公开向量的目录摘要。',
  `pub const DOCUMENTED_DIGEST_HEX: &str = "${DOCUMENTED_DIGEST_HEX}";`,
  '',
  '/// 文档公开向量的 key id（展示序）。',
  `pub const DOCUMENTED_KEY_ID_HEX: &str = "${keyA.keyIdHex}";`,
  '',
  '/// 文档公开向量的 key id（磁盘字节序十六进制）。',
  `pub const DOCUMENTED_KEY_ID_BYTES_HEX: &str = "${Buffer.from(keyA.keyId).toString('hex')}";`,
  '',
  '/// 文档公开向量的签名文件，也作为正常签名文本的基准。',
  `pub const SIG_A7: &str = ${rustString(DOCUMENTED_SIGNATURE_TEXT)};`,
  '',
  '/// 同一签名的 CRLF 版本：读取时容忍，字节布局不变。',
  `pub const SIG_A7_CRLF: &str = ${rustString(
    DOCUMENTED_SIGNATURE_TEXT.replace(/\n/g, '\r\n'),
  )};`,
  '',
  '/// 同一签名去掉最后一个换行。',
  `pub const SIG_A7_NO_FINAL_NEWLINE: &str = ${rustString(
    DOCUMENTED_SIGNATURE_TEXT.slice(0, -1),
  )};`,
  '',
  '/// 预哈希 `ED` 算法标签：本契约拒绝。',
  `pub const SIG_A7_ED_TAG: &str = ${rustString(
    replaceBlob(DOCUMENTED_SIGNATURE_TEXT, prehashedBlob),
  )};`,
  '',
  '/// 非规范 Base64：解码字节相同，但补齐位非零。',
  `pub const SIG_A7_NONCANONICAL_BASE64: &str = ${rustString(nonCanonicalText)};`,
  '',
  '/// 全局签名被替换为 64 个零字节。',
  `pub const SIG_A7_ZERO_GLOBAL: &str = ${rustString(zeroGlobalText)};`,
  '',
];

for (const [name, pair, sequence, catalog, note] of cases) {
  // 先按发布口径校验，再交给签名函数；顺序本身证明向量不依赖签名函数容忍错误字节。
  assertCanonicalSequence(catalog, sequence);
  const signed = signCatalog(catalog, pair.privateKey, { sequence });
  out.push(`/// ${note}（序号 ${sequence}）。`);
  out.push(`pub const ${name}: Vector = Vector {`);
  out.push(`    catalog_hex: "${catalog.toString('hex')}",`);
  if (name === 'A7') {
    out.push('    signature: SIG_A7,');
  } else {
    out.push(`    signature: ${rustString(signed.signatureText)},`);
  }
  out.push(`    digest_hex: "${signed.digest}",`);
  out.push(`    sequence: ${sequence},`);
  out.push(`    key_id_hex: "${signed.keyIdHex}",`);
  out.push('};');
  out.push('');
}

const destination = join(crateDir, 'tests', 'support', 'vectors.rs');
mkdirSync(dirname(destination), { recursive: true });
writeFileSync(destination, out.join('\n'), 'utf8');
process.stdout.write(
  `已生成 ${cases.length} 条向量：${destination}\n` +
    `文档向量：签名 ${documented.signatureText.length} 字节，目录 ${Buffer.byteLength(
      DOCUMENTED_CATALOG_TEXT,
      'utf8',
    )} 字节，key id ${keyA.keyIdHex}\n`,
);
