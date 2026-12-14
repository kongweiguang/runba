// @author kongweiguang
//! 编译期确认 GPUI Kit 与 NSH 使用同一套 GPUI 类型。
//!
//! 如果 Cargo 解析出第二套 `gpui`/`gpui-pre`，下面两个 `PhantomData::<Window>` 的
//! 泛型参数就不再是同一个类型，测试目标会直接编译失败。这比只检查 `cargo tree`
//! 更贴近真实代码：任何通过 `nsh_platform_gpui::gpui` 与 `gpui_kit` 混用的地方
//! 也必须能通过同一类型检查。

use std::marker::PhantomData;

/// 仅在两个类型完全相同时才能实例化。
fn same_type<T>(_: PhantomData<T>, _: PhantomData<T>) {}

/// 两个入口的 `Window` 必须是同一类型。
#[test]
fn gpui_kit_and_nsh_share_one_gpui_type() {
    same_type(
        PhantomData::<gpui_kit::Window>,
        PhantomData::<nsh_platform_gpui::gpui::Window>,
    );
}
