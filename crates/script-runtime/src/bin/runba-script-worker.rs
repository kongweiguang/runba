// @author kongweiguang

//! `runba-script-worker`：独立进程中的受限 QuickJS 源码执行器。
//!
//! 该进程只读写 stdin/stdout 上的有界长度前缀 JSON 帧，不继承宿主环境变量，不提供
//! Node、DOM、文件、网络、模块加载或 QuickJS 字节码接口；脚本只有纯 ECMAScript 标准
//! 内建对象与 `globalThis.runbaHost.call(method, args)`。宿主通过进程隔离、超时/取消
//! 杀进程与重启实现执行资源边界。

#![forbid(unsafe_code)]

#[path = "../protocol.rs"]
mod protocol;

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io;
use std::rc::Rc;
use std::time::Duration;

use rquickjs::{
    CaughtError, Context, Ctx, Error as JsError, Function, Object, Runtime, Value,
    context::EvalOptions,
};
use runba_contracts::{ErrorBody, ErrorCode, HostCallResultStatus, Request};
use serde_json::Value as JsonValue;

use protocol::{
    FrameError, HostToWorker, WORKER_MAX_FRAME_BYTES, WORKER_PROTOCOL_VERSION, WorkerToHost,
    read_frame, reject_binary_source, sanitize_error_message, sanitized_error_body, write_frame,
};

const HOST_PRELUDE: &str = r#"(function () {
  "use strict";
  const nativeCall = globalThis.__runbaHostCall;
  try {
    delete globalThis.__runbaHostCall;
  } catch (_) {
    globalThis.__runbaHostCall = undefined;
  }
  const call = function (method, args) {
    if (typeof method !== "string" || method.length === 0 || method.length > 128) {
      return Promise.reject(new TypeError("runbaHost.call method must be a non-empty string"));
    }
    let normalized = args;
    if (normalized === undefined) {
      normalized = {};
    }
    if (normalized === null || typeof normalized !== "object" || Array.isArray(normalized)) {
      return Promise.reject(new TypeError("runbaHost.call args must be an object"));
    }
    return nativeCall(method, normalized);
  };
  const host = Object.freeze({ call: call });
  Object.defineProperty(globalThis, "runbaHost", {
    value: host,
    enumerable: true,
    configurable: false,
    writable: false
  });
})();"#;

struct ActiveRequest {
    call_seq: u64,
    calls_made: u32,
}

struct WorkerState {
    current: Option<ActiveRequest>,
}

enum CallOutcome {
    Output(JsonValue),
    Error(ErrorBody),
}

struct WorkerEngine {
    state: Rc<RefCell<WorkerState>>,
    runtime: Option<Runtime>,
    context: Option<Context>,
    max_host_calls: u32,
    exit_after_reply: bool,
}

impl WorkerEngine {
    /// 创建尚未加载脚本的执行器；真正的 QuickJS 运行时只在收到合法 Load 帧后创建。
    fn new() -> Self {
        Self {
            state: Rc::new(RefCell::new(WorkerState { current: None })),
            runtime: None,
            context: None,
            max_host_calls: 0,
            exit_after_reply: false,
        }
    }

    /// 加载并校验入口源码：创建受限运行时、安装受控宿主桥、定义 `runbaHost` 并确认
    /// `globalThis.runbaMain` 是函数。这里只求值源码定义，不调用 `runbaMain`。
    fn load(
        &mut self,
        source: String,
        filename: String,
        memory_limit_bytes: usize,
        stack_limit_bytes: usize,
        max_host_calls: u32,
    ) -> Result<(), ErrorBody> {
        if self.runtime.is_some() {
            return Err(sanitized_error_body(
                ErrorCode::InvalidRequest,
                "工作进程已经加载过脚本，不能重复加载",
                Some(false),
            ));
        }
        if let Err(reason) = reject_binary_source(&source) {
            return Err(sanitized_error_body(
                ErrorCode::InvalidRequest,
                reason,
                Some(false),
            ));
        }
        let runtime = Runtime::new().map_err(|error| {
            sanitized_error_body(
                ErrorCode::ResourceLimit,
                &format!("无法创建 QuickJS 运行时：{error}"),
                Some(true),
            )
        })?;
        runtime.set_memory_limit(memory_limit_bytes);
        runtime.set_max_stack_size(stack_limit_bytes);
        let context = Context::full(&runtime).map_err(|error| {
            sanitized_error_body(
                ErrorCode::ResourceLimit,
                &format!("无法创建 QuickJS 上下文：{error}"),
                Some(true),
            )
        })?;

        let state = Rc::new(RefCell::new(WorkerState { current: None }));
        let load_result: Result<(), ErrorBody> = context.with(|ctx| {
            install_host_bridge(&ctx, state.clone(), max_host_calls).map_err(|error| {
                let caught = CaughtError::from_error(&ctx, error);
                caught_to_error_body(&ctx, caught, "无法安装宿主调用桥", ErrorCode::Internal)
            })?;
            let mut prelude_options = EvalOptions::default();
            prelude_options.strict = false;
            prelude_options.filename = Some("runba-prelude.js".to_owned());
            match ctx.eval_with_options::<Value, _>(HOST_PRELUDE, prelude_options) {
                Ok(_) => {}
                Err(error) => {
                    let caught = CaughtError::from_error(&ctx, error);
                    return Err(caught_to_error_body(
                        &ctx,
                        caught,
                        "无法初始化 runbaHost 桥",
                        ErrorCode::Internal,
                    ));
                }
            }
            let mut source_options = EvalOptions::default();
            source_options.strict = false;
            source_options.filename = Some(filename);
            match ctx.eval_with_options::<Value, _>(source.as_bytes(), source_options) {
                Ok(_) => {}
                Err(error) => {
                    let caught = CaughtError::from_error(&ctx, error);
                    return Err(caught_to_error_body(
                        &ctx,
                        caught,
                        "脚本源码解析或顶层执行失败",
                        ErrorCode::InvalidRequest,
                    ));
                }
            }
            let main_value: Value = match ctx.globals().get("runbaMain") {
                Ok(value) => value,
                Err(error) => {
                    let caught = CaughtError::from_error(&ctx, error);
                    return Err(caught_to_error_body(
                        &ctx,
                        caught,
                        "无法读取 globalThis.runbaMain",
                        ErrorCode::InvalidRequest,
                    ));
                }
            };
            if !main_value.is_function() {
                return Err(sanitized_error_body(
                    ErrorCode::InvalidRequest,
                    "脚本入口必须定义 globalThis.runbaMain 函数",
                    Some(false),
                ));
            }
            // 顶层代码可能遗留未等待的微任务；在无活动请求状态下排空，防止其延迟到
            // 下一次请求时借用新请求的宿主权限。超过上限视为不受信任入口。
            if drain_pending_jobs(&ctx, 128) {
                return Err(sanitized_error_body(
                    ErrorCode::InvalidRequest,
                    "脚本顶层遗留的微任务超过上限",
                    Some(false),
                ));
            }
            Ok(())
        });
        load_result?;
        self.runtime = Some(runtime);
        self.context = Some(context);
        self.state = state;
        self.max_host_calls = max_host_calls;
        Ok(())
    }

    /// 同步调用一次 `runbaMain(request)` 并驱动 Promise 作业队列直到产出 v1 Output 或错误。
    ///
    /// 若 Promise 保持 pending 且没有待执行作业（例如 `await new Promise(() => {})`），
    /// 工作进程不会伪造完成，而是等待宿主按超时或取消终止子进程，从而走真实杀进程和重建。
    fn execute(&mut self, request: Request) -> WorkerToHost {
        let request_id = request.request_id.clone();
        let instance_id = request.instance_id.clone();
        let generation = request.generation;
        let Some(context) = &self.context else {
            return WorkerToHost::Error {
                request_id,
                instance_id,
                generation,
                error: sanitized_error_body(
                    ErrorCode::InvalidRequest,
                    "工作进程尚未加载脚本",
                    Some(false),
                ),
            };
        };
        {
            let mut state = self.state.borrow_mut();
            state.current = Some(ActiveRequest {
                call_seq: 0,
                calls_made: 0,
            });
        }
        let outcome = context.with(|ctx| self.run_main(&ctx, &request));
        {
            let mut state = self.state.borrow_mut();
            state.current = None;
        }
        // 先清除当前请求身份再排空本请求遗留微任务：遗漏的迟到回调只能收到
        // “没有活动请求”，不会在下一请求里获得新请求的授权；无法有界排空则响应后退出，
        // 由宿主观察 EOF 并重建全新进程。
        if context.with(|ctx| drain_pending_jobs(&ctx, 256)) {
            self.exit_after_reply = true;
        }
        match outcome {
            CallOutcome::Output(output) => WorkerToHost::Output {
                request_id,
                instance_id,
                generation,
                output,
            },
            CallOutcome::Error(error) => WorkerToHost::Error {
                request_id,
                instance_id,
                generation,
                error,
            },
        }
    }

    /// 取出“响应发送后应退出”标记；用于无法有界清空微任务队列的异常脚本。
    fn take_exit_after_reply(&mut self) -> bool {
        std::mem::take(&mut self.exit_after_reply)
    }

    /// 在已锁定的 QuickJS 上下文中解析请求、调用入口并结算同步/Promise 返回值。
    fn run_main(&self, ctx: &Ctx<'_>, request: &Request) -> CallOutcome {
        let request_json = match serde_json::to_vec(request) {
            Ok(bytes) => bytes,
            Err(_) => {
                return CallOutcome::Error(sanitized_error_body(
                    ErrorCode::Internal,
                    "请求无法编码为 JSON",
                    Some(false),
                ));
            }
        };
        let request_value: Value = match ctx.json_parse(request_json) {
            Ok(value) => value,
            Err(error) => {
                let caught = CaughtError::from_error(ctx, error);
                return CallOutcome::Error(caught_to_error_body(
                    ctx,
                    caught,
                    "请求无法传入脚本",
                    ErrorCode::Internal,
                ));
            }
        };
        let main_value: Value = match ctx.globals().get("runbaMain") {
            Ok(value) => value,
            Err(error) => {
                let caught = CaughtError::from_error(ctx, error);
                return CallOutcome::Error(caught_to_error_body(
                    ctx,
                    caught,
                    "无法读取 globalThis.runbaMain",
                    ErrorCode::InvalidRequest,
                ));
            }
        };
        let Some(main_function) = main_value.into_function() else {
            return CallOutcome::Error(sanitized_error_body(
                ErrorCode::InvalidRequest,
                "globalThis.runbaMain 必须是函数",
                Some(false),
            ));
        };
        let returned = match main_function.call::<_, Value>((request_value,)) {
            Ok(value) => value,
            Err(error) => {
                let caught = CaughtError::from_error(ctx, error);
                return CallOutcome::Error(caught_to_error_body(
                    ctx,
                    caught,
                    "脚本入口执行失败",
                    ErrorCode::Internal,
                ));
            }
        };
        let settled = if returned.is_promise() {
            let Some(promise) = returned.into_promise() else {
                return CallOutcome::Error(sanitized_error_body(
                    ErrorCode::Internal,
                    "Promise 转换失败",
                    Some(false),
                ));
            };
            loop {
                match promise.result::<Value>() {
                    Some(Ok(value)) => break value,
                    Some(Err(error)) => {
                        let caught = CaughtError::from_error(ctx, error);
                        return CallOutcome::Error(caught_to_error_body(
                            ctx,
                            caught,
                            "脚本 Promise 被拒绝",
                            ErrorCode::Internal,
                        ));
                    }
                    None => {
                        if !ctx.execute_pending_job() {
                            // 没有待处理作业却仍未完成：等待宿主超时/取消杀死本进程，
                            // 不能提前返回错误而绕过真实的超时终止语义。
                            loop {
                                std::thread::sleep(Duration::from_millis(50));
                            }
                        }
                    }
                }
            }
        } else {
            returned
        };
        let json_text = match ctx.json_stringify(settled) {
            Ok(Some(text)) => match text.to_string() {
                Ok(value) => value,
                Err(_) => {
                    return CallOutcome::Error(sanitized_error_body(
                        ErrorCode::InvalidRequest,
                        "脚本返回值无法序列化为 JSON 文本",
                        Some(false),
                    ));
                }
            },
            Ok(None) => {
                return CallOutcome::Error(sanitized_error_body(
                    ErrorCode::InvalidRequest,
                    "runbaMain 必须返回 v1 Output，不能返回 undefined",
                    Some(false),
                ));
            }
            Err(error) => {
                let caught = CaughtError::from_error(ctx, error);
                return CallOutcome::Error(caught_to_error_body(
                    ctx,
                    caught,
                    "脚本返回值无法序列化",
                    ErrorCode::InvalidRequest,
                ));
            }
        };
        match serde_json::from_str::<JsonValue>(&json_text) {
            Ok(output) => CallOutcome::Output(output),
            Err(_) => CallOutcome::Error(sanitized_error_body(
                ErrorCode::InvalidRequest,
                "脚本返回值不是合法 JSON",
                Some(false),
            )),
        }
    }
}

/// 安装仅由 prelude 捕获的单一原生宿主桥函数；不暴露任何其他系统能力。
fn install_host_bridge<'js>(
    ctx: &Ctx<'js>,
    state: Rc<RefCell<WorkerState>>,
    max_host_calls: u32,
) -> rquickjs::Result<()> {
    let callback =
        move |ctx: Ctx<'js>, method: String, args: Value<'js>| -> rquickjs::Result<Value<'js>> {
            host_call_bridge(&ctx, &state, max_host_calls, method, args)
        };
    let function = Function::new(ctx.clone(), callback)?;
    ctx.globals().set("__runbaHostCall", function)?;
    Ok(())
}

/// `runbaHost.call(method, args)` 的同步 IPC 实现：总是返回 Promise，结果/错误在一个
/// 完整往返后已结算；没有活动请求时拒绝，top-level 加载阶段不能偷偷调用宿主。
fn host_call_bridge<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<WorkerState>>,
    max_host_calls: u32,
    method: String,
    args: Value<'js>,
) -> rquickjs::Result<Value<'js>> {
    let (promise, resolve, reject) = ctx.promise()?;
    if !args.is_object() || args.is_array() {
        reject_promise_with(
            ctx,
            &reject,
            ErrorCode::InvalidRequest,
            "runbaHost.call args 必须是对象",
            Some(false),
        )?;
        return Ok(promise.into_value());
    }
    let call_meta = {
        let mut guard = state.borrow_mut();
        let Some(active) = guard.current.as_mut() else {
            drop(guard);
            reject_promise_with(
                ctx,
                &reject,
                ErrorCode::InvalidRequest,
                "当前没有活动的脚本请求，不能调用宿主",
                Some(false),
            )?;
            return Ok(promise.into_value());
        };
        if active.calls_made >= max_host_calls {
            drop(guard);
            reject_promise_with(
                ctx,
                &reject,
                ErrorCode::ResourceLimit,
                "单次命令宿主调用次数超出上限",
                Some(false),
            )?;
            return Ok(promise.into_value());
        }
        active.calls_made = active.calls_made.saturating_add(1);
        active.call_seq = active.call_seq.saturating_add(1);
        active.call_seq
    };

    let args_text = match ctx.json_stringify(args) {
        Ok(Some(text)) => match text.to_string() {
            Ok(value) => value,
            Err(_) => {
                reject_promise_with(
                    ctx,
                    &reject,
                    ErrorCode::InvalidRequest,
                    "runbaHost.call 参数无法序列化为 JSON",
                    Some(false),
                )?;
                return Ok(promise.into_value());
            }
        },
        Ok(None) => {
            reject_promise_with(
                ctx,
                &reject,
                ErrorCode::InvalidRequest,
                "runbaHost.call 参数无法序列化",
                Some(false),
            )?;
            return Ok(promise.into_value());
        }
        Err(_) => {
            let _ = ctx.catch();
            reject_promise_with(
                ctx,
                &reject,
                ErrorCode::InvalidRequest,
                "runbaHost.call 参数无法序列化",
                Some(false),
            )?;
            return Ok(promise.into_value());
        }
    };
    let parsed_args: JsonValue = match serde_json::from_str(&args_text) {
        Ok(value) => value,
        Err(_) => {
            reject_promise_with(
                ctx,
                &reject,
                ErrorCode::InvalidRequest,
                "runbaHost.call 参数不是合法 JSON 对象",
                Some(false),
            )?;
            return Ok(promise.into_value());
        }
    };
    let JsonValue::Object(map) = parsed_args else {
        reject_promise_with(
            ctx,
            &reject,
            ErrorCode::InvalidRequest,
            "runbaHost.call args 必须是对象",
            Some(false),
        )?;
        return Ok(promise.into_value());
    };
    let args_map: BTreeMap<String, JsonValue> = map.into_iter().collect();
    let write_result = {
        let stdout = io::stdout();
        let mut output = stdout.lock();
        write_frame(
            &mut output,
            &WorkerToHost::HostCall {
                call_seq: call_meta,
                method: method.clone(),
                args: args_map,
            },
            WORKER_MAX_FRAME_BYTES,
        )
    };
    if write_result.is_err() {
        reject_promise_with(
            ctx,
            &reject,
            ErrorCode::Unavailable,
            "宿主通道已关闭",
            Some(true),
        )?;
        return Ok(promise.into_value());
    }
    let reply = {
        let stdin = io::stdin();
        let mut input = stdin.lock();
        read_frame::<_, HostToWorker>(&mut input, WORKER_MAX_FRAME_BYTES)
    };
    let result = match reply {
        Ok(Some(HostToWorker::HostCallResult { call_seq, result })) if call_seq == call_meta => {
            result
        }
        _ => {
            reject_promise_with(
                ctx,
                &reject,
                ErrorCode::Internal,
                "宿主调用回执异常或通道已关闭",
                Some(false),
            )?;
            return Ok(promise.into_value());
        }
    };
    match result.status {
        HostCallResultStatus::Ok => {
            let map = result.result.unwrap_or_default();
            let json_bytes = match serde_json::to_vec(&map) {
                Ok(bytes) => bytes,
                Err(_) => {
                    reject_promise_with(
                        ctx,
                        &reject,
                        ErrorCode::Internal,
                        "宿主结果无法编码为 JSON",
                        Some(false),
                    )?;
                    return Ok(promise.into_value());
                }
            };
            let value: Value = match ctx.json_parse(json_bytes) {
                Ok(value) => value,
                Err(error) => {
                    let _ = ctx.catch();
                    let body = sanitized_error_body(
                        ErrorCode::Internal,
                        &format!("宿主结果无法传入脚本：{error}"),
                        Some(false),
                    );
                    reject_promise_with(ctx, &reject, body.code, &body.message, body.retryable)?;
                    return Ok(promise.into_value());
                }
            };
            resolve.call::<_, ()>((value,))?;
            Ok(promise.into_value())
        }
        HostCallResultStatus::Error => {
            let body = result.error.unwrap_or_else(|| {
                sanitized_error_body(ErrorCode::Internal, "宿主调用失败", Some(false))
            });
            reject_promise_with(ctx, &reject, body.code, &body.message, body.retryable)?;
            Ok(promise.into_value())
        }
    }
}

/// 有界驱动 QuickJS 微任务队列；返回 true 表示达到上限仍有未清空作业。
///
/// 排空时活动请求已清空，因此任何延迟宿主调用都会被拒绝；上限防止恶意脚本通过
/// 无限微任务链卡死工作进程。
fn drain_pending_jobs(ctx: &Ctx<'_>, limit: usize) -> bool {
    let mut executed = 0_usize;
    loop {
        if !ctx.execute_pending_job() {
            return false;
        }
        executed += 1;
        if executed >= limit {
            return true;
        }
    }
}

/// 用带稳定 `code` 属性的 Error 拒绝 Promise，供脚本按错误码分支处理。
fn reject_promise_with<'js>(
    ctx: &Ctx<'js>,
    reject: &Function<'js>,
    code: ErrorCode,
    message: &str,
    retryable: Option<bool>,
) -> rquickjs::Result<()> {
    let sanitized = sanitize_error_message(message, code.as_str());
    let error_constructor: Function = ctx.globals().get("Error")?;
    let error_value: Value = error_constructor.call((sanitized,))?;
    if let Some(object) = error_value.as_object() {
        let _ = object.set("name", "RunbaHostError");
        let _ = object.set("code", code.as_str());
        if let Some(flag) = retryable {
            let _ = object.set("retryable", flag);
        }
    }
    reject.call::<_, ()>((error_value,))?;
    Ok(())
}

/// 从 JS 异常/拒绝值提取稳定错误码、单行消息与 retryable，避免原始堆栈和大段正文进入回执。
fn caught_to_error_body<'js>(
    ctx: &Ctx<'js>,
    caught: CaughtError<'js>,
    fallback: &str,
    default_code: ErrorCode,
) -> ErrorBody {
    match caught {
        CaughtError::Exception(exception) => {
            error_body_from_object(exception.as_object(), fallback, default_code)
        }
        CaughtError::Value(value) => {
            if let Some(object) = value.as_object() {
                return error_body_from_object(object, fallback, default_code);
            }
            if let Some(string) = value.as_string()
                && let Ok(text) = string.to_string()
            {
                return sanitized_error_body(default_code, &text, Some(false));
            }
            let rendered = ctx
                .json_stringify(value)
                .ok()
                .flatten()
                .and_then(|text| text.to_string().ok())
                .unwrap_or_else(|| fallback.to_owned());
            sanitized_error_body(default_code, &rendered, Some(false))
        }
        CaughtError::Error(error) => {
            let message = match error {
                JsError::Exception => fallback.to_owned(),
                other => format!("{fallback}：{other}"),
            };
            sanitized_error_body(default_code, &message, Some(false))
        }
    }
}

/// 读取 JS Error/对象上的 message/code/retryable；没有稳定 code 时退回给定默认码。
fn error_body_from_object(
    object: &Object<'_>,
    fallback: &str,
    default_code: ErrorCode,
) -> ErrorBody {
    let code = object
        .get::<_, Option<String>>("code")
        .ok()
        .flatten()
        .and_then(|text| serde_json::from_value::<ErrorCode>(JsonValue::String(text)).ok())
        .unwrap_or(default_code);
    let message = object
        .get::<_, Option<String>>("message")
        .ok()
        .flatten()
        .unwrap_or_else(|| fallback.to_owned());
    let retryable = object.get::<_, Option<bool>>("retryable").ok().flatten();
    sanitized_error_body(code, &message, retryable.or(Some(false)))
}

/// 写出工作进程消息；stdout 只承载协议帧，任何写失败都直接结束进程。
fn send_message(message: &WorkerToHost) -> bool {
    let stdout = io::stdout();
    let mut output = stdout.lock();
    write_frame(&mut output, message, WORKER_MAX_FRAME_BYTES).is_ok()
}

/// 读取下一条宿主消息；空 EOF 或帧错误由主循环转换为退出码。
fn receive_message() -> Result<Option<HostToWorker>, FrameError> {
    let stdin = io::stdin();
    let mut input = stdin.lock();
    read_frame(&mut input, WORKER_MAX_FRAME_BYTES)
}

/// 工作进程主循环：Load → Execute 顺序处理，异常则让宿主观察断开并重建新进程。
fn run_worker() -> i32 {
    if std::env::args_os().len() > 1 {
        return 2;
    }
    let mut engine = WorkerEngine::new();
    loop {
        let message = match receive_message() {
            Ok(Some(message)) => message,
            Ok(None) => return 0,
            Err(_) => return 1,
        };
        match message {
            HostToWorker::Load {
                protocol_version,
                source,
                filename,
                memory_limit_bytes,
                stack_limit_bytes,
                max_host_calls,
            } => {
                if protocol_version != WORKER_PROTOCOL_VERSION {
                    let error = sanitized_error_body(
                        ErrorCode::InvalidRequest,
                        "不支持的脚本工作进程协议版本",
                        Some(false),
                    );
                    let _ = send_message(&WorkerToHost::LoadError { error });
                    return 0;
                }
                if let Err(error) = engine.load(
                    source,
                    filename,
                    memory_limit_bytes,
                    stack_limit_bytes,
                    max_host_calls,
                ) {
                    let _ = send_message(&WorkerToHost::LoadError { error });
                    return 0;
                }
                if !send_message(&WorkerToHost::Loaded) {
                    return 1;
                }
            }
            HostToWorker::Execute { request } => {
                let reply = engine.execute(request);
                if !send_message(&reply) {
                    return 1;
                }
                if engine.take_exit_after_reply() {
                    return 0;
                }
            }
            HostToWorker::HostCallResult { .. } => {
                // 宿主调用回执只允许在原生宿主桥内部同步读取，外层循环收到即为协议错乱。
                return 1;
            }
            HostToWorker::Shutdown => return 0,
        }
    }
}

/// 工作进程二进制入口；只接受无参数启动，退出码只表示进程/协议状态而不承载脚本错误。
fn main() {
    std::process::exit(run_worker());
}
