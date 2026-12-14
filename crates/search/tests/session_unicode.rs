// @author kongweiguang

//! Unicode/输入法等价输入与查询会话验收：NFKC 全角/半角、组合/分解字符、
//! 兼容字符展开映射、原文高亮，以及取消令牌与迟到结果拒绝。

mod support;

use runba_contracts::MatchField;
use runba_search::{CancellationToken, QuerySession, SearchEngine, SearchError, SearchOutcome};
use support::{assert_match, assert_valid_outcome, builtin_command, hit_by_title};

/// 构造包含常见输入法/Unicode 变体标题的隔离引擎。
fn unicode_engine() -> SearchEngine {
    let mut engine = SearchEngine::new();
    for (slug, title) in [
        ("cafe-composed", "Café"),
        ("cafe-decomposed", "Cafe\u{301}"),
        ("file-ligature", "ﬁle"),
        ("wechat", "微信"),
        ("kerminal", "Kerminal"),
        ("control", "控制面板"),
    ] {
        engine
            .upsert_command(builtin_command(slug, title, &[]))
            .expect("写入 Unicode 测试条目");
    }
    engine
}

/// 全角拉丁输入经 NFKC 与小写化后等价于普通输入：`ｗｅｉｘｉｎ` 找微信并
/// 高亮两个汉字，`Ｋ` 同时命中 Kerminal 与控制面板且高亮首字符；直接输入
/// 中文 `微信` 也命中并映射原字符 0..2。
#[test]
fn fullwidth_ime_input_matches_and_highlights_like_ascii() {
    let engine = unicode_engine();

    let fullwidth = engine.search("ｗｅｉｘｉｎ");
    assert_valid_outcome(&fullwidth);
    let wechat = hit_by_title(&fullwidth, "微信");
    assert_match(wechat, MatchField::Title, &[(0, 2)]);

    let upper = engine.search("Ｋ");
    assert_valid_outcome(&upper);
    let kerminal = hit_by_title(&upper, "Kerminal");
    assert_match(kerminal, MatchField::Title, &[(0, 1)]);
    let control = hit_by_title(&upper, "控制面板");
    assert_match(control, MatchField::Title, &[(0, 1)]);

    let chinese = engine.search("微信");
    assert_valid_outcome(&chinese);
    let direct = hit_by_title(&chinese, "微信");
    assert_eq!(direct.match_kind, runba_search::MatchKind::ExactCommand);
    assert_match(direct, MatchField::Title, &[(0, 2)]);
}

/// 组合形式 `Café` 与分解形式 `Cafe` + 组合附加符在 NFKC 后等价匹配；
/// 分解形式标题的命中范围覆盖基字符与附加符两个原字符（0..5），
/// 组合标题范围覆盖四个原字符（0..4）。
#[test]
fn composed_and_decomposed_unicode_match_with_original_ranges() {
    let engine = unicode_engine();

    for query in ["Café", "Cafe\u{301}"] {
        let outcome = engine.search(query);
        assert_valid_outcome(&outcome);
        let composed = hit_by_title(&outcome, "Café");
        assert_match(composed, MatchField::Title, &[(0, 4)]);
        let decomposed = hit_by_title(&outcome, "Cafe\u{301}");
        assert_match(decomposed, MatchField::Title, &[(0, 5)]);
    }
}

/// NFKC 兼容展开 `ﬁ` -> `fi`：查询 `file` 命中标题 `ﬁle` 时，多个规范化
/// 字符共享的原字符区间合并为 0..3，不会越界也不会切坏原文。
#[test]
fn compatibility_expansion_maps_back_to_original_chars() {
    let engine = unicode_engine();
    let outcome = engine.search("file");
    assert_valid_outcome(&outcome);
    let ligature = hit_by_title(&outcome, "ﬁle");
    assert_eq!(ligature.match_kind, runba_search::MatchKind::ExactCommand);
    assert_match(ligature, MatchField::Title, &[(0, 3)]);
}

/// 预取消令牌在搜索前直接返回 Cancelled（空查询同样先检查取消）。
#[test]
fn cancelled_token_stops_search_before_work() {
    let engine = unicode_engine();
    let token = CancellationToken::new();
    assert!(!token.is_cancelled());
    token.cancel();
    token.cancel();
    assert!(token.is_cancelled());
    assert_eq!(
        engine.search_cancelable("k", &token).unwrap_err(),
        SearchError::Cancelled
    );
    assert_eq!(
        engine.search_cancelable("", &token).unwrap_err(),
        SearchError::Cancelled
    );
}

/// 会话提交新查询会取消旧令牌；旧请求执行返回 Cancelled，当前请求可执行并
/// 被 accept 接收；重复接收同一结果返回 StaleResult，避免重复渲染或误启动。
#[test]
fn session_cancels_previous_request_and_accepts_current_once() {
    let engine = unicode_engine();
    let mut session = QuerySession::new();

    let first = session.submit("co");
    assert_eq!(first.generation(), 1);
    assert_eq!(first.query(), "co");
    let second = session.submit("wx");
    assert_eq!(second.generation(), 2);
    assert!(first.cancellation().is_cancelled());
    assert!(!second.cancellation().is_cancelled());
    assert_eq!(session.pending_query(), Some("wx"));
    assert_eq!(
        session.run(&engine, &first).unwrap_err(),
        SearchError::Cancelled
    );

    let outcome = session.run(&engine, &second).expect("当前请求应执行");
    assert_eq!(outcome.generation, 2);
    assert_eq!(outcome.query, "wx");
    assert_valid_outcome(&outcome);
    let accepted = session.accept(outcome.clone()).expect("当前结果应接收");
    assert_eq!(accepted, outcome);
    assert_eq!(session.pending_query(), None);
    assert_eq!(
        session.accept(outcome.clone()).unwrap_err(),
        SearchError::StaleResult
    );
}

/// 旧查询先完成、新查询随后提交时，迟到返回的旧结果必须按代次拒绝，
/// 不会覆盖或重排新查询的结果；当前代次结果正常接收。
#[test]
fn late_result_from_old_generation_is_rejected() {
    let engine = unicode_engine();
    let mut session = QuerySession::new();

    let old_request = session.submit("k");
    let old_outcome = session
        .run(&engine, &old_request)
        .expect("旧查询先完成但尚未被 UI 接收");
    let new_request = session.submit("wx");
    assert_eq!(
        session.accept(old_outcome).unwrap_err(),
        SearchError::StaleGeneration {
            expected: 2,
            actual: 1
        }
    );
    assert_eq!(session.pending_query(), Some("wx"));

    let new_outcome = session.run(&engine, &new_request).expect("新查询应执行");
    assert_eq!(new_outcome.generation, 2);
    let accepted = session.accept(new_outcome).expect("新结果应接收");
    assert_eq!(accepted.query, "wx");
    assert_valid_outcome(&accepted);
}

/// 主动取消当前查询后令牌失效且结果被拒绝；代次相同但查询文本不符的结果
/// 也按 StaleResult 丢弃，不能让后台错误结果冒充当前输入。
#[test]
fn cancel_current_and_query_mismatch_are_rejected() {
    let engine = unicode_engine();
    let mut session = QuerySession::new();
    let request = session.submit("kerminal");
    assert!(session.cancel_current());
    assert!(request.cancellation().is_cancelled());
    assert_eq!(
        engine.search_request(&request).unwrap_err(),
        SearchError::Cancelled
    );
    assert_eq!(
        session.run(&engine, &request).unwrap_err(),
        SearchError::Cancelled
    );
    assert!(!session.cancel_current(), "取消后再调用无活动请求可取消");

    let request = session.submit("wx");
    let mut outcome: SearchOutcome = session.run(&engine, &request).expect("当前查询执行");
    outcome.query = "tampered".to_owned();
    assert_eq!(
        session.accept(outcome).unwrap_err(),
        SearchError::StaleResult
    );
    // 查询文本不符不会消费活动请求，正确结果仍可接收。
    let correct = session.run(&engine, &request).expect("重新执行当前查询");
    assert_eq!(session.accept(correct).expect("正确结果可接收").query, "wx");
}
