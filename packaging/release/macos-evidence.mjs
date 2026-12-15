#!/usr/bin/env node
// @author kongweiguang
//! P24 macOS 正式产物独立签名/公证/图标证据采集（仅在受保护 macOS 执行器运行）。
//!
//! 设计原因与约束：
//! - package.sh 的 manifest 布尔字段不能单独作为正式证据；本脚本重新挂载只读 DMG，独立执行
//!   codesign、stapler、spctl、plutil、图标头与零插件布局检查，并把实际观测到的签名权威、
//!   TeamIdentifier、CDHash、DMG/清单哈希等写入 JSON 证据，供 release-check.mjs 正式模式复核。
//! - 只读操作发行产物与系统温度目录挂载点，不读取私钥/钥匙串/用户数据，不签名、不公证、
//!   不发布；挂载点无论成功失败都在 finally 中卸载并清理。

import crypto from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { spawnSync } from "node:child_process";

const VERSION_RE = /^(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)$/u;

/** 校验断言；失败立即抛错，避免写出半可信或不完整证据。 */
function ensure(condition, message) {
  if (!condition) throw new Error(message);
}

/** 分块读取文件计算 SHA-256，避免把大型 DMG 整体读入内存。 */
function sha256File(file) {
  const fd = fs.openSync(file, "r");
  const hash = crypto.createHash("sha256");
  const buffer = Buffer.allocUnsafe(1024 * 1024);
  try {
    for (;;) {
      const read = fs.readSync(fd, buffer, 0, buffer.length, null);
      if (read === 0) break;
      hash.update(buffer.subarray(0, read));
    }
  } finally {
    fs.closeSync(fd);
  }
  return hash.digest("hex");
}

/** 读取 UTF-8 文本并去可选 BOM，保证清单与校验文件解析一致。 */
function readText(file) {
  const text = fs.readFileSync(file, "utf8");
  return text.charCodeAt(0) === 0xfeff ? text.slice(1) : text;
}

/** 确认路径是非空普通文件且不是符号链接，防止证据检查跟随链接越界。 */
function requireRegularFile(file, label, allowEmpty = false) {
  let stat;
  try {
    stat = fs.lstatSync(file);
  } catch (error) {
    throw new Error(`${label} 缺失：${file}（${error instanceof Error ? error.message : String(error)}）`);
  }
  ensure(!stat.isSymbolicLink(), `${label} 不能是符号链接：${file}`);
  ensure(stat.isFile(), `${label} 不是普通文件：${file}`);
  if (!allowEmpty) ensure(stat.size > 0, `${label} 为空文件：${file}`);
  return stat;
}

/** 执行外部只读 macOS 工具并保留尾部输出；超时或非零退出立即失败，不吞错误。 */
function runTool(command, args, label, timeout = 120000) {
  const result = spawnSync(command, args, {
    encoding: "utf8",
    timeout,
    windowsHide: true,
    maxBuffer: 16 * 1024 * 1024,
  });
  if (result.error) {
    throw new Error(`${label} 无法启动：${result.error.message}`);
  }
  if (result.status !== 0) {
    const tail = `${result.stdout ?? ""}\n${result.stderr ?? ""}`.trim().split(/\r?\n/u).slice(-8).join("\n");
    throw new Error(`${label} 失败（退出码 ${result.status}）：${tail}`);
  }
  return { stdout: result.stdout ?? "", stderr: result.stderr ?? "" };
}

/** 解析 `--key value` 参数并拒绝未知/缺值/重复，避免误把错误路径当通过。 */
function parseArgs(argv) {
  const allowed = ["--dist", "--arch", "--version", "--out"];
  const values = {};
  let index = 0;
  while (index < argv.length) {
    const key = argv[index];
    ensure(allowed.includes(key), `未知参数：${key}`);
    ensure(!(key in values), `参数重复：${key}`);
    ensure(index + 1 < argv.length && !argv[index + 1].startsWith("--"), `参数 ${key} 缺少值`);
    values[key] = argv[index + 1];
    index += 2;
  }
  for (const required of allowed) ensure(values[required] !== undefined, `缺少参数 ${required}`);
  return values;
}

/** 从 codesign -dv 文本提取权威、TeamIdentifier、CDHash 与可选 hardened runtime；缺关键项即失败。 */
function parseCodesignDetails(details, label, requireRuntime) {
  ensure(!/Signature=adhoc/iu.test(details), `${label} 是 ad-hoc 签名，不是 Developer ID 正式签名`);
  const authorityMatch = details.match(/^Authority=(.+)$/mu);
  ensure(authorityMatch !== null && authorityMatch[1].includes("Developer ID Application"), `${label} 缺少 Developer ID Application 权威`);
  const teamMatch = details.match(/^TeamIdentifier=([A-Z0-9]+)$/mu);
  ensure(teamMatch !== null, `${label} 缺少 TeamIdentifier`);
  const cdHashMatch = details.match(/^CDHash=([0-9a-fA-F]{40,64})$/mu);
  ensure(cdHashMatch !== null, `${label} 缺少 CDHash`);
  if (requireRuntime) ensure(/flags=.*runtime/u.test(details), `${label} 缺少 hardened runtime`);
  return {
    authority: authorityMatch[1].trim(),
    teamIdentifier: teamMatch[1],
    cdHash: cdHashMatch[1].toLowerCase(),
  };
}

/** 递归检查应用包不含符号链接、插件包或 plugin.json，资源目录只保留 AppIcon.icns。 */
function assertAppPayloadClean(appDir) {
  const visit = (directory, relative) => {
    for (const entry of fs.readdirSync(directory, { withFileTypes: true })) {
      const fullPath = path.join(directory, entry.name);
      const rel = relative === "" ? entry.name : `${relative}/${entry.name}`;
      const stat = fs.lstatSync(fullPath);
      ensure(!stat.isSymbolicLink(), `Runba.app 内不允许符号链接：${rel}`);
      ensure(!entry.name.toLowerCase().endsWith(".runba"), `Runba.app 不应包含插件包：${rel}`);
      ensure(entry.name !== "plugin.json", `Runba.app 不应包含插件清单：${rel}`);
      ensure(!entry.name.toLowerCase().startsWith("plugins"), `Runba.app 不应包含插件目录：${rel}`);
      if (stat.isDirectory()) visit(fullPath, rel);
    }
  };
  visit(appDir, "");
  const resources = fs.readdirSync(path.join(appDir, "Contents", "Resources"), { withFileTypes: true });
  ensure(
    resources.length === 1 && resources[0].isFile() && resources[0].name === "AppIcon.icns",
    "Runba.app/Contents/Resources 必须只包含 AppIcon.icns",
  );
  const macosDir = fs.readdirSync(path.join(appDir, "Contents", "MacOS"), { withFileTypes: true });
  const binaryNames = macosDir.filter((entry) => entry.isFile()).map((entry) => entry.name).sort();
  ensure(
    JSON.stringify(binaryNames) === JSON.stringify(["runba", "runba-plugin-host", "runba-script-worker"]),
    `Runba.app/Contents/MacOS 必须恰好三件可执行文件，实际：${binaryNames.join(", ")}`,
  );
}

/** 原子写出证据 JSON，防止中断留下半写证据；证据只包含公开元数据与文件摘要。 */
function writeJsonAtomic(file, value) {
  fs.mkdirSync(path.dirname(file), { recursive: true });
  const temp = `${file}.tmp-${process.pid}`;
  try {
    fs.writeFileSync(temp, `${JSON.stringify(value, null, 2)}\n`, "utf8");
    fs.renameSync(temp, file);
  } finally {
    if (fs.existsSync(temp)) fs.rmSync(temp, { force: true });
  }
}

/** 主流程：验证参数与 Darwin 环境后挂载 DMG，执行完整独立校验并写出证据。 */
function main(argv) {
  const args = parseArgs(argv);
  ensure(process.platform === "darwin", "macOS 签名/公证证据脚本只能在 Darwin 实机运行；不会在非 macOS 伪造证据");
  ensure(VERSION_RE.test(args["--version"]), `版本必须是纯数字 X.Y.Z：${args["--version"]}`);
  ensure(args["--arch"] === "x64" || args["--arch"] === "arm64", `架构只接受 x64 或 arm64：${args["--arch"]}`);
  const arch = args["--arch"];
  const version = args["--version"];
  const dist = path.resolve(args["--dist"]);
  const out = path.resolve(args["--out"]);
  const distStat = fs.lstatSync(dist);
  ensure(!distStat.isSymbolicLink() && distStat.isDirectory(), `产物目录不是普通目录：${dist}`);
  const dmgName = `Runba-${version}-macos-${arch}.dmg`;
  const shaName = `${dmgName}.sha256`;
  const manifestName = `Runba-${version}-macos-${arch}.manifest.json`;
  const dmgPath = path.join(dist, dmgName);
  const shaPath = path.join(dist, shaName);
  const manifestPath = path.join(dist, manifestName);
  requireRegularFile(dmgPath, "macOS DMG");
  requireRegularFile(shaPath, "macOS 校验文件");
  requireRegularFile(manifestPath, "macOS 清单");
  const dmgSha = sha256File(dmgPath);
  const manifestSha = sha256File(manifestPath);
  const sumsText = readText(shaPath).trim();
  const sumsMatch = /^([0-9a-fA-F]{64})  (.+)$/u.exec(sumsText);
  ensure(sumsMatch !== null && sumsMatch[2] === dmgName, "macOS .dmg.sha256 格式或文件名非法");
  ensure(sumsMatch[1].toLowerCase() === dmgSha, "macOS .dmg.sha256 与 DMG 实际摘要不一致");
  let manifest;
  try {
    manifest = JSON.parse(readText(manifestPath));
  } catch (error) {
    throw new Error(`macOS 清单不是合法 JSON：${error instanceof Error ? error.message : String(error)}`);
  }
  ensure(manifest.format === "runba-macos-package-v1", "macOS 清单 format 错误");
  ensure(manifest.version === version && manifest.arch === arch, "macOS 清单版本/架构不匹配");
  ensure(manifest.mode === "formal-release" && manifest.formalRelease === true, "macOS 清单必须由 formal-release 模式产出");
  ensure(manifest.signing === "developer-id" && manifest.notarization === "accepted-stapled", "macOS 清单签名/公证状态不是正式通过");
  ensure(manifest.dmg?.file === dmgName && manifest.dmg?.sha256 === dmgSha && Number(manifest.dmg?.bytes) === fs.lstatSync(dmgPath).size, "macOS 清单 DMG 摘要/大小与文件不一致");
  const manifestBinaries = Array.isArray(manifest.binaries) ? manifest.binaries : [];
  ensure(manifestBinaries.length === 3, "macOS 清单 binaries 必须为三件");

  const mountDir = fs.mkdtempSync(path.join(os.tmpdir(), "runba-macos-evidence-"));
  let attached = false;
  try {
    runTool("hdiutil", ["attach", "-nobrowse", "-readonly", "-mountpoint", mountDir, dmgPath], "hdiutil attach");
    attached = true;
    const appDir = path.join(mountDir, "Runba.app");
    ensure(fs.existsSync(appDir), "DMG 内缺少 Runba.app");
    assertAppPayloadClean(appDir);
    const plistPath = path.join(appDir, "Contents", "Info.plist");
    requireRegularFile(plistPath, "Info.plist");
    runTool("plutil", ["-lint", plistPath], "plutil lint");
    const plistVersion = runTool("plutil", ["-extract", "CFBundleShortVersionString", "raw", "-o", "-", plistPath], "plutil 版本读取").stdout.trim();
    ensure(plistVersion === version, `Info.plist 版本不一致：${plistVersion}`);
    const iconName = runTool("plutil", ["-extract", "CFBundleIconFile", "raw", "-o", "-", plistPath], "plutil 图标读取").stdout.trim();
    ensure(iconName === "AppIcon", `Info.plist CFBundleIconFile 必须为 AppIcon：${iconName}`);
    const iconPath = path.join(appDir, "Contents", "Resources", "AppIcon.icns");
    const iconStat = requireRegularFile(iconPath, "AppIcon.icns");
    const iconFd = fs.openSync(iconPath, "r");
    let iconMagic = "";
    try {
      const head = Buffer.alloc(4);
      ensure(fs.readSync(iconFd, head, 0, 4, 0) === 4, "AppIcon.icns 头部不足 4 字节");
      iconMagic = head.toString("ascii");
    } finally {
      fs.closeSync(iconFd);
    }
    ensure(iconMagic === "icns", `AppIcon.icns 文件头非法：${iconMagic}`);
    runTool("codesign", ["--verify", "--deep", "--strict", "--verbose=2", appDir], "codesign app 校验");
    for (const binary of ["runba", "runba-plugin-host", "runba-script-worker"]) {
      runTool("codesign", ["--verify", "--strict", "--verbose=2", path.join(appDir, "Contents", "MacOS", binary)], `codesign ${binary} 校验`);
    }
    const appDetailsOutput = runTool("codesign", ["-dv", "--verbose=4", appDir], "codesign app 详情");
    const appDetails = parseCodesignDetails(
      `${appDetailsOutput.stdout}\n${appDetailsOutput.stderr}`,
      "Runba.app",
      true,
    );
    const dmgDetailsOutput = runTool("codesign", ["-dv", "--verbose=4", dmgPath], "codesign DMG 详情");
    const dmgDetails = parseCodesignDetails(
      `${dmgDetailsOutput.stdout}\n${dmgDetailsOutput.stderr}`,
      dmgName,
      false,
    );
    runTool("xcrun", ["stapler", "validate", appDir], "stapler app 票据校验");
    runTool("xcrun", ["stapler", "validate", dmgPath], "stapler DMG 票据校验");
    runTool("spctl", ["--assess", "--type", "execute", "--verbose=4", appDir], "spctl app Gatekeeper 校验");
    runTool("spctl", ["--assess", "--type", "open", "--context", "context:primary-signature", "--verbose=4", dmgPath], "spctl DMG Gatekeeper 校验");

    const evidence = {
      schemaVersion: 1,
      tool: "packaging/release/macos-evidence.mjs",
      version,
      arch,
      generatedAtUtc: new Date().toISOString(),
      manifest: { name: manifestName, sha256: manifestSha },
      dmg: {
        name: dmgName,
        size: fs.lstatSync(dmgPath).size,
        sha256: dmgSha,
        staplerValidated: true,
        spctlAccepted: true,
        codeSign: dmgDetails,
      },
      app: {
        path: "Runba.app",
        codesignValid: true,
        hardenedRuntime: true,
        authority: appDetails.authority,
        teamIdentifier: appDetails.teamIdentifier,
        cdHash: appDetails.cdHash,
        staplerValidated: true,
        spctlAccepted: true,
        infoPlistVersion: plistVersion,
        icon: { path: "Contents/Resources/AppIcon.icns", magic: iconMagic, bytes: iconStat.size },
      },
      binaries: [
        { path: "Contents/MacOS/runba", codesignValid: true },
        { path: "Contents/MacOS/runba-script-worker", codesignValid: true },
        { path: "Contents/MacOS/runba-plugin-host", codesignValid: true },
      ],
    };
    writeJsonAtomic(out, evidence);
    console.log(`[macos-evidence] 通过：DMG/codesign/公证票据/Gatekeeper/AppIcon.icns 均复核成功 manifestSha256=${manifestSha}`);
    return 0;
  } finally {
    if (attached) {
      try {
        runTool("hdiutil", ["detach", mountDir, "-quiet"], "hdiutil detach", 60000);
      } catch {
        // 卸载失败不掩盖主错误；仍尝试移除空临时目录并在失败时保留供排查。
      }
    }
    if (fs.existsSync(mountDir)) fs.rmSync(mountDir, { recursive: true, force: true });
  }
}

try {
  process.exitCode = main(process.argv.slice(2));
} catch (error) {
  console.error(`[macos-evidence][FAIL] ${error instanceof Error ? error.message : String(error)}`);
  process.exitCode = 1;
}
