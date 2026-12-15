// @author kongweiguang

//! P17k 系统文件选择与保存对话框适配器。
//!
//! 只负责让用户通过系统对话框逐次选择文件/保存位置，并返回宿主可信路径；
//! 扩展名筛选在打开对话框前先做字符白名单校验，避免把插件提供的任意文本拼进
//! 系统过滤器。路径曝光、符号链接/普通文件校验、句柄签发与方向控制仍由 P17h
//! `ResourceStore` 完成，插件永远收不到真实路径。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use runba_contracts::ErrorCode;
use runba_nsh_runtime::{HostServiceError, HostServiceResult};
use runba_plugin_host::{HostAccessContext, ResourceBackend, SaveTarget, SelectedResource};

use super::ensure_context;

/// P17h 单次最多签发 100 个资源句柄，这里提前拒绝更多选择避免部分安装。
const MAX_PICKED_FILES: usize = 100;

/// 系统文件对话框底层接口。
///
/// 抽成接口让单元测试只验证输入校验、取消语义与结果映射，不弹出真实系统对话框。
pub(crate) trait ResourceUi: Send + Sync {
    /// 弹出选择器；`Ok(None)` 表示用户取消。
    fn pick_files(&self, extensions: Option<&[String]>) -> Result<Option<Vec<PathBuf>>, ()>;
    /// 弹出保存对话框；`Ok(None)` 表示用户取消。
    fn save_file(
        &self,
        suggested_name: &str,
        extension_filter: Option<&str>,
    ) -> Result<Option<PathBuf>, ()>;
}

/// 桌面真实资源对话框适配器；构造不触发任何系统对话框。
pub(crate) struct NativeResources {
    ui: Arc<dyn ResourceUi>,
}

impl NativeResources {
    /// 创建基于 rfd 的系统对话框适配器；构造阶段无桌面交互。
    pub(crate) fn new() -> Self {
        Self {
            ui: Arc::new(RfdResourceUi),
        }
    }
}

impl ResourceBackend for NativeResources {
    /// 让用户选择待读文件并返回路径；取消返回空列表，宿主据此签发零个句柄。
    fn pick_files(
        &self,
        context: &HostAccessContext,
        extensions: Option<&[String]>,
    ) -> HostServiceResult<Vec<SelectedResource>> {
        ensure_context(context)?;
        let validated = validate_extensions(extensions)?;
        // 模态计数覆盖真实系统文件选择与隔离替身，取消/错误展开在调用结束即归还。
        let selected = {
            let _modal = super::enter_native_modal();
            self.ui
                .pick_files(validated.as_deref())
                .map_err(|_| dialog_error("无法打开系统文件选择器"))?
        };
        let Some(paths) = selected else {
            return Ok(Vec::new());
        };
        if paths.len() > MAX_PICKED_FILES {
            return Err(HostServiceError::new(
                ErrorCode::ResourceLimit,
                "一次最多选择 100 个文件",
            ));
        }
        Ok(paths.into_iter().map(SelectedResource::from_path).collect())
    }

    /// 让用户选择保存位置；用户取消时返回稳定错误而不是伪造路径。
    fn save_file(
        &self,
        context: &HostAccessContext,
        suggested_name: &str,
        mime: Option<&str>,
    ) -> HostServiceResult<SaveTarget> {
        ensure_context(context)?;
        validate_suggested_name(suggested_name)?;
        let extension = save_filter_extension(suggested_name, mime);
        let selected = {
            let _modal = super::enter_native_modal();
            self.ui
                .save_file(suggested_name, extension.as_deref())
                .map_err(|_| dialog_error("无法打开系统保存对话框"))?
        };
        let Some(path) = selected else {
            return Err(HostServiceError::new(
                ErrorCode::Unavailable,
                "已取消保存选择",
            ));
        };
        Ok(SaveTarget::from_path(path))
    }
}

/// 统一对话框失败错误，不包含插件提供的文件名、扩展名或系统路径。
fn dialog_error(message: &str) -> HostServiceError {
    HostServiceError::new(ErrorCode::Unavailable, message)
}

/// 校验并规范化扩展名筛选。
///
/// 对齐 P03 契约限制（最多 16 项、每项不超过 16 个 ASCII 字母数字、不带前导点），
/// 空列表按“无筛选”处理，与 P17h 对 `extensions: []` 的语义保持一致。拒绝 `*`、
/// 分号、路径分隔符与控制字符，避免影响系统文件对话框过滤器。
pub(crate) fn validate_extensions(
    extensions: Option<&[String]>,
) -> HostServiceResult<Option<Vec<String>>> {
    let Some(list) = extensions else {
        return Ok(None);
    };
    if list.is_empty() {
        return Ok(None);
    }
    if list.len() > 16 {
        return Err(HostServiceError::new(
            ErrorCode::InvalidRequest,
            "扩展名筛选数量超过 16 项",
        ));
    }
    let mut normalized = Vec::with_capacity(list.len());
    for extension in list {
        if !is_safe_extension(extension) {
            return Err(HostServiceError::new(
                ErrorCode::InvalidRequest,
                "扩展名筛选只接受不带前导点的字母数字扩展名",
            ));
        }
        normalized.push(extension.to_ascii_lowercase());
    }
    Ok(Some(normalized))
}

/// 判断扩展名是否符合契约白名单；防止把通配符或路径片段交给系统对话框。
fn is_safe_extension(extension: &str) -> bool {
    !extension.is_empty()
        && extension.len() <= 16
        && extension.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

/// 校验插件建议文件名是纯展示文件名。
///
/// P17h 已检查空值与控制字符；这里进一步拒绝路径分隔符、父目录与 Windows 保留
/// 字符，确保建议名只作为对话框预填文本，不会改变目录或在选择前泄漏路径意图。
pub(crate) fn validate_suggested_name(name: &str) -> HostServiceResult<()> {
    let invalid = name.trim().is_empty()
        || name.chars().count() > 255
        || name != name.trim()
        || name == "."
        || name == ".."
        || name.chars().any(char::is_control)
        || name.chars().any(|character| {
            matches!(
                character,
                '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'
            )
        });
    if invalid {
        return Err(HostServiceError::new(
            ErrorCode::InvalidRequest,
            "suggestedName 必须是纯文件名",
        ));
    }
    Ok(())
}

/// 推导保存对话框的默认扩展名筛选。
///
/// 优先使用建议文件名已有扩展名，保持用户预期；没有扩展名时按 MIME 映射常用
/// 扩展名，让 Windows 保存对话框能自动补齐扩展名。未知 MIME 不强制筛选。
pub(crate) fn save_filter_extension(suggested_name: &str, mime: Option<&str>) -> Option<String> {
    if let Some(extension) = Path::new(suggested_name)
        .extension()
        .and_then(|value| value.to_str())
        && is_safe_extension(extension)
    {
        return Some(extension.to_ascii_lowercase());
    }
    let mime = mime?
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    match mime.as_str() {
        "image/png" => Some("png".to_owned()),
        "image/jpeg" | "image/jpg" => Some("jpg".to_owned()),
        "image/bmp" => Some("bmp".to_owned()),
        "image/gif" => Some("gif".to_owned()),
        "image/webp" => Some("webp".to_owned()),
        "application/json" => Some("json".to_owned()),
        "text/plain" => Some("txt".to_owned()),
        "text/markdown" => Some("md".to_owned()),
        "text/csv" => Some("csv".to_owned()),
        "text/html" => Some("html".to_owned()),
        "application/xml" => Some("xml".to_owned()),
        "application/pdf" => Some("pdf".to_owned()),
        "application/zip" => Some("zip".to_owned()),
        _ => None,
    }
}

/// rfd 系统对话框实现；Windows 启用 Common Controls v6 以支持自定义确认框按钮。
struct RfdResourceUi;

impl ResourceUi for RfdResourceUi {
    /// 弹出系统多选文件对话框，按校验后的扩展名添加过滤器。
    fn pick_files(&self, extensions: Option<&[String]>) -> Result<Option<Vec<PathBuf>>, ()> {
        let mut dialog = rfd::FileDialog::new().set_title("Runba · 选择文件");
        if let Some(extensions) = extensions
            && !extensions.is_empty()
        {
            dialog = dialog.add_filter("允许的文件", extensions);
        }
        Ok(dialog.pick_files())
    }

    /// 弹出系统保存对话框，预填建议文件名并附上默认扩展名过滤。
    fn save_file(
        &self,
        suggested_name: &str,
        extension_filter: Option<&str>,
    ) -> Result<Option<PathBuf>, ()> {
        let mut dialog = rfd::FileDialog::new()
            .set_title("Runba · 保存文件")
            .set_file_name(suggested_name);
        if let Some(extension) = extension_filter {
            let extensions = [extension.to_owned()];
            dialog = dialog.add_filter(
                format!("{} 文件", extension.to_ascii_uppercase()),
                &extensions,
            );
        }
        Ok(dialog.save_file())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    use runba_plugin_host::ResourceBackend;

    /// 构造字段完整但不对应真实文件的测试上下文。
    fn test_context() -> HostAccessContext {
        HostAccessContext {
            plugin_id: "dev.runba.p17.native".to_owned(),
            plugin_version: "1.0.0".to_owned(),
            command_id: "export".to_owned(),
            request_id: "request-resources".to_owned(),
            instance_id: "instance-resources".to_owned(),
            generation: 1,
            data_dir: PathBuf::from("runba-test-placeholder"),
            dark: false,
        }
    }

    /// 测试用对话框替身记录输入并返回预置结果，不创建系统窗口。
    #[derive(Default)]
    struct FakeUiState {
        pick_result: Option<Vec<PathBuf>>,
        save_result: Option<PathBuf>,
        fail: bool,
        pick_calls: Vec<Option<Vec<String>>>,
        save_calls: Vec<(String, Option<String>)>,
        modal_counts: Vec<usize>,
    }

    #[derive(Default)]
    struct FakeResourceUi {
        state: Mutex<FakeUiState>,
    }

    impl ResourceUi for FakeResourceUi {
        /// 记录实际传给选择器的筛选并返回预置文件列表。
        fn pick_files(&self, extensions: Option<&[String]>) -> Result<Option<Vec<PathBuf>>, ()> {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.pick_calls.push(extensions.map(<[String]>::to_vec));
            state
                .modal_counts
                .push(super::super::modal::native_modal_count());
            if state.fail {
                return Err(());
            }
            Ok(state.pick_result.clone())
        }

        /// 记录建议名/过滤扩展名并返回预置保存路径。
        fn save_file(
            &self,
            suggested_name: &str,
            extension_filter: Option<&str>,
        ) -> Result<Option<PathBuf>, ()> {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.save_calls.push((
                suggested_name.to_owned(),
                extension_filter.map(str::to_owned),
            ));
            state
                .modal_counts
                .push(super::super::modal::native_modal_count());
            if state.fail {
                return Err(());
            }
            Ok(state.save_result.clone())
        }
    }

    /// 构造使用内存对话框替身的资源适配器。
    fn fake_resources() -> (NativeResources, Arc<FakeResourceUi>) {
        let ui = Arc::new(FakeResourceUi::default());
        let backend = NativeResources {
            ui: ui.clone() as Arc<dyn ResourceUi>,
        };
        (backend, ui)
    }

    /// 文件选择应规范化扩展名、映射路径元数据，并在取消时返回空列表。
    #[test]
    fn pick_files_maps_selection_and_cancel_without_touching_metadata() {
        let _modal_serial = super::super::modal::modal_test_lock();
        assert!(!super::super::modal::native_modal_active());
        let (resources, ui) = fake_resources();
        let context = test_context();
        ui.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .pick_result = Some(vec![
            PathBuf::from("/tmp/runba-p17-a.PNG"),
            PathBuf::from("/tmp/runba-p17-b.txt"),
        ]);
        let selected = resources
            .pick_files(&context, Some(&["PNG".to_owned(), "TXT".to_owned()]))
            .expect("选择结果应映射成功");
        assert_eq!(selected.len(), 2);
        assert_eq!(selected[0].path, PathBuf::from("/tmp/runba-p17-a.PNG"));
        assert!(selected[0].name.is_none());
        assert!(selected[0].mime.is_none());
        assert!(selected[0].kind.is_none());
        let pick_calls = ui
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .pick_calls
            .clone();
        assert_eq!(
            pick_calls,
            vec![Some(vec!["png".to_owned(), "txt".to_owned()])]
        );
        assert!(!super::super::modal::native_modal_active());

        ui.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .pick_result = None;
        assert!(
            resources
                .pick_files(&context, None)
                .expect("取消选择返回空列表")
                .is_empty()
        );
        assert!(!super::super::modal::native_modal_active());
        assert!(
            ui.state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .modal_counts
                .iter()
                .all(|count| *count == 1),
            "文件选择对话框显示期间必须登记模态计数"
        );
    }

    /// 扩展名白名单必须在打开对话框前拒绝通配符、前导点和路径分隔符。
    #[test]
    fn invalid_extensions_are_rejected_before_ui() {
        let (resources, ui) = fake_resources();
        let context = test_context();
        for rejected in [
            vec!["*".to_owned()],
            vec![".png".to_owned()],
            vec!["png;exe".to_owned()],
            vec!["a/b".to_owned()],
            vec!["".to_owned()],
            vec!["a".repeat(25)],
        ] {
            let error = resources
                .pick_files(&context, Some(&rejected))
                .expect_err("非法扩展名必须拒绝");
            assert_eq!(error.code, ErrorCode::InvalidRequest);
        }
        assert!(
            ui.state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .pick_calls
                .is_empty()
        );
        assert!(validate_extensions(Some(&[])).expect("空筛选").is_none());
    }

    /// 保存对话框应先校验纯文件名，再透传过滤扩展名；取消返回稳定 unavailable。
    #[test]
    fn save_file_validates_name_and_maps_cancel() {
        let _modal_serial = super::super::modal::modal_test_lock();
        assert!(!super::super::modal::native_modal_active());
        let (resources, ui) = fake_resources();
        let context = test_context();
        let target = PathBuf::from("/tmp/runba-p17-report.json");
        ui.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .save_result = Some(target.clone());
        let saved = resources
            .save_file(&context, "report.json", Some("application/json"))
            .expect("保存目标");
        assert_eq!(saved.path, target);
        assert!(saved.name.is_none());
        let save_calls = ui
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .save_calls
            .clone();
        assert_eq!(
            save_calls,
            vec![("report.json".to_owned(), Some("json".to_owned()))]
        );

        ui.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .save_result = None;
        let cancelled = resources
            .save_file(&context, "report.json", None)
            .expect_err("取消保存必须返回错误");
        assert_eq!(cancelled.code, ErrorCode::Unavailable);
        assert!(!super::super::modal::native_modal_active());
        assert!(
            ui.state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .modal_counts
                .iter()
                .all(|count| *count == 1),
            "保存对话框及取消路径显示期间必须登记并在返回后归零"
        );

        for rejected in [
            "",
            " ../evil.json ",
            "../evil.json",
            "a\\b.txt",
            "a:b.txt",
            ".",
            "..",
        ] {
            let error = resources
                .save_file(&context, rejected, None)
                .expect_err("非法建议文件名必须拒绝");
            assert_eq!(error.code, ErrorCode::InvalidRequest);
        }
    }

    /// 默认扩展名筛选应优先保留建议名扩展名，其次按 MIME 映射。
    #[test]
    fn save_filter_extension_uses_name_then_mime() {
        assert_eq!(
            save_filter_extension("report.JSON", Some("image/png")),
            Some("json".to_owned())
        );
        assert_eq!(
            save_filter_extension("report", Some("image/png")),
            Some("png".to_owned())
        );
        assert_eq!(
            save_filter_extension("report", Some("application/json; charset=utf-8")),
            Some("json".to_owned())
        );
        assert_eq!(
            save_filter_extension("report", Some("application/octet-stream")),
            None
        );
    }

    /// 底层对话框失败与无效上下文必须被拒绝且不回显路径/文件名。
    #[test]
    fn dialog_errors_and_context_are_stable() {
        let _modal_serial = super::super::modal::modal_test_lock();
        let (resources, ui) = fake_resources();
        let context = test_context();
        ui.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .fail = true;
        let error = resources
            .pick_files(&context, None)
            .expect_err("对话框失败");
        assert_eq!(error.code, ErrorCode::Unavailable);
        assert!(!error.message.contains("/tmp"));
        let error = resources
            .save_file(&context, "secret-name.txt", None)
            .expect_err("对话框失败");
        assert_eq!(error.code, ErrorCode::Unavailable);
        assert!(!error.message.contains("secret-name"));
        assert!(
            !super::super::modal::native_modal_active(),
            "对话框异常返回后必须恢复模态计数"
        );

        let mut invalid = test_context();
        invalid.request_id.clear();
        assert_eq!(
            resources
                .pick_files(&invalid, None)
                .expect_err("无效上下文")
                .code,
            ErrorCode::PermissionDenied
        );
    }
}
