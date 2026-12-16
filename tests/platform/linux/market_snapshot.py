#!/usr/bin/env python3
# @author kongweiguang
# P25l Linux 离线测试市场辅助：安全解包官方六包测试市场 ZIP、校验 P24k6 的
# artifacts/ 布局与六款原始 ID 包摘要、计算快照整目录只读摘要，并核对真实
# `runba --test-market` 启动后的插件中心缓存代数与安装注册表来源枚举。
import hashlib
import json
import os
from pathlib import Path
import sys
import zipfile

EXPECTED_SEQUENCE = 2
# 本次验收锁定用户指定的六包版本，防止旧市场和旧制品彼此一致时误报通过。
EXPECTED_VERSION = "1.0.1"
EXPECTED_IDS = {
    "runba.calculator",
    "runba.clipboard",
    "runba.code-helper",
    "runba.json-editor",
    "runba.password",
    "runba.qrcode",
}


# 计算文件 SHA-256；只读快照与注册表摘要校验统一使用小写十六进制。
def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


# 读取并校验必需普通文件；拒绝符号链接、空文件与越出根目录的路径。
def require_regular_file(root: Path, relative: str) -> Path:
    path = root / relative
    if not path.exists():
        raise RuntimeError(f"缺少必需文件：{relative}")
    if path.is_symlink() or not path.is_file():
        raise RuntimeError(f"必需路径不是普通文件：{relative}")
    resolved = path.resolve()
    if not resolved.is_relative_to(root.resolve()):
        raise RuntimeError(f"文件越出根目录：{relative}")
    return path


# 安全解包 ZIP：只接受普通文件且路径名不含绝对路径、反斜杠或 ..，避免测试夹具路径穿越。
def safe_extract(zip_path: Path, dest: Path) -> None:
    if not zip_path.is_file():
        raise RuntimeError(f"测试市场 ZIP 不存在：{zip_path.name}")
    dest.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(zip_path) as archive:
        for info in archive.infolist():
            name = info.filename
            if not name or name.startswith("/") or "\\" in name:
                raise RuntimeError(f"ZIP 条目路径非法：{name!r}")
            parts = [part for part in name.split("/") if part not in ("", ".")]
            if any(part == ".." for part in parts):
                raise RuntimeError(f"ZIP 条目包含父目录：{name!r}")
            target = dest.joinpath(*parts)
            if info.is_dir():
                target.mkdir(parents=True, exist_ok=True)
                continue
            target.parent.mkdir(parents=True, exist_ok=True)
            with archive.open(info) as source, open(target, "wb") as output:
                while True:
                    chunk = source.read(64 * 1024)
                    if not chunk:
                        break
                    output.write(chunk)


# 计算目录整树只读摘要：按相对路径排序，每行记录路径/大小/文件 SHA-256 后再做 SHA-256。
def directory_digest(root: Path) -> dict:
    lines = []
    total_bytes = 0
    files = sorted(
        (path for path in root.rglob("*") if path.is_file()),
        key=lambda path: path.relative_to(root).as_posix(),
    )
    for path in files:
        relative = path.relative_to(root).as_posix()
        data = path.read_bytes()
        total_bytes += len(data)
        lines.append(f"{relative}|{len(data)}|{sha256_bytes(data)}\n")
    return {
        "digest": sha256_bytes("".join(lines).encode("utf-8")),
        "fileCount": len(files),
        "bytes": total_bytes,
    }


# 定位解包后的快照根：允许 ZIP 顶层为单个市场目录或直接为根文件。
def locate_snapshot_root(extracted: Path) -> Path:
    if (extracted / "catalog.json").is_file():
        return extracted
    directories = [path for path in extracted.iterdir() if path.is_dir()]
    if len(directories) == 1 and (directories[0] / "catalog.json").is_file():
        return directories[0]
    raise RuntimeError("解包目录中未找到唯一测试市场根")


# 序号 1 已被旧试用版缓存。核对新快照中每款插件自己的清单，避免把套件版本当成包版本。
def validate_snapshot(root: Path) -> dict:
    catalog_path = require_regular_file(root, "catalog.json")
    signature_path = require_regular_file(root, "catalog.json.minisig")
    require_regular_file(root, "public-key.txt")
    artifacts = root / "artifacts"
    if not artifacts.is_dir() or artifacts.is_symlink():
        raise RuntimeError("测试市场缺少普通 artifacts 目录")
    catalog_bytes = catalog_path.read_bytes()
    catalog = json.loads(catalog_bytes.decode("utf-8"))
    if catalog.get("schemaVersion") != 1 or catalog.get("sequence") != EXPECTED_SEQUENCE:
        raise RuntimeError(
            f"目录基本信息不符：schema={catalog.get('schemaVersion')} sequence={catalog.get('sequence')}"
        )
    plugins = catalog.get("plugins")
    if not isinstance(plugins, list) or len(plugins) != 6:
        raise RuntimeError("测试市场目录必须恰好包含六款插件")
    ids = {plugin.get("id") for plugin in plugins}
    if ids != EXPECTED_IDS:
        raise RuntimeError(f"测试市场插件 ID 不是六个原 ID：{sorted(ids)}")
    expected_by_id = {}
    expected_path = root / "expected.json"
    if expected_path.is_file():
        expected = json.loads(expected_path.read_text(encoding="utf-8"))
        expected_by_id = {item["id"]: item for item in expected.get("plugins", [])}
    packages = {}
    for plugin in plugins:
        plugin_id = plugin["id"]
        versions = plugin.get("versions", [])
        if len(versions) != 1:
            raise RuntimeError(f"{plugin_id} 应只有一个目录版本")
        version = versions[0]
        package_version = version["version"]
        if package_version != EXPECTED_VERSION:
            raise RuntimeError(f"{plugin_id} 版本应为 {EXPECTED_VERSION}，实际 {package_version}")
        download = version.get("download", {})
        filename = f"{plugin_id}-{package_version}.runba"
        if "/" in filename or "\\" in filename or ":" in filename:
            raise RuntimeError(f"{plugin_id} 版本包含路径分隔符")
        expected_url = f"https://cdn.runba.test/packages/{filename}"
        if download.get("url") != expected_url:
            raise RuntimeError(f"{plugin_id} 下载 URL 不符合测试快照约定")
        artifact = require_regular_file(root, f"artifacts/{filename}")
        data = artifact.read_bytes()
        actual_sha = sha256_bytes(data)
        if download.get("size") != len(data) or download.get("sha256") != actual_sha:
            raise RuntimeError(f"{plugin_id} 包大小或 SHA-256 与目录不一致")
        with zipfile.ZipFile(artifact) as package:
            manifest = json.loads(package.read("plugin.json"))
        if manifest.get("id") != plugin_id or manifest.get("version") != package_version:
            raise RuntimeError(f"{plugin_id} 包内版本或 ID 与目录不一致")
        expected = expected_by_id.get(plugin_id)
        if expected is not None:
            if (
                expected.get("version") != package_version
                or expected.get("sha256") != actual_sha
                or expected.get("size") != len(data)
                or expected.get("artifact") != f"artifacts/{filename}"
            ):
                raise RuntimeError(f"{plugin_id} 与 expected.json 不一致")
        packages[plugin_id] = {
            "version": package_version,
            "size": len(data),
            "sha256": actual_sha,
            "artifact": f"artifacts/{filename}",
        }
    meta_path = root / "test-market.json"
    key_id_hex = None
    if meta_path.is_file():
        meta = json.loads(meta_path.read_text(encoding="utf-8"))
        if meta.get("testOnly") is not True or meta.get("official") is not False:
            raise RuntimeError("test-market.json 必须声明 testOnly=true 且 official=false")
        layout = meta.get("layout", {})
        if layout.get("artifactDirectory") != "artifacts" or layout.get("catalogDownloadPrefix") != "/packages/":
            raise RuntimeError("test-market.json 缺少 P24k6 artifacts/ 与 /packages/ 布局映射")
        if meta.get("catalogSha256") != sha256_bytes(catalog_bytes):
            raise RuntimeError("test-market.json catalogSha256 与目录不一致")
        if meta.get("signatureSha256") != sha256_bytes(signature_path.read_bytes()):
            raise RuntimeError("test-market.json signatureSha256 与签名文件不一致")
        key_id_hex = meta.get("keyIdHex")
    if expected_path.is_file() and key_id_hex is None:
        expected = json.loads(expected_path.read_text(encoding="utf-8"))
        key_id_hex = expected.get("keyIdHex")
    if not key_id_hex:
        raise RuntimeError("测试市场快照缺少 keyIdHex 元数据")
    digest = directory_digest(root)
    return {
        "root": str(root.resolve()),
        "sequence": catalog["sequence"],
        "keyIdHex": key_id_hex,
        "pluginOrder": [plugin["id"] for plugin in plugins],
        "packages": packages,
        "catalogSha256": sha256_bytes(catalog_bytes),
        "signatureSha256": sha256_bytes(signature_path.read_bytes()),
        "fileCount": digest["fileCount"],
        "bytes": digest["bytes"],
        "digest": digest["digest"],
    }


# 核对离线测试市场 ZIP 内嵌六包与插件仓最新 dist/artifacts 六包逐字节一致，
# 旧产物可能保留在同一目录，按 ZIP 中每个原 ID 的唯一包与同名构建产物比对。
def verify_zip_matches_artifacts(zip_path: Path, artifacts_dir: Path) -> dict:
    if not zip_path.is_file():
        raise RuntimeError(f"测试市场 ZIP 不存在：{zip_path.name}")
    if not artifacts_dir.is_dir():
        raise RuntimeError(f"插件产物目录不存在：{artifacts_dir.name}")
    packages = {}
    with zipfile.ZipFile(zip_path) as archive:
        names = [info.filename for info in archive.infolist() if not info.is_dir()]
        catalogs = [name for name in names if Path(name).name == "catalog.json"]
        if len(catalogs) != 1 or json.loads(archive.read(catalogs[0])).get("sequence") != EXPECTED_SEQUENCE:
            raise RuntimeError("ZIP 缺少本次试用市场目录或序号不符")
        for plugin_id in sorted(EXPECTED_IDS):
            candidates = [
                name for name in names
                if Path(name).parent.name == "artifacts"
                and Path(name).name.startswith(f"{plugin_id}-") and name.endswith(".runba")
            ]
            if len(candidates) != 1:
                raise RuntimeError(f"ZIP 中 {plugin_id} 内嵌包条目数量不符：{candidates}")
            filename = Path(candidates[0]).name
            zip_bytes = archive.read(candidates[0])
            artifact_path = artifacts_dir / filename
            if not artifact_path.is_file():
                raise RuntimeError(f"dist/artifacts 缺少最新包：{filename}")
            artifact_bytes = artifact_path.read_bytes()
            if zip_bytes != artifact_bytes:
                raise RuntimeError(f"ZIP 内嵌 {plugin_id} 包与最新 dist/artifacts 不一致")
            with zipfile.ZipFile(artifact_path) as package:
                manifest = json.loads(package.read("plugin.json"))
            if manifest.get("id") != plugin_id or filename != f"{plugin_id}-{manifest['version']}.runba":
                raise RuntimeError(f"{filename} 与原始包清单不符")
            if manifest.get("version") != EXPECTED_VERSION:
                raise RuntimeError(f"{plugin_id} 版本应为 {EXPECTED_VERSION}，实际 {manifest.get('version')}")
            digest = sha256_bytes(artifact_bytes)
            packages[plugin_id] = {
                "version": manifest["version"],
                "size": len(artifact_bytes),
                "sha256": digest,
                "matchesDistArtifact": True,
            }
    return {
        "zipSha256": sha256_bytes(zip_path.read_bytes()),
        "packageCount": len(packages),
        "packages": packages,
        "allMatch": True,
    }


# 按已验证快照检查当前缓存代，避免重启后仍读取前一代目录。
def check_cache(isolated_root: str, snapshot_root: str) -> dict:
    info = validate_snapshot(Path(snapshot_root))
    cache_dir = Path(isolated_root) / "runba-test" / "cache" / "plugin-center"
    root_catalog = require_regular_file(cache_dir, "catalog.json")
    root_signature = require_regular_file(cache_dir, "catalog.json.minisig")
    state_path = require_regular_file(cache_dir, "state.json")
    state = json.loads(state_path.read_text(encoding="utf-8"))
    if state.get("lastSequence") != info["sequence"]:
        raise RuntimeError(f"缓存序号不符：{state.get('lastSequence')}")
    if state.get("lastDigest") != info["catalogSha256"]:
        raise RuntimeError("缓存 lastDigest 与快照目录摘要不一致")
    if state.get("sourceHost") != "snapshot.runba.invalid":
        raise RuntimeError(f"缓存来源主机不符：{state.get('sourceHost')}")
    if state.get("keyIdHex") != "D5BE4E41EF38FB79":
        raise RuntimeError(f"缓存 keyIdHex 不符：{state.get('keyIdHex')}")
    generation = state.get("cacheGeneration")
    if not isinstance(generation, str) or not generation.startswith(f"seq-{info['sequence']}-"):
        raise RuntimeError(f"缓存 cacheGeneration 缺失或格式不符：{generation!r}")
    generation_dir = cache_dir / "generations" / generation
    if not generation_dir.is_dir() or generation_dir.is_symlink():
        raise RuntimeError(f"缓存代目录缺失：{generation}")
    for name in ("catalog.json", "catalog.json.minisig", "state.json"):
        require_regular_file(generation_dir, name)
    for root_file, generation_file in (
        (root_catalog, generation_dir / "catalog.json"),
        (root_signature, generation_dir / "catalog.json.minisig"),
    ):
        if root_file.read_bytes() != generation_file.read_bytes():
            raise RuntimeError(f"根镜像与缓存代文件不一致：{root_file.name}")
    if json.loads((generation_dir / "state.json").read_text(encoding="utf-8")) != state:
        raise RuntimeError("缓存代 state.json 与根 state.json 不一致")
    return {
        "cacheGeneration": generation,
        "sourceHost": state["sourceHost"],
        "keyIdHex": state["keyIdHex"],
        "lastDigest": state["lastDigest"],
        "generationFilesComplete": True,
        "verifiedAtUnixMs": state.get("fetchedAtUnixMs"),
    }


# 核对真实产品从隔离测试市场安装后的注册表：六个原 ID、active、market-test、official=false、
# 逐包核对当前目录版本与注册表，防止旧包仍 active 时误判升级成功。
def check_install(isolated_root: str, snapshot_root: str) -> dict:
    info = validate_snapshot(Path(snapshot_root))
    isolated = Path(isolated_root)
    registry_path = require_regular_file(isolated, "runba-test/data/plugins/registry.json")
    registry = json.loads(registry_path.read_text(encoding="utf-8"))
    plugins = registry.get("plugins", {})
    if set(plugins) != EXPECTED_IDS:
        raise RuntimeError(f"注册表插件集合不符：{sorted(plugins)}")
    plugin_root = registry_path.parent
    for plugin_id in sorted(EXPECTED_IDS):
        record = plugins[plugin_id]
        expected = info["packages"][plugin_id]
        if record.get("version") != expected["version"] or record.get("state") != "active":
            raise RuntimeError(
                f"{plugin_id} 未处于 active {expected['version']}：{record.get('state')}/{record.get('version')}"
            )
        source = record.get("source", {})
        if source.get("kind") != "market-test" or source.get("official") is not False:
            raise RuntimeError(
                f"{plugin_id} 来源枚举不符：{source.get('kind')}/official={source.get('official')}"
            )
        if source.get("publisher_id") != "runba":
            raise RuntimeError(f"{plugin_id} publisher_id 不符：{source.get('publisher_id')}")
        if source.get("catalog_sequence") != info["sequence"] or source.get("catalog_digest") != info["catalogSha256"]:
            raise RuntimeError(f"{plugin_id} 目录来源摘要/序号不符")
        if record.get("package_sha256") != expected["sha256"] or record.get("package_size") != expected["size"]:
            raise RuntimeError(f"{plugin_id} 安装包摘要/大小与市场目录不一致")
        manifest = record.get("manifest", {})
        if manifest.get("id") != plugin_id or manifest.get("version") != expected["version"]:
            raise RuntimeError(f"{plugin_id} 清单身份不符")
        install_dir = record.get("install_dir", "")
        if not isinstance(install_dir, str) or not install_dir.startswith(plugin_id + "/versions/"):
            raise RuntimeError(f"{plugin_id} install_dir 格式异常：{install_dir}")
        resolved_install = (plugin_root / install_dir).resolve()
        if not resolved_install.is_relative_to(plugin_root.resolve()) or not resolved_install.is_dir():
            raise RuntimeError(f"{plugin_id} 安装目录缺失或越界")
        if (resolved_install / "plugin.json").is_file() is False:
            raise RuntimeError(f"{plugin_id} 安装目录缺少 plugin.json")
    if list(isolated.rglob("runba-production")):
        raise RuntimeError("隔离根出现 runba-production 目录")
    versions = {pkg["version"] for pkg in info["packages"].values()}
    return {
        "pluginCount": len(plugins),
        "ids": sorted(plugins),
        "version": next(iter(versions)) if len(versions) == 1 else "mixed",
        "activeCount": len(plugins),
        "sourceKinds": ["market-test"],
        "officialFalseCount": len(plugins),
        "catalogSequence": info["sequence"],
        "catalogDigest": info["catalogSha256"],
        "packageHashesMatch": True,
        "installDirsExist": True,
        "noProductionWrites": True,
    }


# 核对隐藏启动后的全新隔离布局：无预装插件、Test 存储目录与 SQLite 存在、无生产目录。
def check_empty(isolated_root: str) -> dict:
    isolated = Path(isolated_root)
    for relative in (
        "runba-test/config",
        "runba-test/data",
        "runba-test/cache",
        "runba-test/logs",
    ):
        path = isolated / relative
        if not path.is_dir():
            raise RuntimeError(f"全新隔离布局缺少目录：{relative}")
    db_path = isolated / "runba-test/data/runba.sqlite3"
    if not db_path.is_file():
        raise RuntimeError("全新隔离布局缺少 SQLite 数据库")
    registry_path = isolated / "runba-test/data/plugins/registry.json"
    plugin_count = 0
    if registry_path.is_file():
        registry = json.loads(registry_path.read_text(encoding="utf-8"))
        plugin_count = len(registry.get("plugins", {}))
    if plugin_count != 0:
        raise RuntimeError(f"首次启动不应预装插件，实际 {plugin_count}")
    if list(isolated.rglob("runba-production")):
        raise RuntimeError("隔离根出现 runba-production 目录")
    return {
        "pluginCount": 0,
        "sqliteExists": True,
        "requiredDirsPresent": True,
        "noProductionWrites": True,
    }


# 命令行入口：verify-artifacts / extract / digest / check-cache / check-install / check-empty，统一输出 JSON。
def main(argv) -> int:
    if len(argv) < 2:
        print(
            "用法: market_snapshot.py verify-artifacts <zip> <artifacts-dir> | "
            "extract <zip> <dest> <info-out> | digest <dir> | "
            "check-cache <iso> <snapshot> | check-install <iso> <snapshot> | check-empty <iso>",
            file=sys.stderr,
        )
        return 2
    command = argv[1]
    try:
        if command == "verify-artifacts":
            if len(argv) != 4:
                raise RuntimeError("verify-artifacts 需要 <zip> <artifacts-dir>")
            result = verify_zip_matches_artifacts(Path(argv[2]), Path(argv[3]))
            print(json.dumps(result, ensure_ascii=False))
            return 0
        if command == "extract":
            if len(argv) != 5:
                raise RuntimeError("extract 需要 <zip> <dest> <info-out>")
            zip_path, dest, info_out = Path(argv[2]), Path(argv[3]), Path(argv[4])
            safe_extract(zip_path, dest)
            root = locate_snapshot_root(dest)
            info = validate_snapshot(root)
            info_out.parent.mkdir(parents=True, exist_ok=True)
            info_out.write_text(json.dumps(info, ensure_ascii=False, indent=2), encoding="utf-8")
            print(json.dumps({"root": str(root.resolve()), "digest": info["digest"]}, ensure_ascii=False))
            return 0
        if command == "digest":
            result = directory_digest(Path(argv[2]))
            print(json.dumps(result, ensure_ascii=False))
            return 0
        if command == "check-cache":
            result = check_cache(argv[2], argv[3])
            print(json.dumps(result, ensure_ascii=False))
            return 0
        if command == "check-install":
            result = check_install(argv[2], argv[3])
            print(json.dumps(result, ensure_ascii=False))
            return 0
        if command == "check-empty":
            result = check_empty(argv[2])
            print(json.dumps(result, ensure_ascii=False))
            return 0
    except Exception as error:
        print(f"market_snapshot 错误：{error}", file=sys.stderr)
        return 1
    print(f"未知命令：{command}", file=sys.stderr)
    return 2


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
