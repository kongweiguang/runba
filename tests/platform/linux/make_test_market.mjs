#!/usr/bin/env node
// @author kongweiguang
// 用既有市场签名模块为 P23 Linux 隔离验收生成临时签名市场：只签当前真实
// official calculator .runba 包，测试私钥为公开固定种子 16，仅写入临时目录，
// 不读取正式密钥、不联网、不改插件仓或市场仓。
import { copyFileSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { createHash } from "node:crypto";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

const [packagePath, pluginJsonPath, outDir, signatureModulePath] = process.argv.slice(2);
if (!packagePath || !pluginJsonPath || !outDir || !signatureModulePath) {
  console.error("用法: make_test_market.mjs <package.runba> <plugin.json> <out-dir> <signature.mjs>");
  process.exit(2);
}
const manifest = JSON.parse(readFileSync(pluginJsonPath, "utf8"));
const packageBytes = readFileSync(packagePath);
const sha256 = createHash("sha256").update(packageBytes).digest("hex");
const marketModule = await import(pathToFileURL(resolve(signatureModulePath)).href);
const seed = Buffer.alloc(32, 16);
const pair = marketModule.createKeyPairFromSeed(seed);
const publicKeyText = marketModule.encodePublicKey(pair.publicKey, {
  untrustedComment: "Runba official plugins acceptance test key",
});
const catalog = {
  schemaVersion: 1,
  sequence: 1,
  plugins: [
    {
      id: manifest.id,
      name: manifest.name,
      summary: manifest.description,
      publisher: { id: "runba", name: "Runba" },
      categories: ["utilities"],
      icon: `https://cdn.runba.test/icons/${manifest.id}.png`,
      versions: [
        {
          version: manifest.version,
          apiVersion: manifest.apiVersion,
          minHostVersion: manifest.minHostVersion,
          platforms: manifest.platforms,
          runtime: manifest.runtime,
          download: {
            // 使用与市场目录同一测试域名，兼容既有隔离传输实现；仍只读取本地临时目录。
            url: `https://market.runba.test/packages/${manifest.id}-${manifest.version}.runba`,
            size: packageBytes.length,
            sha256,
          },
          permissions: manifest.permissions,
          publishedAt: "2026-12-14T00:00:00Z",
        },
      ],
    },
  ],
};
const catalogBytes = Buffer.from(`${JSON.stringify(catalog, null, 2)}\n`, "utf8");
const signed = marketModule.signCatalog(catalogBytes, pair.privateKey, {
  sequence: 1,
  untrustedComment: "Runba official plugins acceptance signature",
});
const verified = marketModule.verifyCatalogSignature({
  catalogBytes,
  signatureText: signed.signatureText,
  publicKey: pair.publicKey,
});
if (verified.sequence !== 1) throw new Error("测试市场签名自检序号不符");

const out = resolve(outDir);
mkdirSync(join(out, "packages"), { recursive: true });
writeFileSync(join(out, "catalog.json"), catalogBytes);
writeFileSync(join(out, "catalog.json.minisig"), signed.signatureText, "utf8");
writeFileSync(join(out, "public-key.txt"), publicKeyText, "utf8");
copyFileSync(packagePath, join(out, "packages", `${manifest.id}-${manifest.version}.runba`));
const summary = {
  pluginId: manifest.id,
  version: manifest.version,
  packageSha256: sha256,
  sequence: 1,
  catalogSha256: marketModule.digestCatalog(catalogBytes),
  keyIdHex: signed.keyIdHex,
  publicKey: publicKeyText,
};
writeFileSync(join(out, "market-summary.json"), `${JSON.stringify(summary, null, 2)}\n`, "utf8");
console.log(JSON.stringify(summary));
