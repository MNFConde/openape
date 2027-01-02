//! OpenAPE Windows subset of gpui-kit 1.0.0 and gpui_platform 0.3.0.
//! Apache-2.0. Modified 2026-12-28 to select WindowsPlatform directly,
//! omitting other backends, the test driver and unsupported features.
#[cfg(not(windows))]
compile_error!("OpenAPE only ships the GPUI desktop on Windows");

pub use ::gpui::*;
#[cfg(debug_assertions)]
pub use gpui_macros::derive_inspector_reflection;
pub use gpui_macros::{
    Action, AppContext, IntoElement, Render, VisualContext, bench, border_style_methods,
    box_shadow_style_methods, cursor_style_methods, margin_style_methods, overflow_style_methods,
    padding_style_methods, position_style_methods, property_test, register_action, style_helpers,
    test, visibility_style_methods,
};

#[doc(hidden)]
pub use crate as gpui;

pub const GPUI_FAST: bool = false;
pub use ::gpui_base as base;
pub use gpui_base::is_mobile;

pub fn application() -> Application {
    let platform = gpui_platform_windows::WindowsPlatform::new(false)
        .expect("failed to initialize Windows platform");
    Application::with_platform(std::rc::Rc::new(platform))
}

#[cfg(feature = "component")]
pub use ::gpui_component as component;

#[cfg(feature = "assets")]
pub use ::gpui_kit_assets as assets;

/// Open a window with a Base Root and return the window and application content.
/// Applications own quit/close actions and confirmation flows.
/// Call [`init`] before opening application windows.
/// The builder returns application content, not another Root.
///
/// Like [`App::open_window`], the window opens asynchronously: the returned
/// task resolves once it is open. Dropping a pending task cancels the
/// request, so `.detach()` it (or `.detach_and_log_err(cx)`) when nothing
/// needs the result. In an async context, call this inside `cx.update`.
pub fn open_window<V: Render>(
    options: WindowOptions,
    cx: &mut App,
    build: impl FnOnce(&mut Window, &mut App) -> Entity<V> + 'static,
) -> Task<Result<(AnyWindowHandle, Entity<V>)>> {
    let built = std::rc::Rc::new(std::cell::RefCell::new(None));
    let window = cx.open_window(options, {
        let built = built.clone();
        move |window, cx| {
            let view = build(window, cx);
            *built.borrow_mut() = Some(view.clone());
            cx.new(|cx| base::Root::new(view, window, cx))
        }
    });
    cx.spawn(async move |_| {
        let window = window.await?;
        let view = built
            .borrow_mut()
            .take()
            .expect("open_window ran its build closure");
        Ok((window.into(), view))
    })
}

/// Initializes every enabled layer. Call it once, before using anything else.
///
/// With the `component` feature (on by default) this is
/// `gpui_component::init`, which also initializes `gpui-base`; otherwise it
/// is `gpui_base::init`.
pub fn init(cx: &mut App) {
    #[cfg(feature = "component")]
    gpui_component::init(cx);
    #[cfg(not(feature = "component"))]
    gpui_base::init(cx);
}

/// Fluent UI test observation, inert unless `test-support` is enabled.
pub use gpui_base::TestSupportExt;
