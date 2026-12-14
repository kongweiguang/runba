// @author kongweiguang

//! 一万条本地搜索性能基线：使用公开 `SearchEngine`/`CommandItem` 构建混合
//! 中文/拉丁命令条目，测量多组典型查询的 P95。Release 构建要求 P95 不超过
//! 计划目标 10 ms；Debug 构建只做宽松上限防止 CI 环境抖动。

mod support;

use std::time::{Duration, Instant};

use runba_search::{SearchConfig, SearchEngine};
use support::builtin_command;

/// 生成 10,000 条确定性测试条目：标题混合中文拼音、首字母、拉丁单词和
/// 模糊场景，避免基准只测简单 ASCII 或全不命中路径。
fn build_engine() -> SearchEngine {
    let mut engine = SearchEngine::with_config(SearchConfig {
        max_results: 50,
        ..SearchConfig::default()
    });
    let templates = [
        "控制面板",
        "微信助手",
        "计算器",
        "Codex",
        "Code",
        "VS Code",
        "Kerminal",
        "Control Panel",
        "nnDesk",
        "系统工具",
    ];
    for index in 0..10_000usize {
        let base = templates[index % templates.len()];
        let title = format!("{base} {index}");
        engine
            .upsert_command(builtin_command(&format!("perf-{index}"), &title, &[]))
            .expect("写入性能样本条目");
    }
    engine
}

/// 计算有序耗时的第 95 百分位（向上取整取最近样本）。
fn percentile(sorted: &[Duration], percentile: f64) -> Duration {
    let index = ((sorted.len() as f64 * percentile).ceil() as usize)
        .saturating_sub(1)
        .min(sorted.len().saturating_sub(1));
    sorted[index]
}

/// 10,000 条条目下测量 `wx`、`weixin`、`jsq`、`vsc`、`co`、`k` 及长查询，
/// 验证每组查询都有真实命中；输出基线并执行目标断言。
#[test]
fn ten_thousand_entries_search_baseline() {
    let engine = build_engine();
    assert_eq!(engine.len(), 10_000);
    let queries = [
        "wx",
        "weixin",
        "jsq",
        "vsc",
        "co",
        "k",
        "control",
        "控制面板",
        "codex",
    ];

    for query in queries {
        let outcome = engine.search(query);
        assert!(!outcome.is_empty(), "查询 {query} 应有命中");
        support::assert_valid_outcome(&outcome);
    }
    for query in queries {
        for _ in 0..3 {
            let _ = engine.search(query);
        }
    }

    let mut all = Vec::new();
    let mut per_query = Vec::new();
    for query in queries {
        let mut samples = Vec::new();
        for _ in 0..40 {
            let started = Instant::now();
            let outcome = engine.search(query);
            samples.push(started.elapsed());
            assert!(!outcome.is_empty(), "查询 {query} 采样时应命中");
        }
        samples.sort();
        let p95 = percentile(&samples, 0.95);
        per_query.push((query, p95));
        all.extend(samples);
    }
    all.sort();
    let p50 = percentile(&all, 0.50);
    let p95 = percentile(&all, 0.95);
    let max = *all.last().expect("至少有一个采样");
    for (query, query_p95) in &per_query {
        println!(
            "runba-search 10k query={query:?} p95={:.3}ms",
            query_p95.as_secs_f64() * 1_000.0
        );
    }
    println!(
        "runba-search 10k baseline entries=10000 queries={} samples={} p50={:.3}ms p95={:.3}ms max={:.3}ms profile={}",
        queries.len(),
        all.len(),
        p50.as_secs_f64() * 1_000.0,
        p95.as_secs_f64() * 1_000.0,
        max.as_secs_f64() * 1_000.0,
        if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        }
    );

    if cfg!(debug_assertions) {
        assert!(
            p95 <= Duration::from_millis(250),
            "Debug 构建搜索 P95 超过宽松上限：{:.3}ms",
            p95.as_secs_f64() * 1_000.0
        );
    } else {
        assert!(
            p95 <= Duration::from_millis(10),
            "Release 构建一万条搜索 P95 应不超过 10ms，实际 {:.3}ms",
            p95.as_secs_f64() * 1_000.0
        );
    }
}
