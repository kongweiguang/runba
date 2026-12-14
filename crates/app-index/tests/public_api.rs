// @author kongweiguang

//! 从外部集成测试视角核对 `runba-app-index` 的公开 API、错误类型与隔离
//! 存储接线；不读取真实系统来源，不启动任何应用。

use std::sync::{Arc, Mutex};
use std::time::Duration;

use runba_app_index::{
    AppIcon, AppIndex, IndexConfig, IndexErrorKind, IndexPlatform, IndexWatcher, LaunchOutcome,
    WatchConfig, snapshot_file_path,
};
use runba_infrastructure::{IsolatedWorkspace, StorageEnvironment, StoragePaths};

fn assert_send_sync<T: Send + Sync>() {}

/// 公开类型必须可跨线程共享或发送给后台阻塞线程，快照路径落在 P06 的索引
/// 目录下；首次只扫描自定义空目录也能建立并恢复有效空快照。
#[test]
fn public_api_cold_start_watch_and_thread_bounds() {
    assert_send_sync::<AppIndex>();
    assert_send_sync::<IndexWatcher>();
    assert_send_sync::<LaunchOutcome>();
    assert_send_sync::<AppIcon>();

    let mut workspace = IsolatedWorkspace::create("p07-public-api").expect("创建隔离目录");
    let paths =
        StoragePaths::under_root(StorageEnvironment::Test, workspace.root()).expect("构造隔离存储");
    let custom = workspace.root().join("custom");
    std::fs::create_dir_all(&custom).expect("创建自定义目录");
    let config = IndexConfig::only_directories([custom]);

    let (index, report) = AppIndex::open(paths.clone(), config.clone()).expect("首次打开");
    assert!(report.rebuilt && !report.restored_from_snapshot);
    assert_eq!(report.entry_count, 0);
    assert_eq!(index.platform(), IndexPlatform::current());
    assert_eq!(index.snapshot_path(), snapshot_file_path(&paths));
    assert!(index.snapshot_path().is_file());
    assert!(index.paths().index_dir().starts_with(workspace.root()));

    let (restored, report) = AppIndex::open(paths, config).expect("恢复打开");
    assert!(report.restored_from_snapshot && !report.rebuilt);
    assert!(restored.entries().next().is_none());
    assert!(restored.get_by_id("w:missing").is_none());

    let shared = Arc::new(Mutex::new(restored));
    let invalid = AppIndex::watch(&shared, WatchConfig::new(Duration::ZERO))
        .err()
        .expect("零周期监听应被拒绝");
    assert_eq!(invalid.kind(), IndexErrorKind::InvalidInput);
    let (mut watcher, _receiver) =
        AppIndex::watch(&shared, WatchConfig::new(Duration::from_millis(50))).expect("启动监听");
    watcher.stop();
    workspace.cleanup().expect("清理隔离目录");
}

/// 相对自定义目录返回无路径泄露的 `InvalidInput`，可投影为宿主的固定组件
/// 端口错误，便于桌面组合根复用现有错误呈现。
#[test]
fn public_error_projection_does_not_expose_input_path() {
    let mut workspace = IsolatedWorkspace::create("p07-public-error").expect("创建隔离目录");
    let paths =
        StoragePaths::under_root(StorageEnvironment::Test, workspace.root()).expect("构造隔离存储");
    let config = IndexConfig::only_directories(["relative/private-name"]);
    let error = match AppIndex::open(paths, config) {
        Ok(_) => panic!("相对路径必须被拒绝"),
        Err(error) => error,
    };
    assert_eq!(error.kind(), IndexErrorKind::InvalidInput);
    assert_eq!(error.operation(), "validate-config");
    assert!(!error.to_string().contains("private-name"));
    assert_eq!(error.to_host_error().component(), "app-index");
    assert!(!error.to_host_error().message().contains("private-name"));
    workspace.cleanup().expect("清理隔离目录");
}
