// @author kongweiguang
//! 报告写入失败必须让调用方看到错误，不能静默保留旧报告。

use std::time::{SystemTime, UNIX_EPOCH};

use runba_p01_prototype::{Report, write_report};

/// 构造一个无检查项的最小报告，只测试写入路径。
fn sample_report() -> Report {
    Report::from_checks("test", Vec::new(), Vec::new(), Vec::new())
}

/// 正常文件应写入成功。
#[test]
fn report_writes_to_a_file() {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let path = std::env::temp_dir().join(format!(
        "runba-p01-report-test-{}-{stamp}.json",
        std::process::id()
    ));
    let result = write_report(&path, &sample_report());
    assert!(result.is_ok(), "写报告失败: {result:?}");
    let text = std::fs::read_to_string(&path).expect("报告应可读");
    assert!(text.contains("\"mode\": \"test\""));
    let _ = std::fs::remove_file(&path);
}

/// 目标是目录时必须返回错误；调用方据此非零退出。
#[test]
fn report_write_failure_is_reported() {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let directory = std::env::temp_dir().join(format!(
        "runba-p01-report-dir-{}-{stamp}",
        std::process::id()
    ));
    std::fs::create_dir_all(&directory).expect("测试目录应创建");
    let result = write_report(&directory, &sample_report());
    assert!(result.is_err(), "以目录为报告路径必须失败");
    let _ = std::fs::remove_dir_all(&directory);
}
