# @author kongweiguang
"""P25 只读状态读取器：复制 SQLite 主库与侧车到临时目录后读取单个设置键。

设计原因：宿主运行期间持有 WAL 写连接，直接以只读方式打开原库可能创建 shm 或
干扰检查点；复制完整主库+wal+shm/journal 到临时目录再打开，既能读到最新已提交状态，
也保证不会向隔离数据目录写入任何额外文件。脚本只输出原始 value_json 文本。
"""

import os
import shutil
import sqlite3
import sys
import tempfile


def read_setting(source_db: str, namespace: str, key: str) -> str:
    """从复制出来的 SQLite 快照读取 settings(namespace, key) 的 value_json。"""
    if not os.path.isfile(source_db):
        return ""
    with tempfile.TemporaryDirectory(prefix="runba-p25-state-") as temp_dir:
        copied = os.path.join(temp_dir, "runba.sqlite3")
        shutil.copy2(source_db, copied)
        for suffix in ("-wal", "-shm", "-journal"):
            sidecar = source_db + suffix
            if os.path.isfile(sidecar):
                shutil.copy2(sidecar, copied + suffix)
        connection = sqlite3.connect(copied, timeout=2.0)
        try:
            row = connection.execute(
                "SELECT value_json FROM settings WHERE namespace = ? AND key = ?",
                (namespace, key),
            ).fetchone()
        finally:
            connection.close()
        if row is None or row[0] is None:
            return ""
        return str(row[0])


def main() -> int:
    """命令行入口：runba-p25 read_state.py <db> <namespace> <key>。"""
    if len(sys.argv) != 4:
        sys.stderr.write("用法: read_state.py <sqlite> <namespace> <key>\n")
        return 2
    try:
        value = read_setting(sys.argv[1], sys.argv[2], sys.argv[3])
    except Exception as error:  # 损坏或忙时返回空值，由调用方决定重试或失败
        sys.stderr.write(f"read_state-error: {error}\n")
        return 1
    sys.stdout.write(value)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
