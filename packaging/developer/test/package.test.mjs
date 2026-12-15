// @author kongweiguang

//! P24d2 输出安全回归：验证交付物只替换自己生成的固定文件，失败中途回滚保留上一版与
//! 无关文件；发生前置失败时不得清空/误删既有输出目录。

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import {
  OWNED_OUTPUT_FILES,
  assertPreviewCatalogCompatible,
  replaceGeneratedFiles,
  runPackaging,
} from "../package.mjs";

/** 在系统临时目录创建独立测试根，测试结束由调用方清理，避免触碰真实 dist。 */
function makeTempRoot() {
  return fs.mkdtempSync(path.join(os.tmpdir(), "runba-p24d-test-"));
}

/** 构造覆盖全部自有输出文件名的测试载荷，内容带批次标记便于断言替换或回滚。 */
function makeDeliverables(tag) {
  return OWNED_OUTPUT_FILES.map((name) => ({
    name,
    data: Buffer.from(`${tag}:${name}\n`, "utf8"),
  }));
}

/** 写入一组旧版自有文件与无关文件，模拟真实 dist/developer 中已有上一版交付物的状态。 */
function seedExistingOutput(outRoot, tag) {
  fs.mkdirSync(outRoot, { recursive: true });
  for (const name of OWNED_OUTPUT_FILES) {
    fs.writeFileSync(path.join(outRoot, name), `old:${tag}:${name}\n`, "utf8");
  }
  fs.writeFileSync(path.join(outRoot, "unrelated.txt"), "不要删除我\n", "utf8");
  fs.mkdirSync(path.join(outRoot, "keep-dir"), { recursive: true });
  fs.writeFileSync(path.join(outRoot, "keep-dir", "notes.md"), "# 保留\n", "utf8");
}

/** 列出目录内相对路径，供断言无关文件保留与临时暂存目录清理。 */
function listRelative(root, rel = "") {
  const out = [];
  for (const entry of fs.readdirSync(path.join(root, ...rel.split("/").filter(Boolean)), {
    withFileTypes: true,
  })) {
    const child = rel === "" ? entry.name : `${rel}/${entry.name}`;
    if (entry.isDirectory()) out.push(...listRelative(root, child));
    else out.push(child);
  }
  return out.sort();
}

/** 用原始目录字节模拟验签后得到的序号与摘要，避免 JSON 重序列化掩盖字节差异。 */
function verifiedCatalog(bytes) {
  return {
    sequence: JSON.parse(bytes.toString("utf8")).sequence,
    catalogSha256: createHash("sha256").update(bytes).digest("hex"),
  };
}

/** 首发和序号 1 升级均可打包；同序号必须允许原始目录不变的重打。 */
test("试用目录基线缺失、序号递增及同字节重打允许通过", () => {
  const tempRoot = makeTempRoot();
  try {
    const preview = path.join(tempRoot, "catalog.json");
    const first = Buffer.from('{"schemaVersion":1,"sequence":1,"plugins":[]}\n');
    const next = Buffer.from('{"schemaVersion":1,"sequence":2,"plugins":[]}\n');
    assert.doesNotThrow(() => assertPreviewCatalogCompatible(verifiedCatalog(next), preview));
    fs.writeFileSync(preview, first);
    assert.doesNotThrow(() => assertPreviewCatalogCompatible(verifiedCatalog(next), preview));
    fs.writeFileSync(preview, next);
    assert.doesNotThrow(() => assertPreviewCatalogCompatible(verifiedCatalog(next), preview));
    assert.deepEqual(fs.readFileSync(preview), next, "比较过程不应修改已分发目录");
  } finally {
    fs.rmSync(tempRoot, { recursive: true, force: true });
  }
});

/** 即使 JSON 语义相同，待签名的目录字节变化也会让客户端拒绝同序号目录。 */
test("试用目录拒绝降序和同序号不同原始字节，并保留基线", () => {
  const tempRoot = makeTempRoot();
  try {
    const preview = path.join(tempRoot, "catalog.json");
    const published = Buffer.from('{"schemaVersion":1,"sequence":2,"plugins":[]}\n');
    const sameSequence = Buffer.from('{"schemaVersion": 1, "sequence": 2, "plugins": []}\n');
    const older = Buffer.from('{"schemaVersion":1,"sequence":1,"plugins":[]}\n');
    fs.writeFileSync(preview, published);
    assert.throws(() => assertPreviewCatalogCompatible(verifiedCatalog(sameSequence), preview), /相同但摘要不同/u);
    assert.throws(() => assertPreviewCatalogCompatible(verifiedCatalog(older), preview), /拒绝回退/u);
    assert.deepEqual(fs.readFileSync(preview), published);
  } finally {
    fs.rmSync(tempRoot, { recursive: true, force: true });
  }
});

/** 重新检查基线时必须发现构建期间的新目录或损坏，避免把异常当作首次交付。 */
test("试用目录变化或损坏时再次检查失败关闭", () => {
  const tempRoot = makeTempRoot();
  try {
    const preview = path.join(tempRoot, "catalog.json");
    const current = verifiedCatalog(Buffer.from('{"schemaVersion":1,"sequence":2,"plugins":[]}'));
    fs.writeFileSync(preview, '{"schemaVersion":1,"sequence":1,"plugins":[]}');
    assert.doesNotThrow(() => assertPreviewCatalogCompatible(current, preview));
    fs.writeFileSync(preview, '{"schemaVersion":1,"sequence":2,"plugins":["changed"]}');
    assert.throws(() => assertPreviewCatalogCompatible(current, preview), /相同但摘要不同/u);
    for (const invalid of ["{", "null", "[]", '{"schemaVersion":1,"sequence":0}', '{"schemaVersion":1,"sequence":1.5}', '{"schemaVersion":2,"sequence":2}']) {
      fs.writeFileSync(preview, invalid);
      assert.throws(() => assertPreviewCatalogCompatible(current, preview), /已分发的试用目录/u);
      assert.equal(fs.readFileSync(preview, "utf8"), invalid);
    }
    fs.rmSync(preview);
    fs.mkdirSync(preview);
    assert.throws(() => assertPreviewCatalogCompatible(current, preview), /无法读取已分发的试用目录/u);
    assert.ok(fs.statSync(preview).isDirectory());
  } finally {
    fs.rmSync(tempRoot, { recursive: true, force: true });
  }
});

test("replaceGeneratedFiles 成功时只替换自有文件并保留无关文件", () => {
  const tempRoot = makeTempRoot();
  try {
    const outRoot = path.join(tempRoot, "developer");
    seedExistingOutput(outRoot, "v1");
    const result = replaceGeneratedFiles(outRoot, makeDeliverables("v2"));
    assert.equal(result.replaced, OWNED_OUTPUT_FILES.length);
    for (const name of OWNED_OUTPUT_FILES) {
      assert.equal(fs.readFileSync(path.join(outRoot, name), "utf8"), `v2:${name}\n`);
    }
    assert.equal(fs.readFileSync(path.join(outRoot, "unrelated.txt"), "utf8"), "不要删除我\n");
    assert.equal(fs.readFileSync(path.join(outRoot, "keep-dir", "notes.md"), "utf8"), "# 保留\n");
    assert.equal(
      listRelative(outRoot).some((item) => item.startsWith(".p24d-stage-")),
      false,
      "成功后不应残留暂存目录",
    );
  } finally {
    fs.rmSync(tempRoot, { recursive: true, force: true });
  }
});

test("replaceGeneratedFiles 中途失败逆序回滚，恢复上一版并清理新文件与暂存目录", () => {
  const tempRoot = makeTempRoot();
  try {
    const outRoot = path.join(tempRoot, "developer");
    fs.mkdirSync(outRoot, { recursive: true });
    // 只预置部分自有文件：验证已存在的旧文件被恢复、原本不存在的新文件被完全移除。
    fs.writeFileSync(path.join(outRoot, OWNED_OUTPUT_FILES[0]), "old-kit\n", "utf8");
    fs.writeFileSync(path.join(outRoot, "MANIFEST.json"), "old-manifest\n", "utf8");
    fs.writeFileSync(path.join(outRoot, "unrelated.txt"), "保留\n", "utf8");
    const beforeList = listRelative(outRoot);
    assert.throws(
      () =>
        replaceGeneratedFiles(outRoot, makeDeliverables("v2"), {
          failAfterReplacements: 3,
        }),
      /模拟替换中途失败/u,
    );
    assert.equal(fs.readFileSync(path.join(outRoot, OWNED_OUTPUT_FILES[0]), "utf8"), "old-kit\n");
    assert.equal(fs.readFileSync(path.join(outRoot, "MANIFEST.json"), "utf8"), "old-manifest\n");
    assert.equal(fs.existsSync(path.join(outRoot, OWNED_OUTPUT_FILES[1])), false);
    assert.equal(fs.existsSync(path.join(outRoot, "verification.json")), false);
    assert.equal(fs.existsSync(path.join(outRoot, "SHA256SUMS")), false);
    assert.equal(fs.readFileSync(path.join(outRoot, "unrelated.txt"), "utf8"), "保留\n");
    assert.deepEqual(listRelative(outRoot), beforeList, "失败后文件集合必须与处理前一致");
  } finally {
    fs.rmSync(tempRoot, { recursive: true, force: true });
  }
});

test("replaceGeneratedFiles 拒绝覆盖目录或符号链接目标且不改动任何旧文件", () => {
  const tempRoot = makeTempRoot();
  try {
    const outRoot = path.join(tempRoot, "developer");
    seedExistingOutput(outRoot, "v1");
    fs.rmSync(path.join(outRoot, "MANIFEST.json"));
    fs.mkdirSync(path.join(outRoot, "MANIFEST.json"));
    fs.writeFileSync(path.join(outRoot, "MANIFEST.json", "sentinel.txt"), "目录不能被当文件删除\n");
    const before = listRelative(outRoot);
    assert.throws(
      () => replaceGeneratedFiles(outRoot, makeDeliverables("v2")),
      /拒绝覆盖非普通文件/u,
    );
    assert.deepEqual(listRelative(outRoot), before);
    assert.equal(
      fs.readFileSync(path.join(outRoot, "MANIFEST.json", "sentinel.txt"), "utf8"),
      "目录不能被当文件删除\n",
    );
    assert.equal(fs.readFileSync(path.join(outRoot, OWNED_OUTPUT_FILES[0]), "utf8"), `old:v1:${OWNED_OUTPUT_FILES[0]}\n`);
  } finally {
    fs.rmSync(tempRoot, { recursive: true, force: true });
  }
});

test("runPackaging 前置失败不触碰既有输出目录与无关文件", () => {
  const tempRoot = makeTempRoot();
  try {
    const outRoot = path.join(tempRoot, "developer");
    seedExistingOutput(outRoot, "v1");
    const before = Object.fromEntries(
      listRelative(outRoot).map((rel) => [
        rel,
        fs.readFileSync(path.join(outRoot, ...rel.split("/")), "utf8"),
      ]),
    );
    assert.throws(
      () => runPackaging({ outRoot, quiet: true, failBeforeVerify: true }),
      /注入失败/u,
    );
    const after = Object.fromEntries(
      listRelative(outRoot).map((rel) => [
        rel,
        fs.readFileSync(path.join(outRoot, ...rel.split("/")), "utf8"),
      ]),
    );
    assert.deepEqual(after, before, "打包失败不得丢失上一版或误删无关文件");
  } finally {
    fs.rmSync(tempRoot, { recursive: true, force: true });
  }
});
