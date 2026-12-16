// @author kongweiguang

//! Windows 系统设置页面白名单与本地注册核对。
//!
//! 系统设置页不能接受外部传入的任意 URI，因此用封闭枚举表示官方文档列出的
//! 页面，每个页面只映射到一个固定的 `ms-settings:` URI 与中文标题。发现阶段
//! 再从本机已安装的 Settings 应用 `SystemSettings.dll` 中读取页面注册表，
//! 只有本机确实包含该 URI 的页面才会进入索引；设置图标由调用方从 Settings
//! 包清单解析后传入，避免硬编码系统图标文件或伪造页面名称。

use serde::{Deserialize, Serialize};

use runba_contracts::ApplicationSource;

use crate::model::{Candidate, IconSource, LaunchTarget};

/// 受支持且有官方文档的 Windows 设置页面闭集；未知变体在快照反序列化时
/// 直接失败，不能通过索引或启动接口注入任意 `ms-settings:` 协议字符串。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(crate) enum WindowsSettingsPage {
    #[serde(rename = "network-wifi")]
    NetworkWifi,
    #[serde(rename = "network-ethernet")]
    NetworkEthernet,
    #[serde(rename = "network-status")]
    NetworkStatus,
    #[serde(rename = "network-vpn")]
    NetworkVpn,
    #[serde(rename = "network-proxy")]
    NetworkProxy,
    #[serde(rename = "network-airplanemode")]
    NetworkAirplaneMode,
    #[serde(rename = "network-mobilehotspot")]
    NetworkMobileHotspot,
    #[serde(rename = "startupapps")]
    StartupApps,
    #[serde(rename = "optionalfeatures")]
    OptionalFeatures,
    #[serde(rename = "developers")]
    Developers,
    #[serde(rename = "personalization-start")]
    PersonalizationStart,
    #[serde(rename = "taskbar")]
    Taskbar,
    #[serde(rename = "display")]
    Display,
    #[serde(rename = "sound")]
    Sound,
    #[serde(rename = "bluetooth")]
    Bluetooth,
    #[serde(rename = "notifications")]
    Notifications,
    #[serde(rename = "appsfeatures")]
    AppsFeatures,
    #[serde(rename = "windowsupdate")]
    WindowsUpdate,
    #[serde(rename = "about")]
    About,
    #[serde(rename = "clipboard")]
    Clipboard,
    #[serde(rename = "camera")]
    Camera,
    #[serde(rename = "privacy-microphone")]
    PrivacyMicrophone,
    #[serde(rename = "privacy-location")]
    PrivacyLocation,
    #[serde(rename = "keyboard")]
    Keyboard,
    #[serde(rename = "regionlanguage")]
    RegionLanguage,
    #[serde(rename = "dateandtime")]
    DateAndTime,
    #[serde(rename = "powersleep")]
    PowerSleep,
    #[serde(rename = "multitasking")]
    Multitasking,
}

impl WindowsSettingsPage {
    /// 固定顺序的白名单；顺序同时作为扫描结果与搜索并列排序的确定性来源。
    pub(crate) const ALL: &'static [Self] = &[
        Self::NetworkWifi,
        Self::NetworkEthernet,
        Self::NetworkStatus,
        Self::NetworkVpn,
        Self::NetworkProxy,
        Self::NetworkAirplaneMode,
        Self::NetworkMobileHotspot,
        Self::StartupApps,
        Self::OptionalFeatures,
        Self::Developers,
        Self::PersonalizationStart,
        Self::Taskbar,
        Self::Display,
        Self::Sound,
        Self::Bluetooth,
        Self::Notifications,
        Self::AppsFeatures,
        Self::WindowsUpdate,
        Self::About,
        Self::Clipboard,
        Self::Camera,
        Self::PrivacyMicrophone,
        Self::PrivacyLocation,
        Self::Keyboard,
        Self::RegionLanguage,
        Self::DateAndTime,
        Self::PowerSleep,
        Self::Multitasking,
    ];

    /// 页面稳定键：用于快照序列化、稳定 ID 与去重键，不包含可变展示名。
    pub(crate) fn slug(self) -> &'static str {
        match self {
            Self::NetworkWifi => "network-wifi",
            Self::NetworkEthernet => "network-ethernet",
            Self::NetworkStatus => "network-status",
            Self::NetworkVpn => "network-vpn",
            Self::NetworkProxy => "network-proxy",
            Self::NetworkAirplaneMode => "network-airplanemode",
            Self::NetworkMobileHotspot => "network-mobilehotspot",
            Self::StartupApps => "startupapps",
            Self::OptionalFeatures => "optionalfeatures",
            Self::Developers => "developers",
            Self::PersonalizationStart => "personalization-start",
            Self::Taskbar => "taskbar",
            Self::Display => "display",
            Self::Sound => "sound",
            Self::Bluetooth => "bluetooth",
            Self::Notifications => "notifications",
            Self::AppsFeatures => "appsfeatures",
            Self::WindowsUpdate => "windowsupdate",
            Self::About => "about",
            Self::Clipboard => "clipboard",
            Self::Camera => "camera",
            Self::PrivacyMicrophone => "privacy-microphone",
            Self::PrivacyLocation => "privacy-location",
            Self::Keyboard => "keyboard",
            Self::RegionLanguage => "regionlanguage",
            Self::DateAndTime => "dateandtime",
            Self::PowerSleep => "powersleep",
            Self::Multitasking => "multitasking",
        }
    }

    /// 官方文档定义的固定 `ms-settings:` 页面目标；启动层只从这里取 URI，
    /// 不接受调用方拼接或透传协议字符串。
    pub(crate) fn uri(self) -> &'static str {
        match self {
            Self::NetworkWifi => "ms-settings:network-wifi",
            Self::NetworkEthernet => "ms-settings:network-ethernet",
            Self::NetworkStatus => "ms-settings:network-status",
            Self::NetworkVpn => "ms-settings:network-vpn",
            Self::NetworkProxy => "ms-settings:network-proxy",
            Self::NetworkAirplaneMode => "ms-settings:network-airplanemode",
            Self::NetworkMobileHotspot => "ms-settings:network-mobilehotspot",
            Self::StartupApps => "ms-settings:startupapps",
            Self::OptionalFeatures => "ms-settings:optionalfeatures",
            Self::Developers => "ms-settings:developers",
            Self::PersonalizationStart => "ms-settings:personalization-start",
            Self::Taskbar => "ms-settings:taskbar",
            Self::Display => "ms-settings:display",
            Self::Sound => "ms-settings:sound",
            Self::Bluetooth => "ms-settings:bluetooth",
            Self::Notifications => "ms-settings:notifications",
            Self::AppsFeatures => "ms-settings:appsfeatures",
            Self::WindowsUpdate => "ms-settings:windowsupdate",
            Self::About => "ms-settings:about",
            Self::Clipboard => "ms-settings:clipboard",
            Self::Camera => "ms-settings:camera",
            Self::PrivacyMicrophone => "ms-settings:privacy-microphone",
            Self::PrivacyLocation => "ms-settings:privacy-location",
            Self::Keyboard => "ms-settings:keyboard",
            Self::RegionLanguage => "ms-settings:regionlanguage",
            Self::DateAndTime => "ms-settings:dateandtime",
            Self::PowerSleep => "ms-settings:powersleep",
            Self::Multitasking => "ms-settings:multitasking",
        }
    }

    /// 中文展示名与用户参考和本机中文 Windows 设置页称呼对齐，供通用拼音
    /// 首字母匹配（如“无线网络”“网线网络”匹配 `wx`）。
    pub(crate) fn title(self) -> &'static str {
        match self {
            Self::NetworkWifi => "无线网络",
            Self::NetworkEthernet => "网线网络",
            Self::NetworkStatus => "网络状态",
            Self::NetworkVpn => "VPN",
            Self::NetworkProxy => "代理",
            Self::NetworkAirplaneMode => "飞行模式",
            Self::NetworkMobileHotspot => "移动热点",
            Self::StartupApps => "开机启动",
            Self::OptionalFeatures => "可选功能",
            Self::Developers => "开发者设置",
            Self::PersonalizationStart => "开始菜单设置",
            Self::Taskbar => "任务栏设置",
            Self::Display => "显示设置",
            Self::Sound => "声音设置",
            Self::Bluetooth => "蓝牙设置",
            Self::Notifications => "通知设置",
            Self::AppsFeatures => "应用和功能",
            Self::WindowsUpdate => "Windows 更新",
            Self::About => "关于",
            Self::Clipboard => "剪贴板设置",
            Self::Camera => "相机设置",
            Self::PrivacyMicrophone => "麦克风权限",
            Self::PrivacyLocation => "位置权限",
            Self::Keyboard => "键盘设置",
            Self::RegionLanguage => "语言和区域",
            Self::DateAndTime => "日期和时间",
            Self::PowerSleep => "电源和睡眠",
            Self::Multitasking => "多任务设置",
        }
    }
}

/// 在本地 Settings 页面注册文本中检查固定 URI 是否作为完整页面标识出现。
/// 前后边界拒绝把 `ms-settings:network-wifisettings`、带查询串或其他前缀的
/// 字符串误判成已注册页面；只允许白名单 URI 本身，不解析外部输入。
pub(crate) fn contains_registered_uri(catalog: &str, uri: &str) -> bool {
    if uri.is_empty() {
        return false;
    }
    let mut start_from = 0usize;
    while let Some(offset) = catalog[start_from..].find(uri) {
        let index = start_from + offset;
        let before = catalog[..index].chars().next_back();
        let after = catalog[index + uri.len()..].chars().next();
        let before_ok =
            before.is_none_or(|ch| !(ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.')));
        let after_ok = after.is_none_or(|ch| {
            !(ch.is_ascii_alphanumeric()
                || matches!(ch, '-' | '_' | '.' | '/' | '?' | '&' | '=' | '%' | ':'))
        });
        if before_ok && after_ok {
            return true;
        }
        start_from = index + 1;
    }
    false
}

/// 根据本机 Settings 注册文本生成系统设置候选与未注册数量：只输出白名单中
/// 且本机已注册的页面；图标由调用方复用 Settings 包解析结果，不在此处虚构。
pub(crate) fn candidates_for_catalog(
    catalog: &str,
    icon: Option<IconSource>,
) -> (Vec<Candidate>, usize) {
    let mut candidates = Vec::new();
    let mut unregistered = 0usize;
    for &page in WindowsSettingsPage::ALL {
        if !contains_registered_uri(catalog, page.uri()) {
            unregistered += 1;
            continue;
        }
        candidates.push(Candidate {
            title: page.title().to_owned(),
            source: ApplicationSource::StartMenu,
            launch: LaunchTarget::WindowsSettings { page },
            arguments: Vec::new(),
            working_dir: None,
            icon: icon.clone(),
        });
    }
    (candidates, unregistered)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 白名单必须是唯一且封闭的：slug/URI/标题均不重复，URI 只包含固定
    /// `ms-settings:` 小写页面标识，序列化后仍是稳定的 slug。
    #[test]
    fn whitelist_is_closed_unique_and_serializable() {
        let mut slugs = std::collections::BTreeSet::new();
        let mut uris = std::collections::BTreeSet::new();
        let mut titles = std::collections::BTreeSet::new();
        for &page in WindowsSettingsPage::ALL {
            assert!(slugs.insert(page.slug()), "slug 重复：{}", page.slug());
            assert!(uris.insert(page.uri()), "URI 重复：{}", page.uri());
            assert!(titles.insert(page.title()), "标题重复：{}", page.title());
            assert_eq!(page.uri(), format!("ms-settings:{}", page.slug()));
            assert!(page.uri().chars().all(|ch| ch.is_ascii_lowercase()
                || ch.is_ascii_digit()
                || matches!(ch, ':' | '-')));
            let encoded = serde_json::to_value(page).expect("序列化页面");
            assert_eq!(encoded, serde_json::json!(page.slug()));
            let decoded: WindowsSettingsPage =
                serde_json::from_value(encoded).expect("反序列化页面");
            assert_eq!(decoded, page);
        }
        // 官方常见页与用户参考中的关键入口必须在白名单内。
        assert!(WindowsSettingsPage::ALL.contains(&WindowsSettingsPage::NetworkWifi));
        assert!(WindowsSettingsPage::ALL.contains(&WindowsSettingsPage::NetworkEthernet));
        assert!(WindowsSettingsPage::ALL.contains(&WindowsSettingsPage::StartupApps));
        assert_eq!(
            WindowsSettingsPage::NetworkWifi.uri(),
            "ms-settings:network-wifi"
        );
        assert_eq!(
            WindowsSettingsPage::NetworkEthernet.uri(),
            "ms-settings:network-ethernet"
        );
        assert_eq!(
            WindowsSettingsPage::StartupApps.uri(),
            "ms-settings:startupapps"
        );
        assert_eq!(WindowsSettingsPage::NetworkWifi.title(), "无线网络");
        assert_eq!(WindowsSettingsPage::NetworkEthernet.title(), "网线网络");
    }

    /// 任意未知页面字符串不能被反序列化进封闭枚举，防止快照或外部输入
    /// 把任意协议字符串注入系统设置入口。
    #[test]
    fn unknown_page_or_uri_is_rejected_by_serde() {
        for value in [
            serde_json::json!("arbitrary-protocol"),
            serde_json::json!("network-wifi?evil=1"),
            serde_json::json!("ms-settings:network-wifi"),
            serde_json::json!(42),
        ] {
            assert!(serde_json::from_value::<WindowsSettingsPage>(value).is_err());
        }
    }

    /// 本地注册文本只确认完整 URI 边界；更长页面名、带查询串、其他协议或
    /// 未列入白名单的 URI 都不产生入口，未注册的白名单页面计入 unregistered。
    #[test]
    fn catalog_filtering_uses_exact_closed_whitelist_and_boundaries() {
        let catalog = concat!(
            "SettingsPageNetworkWiFi\0ms-settings:network-wifi\0",
            "SettingsPageStartup\0ms-settings:startupapps\0",
            "decoy\0ms-settings:network-wifisettings\0",
            "decoy\0ms-settings:startupapps?evil=1\0",
            "decoy\0xms-settings:network-wifi\0",
            "decoy\0ms-settings:arbitrary\0",
        );
        assert!(contains_registered_uri(catalog, "ms-settings:network-wifi"));
        assert!(contains_registered_uri(catalog, "ms-settings:startupapps"));
        assert!(!contains_registered_uri(
            "SettingsPageNetworkWiFi\0ms-settings:network-wifisettings\0",
            "ms-settings:network-wifi"
        ));
        assert!(!contains_registered_uri(
            "ms-settings:startupapps?evil=1",
            "ms-settings:startupapps"
        ));
        assert!(!contains_registered_uri(
            "xms-settings:network-wifi",
            "ms-settings:network-wifi"
        ));
        assert!(!contains_registered_uri(
            catalog,
            "ms-settings:optionalfeatures"
        ));
        let icon = IconSource::File {
            path: std::path::PathBuf::from(r"C:\Windows\ImmersiveControlPanel\images\logo.png"),
            index: None,
        };
        let (candidates, unregistered) = candidates_for_catalog(catalog, Some(icon.clone()));
        assert_eq!(candidates.len(), 2);
        assert_eq!(unregistered, WindowsSettingsPage::ALL.len() - 2);
        let titles: Vec<&str> = candidates.iter().map(|item| item.title.as_str()).collect();
        assert_eq!(titles, vec!["无线网络", "开机启动"]);
        for (candidate, expected_title) in candidates.iter().zip(["无线网络", "开机启动"]) {
            assert_eq!(candidate.title, expected_title);
            assert_eq!(candidate.source, ApplicationSource::StartMenu);
            assert!(candidate.arguments.is_empty());
            assert!(candidate.working_dir.is_none());
            assert_eq!(candidate.icon, Some(icon.clone()));
            assert!(matches!(
                candidate.launch,
                LaunchTarget::WindowsSettings { .. }
            ));
        }
        let (empty, unregistered_empty) = candidates_for_catalog("", None);
        assert!(empty.is_empty());
        assert_eq!(unregistered_empty, WindowsSettingsPage::ALL.len());
    }
}
