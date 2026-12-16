// @author kongweiguang

//! P25rank 搜索质量回归：连续拼音首字母、完整拼音子串、英文词首、别名
//! 高亮、模糊跨度约束与去重/历史行为。所有样本均在内存中构造，不读取真实
//! 应用索引、系统配置或用户数据。

mod support;

use runba_contracts::{ItemId, MatchField};
use runba_search::{MatchKind, SearchEngine};
use support::{assert_match, assert_valid_outcome, builtin_command, hit_by_title};

/// 连续拼音首字母允许从词中汉字开始：企业微信的 qywx 中 wx 命中末两字，
/// 同时 Windows 安全中心等长标题中的分散字母不能靠模糊命中 wx；完整拼音
/// 子串 weixin 也命中企业微信并映射到原汉字范围。
#[test]
fn continuous_pinyin_initials_rank_and_highlight() {
    let mut engine = SearchEngine::new();
    for (slug, title) in [
        ("wechat", "微信"),
        ("wxwork", "企业微信"),
        ("wifi", "无线网络"),
        ("wired", "网线网络"),
        ("powershell", "Windows PowerShell (x86)"),
        ("security", "Windows 安全中心"),
        ("icloud", "iCloudPasswordsExtensionHelper"),
    ] {
        engine
            .upsert_command(builtin_command(slug, title, &[]))
            .expect("写入测试条目");
    }

    let wx = engine.search("wx");
    assert_valid_outcome(&wx);
    let titles: Vec<&str> = wx.hits.iter().map(|hit| hit.item.title.as_str()).collect();
    assert_eq!(wx.hits[0].item.title, "微信");
    assert_eq!(wx.hits[0].match_kind, MatchKind::Initials);
    assert_match(&wx.hits[0], MatchField::Title, &[(0, 2)]);
    assert!(titles.contains(&"无线网络"));
    assert!(titles.contains(&"网线网络"));
    assert!(titles.contains(&"企业微信"));
    assert!(!titles.contains(&"Windows PowerShell (x86)"));
    assert!(!titles.contains(&"Windows 安全中心"));
    assert!(!titles.contains(&"iCloudPasswordsExtensionHelper"));
    let wxwork = hit_by_title(&wx, "企业微信");
    assert_eq!(wxwork.match_kind, MatchKind::Initials);
    assert_match(wxwork, MatchField::Title, &[(2, 4)]);
    assert_match(hit_by_title(&wx, "无线网络"), MatchField::Title, &[(0, 2)]);
    assert_match(hit_by_title(&wx, "网线网络"), MatchField::Title, &[(0, 2)]);
    assert!(
        wx.hits.iter().position(|hit| hit.item.title == "微信")
            < wx.hits.iter().position(|hit| hit.item.title == "企业微信"),
        "前缀命中应排在连续子串前面"
    );

    let weixin = engine.search("weixin");
    assert_valid_outcome(&weixin);
    assert_eq!(weixin.hits.len(), 2);
    assert_match(&weixin.hits[0], MatchField::Title, &[(0, 2)]);
    let work = hit_by_title(&weixin, "企业微信");
    assert_eq!(work.match_kind, MatchKind::Pinyin);
    assert_match(work, MatchField::Title, &[(2, 4)]);
    assert!(
        weixin.hits[0].item.title == "微信" && weixin.hits[1].item.title == "企业微信",
        "完整拼音相等应排在连续子串前面"
    );
}

/// 中文完整拼音子串从音节首开始匹配并高亮对应汉字；英文词首首字母
/// 忽略空格命中 Visual Studio Code / Google Chrome，保留原文不连续范围。
#[test]
fn pinyin_substrings_and_english_word_initials_highlight_original_chars() {
    let mut engine = SearchEngine::new();
    for (slug, title) in [
        ("control", "控制面板"),
        ("feedback", "反馈中心"),
        ("microphone", "麦克风权限"),
        ("exam", "软考达人"),
        ("shortcut", "v2rayN.exe - 快捷方式"),
        ("vscode-long", "Visual Studio Code"),
        ("chrome", "Google Chrome"),
        ("vscode-short", "VS Code"),
    ] {
        engine
            .upsert_command(builtin_command(slug, title, &[]))
            .expect("写入测试条目");
    }

    let k = engine.search("k");
    assert_valid_outcome(&k);
    assert_match(hit_by_title(&k, "控制面板"), MatchField::Title, &[(0, 1)]);
    assert_match(hit_by_title(&k, "反馈中心"), MatchField::Title, &[(1, 2)]);
    assert_match(hit_by_title(&k, "麦克风权限"), MatchField::Title, &[(1, 2)]);
    assert_match(hit_by_title(&k, "软考达人"), MatchField::Title, &[(1, 2)]);
    assert_match(
        hit_by_title(&k, "v2rayN.exe - 快捷方式"),
        MatchField::Title,
        &[(13, 14)],
    );

    let vsc = engine.search("vsc");
    assert_valid_outcome(&vsc);
    let long = hit_by_title(&vsc, "Visual Studio Code");
    assert_eq!(long.match_kind, MatchKind::Initials);
    assert_match(long, MatchField::Title, &[(0, 1), (7, 8), (14, 15)]);
    let short = hit_by_title(&vsc, "VS Code");
    assert_eq!(short.match_kind, MatchKind::Pinyin);
    assert_match(short, MatchField::Title, &[(0, 2), (3, 4)]);

    let gc = engine.search("gc");
    assert_valid_outcome(&gc);
    let chrome = hit_by_title(&gc, "Google Chrome");
    assert_eq!(chrome.match_kind, MatchKind::Initials);
    assert_match(chrome, MatchField::Title, &[(0, 1), (7, 8)]);
}

/// 系统设置页标题沿用通用拼音规则：`wx` 依次命中微信、无线网络、网线网络、
/// 企业微信，连续首字母子串高亮对应汉字；`k` 覆盖开机启动、可选功能、
/// 开发者设置、开始菜单设置与麦克风权限（克），无需为系统入口增加特殊分支。
#[test]
fn system_settings_titles_use_generic_pinyin_and_preserve_order() {
    let mut engine = SearchEngine::new();
    for (slug, title) in [
        ("wechat", "微信"),
        ("wxwork", "企业微信"),
        ("wifi", "无线网络"),
        ("ethernet", "网线网络"),
        ("startup", "开机启动"),
        ("features", "可选功能"),
        ("developers", "开发者设置"),
        ("start-menu", "开始菜单设置"),
        ("microphone", "麦克风权限"),
    ] {
        engine
            .upsert_command(builtin_command(slug, title, &[]))
            .expect("写入系统设置测试标题");
    }

    let wx = engine.search("wx");
    assert_valid_outcome(&wx);
    let titles: Vec<&str> = wx.hits.iter().map(|hit| hit.item.title.as_str()).collect();
    assert_eq!(titles, vec!["微信", "无线网络", "网线网络", "企业微信"]);
    assert_match(&wx.hits[0], MatchField::Title, &[(0, 2)]);
    assert_match(&wx.hits[1], MatchField::Title, &[(0, 2)]);
    assert_match(&wx.hits[2], MatchField::Title, &[(0, 2)]);
    assert_match(&wx.hits[3], MatchField::Title, &[(2, 4)]);

    let k = engine.search("k");
    assert_valid_outcome(&k);
    for (title, ranges) in [
        ("开机启动", &[(0, 1)][..]),
        ("可选功能", &[(0, 1)][..]),
        ("开发者设置", &[(0, 1)][..]),
        ("开始菜单设置", &[(0, 1)][..]),
        ("麦克风权限", &[(1, 2)][..]),
    ] {
        assert_match(hit_by_title(&k, title), MatchField::Title, ranges);
    }
}

/// 别名仍保持最高优先级，并同样支持中文连续拼音子串与英文词内完整拼音；
/// 别名命中范围相对别名字符串（契约 keywords 字段）。
#[test]
fn aliases_support_continuous_pinyin_and_english_words_with_highlight() {
    let mut engine = SearchEngine::new();
    engine
        .upsert_command(builtin_command("calc", "Calculator", &[]))
        .expect("写入 Calculator");
    engine
        .upsert_command(builtin_command("foo", "Foo Tool", &[]))
        .expect("写入 Foo Tool");
    let calc_id = ItemId("builtin:calc".to_owned());
    let foo_id = ItemId("builtin:foo".to_owned());
    engine
        .set_alias(&calc_id, "企业微信")
        .expect("设置中文别名");
    engine
        .set_alias(&foo_id, "Visual Studio Code")
        .expect("设置英文别名");

    for query in ["wx", "weixin"] {
        let outcome = engine.search(query);
        assert_valid_outcome(&outcome);
        let calc = hit_by_title(&outcome, "Calculator");
        assert_eq!(calc.match_kind, MatchKind::Alias);
        assert_match(calc, MatchField::Keywords, &[(2, 4)]);
    }

    let vsc = engine.search("vsc");
    assert_valid_outcome(&vsc);
    let foo = hit_by_title(&vsc, "Foo Tool");
    assert_eq!(foo.match_kind, MatchKind::Alias);
    assert_match(foo, MatchField::Keywords, &[(0, 1), (7, 8), (14, 15)]);

    let code = engine.search("code");
    assert_valid_outcome(&code);
    let foo_code = hit_by_title(&code, "Foo Tool");
    assert_eq!(foo_code.match_kind, MatchKind::Alias);
    assert_match(foo_code, MatchField::Keywords, &[(14, 18)]);
}

/// 保留模糊匹配用于缺字拼写与单字符查询；两字符模糊只接受相邻连续命中，
/// 多字符模糊限制跨度，避免 wx/fs/figma 在无关长标题中零散取字。
#[test]
fn fuzzy_matching_stays_useful_but_rejects_sparse_hits() {
    let mut engine = SearchEngine::new();
    for (slug, title) in [
        ("wechat", "微信"),
        ("powershell", "Windows PowerShell (x86)"),
        ("security", "Windows 安全中心"),
        ("icloud", "iCloudPasswordsExtensionHelper"),
        ("store", "Microsoft Store"),
        (
            "vlc-reset",
            "VLC media player - reset preferences and cache files",
        ),
        ("feishu", "飞书"),
        ("figma", "Figma"),
        ("openbox", "Openbox Configuration Manager (Ubuntu-22.04)"),
        ("cockpit", "Cockpit Tools"),
        ("nndesk", "nnDesk"),
    ] {
        engine
            .upsert_command(builtin_command(slug, title, &[]))
            .expect("写入测试条目");
    }

    for query in ["weixn", "wixin"] {
        let outcome = engine.search(query);
        assert_valid_outcome(&outcome);
        let wechat = hit_by_title(&outcome, "微信");
        assert_eq!(wechat.match_kind, MatchKind::Fuzzy);
        assert_match(wechat, MatchField::Title, &[(0, 2)]);
    }

    let wx = engine.search("wx");
    assert_valid_outcome(&wx);
    let wx_titles: Vec<&str> = wx.hits.iter().map(|hit| hit.item.title.as_str()).collect();
    assert_eq!(wx_titles, vec!["微信"]);

    let fs = engine.search("fs");
    assert_valid_outcome(&fs);
    let fs_titles: Vec<&str> = fs.hits.iter().map(|hit| hit.item.title.as_str()).collect();
    assert_eq!(fs_titles, vec!["飞书"]);
    assert_match(&fs.hits[0], MatchField::Title, &[(0, 2)]);

    let figma = engine.search("figma");
    assert_valid_outcome(&figma);
    let figma_titles: Vec<&str> = figma
        .hits
        .iter()
        .map(|hit| hit.item.title.as_str())
        .collect();
    assert_eq!(figma_titles, vec!["Figma"]);

    let co = engine.search("co");
    assert_valid_outcome(&co);
    assert!(
        !co.hits.iter().any(|hit| hit.item.title == "Microsoft Store"
            || hit.item.title == "iCloudPasswordsExtensionHelper"),
        "两字符查询不能用压缩流中的夹位字母命中无关标题"
    );

    let k = engine.search("k");
    assert_valid_outcome(&k);
    let cockpit = hit_by_title(&k, "Cockpit Tools");
    assert_eq!(cockpit.match_kind, MatchKind::Fuzzy);
    assert_match(cockpit, MatchField::Title, &[(3, 4)]);
    let nndesk = hit_by_title(&k, "nnDesk");
    assert_eq!(nndesk.match_kind, MatchKind::Fuzzy);
    assert_match(nndesk, MatchField::Title, &[(5, 6)]);
}
