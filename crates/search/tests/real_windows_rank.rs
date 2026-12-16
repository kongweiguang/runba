// @author kongweiguang

//! 真实 Windows 本机只读搜索核对：只读取系统应用来源并写入隔离临时快照，
//! 不启动应用、不操作桌面/剪贴板、不修改系统或用户数据。手动 `--ignored`
//! 执行，核对 wx、weixin、jsq、k、co、vsc、figma、fs 的排序、高亮与去重。

#![cfg(windows)]

mod support;

use std::collections::{BTreeSet, HashSet};

use runba_app_index::{AppIndex, IndexConfig};
use runba_infrastructure::{IsolatedWorkspace, StorageEnvironment, StoragePaths};
use runba_search::SearchEngine;
use support::{assert_match, assert_valid_outcome};

/// 在当前 Windows 机器上打开真实应用索引并同步到搜索引擎，逐查询检查契约
/// 合法、命中范围不越界、无卸载器/辅助程序/同逻辑应用重复，并对本机实际存在
/// 的微信、企业微信、计算器、控制面板、VS Code、Figma、飞书做针对性核对。
#[test]
#[ignore = "只读探测真实 Windows 应用索引并核对 wx/weixin/jsq/k/co/vsc/figma/fs；手动 --ignored 运行"]
fn real_windows_read_only_rank_probe() {
    let mut workspace = IsolatedWorkspace::create("p25rank-real").expect("创建隔离工作区");
    let paths = StoragePaths::under_root(StorageEnvironment::Test, workspace.root())
        .expect("构造隔离存储路径");
    let (index, report) = AppIndex::open(paths, IndexConfig::default()).expect("只读打开真实索引");
    assert!(report.rebuilt, "隔离路径首次打开应扫描真实来源");
    let mut engine = SearchEngine::new();
    let synced = engine.sync_app_index(&index);
    assert!(synced > 0, "真实机器应发现应用");

    let available: BTreeSet<String> = index
        .entries()
        .filter(|entry| entry.is_searchable())
        .map(|entry| entry.title().to_owned())
        .collect();
    let mut source_counts = std::collections::BTreeMap::new();
    for entry in index.entries() {
        *source_counts
            .entry(entry.source().as_str())
            .or_insert(0usize) += 1;
    }
    println!(
        "real-rank entries={} synced={} available_titles={} sources={source_counts:?}",
        index.len(),
        synced,
        available.len()
    );

    // 真实系统设置页仅在系统发现开启时出现：确认关键页面、无参数/路径、
    // 复用系统“设置”应用的真实图标，并核对 wx 的通用拼音排序。
    let settings_titles = [
        "无线网络",
        "网线网络",
        "开机启动",
        "可选功能",
        "开发者设置",
        "开始菜单设置",
        "麦克风权限",
    ];
    for title in settings_titles {
        assert!(available.contains(title), "真实系统设置页应被发现：{title}");
        let entry = index
            .entries()
            .find(|entry| entry.title() == title)
            .expect("设置页条目存在");
        assert_eq!(
            entry.source(),
            runba_contracts::ApplicationSource::StartMenu
        );
        assert!(entry.target_path().is_none());
        assert!(entry.arguments().is_empty());
    }
    if let Some(settings_app) = index.entries().find(|entry| entry.title() == "设置") {
        let settings_icon = index
            .load_icon(settings_app.id())
            .expect("加载设置图标")
            .expect("设置应用应有真实图标");
        for title in settings_titles {
            let entry = index
                .entries()
                .find(|entry| entry.title() == title)
                .expect("设置页条目存在");
            let page_icon = index
                .load_icon(entry.id())
                .expect("加载设置页图标")
                .expect("设置页应复用系统设置真实图标");
            assert_eq!(
                page_icon.path(),
                settings_icon.path(),
                "{title} 应与系统设置应用共用图标来源"
            );
        }
    }

    let queries = ["wx", "weixin", "jsq", "k", "co", "vsc", "figma", "fs"];
    for query in queries {
        let outcome = engine.search(query);
        assert_valid_outcome(&outcome);
        assert!(!outcome.is_empty(), "查询 {query} 应有真实结果");
        let mut seen_keys = HashSet::new();
        for hit in &outcome.hits {
            let title_len = hit.item.title.chars().count() as u32;
            assert!(
                !hit.ranges().is_empty(),
                "命中应提供高亮范围：{}",
                hit.item.title
            );
            for range in hit.ranges() {
                assert!(
                    range.start < range.end && range.end <= title_len,
                    "高亮范围越界：{} {:?}",
                    hit.item.title,
                    range
                );
            }
            let lower = hit.item.title.to_lowercase();
            assert!(
                !lower.starts_with("卸载")
                    && !lower.starts_with("uninstall ")
                    && !lower.contains("helper")
                    && !lower.contains("askpass")
                    && !lower.contains("uninst"),
                "查询 {query} 不应出现卸载器或辅助程序：{}",
                hit.item.title
            );
            if let Some(app_id) = hit.item.primary_action.app_id.as_ref()
                && let Some(entry) = index.get_by_id(app_id.as_str())
            {
                assert!(entry.is_searchable());
                assert!(
                    seen_keys.insert(entry.dedup_key()),
                    "查询 {query} 同一逻辑应用不应重复展示：{}",
                    hit.item.title
                );
            }
        }
        let top: Vec<&str> = outcome
            .hits
            .iter()
            .take(6)
            .map(|hit| hit.item.title.as_str())
            .collect();
        println!("query={query} hits={} top={top:?}", outcome.len());
    }

    if available.contains("微信") {
        for query in ["wx", "weixin"] {
            let outcome = engine.search(query);
            let wechat: Vec<_> = outcome
                .hits
                .iter()
                .filter(|hit| hit.item.title == "微信")
                .collect();
            assert_eq!(wechat.len(), 1, "{query} 只展示一条微信");
            assert_match(wechat[0], runba_contracts::MatchField::Title, &[(0, 2)]);
            assert_eq!(
                outcome.hits[0].item.title, "微信",
                "{query} 应把微信排在首位"
            );
        }
        let wx = engine.search("wx");
        let wx_titles: Vec<&str> = wx.hits.iter().map(|hit| hit.item.title.as_str()).collect();
        assert_eq!(
            wx_titles,
            vec!["微信", "无线网络", "网线网络", "企业微信"],
            "wx 应按通用拼音排序并可去重"
        );
        for (index, ranges) in [
            (0usize, &[(0, 2)][..]),
            (1usize, &[(0, 2)][..]),
            (2usize, &[(0, 2)][..]),
            (3usize, &[(2, 4)][..]),
        ] {
            assert_match(&wx.hits[index], runba_contracts::MatchField::Title, ranges);
        }
        if available.contains("企业微信") {
            let wxwork = wx
                .hits
                .iter()
                .find(|hit| hit.item.title == "企业微信")
                .expect("wx 应命中企业微信的连续首字母");
            assert_match(wxwork, runba_contracts::MatchField::Title, &[(2, 4)]);
        }
        let weixin = engine.search("weixin");
        if available.contains("企业微信") {
            let wxwork = weixin
                .hits
                .iter()
                .find(|hit| hit.item.title == "企业微信")
                .expect("weixin 应命中企业微信的完整拼音子串");
            assert_match(wxwork, runba_contracts::MatchField::Title, &[(2, 4)]);
        }
    }
    if available.contains("计算器") {
        let outcome = engine.search("jsq");
        assert_eq!(outcome.hits[0].item.title, "计算器");
        assert_match(
            &outcome.hits[0],
            runba_contracts::MatchField::Title,
            &[(0, 3)],
        );
    }
    if available.contains("控制面板") {
        let outcome = engine.search("k");
        let control = outcome
            .hits
            .iter()
            .find(|hit| hit.item.title == "控制面板")
            .expect("k 应通过拼音子串命中控制面板");
        assert_match(control, runba_contracts::MatchField::Title, &[(0, 1)]);
        for title in ["开机启动", "可选功能", "开发者设置", "开始菜单设置"] {
            let hit = outcome
                .hits
                .iter()
                .find(|hit| hit.item.title == title)
                .unwrap_or_else(|| panic!("k 应通过通用拼音命中：{title}"));
            assert_match(hit, runba_contracts::MatchField::Title, &[(0, 1)]);
        }
        let microphone = outcome
            .hits
            .iter()
            .find(|hit| hit.item.title == "麦克风权限")
            .expect("k 应命中麦克风权限中的“克”");
        assert_match(microphone, runba_contracts::MatchField::Title, &[(1, 2)]);
    }
    if available.contains("Visual Studio Code") {
        let outcome = engine.search("vsc");
        assert_eq!(outcome.hits[0].item.title, "Visual Studio Code");
        assert_match(
            &outcome.hits[0],
            runba_contracts::MatchField::Title,
            &[(0, 1), (7, 8), (14, 15)],
        );
        assert!(
            outcome
                .hits
                .iter()
                .all(|hit| hit.item.title == "Visual Studio Code"),
            "vsc 不应命中只含零散 v/s/c 的无关标题"
        );
    }
    if available.contains("Figma") {
        let outcome = engine.search("figma");
        assert_eq!(outcome.hits[0].item.title, "Figma");
        assert_match(
            &outcome.hits[0],
            runba_contracts::MatchField::Title,
            &[(0, 5)],
        );
        assert!(
            !outcome
                .hits
                .iter()
                .any(|hit| hit.item.title.contains("Openbox")),
            "figma 不应模糊命中无关标题"
        );
    }
    if available.contains("飞书") {
        let outcome = engine.search("fs");
        assert_eq!(outcome.hits[0].item.title, "飞书");
        assert_match(
            &outcome.hits[0],
            runba_contracts::MatchField::Title,
            &[(0, 2)],
        );
        assert!(
            !outcome
                .hits
                .iter()
                .any(|hit| hit.item.title.contains("VLC") || hit.item.title == "Microsoft Store"),
            "fs 不应命中稀疏无关标题"
        );
    }

    workspace.cleanup().expect("清理隔离工作区");
}
