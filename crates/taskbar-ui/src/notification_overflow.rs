use std::rc::Rc;

use gpui::{
    Context, FocusHandle, InteractiveElement, IntoElement, ObjectFit, ParentElement, Render,
    StatefulInteractiveElement, Styled, StyledImage, Subscription, Window, div, img,
    prelude::FluentBuilder as _, px, rgb,
};
use shell_provider_protocol::{IconKey, NotificationEventKind};

use explorer_i18n::Catalog;

use crate::taskbar_settings::live_desktop_catalog;
use crate::{NotificationAccessibleNode, WindowsGuiMetrics, view::icon_render_image};

pub type NotificationOverflowAction = Rc<dyn Fn(&IconKey, NotificationEventKind)>;
pub type NotificationOverflowDismiss = Rc<dyn Fn(&mut Window, &mut gpui::App)>;

fn overflow_catalog() -> Catalog {
    live_desktop_catalog()
}

pub struct NotificationOverflowView {
    pub nodes: Vec<NotificationAccessibleNode>,
    action: NotificationOverflowAction,
    dismiss: NotificationOverflowDismiss,
    focus: FocusHandle,
    _activation_subscription: Subscription,
}

impl NotificationOverflowView {
    pub fn new(
        nodes: Vec<NotificationAccessibleNode>,
        action: NotificationOverflowAction,
        dismiss: NotificationOverflowDismiss,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let activation_subscription = cx.observe_window_activation(window, |this, window, cx| {
            if !window.is_window_active() {
                let dismiss = this.dismiss.clone();
                dismiss(window, cx);
            }
        });
        Self {
            nodes,
            action,
            dismiss,
            focus: cx.focus_handle(),
            _activation_subscription: activation_subscription,
        }
    }
}

impl Render for NotificationOverflowView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if window.focused(cx).is_none() {
            window.focus(&self.focus, cx);
        }
        use platform_win::common::appearance::DesktopAppearance;
        let (panel_background, panel_border, text, hover_background, pressed_background) =
            match crate::desktop_appearance(window.appearance()) {
                DesktopAppearance::Light => (0xf3f3f3, 0xd0d0d0, 0x202020, 0xe7e7e7, 0xdcdcdc),
                DesktopAppearance::Dark => (0x202020, 0x454545, 0xffffff, 0x323232, 0x3e3e3e),
                DesktopAppearance::HighContrast => (0x000000, 0xffffff, 0xffffff, 0x1a1a1a, 0x303030),
            };
        let empty = self.nodes.is_empty();
        let catalog = overflow_catalog();
        let dismiss = self.dismiss.clone();
        let action = self.action.clone();
        div()
            .id("owned-notification-overflow")
            .role(gpui::Role::Dialog)
            .aria_label(catalog.t("desktop-tray-icons"))
            .tab_group()
            .track_focus(&self.focus)
            .size_full()
            .p(px(WindowsGuiMetrics::NOTIFICATION_OVERFLOW_PADDING))
            .rounded(px(WindowsGuiMetrics::POPUP_RADIUS))
            .border_1()
            .border_color(rgb(panel_border))
            .bg(rgb(panel_background))
            .text_color(rgb(text))
            .shadow_lg()
            .flex()
            .flex_wrap()
            .content_start()
            .on_key_down(
                cx.listener(move |_, event: &gpui::KeyDownEvent, window, cx| {
                    let modifiers = event.keystroke.modifiers;
                    match event.keystroke.key.as_str() {
                        "escape" => dismiss(window, cx),
                        "tab" if !(modifiers.alt || modifiers.control || modifiers.platform) => {
                            if modifiers.shift {
                                window.focus_prev(cx);
                            } else {
                                window.focus_next(cx);
                            }
                        }
                        _ => return,
                    }
                    cx.stop_propagation();
                }),
            )
            .when(empty, |panel| {
                panel.items_center().justify_center().child(
                    div()
                        .id("notification-overflow-empty")
                        .role(gpui::Role::Status)
                        .aria_label(catalog.t("desktop-no-tray-icons-registered"))
                        .child(catalog.t("desktop-no-tray-icons")),
                )
            })
            .children(self.nodes.iter().cloned().map(move |node| {
                let click_action = action.clone();
                let key_context_action = action.clone();
                let context_action = action.clone();
                let click_key = node.key.clone();
                let key_context_key = node.key.clone();
                let context_key = node.key.clone();
                let icon = node.icon.as_ref().and_then(icon_render_image);
                div()
                    .id(node.stable_id)
                    .role(gpui::Role::Button)
                    .aria_label(node.name)
                    .tab_index(0)
                    .w(px(WindowsGuiMetrics::NOTIFICATION_OVERFLOW_CELL))
                    .h(px(WindowsGuiMetrics::NOTIFICATION_OVERFLOW_CELL))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(rgb(panel_background))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(move |style| style.bg(rgb(hover_background)))
                    .active(move |style| style.bg(rgb(pressed_background)))
                    .focus_visible(move |style| style.border_2().border_color(rgb(panel_border)))
                    .on_click(move |_, _, _| {
                        click_action(&click_key, NotificationEventKind::Activate);
                    })
                    .on_mouse_down(gpui::MouseButton::Right, move |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .on_mouse_up(gpui::MouseButton::Right, move |_, _, cx| {
                        context_action(&context_key, NotificationEventKind::Context);
                        cx.stop_propagation();
                    })
                    .on_key_down(move |event, _, cx| {
                        if event.keystroke.key == "f10" && event.keystroke.modifiers.shift {
                            key_context_action(&key_context_key, NotificationEventKind::Context);
                            cx.stop_propagation();
                        }
                    })
                    .when_some(icon, |entry, icon| {
                        entry.child(
                            img(icon)
                                .w(px(WindowsGuiMetrics::TRAY_ICON_EDGE))
                                .h(px(WindowsGuiMetrics::TRAY_ICON_EDGE))
                                .object_fit(ObjectFit::Contain),
                        )
                    })
            }))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn overflow_surface_matches_windows11_interaction_contract() {
        let source = include_str!("notification_overflow.rs");
        for required in [
            "owned-notification-overflow",
            "desktop-tray-icons",
            "notification-overflow-empty",
            "desktop-no-tray-icons",
            "desktop-no-tray-icons-registered",
            "observe_window_activation",
            "\"escape\" => dismiss(window, cx)",
            "NotificationEventKind::Activate",
            "NotificationEventKind::Context",
            ".on_mouse_up(gpui::MouseButton::Right",
            ".hover(move |style|",
            ".active(move |style|",
            ".focus_visible(move |style|",
            "DesktopAppearance::HighContrast",
            ".w(px(WindowsGuiMetrics::TRAY_ICON_EDGE))",
        ] {
            assert!(
                source.contains(required),
                "missing overflow contract: {required}"
            );
        }
        let down = source
            .find(".on_mouse_down(gpui::MouseButton::Right")
            .unwrap();
        let up = source[down..]
            .find(".on_mouse_up(gpui::MouseButton::Right")
            .map(|offset| down + offset)
            .unwrap();
        let context = source[up..]
            .find("context_action(&context_key, NotificationEventKind::Context)")
            .map(|offset| up + offset)
            .unwrap();
        assert!(down < up && up < context);
        assert_eq!(
            source
                .split("#[cfg(test)]")
                .next()
                .unwrap()
                .matches("NotificationEventKind::Activate")
                .count(),
            1,
            "GPUI click dispatch handles pointer and keyboard activation together"
        );
    }
}
