use std::{
    cell::RefCell,
    collections::{BTreeMap, VecDeque},
    hash::{DefaultHasher, Hash, Hasher},
    path::PathBuf,
    rc::Rc,
    sync::Arc,
};

use gpui::{
    AppContext, Context, DragMoveEvent, FocusHandle, ImageSource, InteractiveElement, IntoElement, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ObjectFit, ParentElement, Render,
    StatefulInteractiveElement, Styled, StyledImage, Window, div, img, prelude::FluentBuilder as _,
    px, rgb, rgba,
};

use crate::{AccessibleNode, MenuModel};
use shell_provider_protocol::{IconData, MenuInvocation};

thread_local! {
    static ICON_RENDER_CACHE: RefCell<VecDeque<(u64, IconData, Arc<gpui::RenderImage>)>> = const { RefCell::new(VecDeque::new()) };
}

const ICON_RENDER_CACHE_LIMIT: usize = 2_048;

fn icon_hash(icon: &IconData) -> u64 {
    let mut hasher = DefaultHasher::new();
    icon.width.hash(&mut hasher);
    icon.height.hash(&mut hasher);
    icon.rgba.hash(&mut hasher);
    hasher.finish()
}

fn bc7_render_image(icon: &IconData) -> Option<Arc<gpui::RenderImage>> {
    let raster = platform_win::common::icon::encode_bc7(icon)?;
    gpui::RenderImage::new_bc7_srgb(gpui::CompressedRaster {
        kind: gpui::CompressedRasterKind::Icon,
        width: raster.width,
        height: raster.height,
        padded_width: raster.padded_width,
        padded_height: raster.padded_height,
        row_pitch: raster.row_pitch,
        blocks: Arc::from(raster.blocks),
    })
    .map(Arc::new)
}

fn uncached_icon_render_image(icon: &IconData) -> Option<Arc<gpui::RenderImage>> {
    if !platform_win::common::icon::valid_icon_data(icon) {
        return None;
    }
    if gpui::compressed_gpu_cache_stats().0.supported == Some(true)
        && let Some(image) = bc7_render_image(icon)
    {
        return Some(image);
    }
    // GPUI's Windows polychrome atlas consumes BGRA bytes.
    let mut bgra = icon.rgba.clone();
    for pixel in bgra.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    let buffer = image::RgbaImage::from_raw(icon.width, icon.height, bgra)?;
    Some(Arc::new(gpui::RenderImage::new(vec![image::Frame::new(
        buffer,
    )])))
}

fn icon_render_image(icon: &IconData) -> Option<Arc<gpui::RenderImage>> {
    if !platform_win::common::icon::valid_icon_data(icon) {
        return None;
    }
    let key = icon_hash(icon);
    ICON_RENDER_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some((_, _, image)) = cache
            .iter()
            .find(|(candidate_key, candidate, _)| *candidate_key == key && candidate == icon)
        {
            return Some(Arc::clone(image));
        }
        let image = uncached_icon_render_image(icon)?;
        if cache.len() == ICON_RENDER_CACHE_LIMIT {
            cache.pop_front();
        }
        cache.push_back((key, icon.clone(), Arc::clone(&image)));
        Some(image)
    })
}

type ItemAction = Rc<dyn Fn(&str)>;
type ItemRecycleAction = Rc<dyn Fn(&str) -> bool>;
type ItemPermanentDeleteAction = Rc<dyn Fn(&str) -> bool>;
type ItemRenameAction = Rc<dyn Fn(&str, &str) -> bool>;
type ItemTransferAction = Rc<dyn Fn(&str, &str) -> bool>;
type ItemRepositionAction = Rc<dyn Fn(&str, f32, f32)>;
type ExternalDropAction = Rc<dyn Fn(&[PathBuf]) -> bool>;
type ContextMenuAction = Rc<dyn Fn(&str) -> Option<MenuModel>>;
type ContextInvokeAction = Rc<dyn Fn(&MenuInvocation) -> Option<String>>;
type ItemPropertiesAction = Rc<dyn Fn(&str)>;
type BackgroundNewAction = Rc<dyn Fn() -> bool>;
type RefreshAction = Rc<dyn Fn() -> Vec<AccessibleNode>>;
type SortAction = Rc<dyn Fn(&str) -> Vec<AccessibleNode>>;
type CancelTransferAction = Rc<dyn Fn()>;

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DesktopTransferStatus {
    pub label: String,
    pub completed_bytes: u64,
    pub total_bytes: u64,
    pub cancellable: bool,
}

#[derive(Clone)]
struct DesktopDrag {
    stable_id: String,
    label: String,
}

struct DesktopDragPreview {
    label: String,
}

const DESKTOP_ITEM_WIDTH: f32 = 104.0;
const DESKTOP_ITEM_HEIGHT: f32 = 112.0;
const MARQUEE_THRESHOLD: f32 = 3.0;

#[derive(Clone, Copy, Debug, PartialEq)]
struct MarqueeBounds {
    left: f32,
    top: f32,
    width: f32,
    height: f32,
}

impl MarqueeBounds {
    fn between(anchor: (f32, f32), current: (f32, f32)) -> Self {
        let left = anchor.0.min(current.0);
        let top = anchor.1.min(current.1);
        Self {
            left,
            top,
            width: (anchor.0 - current.0).abs(),
            height: (anchor.1 - current.1).abs(),
        }
    }

    fn visible(self) -> bool {
        self.width >= MARQUEE_THRESHOLD || self.height >= MARQUEE_THRESHOLD
    }

    fn intersects(self, left: f32, top: f32, width: f32, height: f32) -> bool {
        self.left <= left + width
            && self.left + self.width >= left
            && self.top <= top + height
            && self.top + self.height >= top
    }
}

#[derive(Clone, Debug)]
struct MarqueeGesture {
    anchor: (f32, f32),
    current: (f32, f32),
    additive: bool,
    baseline: std::collections::BTreeSet<String>,
}

impl MarqueeGesture {
    fn bounds(&self) -> MarqueeBounds {
        MarqueeBounds::between(self.anchor, self.current)
    }
}

impl Render for DesktopDragPreview {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_3()
            .py_2()
            .rounded_md()
            .bg(rgb(0x285b8f))
            .text_color(rgb(0xffffff))
            .child(self.label.clone())
    }
}

pub struct DesktopView {
    pub accessible_root_name: String,
    pub items: Vec<AccessibleNode>,
    pub fallback_background: bool,
    fixed_action: Option<Rc<dyn Fn()>>,
    item_action: Option<ItemAction>,
    item_recycle_action: Option<ItemRecycleAction>,
    item_permanent_delete_action: Option<ItemPermanentDeleteAction>,
    item_rename_action: Option<ItemRenameAction>,
    item_transfer_action: Option<ItemTransferAction>,
    item_reposition_action: Option<ItemRepositionAction>,
    external_drop_action: Option<ExternalDropAction>,
    context_menu_action: Option<ContextMenuAction>,
    context_invoke_action: Option<ContextInvokeAction>,
    item_properties_action: Option<ItemPropertiesAction>,
    background_new_action: Option<BackgroundNewAction>,
    refresh_action: Option<RefreshAction>,
    sort_action: Option<SortAction>,
    cancel_transfer_action: Option<CancelTransferAction>,
    rendered_action: Option<Rc<dyn Fn()>>,
    keyboard_focus: Option<FocusHandle>,
    wallpaper: Option<ImageSource>,
    rename_target: Option<String>,
    rename_buffer: String,
    context_menu: Option<MenuModel>,
    context_target: Option<String>,
    context_anchor: Option<(f32, f32)>,
    item_positions: BTreeMap<String, (f32, f32)>,
    drag_position: Option<(f32, f32)>,
    drag_consumed: bool,
    transfer_status: Option<DesktopTransferStatus>,
    marquee: Option<MarqueeGesture>,
    /// Off Windows only: per-icon focus handles, so pressing an icon gives it
    /// keyboard focus (its mouse-down stops propagation, which otherwise also
    /// skips GPUI's focus-on-press) and F2/Delete/rename typing reach it.
    item_focus: BTreeMap<String, FocusHandle>,
    pending_item_focus: Option<String>,
}

impl DesktopView {
    pub fn new(items: Vec<AccessibleNode>, fallback_background: bool) -> Self {
        Self {
            accessible_root_name: "SuperDesktop".into(),
            items,
            fallback_background,
            fixed_action: None,
            item_action: None,
            item_recycle_action: None,
            item_permanent_delete_action: None,
            item_rename_action: None,
            item_transfer_action: None,
            item_reposition_action: None,
            external_drop_action: None,
            context_menu_action: None,
            context_invoke_action: None,
            item_properties_action: None,
            background_new_action: None,
            refresh_action: None,
            sort_action: None,
            cancel_transfer_action: None,
            rendered_action: None,
            keyboard_focus: None,
            wallpaper: None,
            rename_target: None,
            rename_buffer: String::new(),
            context_menu: None,
            context_target: None,
            context_anchor: None,
            item_positions: BTreeMap::new(),
            drag_position: None,
            drag_consumed: false,
            transfer_status: None,
            marquee: None,
            item_focus: BTreeMap::new(),
            pending_item_focus: None,
        }
    }

    fn begin_marquee(&mut self, position: (f32, f32), additive: bool) {
        let baseline = self
            .items
            .iter()
            .filter(|item| item.selected)
            .map(|item| item.stable_id.clone())
            .collect();
        if !additive {
            for item in &mut self.items {
                item.selected = false;
                item.focused = false;
            }
        }
        self.marquee = Some(MarqueeGesture {
            anchor: position,
            current: position,
            additive,
            baseline,
        });
    }

    fn update_marquee(&mut self, position: (f32, f32)) {
        let Some(gesture) = self.marquee.as_mut() else {
            return;
        };
        gesture.current = position;
        let bounds = gesture.bounds();
        let baseline = gesture.baseline.clone();
        let additive = gesture.additive;
        let positions = &self.item_positions;
        let mut first_selected = None;
        for (index, item) in self.items.iter_mut().enumerate() {
            let default_column = index / 8;
            let default_row = index % 8;
            let (left, top) = positions.get(&item.stable_id).copied().unwrap_or((
                8.0 + default_column as f32 * DESKTOP_ITEM_WIDTH,
                8.0 + default_row as f32 * DESKTOP_ITEM_HEIGHT,
            ));
            let hit = bounds.visible()
                && bounds.intersects(left, top, DESKTOP_ITEM_WIDTH, DESKTOP_ITEM_HEIGHT);
            item.selected = hit || (additive && baseline.contains(&item.stable_id));
            item.focused = false;
            if item.selected && first_selected.is_none() {
                first_selected = Some(index);
            }
        }
        if let Some(index) = first_selected {
            self.items[index].focused = true;
        }
    }

    fn end_marquee(&mut self, position: Option<(f32, f32)>) {
        if let Some(position) = position {
            self.update_marquee(position);
        }
        self.marquee = None;
    }

    pub fn with_fixed_action(mut self, action: Rc<dyn Fn()>) -> Self {
        self.fixed_action = Some(action);
        self
    }

    pub fn with_item_action(mut self, action: ItemAction) -> Self {
        self.item_action = Some(action);
        self
    }

    pub fn with_item_recycle_action(mut self, action: ItemRecycleAction) -> Self {
        self.item_recycle_action = Some(action);
        self
    }

    pub fn with_item_permanent_delete_action(mut self, action: ItemPermanentDeleteAction) -> Self {
        self.item_permanent_delete_action = Some(action);
        self
    }

    pub fn with_item_rename_action(mut self, action: ItemRenameAction) -> Self {
        self.item_rename_action = Some(action);
        self
    }

    pub fn with_item_transfer_action(mut self, action: ItemTransferAction) -> Self {
        self.item_transfer_action = Some(action);
        self
    }

    pub fn with_item_reposition_action(mut self, action: ItemRepositionAction) -> Self {
        self.item_reposition_action = Some(action);
        self
    }

    pub fn with_item_positions(mut self, positions: BTreeMap<String, (f32, f32)>) -> Self {
        self.item_positions = positions;
        self
    }

    pub fn with_external_drop_action(mut self, action: ExternalDropAction) -> Self {
        self.external_drop_action = Some(action);
        self
    }

    pub fn with_context_menu_action(mut self, action: ContextMenuAction) -> Self {
        self.context_menu_action = Some(action);
        self
    }

    pub fn with_context_invoke_action(mut self, action: ContextInvokeAction) -> Self {
        self.context_invoke_action = Some(action);
        self
    }

    pub fn with_item_properties_action(mut self, action: ItemPropertiesAction) -> Self {
        self.item_properties_action = Some(action);
        self
    }

    pub fn with_background_new_action(mut self, action: BackgroundNewAction) -> Self {
        self.background_new_action = Some(action);
        self
    }

    pub fn with_refresh_action(mut self, action: RefreshAction) -> Self {
        self.refresh_action = Some(action);
        self
    }

    pub fn with_sort_action(mut self, action: SortAction) -> Self {
        self.sort_action = Some(action);
        self
    }

    pub fn with_cancel_transfer_action(mut self, action: CancelTransferAction) -> Self {
        self.cancel_transfer_action = Some(action);
        self
    }

    pub fn set_transfer_status(&mut self, status: Option<DesktopTransferStatus>) {
        self.transfer_status = status;
    }

    pub fn refresh_authoritative(&mut self) {
        if let Some(refresh) = self.refresh_action.clone() {
            self.apply_authoritative_refresh(refresh());
        }
    }

    pub fn with_rendered_action(mut self, action: Rc<dyn Fn()>) -> Self {
        self.rendered_action = Some(action);
        self
    }

    pub fn with_wallpaper(mut self, path: PathBuf) -> Self {
        self.set_wallpaper_source(path.into());
        self
    }

    pub fn set_wallpaper_source(&mut self, wallpaper: ImageSource) {
        self.wallpaper = Some(wallpaper);
    }

    pub fn enable_keyboard_focus(mut self, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        self.keyboard_focus = Some(focus);
        self
    }

    fn apply_authoritative_refresh(&mut self, mut refreshed: Vec<AccessibleNode>) {
        let selected = self
            .items
            .iter()
            .filter(|item| item.selected)
            .map(|item| item.stable_id.as_str())
            .collect::<std::collections::BTreeSet<_>>();
        let focused = self
            .items
            .iter()
            .find(|item| item.focused)
            .map(|item| item.stable_id.as_str());
        for item in &mut refreshed {
            item.selected = selected.contains(item.stable_id.as_str());
            item.focused = focused == Some(item.stable_id.as_str());
        }
        self.items = refreshed;
    }

    fn open_context_menu(&mut self, stable_id: &str) {
        let anchor = self
            .item_positions
            .get(stable_id)
            .map(|(x, y)| (*x + 52.0, *y + 52.0));
        self.open_context_menu_at(stable_id, anchor);
    }

    fn open_context_menu_at(&mut self, stable_id: &str, anchor: Option<(f32, f32)>) {
        self.context_menu = self
            .context_menu_action
            .as_ref()
            .and_then(|action| action(stable_id));
        self.context_target = self.context_menu.as_ref().map(|_| stable_id.to_owned());
        self.context_anchor = self
            .context_menu
            .as_ref()
            .map(|_| anchor.unwrap_or((16.0, 16.0)));
    }

    fn invoke_context(&mut self, index: Option<usize>) {
        let invocation = self.context_menu.as_ref().and_then(|menu| match index {
            Some(index) => menu.invoke(index),
            None => menu.invoke_focused(),
        });
        let command = invocation.as_ref().and_then(|invocation| {
            self.context_invoke_action
                .as_ref()
                .and_then(|action| action(invocation))
        });
        let target = self.context_target.clone();
        self.context_menu = None;
        self.context_target = None;
        self.context_anchor = None;
        let (Some(command), Some(target)) = (command.as_deref(), target.as_deref()) else {
            return;
        };
        match command {
            "open" => {
                if let Some(action) = &self.item_action {
                    action(target);
                }
            }
            "rename" => {
                if let Some(item) = self.items.iter().find(|item| item.stable_id == target) {
                    self.rename_target = Some(target.to_owned());
                    self.rename_buffer.clone_from(&item.name);
                    if !cfg!(windows) {
                        self.pending_item_focus = Some(target.to_owned());
                    }
                }
            }
            "recycle" => {
                if self
                    .item_recycle_action
                    .as_ref()
                    .is_some_and(|action| action(target))
                    && let Some(refresh) = &self.refresh_action
                {
                    self.apply_authoritative_refresh(refresh());
                }
            }
            "properties" => {
                if let Some(action) = &self.item_properties_action {
                    action(target);
                }
            }
            "refresh" => {
                if let Some(refresh) = &self.refresh_action {
                    self.apply_authoritative_refresh(refresh());
                }
            }
            command if command.starts_with("sort-") => {
                if let Some(sort) = &self.sort_action {
                    self.apply_authoritative_refresh(sort(command));
                }
            }
            "new" => {
                if self
                    .background_new_action
                    .as_ref()
                    .is_some_and(|action| action())
                    && let Some(refresh) = &self.refresh_action
                {
                    self.apply_authoritative_refresh(refresh());
                }
            }
            _ => {}
        }
    }
}

impl Render for DesktopView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let fixed_action = self.fixed_action.clone();
        let root_action = fixed_action.clone();
        let root_refresh = self.refresh_action.clone();
        let external_drop_action = self.external_drop_action.clone();
        let item_action = self.item_action.clone();
        let item_recycle_action = self.item_recycle_action.clone();
        let item_permanent_delete_action = self.item_permanent_delete_action.clone();
        let item_rename_action = self.item_rename_action.clone();
        let item_transfer_action = self.item_transfer_action.clone();
        let item_reposition_action = self.item_reposition_action.clone();
        let item_refresh_action = self.refresh_action.clone();
        let rename_target = self.rename_target.clone();
        let rename_buffer = self.rename_buffer.clone();
        let context_nodes = self
            .context_menu
            .as_ref()
            .map(MenuModel::accessible_nodes)
            .unwrap_or_default();
        let keyboard_focus = self.keyboard_focus.clone();
        let wallpaper = self.wallpaper.clone();
        let transfer_status = self.transfer_status.clone();
        let cancel_transfer_action = self.cancel_transfer_action.clone();
        let item_positions = self.item_positions.clone();
        let marquee_bounds = self.marquee.as_ref().map(MarqueeGesture::bounds);
        if !cfg!(windows) {
            let items = &self.items;
            self.item_focus
                .retain(|id, _| items.iter().any(|item| &item.stable_id == id));
            for item in &self.items {
                self.item_focus
                    .entry(item.stable_id.clone())
                    .or_insert_with(|| cx.focus_handle().tab_index(0).tab_stop(true));
            }
            if let Some(id) = self.pending_item_focus.take()
                && let Some(focus) = self.item_focus.get(&id)
            {
                window.focus(focus, cx);
            }
        }
        let item_focus = self.item_focus.clone();
        if let Some(action) = &self.rendered_action {
            action();
        }
        use platform_win::common::appearance::DesktopAppearance;
        let high_contrast = DesktopAppearance::current(false) == DesktopAppearance::HighContrast;
        let background = if self.fallback_background {
            rgb(0x20242b)
        } else {
            rgb(0x101820)
        };
        let has_context_menu = !context_nodes.is_empty();
        let menu_width = 220.0;
        let menu_height = context_nodes.len() as f32 * 40.0 + 8.0;
        let window_size = window.bounds().size;
        let (anchor_x, anchor_y) = self.context_anchor.unwrap_or((16.0, 16.0));
        let context_left = anchor_x
            .max(8.0)
            .min((window_size.width.as_f32() - menu_width - 8.0).max(8.0));
        let context_top = anchor_y
            .max(8.0)
            .min((window_size.height.as_f32() - menu_height - 8.0).max(8.0));
        let transfer_status_element = transfer_status.map(|status| {
            let percent = status
                .completed_bytes
                .saturating_mul(100)
                .checked_div(status.total_bytes)
                .unwrap_or_default();
            div()
                .id("desktop-transfer-status")
                .absolute()
                .right_4()
                .bottom_4()
                .min_w(px(280.))
                .p_3()
                .rounded_md()
                .bg(rgb(0x20242b))
                .border_1()
                .border_color(rgb(0x66717d))
                .child(format!("{} — {percent}%", status.label))
                .when(status.cancellable, |element| {
                    element.child(
                        div()
                            .id("desktop-transfer-cancel")
                            .mt_2()
                            .px_3()
                            .py_1()
                            .rounded_sm()
                            .bg(rgb(0x8f2d2d))
                            .cursor_pointer()
                            .on_click(cx.listener(move |_, _, _, _| {
                                if let Some(cancel) = &cancel_transfer_action {
                                    cancel();
                                }
                            }))
                            .child("Cancel"),
                    )
                })
        });
        let context_menu_element = div()
            .id("desktop-context-menu")
            .role(gpui::Role::Menu)
            .absolute()
            .left(px(context_left))
            .top(px(context_top))
            .min_w(px(220.))
            .p_1()
            .rounded_md()
            .bg(rgb(0x20242b))
            .border_1()
            .border_color(rgb(0x66717d))
            .flex()
            .flex_col()
            .children(context_nodes.into_iter().enumerate().map(|(index, node)| {
                div()
                    .id(node.stable_id)
                    .role(gpui::Role::MenuItem)
                    .aria_label(node.name.clone())
                    .tab_index(0)
                    .px_3()
                    .py_2()
                    .rounded_sm()
                    .when(node.focused, |element| element.bg(rgb(0x285b8f)))
                    // Off Windows: keep the press from reaching the root, whose
                    // mouse-down closes the menu before this entry's click lands.
                    .when(!cfg!(windows), |element| {
                        element.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    })
                    .when(!node.enabled, |element| element.text_color(rgb(0x8b929a)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.invoke_context(Some(index));
                        cx.stop_propagation();
                        cx.notify();
                    }))
                    .child(node.name)
            }));
        div()
            .id("superdesktop-root")
            .role(gpui::Role::List)
            .aria_label(self.accessible_root_name.clone())
            .tab_index(0)
            .when_some(keyboard_focus, |element, focus| element.track_focus(&focus))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    this.context_menu = None;
                    this.context_target = None;
                    this.context_anchor = None;
                    this.begin_marquee(
                        (f32::from(event.position.x), f32::from(event.position.y)),
                        event.modifiers.control,
                    );
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if this.marquee.is_none() {
                    return;
                }
                if !event.dragging() {
                    this.end_marquee(None);
                } else {
                    this.update_marquee((f32::from(event.position.x), f32::from(event.position.y)));
                }
                cx.stop_propagation();
                cx.notify();
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, event: &MouseUpEvent, _, cx| {
                    if this.marquee.is_some() {
                        this.end_marquee(Some((
                            f32::from(event.position.x),
                            f32::from(event.position.y),
                        )));
                        cx.stop_propagation();
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Right,
                cx.listener(|this, event: &MouseUpEvent, _, cx| {
                    this.open_context_menu_at(
                        "desktop-background",
                        Some((f32::from(event.position.x), f32::from(event.position.y))),
                    );
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .on_key_down(cx.listener(move |this, event: &gpui::KeyDownEvent, _, cx| {
                if let Some(menu) = this.context_menu.as_mut() {
                    match event.keystroke.key.as_str() {
                        "down" => menu.move_focus(1),
                        "up" => menu.move_focus(-1),
                        "right" => {
                            menu.enter_submenu();
                        }
                        "left" => {
                            menu.leave_submenu();
                        }
                        "enter" | "space" => this.invoke_context(None),
                        "escape" => {
                            menu.dismiss();
                            this.context_menu = None;
                            this.context_target = None;
                            this.context_anchor = None;
                        }
                        _ => return,
                    }
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                if event.keystroke.key == "f5"
                    && let Some(refresh) = &root_refresh
                {
                    this.apply_authoritative_refresh(refresh());
                    cx.notify();
                    return;
                }
                if event.keystroke.key == "f10" && event.keystroke.modifiers.shift {
                    this.open_context_menu("desktop-background");
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                if matches!(event.keystroke.key.as_str(), "enter" | "space")
                    && let Some(action) = &root_action
                {
                    action();
                }
            }))
            .on_drop(cx.listener(move |_, paths: &gpui::ExternalPaths, _, cx| {
                if let Some(drop) = &external_drop_action {
                    let _ = drop(paths.paths());
                    cx.notify();
                }
            }))
            .on_drag_move::<DesktopDrag>(cx.listener(
                |this, event: &DragMoveEvent<DesktopDrag>, _, _| {
                    this.drag_position = Some((
                        f32::from(event.event.position.x - event.bounds.origin.x),
                        f32::from(event.event.position.y - event.bounds.origin.y),
                    ));
                    this.drag_consumed = false;
                },
            ))
            .on_drop(cx.listener(move |this, source: &DesktopDrag, _, cx| {
                if !this.drag_consumed
                    && let Some((x, y)) = this.drag_position.take()
                {
                    this.item_positions.insert(source.stable_id.clone(), (x, y));
                    if let Some(reposition) = &item_reposition_action {
                        reposition(&source.stable_id, x, y);
                    }
                    cx.notify();
                }
                this.drag_consumed = false;
            }))
            .size_full()
            .relative()
            .flex()
            .bg(background)
            .when(high_contrast, |element| element.bg(rgb(0x000000)))
            .text_color(rgb(0xf3f7f8))
            .text_size(px(16.))
            .when_some(wallpaper, |element, path| {
                element.child(
                    img(path)
                        .absolute()
                        .inset_0()
                        .size_full()
                        .object_fit(ObjectFit::Cover),
                )
            })
            .when_some(
                marquee_bounds.filter(|bounds| bounds.visible()),
                |element, bounds| {
                    element.child(
                        div()
                            .id("desktop-selection-marquee")
                            .absolute()
                            .left(px(bounds.left))
                            .top(px(bounds.top))
                            .w(px(bounds.width))
                            .h(px(bounds.height))
                            .bg(rgba(0x0078d455))
                            .border_2()
                            .border_color(rgba(0x0078d4ee)),
                    )
                },
            )
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .p_2()
                    .children(self.items.iter().enumerate().map(move |(index, item)| {
                        let fixed_action = fixed_action.clone();
                        let item_action = item_action.clone();
                        let key_item_action = item_action.clone();
                        let recycle_action = item_recycle_action.clone();
                        let permanent_delete_action = item_permanent_delete_action.clone();
                        let rename_action = item_rename_action.clone();
                        let transfer_action = item_transfer_action.clone();
                        let refresh_action = item_refresh_action.clone();
                        let stable_id = item.stable_id.clone();
                        let click_id = stable_id.clone();
                        let key_id = stable_id.clone();
                        let context_id = stable_id.clone();
                        let key_action = fixed_action.clone();
                        let a11y_id = stable_id.clone();
                        let a11y_fixed_action = fixed_action.clone();
                        let a11y_item_action = item_action.clone();
                        let focus = item_focus.get(&stable_id).cloned();
                        let press_focus = focus.clone();
                        let renaming = rename_target.as_deref() == Some(stable_id.as_str());
                        let display_name = if renaming {
                            rename_buffer.clone()
                        } else {
                            item.name.clone()
                        };
                        let accessible_name = if item.selected {
                            format!("{} [selected]", display_name)
                        } else {
                            display_name.clone()
                        };
                        let render_icon = item.icon.as_ref().and_then(icon_render_image);
                        let has_render_icon = render_icon.is_some();
                        let default_column = index / 8;
                        let default_row = index % 8;
                        let (item_x, item_y) = item_positions.get(&stable_id).copied().unwrap_or((
                            8.0 + default_column as f32 * 104.0,
                            8.0 + default_row as f32 * 112.0,
                        ));
                        div()
                            .id(item.stable_id.clone())
                            .role(gpui::Role::Button)
                            .aria_label(accessible_name)
                            .tab_index(0)
                            .w(px(104.))
                            .h(px(112.))
                            .absolute()
                            .left(px(item_x))
                            .top(px(item_y))
                            .flex_none()
                            .p_2()
                            .flex()
                            .flex_col()
                            .items_center()
                            .justify_center()
                            .rounded_md()
                            .cursor_pointer()
                            .when_some(focus, |element, focus| element.track_focus(&focus))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |_, _, window, cx| {
                                    if let Some(focus) = &press_focus {
                                        window.focus(focus, cx);
                                    }
                                    cx.stop_propagation();
                                }),
                            )
                            .on_drag(
                                DesktopDrag {
                                    stable_id: stable_id.clone(),
                                    label: item.name.clone(),
                                },
                                |data: &DesktopDrag, _, _, cx| {
                                    let label = data.label.clone();
                                    cx.new(|_| DesktopDragPreview { label })
                                },
                            )
                            .on_drop(cx.listener(move |this, source: &DesktopDrag, _, cx| {
                                if source.stable_id != stable_id
                                    && let Some(transfer) = &transfer_action
                                    && transfer(&source.stable_id, &stable_id)
                                {
                                    this.drag_consumed = true;
                                    cx.notify();
                                }
                            }))
                            .when(item.selected, |element| element.bg(rgb(0x285b8f)))
                            .when(item.focused || high_contrast, |element| {
                                element.border_2().border_color(if high_contrast {
                                    rgb(0xffff00)
                                } else {
                                    rgb(0xffffff)
                                })
                            })
                            .on_mouse_up(
                                MouseButton::Right,
                                cx.listener(move |this, event: &MouseUpEvent, _, cx| {
                                    for candidate in &mut this.items {
                                        candidate.selected = candidate.stable_id == context_id;
                                        candidate.focused = candidate.selected;
                                    }
                                    this.open_context_menu_at(
                                        &context_id,
                                        Some((
                                            f32::from(event.position.x),
                                            f32::from(event.position.y),
                                        )),
                                    );
                                    cx.stop_propagation();
                                    cx.notify();
                                }),
                            )
                            .on_a11y_action(gpui::AccessibleAction::Click, move |_, _, _| {
                                if a11y_id.contains(":superexplorer") {
                                    if let Some(action) = &a11y_fixed_action {
                                        action();
                                    }
                                } else if let Some(action) = &a11y_item_action {
                                    action(&a11y_id);
                                }
                            })
                            .on_click(cx.listener(move |this, event: &gpui::ClickEvent, _, cx| {
                                for candidate in &mut this.items {
                                    candidate.selected = candidate.stable_id == click_id;
                                    candidate.focused = candidate.selected;
                                }
                                if this.rename_target.as_deref() != Some(click_id.as_str()) {
                                    this.rename_target = None;
                                    this.rename_buffer.clear();
                                }
                                if event.click_count() >= 2 {
                                    if click_id.contains(":superexplorer") {
                                        if let Some(action) = &fixed_action {
                                            action();
                                        }
                                    } else if let Some(action) = &item_action {
                                        action(&click_id);
                                    }
                                }
                                cx.notify();
                            }))
                            .on_key_down(cx.listener(
                                move |this, event: &gpui::KeyDownEvent, _, cx| {
                                    cx.stop_propagation();
                                    if this.rename_target.as_deref() == Some(key_id.as_str()) {
                                        match event.keystroke.key.as_str() {
                                            "enter" => {
                                                if let Some(rename) = &rename_action
                                                    && rename(&key_id, &this.rename_buffer)
                                                {
                                                    this.rename_target = None;
                                                    this.rename_buffer.clear();
                                                    if let Some(refresh) = &refresh_action {
                                                        this.apply_authoritative_refresh(refresh());
                                                    }
                                                }
                                            }
                                            "escape" => {
                                                this.rename_target = None;
                                                this.rename_buffer.clear();
                                            }
                                            "backspace" => {
                                                this.rename_buffer.pop();
                                            }
                                            _ if !event.keystroke.modifiers.control
                                                && !event.keystroke.modifiers.alt
                                                && !event.keystroke.modifiers.platform =>
                                            {
                                                if let Some(text) = &event.keystroke.key_char
                                                    && !text.chars().any(char::is_control)
                                                {
                                                    this.rename_buffer.push_str(text);
                                                }
                                            }
                                            _ => {}
                                        }
                                        cx.notify();
                                        return;
                                    }
                                    match event.keystroke.key.as_str() {
                                        "enter" | "space" => {
                                            if key_id.contains(":superexplorer") {
                                                if let Some(action) = &key_action {
                                                    action();
                                                }
                                            } else if let Some(action) = &key_item_action {
                                                action(&key_id);
                                            }
                                        }
                                        "delete" if !event.keystroke.modifiers.shift => {
                                            if let Some(recycle) = &recycle_action
                                                && recycle(&key_id)
                                                && let Some(refresh) = &refresh_action
                                            {
                                                this.apply_authoritative_refresh(refresh());
                                                cx.notify();
                                            }
                                        }
                                        "delete" if event.keystroke.modifiers.shift => {
                                            if let Some(delete) = &permanent_delete_action
                                                && delete(&key_id)
                                                && let Some(refresh) = &refresh_action
                                            {
                                                this.apply_authoritative_refresh(refresh());
                                                cx.notify();
                                            }
                                        }
                                        "f2" => {
                                            if let Some(item) = this
                                                .items
                                                .iter()
                                                .find(|candidate| candidate.stable_id == key_id)
                                            {
                                                this.rename_target = Some(key_id.clone());
                                                this.rename_buffer.clone_from(&item.name);
                                                cx.notify();
                                            }
                                        }
                                        "f10" if event.keystroke.modifiers.shift => {
                                            this.open_context_menu(&key_id);
                                            cx.notify();
                                        }
                                        "f5" => {
                                            if let Some(refresh) = &refresh_action {
                                                this.apply_authoritative_refresh(refresh());
                                                cx.notify();
                                            }
                                        }
                                        _ => {}
                                    }
                                },
                            ))
                            .child(
                                div()
                                    .w(px(52.))
                                    .h(px(52.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .when_some(render_icon, |element, icon| {
                                        element.child(
                                            img(icon)
                                                .w(px(48.))
                                                .h(px(48.))
                                                .object_fit(ObjectFit::Contain),
                                        )
                                    })
                                    .when(!has_render_icon, |element| {
                                        element.child(div().text_size(px(32.)).child("▣"))
                                    }),
                            )
                            .child(
                                div()
                                    .text_center()
                                    .when(renaming, |element| {
                                        element
                                            .bg(rgb(0xffffff))
                                            .text_color(rgb(0x000000))
                                            .border_2()
                                            .border_color(rgb(0x2878d4))
                                    })
                                    .child(display_name),
                            )
                    })),
            )
            .when_some(transfer_status_element, |root, status| root.child(status))
            .when(has_context_menu, |root| root.child(context_menu_element))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AccessibleAction;
    use std::cell::Cell;

    fn node(id: &str) -> AccessibleNode {
        AccessibleNode {
            stable_id: id.into(),
            name: id.into(),
            icon: None,
            role: "button",
            selected: false,
            focused: false,
            actions: vec![AccessibleAction::Invoke],
            message_key: None,
        }
    }

    #[test]
    fn authoritative_refresh_restores_only_surviving_selection() {
        let mut selected = node("survives");
        selected.selected = true;
        selected.focused = true;
        let mut view = DesktopView::new(vec![selected, node("removed")], false);
        view.apply_authoritative_refresh(vec![node("new"), node("survives")]);
        assert!(!view.items[0].selected);
        assert!(view.items[1].selected);
        assert!(view.items[1].focused);

        view.apply_authoritative_refresh(vec![node("new")]);
        assert!(
            view.items
                .iter()
                .all(|item| !item.selected && !item.focused)
        );
    }

    #[test]
    fn marquee_normalizes_reverse_drag_and_uses_threshold() {
        let forward = MarqueeBounds::between((10.0, 20.0), (120.0, 160.0));
        let reverse = MarqueeBounds::between((120.0, 160.0), (10.0, 20.0));
        assert_eq!(forward, reverse);
        assert!(forward.visible());
        assert!(forward.intersects(8.0, 8.0, 104.0, 112.0));
        assert!(!MarqueeBounds::between((10.0, 10.0), (12.0, 12.0)).visible());
    }

    #[test]
    fn marquee_recomputes_live_hits_and_ctrl_unions_baseline() {
        let mut first = node("first");
        first.selected = true;
        let mut view = DesktopView::new(vec![first, node("second")], false);
        view.begin_marquee((8.0, 120.0), true);
        view.update_marquee((110.0, 230.0));
        assert!(view.items.iter().all(|item| item.selected));
        view.update_marquee((9.0, 121.0));
        assert!(view.items[0].selected);
        assert!(!view.items[1].selected);
        view.end_marquee(None);
        assert!(view.marquee.is_none());
    }

    #[test]
    fn ordinary_empty_click_clears_and_lost_button_cancels_transient_state() {
        let mut selected = node("selected");
        selected.selected = true;
        let mut view = DesktopView::new(vec![selected], false);
        view.begin_marquee((500.0, 500.0), false);
        assert!(!view.items[0].selected);
        view.end_marquee(Some((501.0, 501.0)));
        assert!(view.marquee.is_none());
        assert!(!view.items[0].selected);
    }

    #[test]
    fn item_primary_down_stops_background_marquee_in_source_contract() {
        let source = include_str!("view.rs");
        assert!(source.contains("desktop-selection-marquee"));
        assert!(source.contains("cx.listener(|_, _, _, cx| cx.stop_propagation())"));
    }

    #[test]
    fn desktop_icon_pixels_are_validated_as_rgba() {
        let image = icon_render_image(&IconData {
            width: 1,
            height: 1,
            rgba: vec![0, 128, 255, 255],
        })
        .unwrap();
        assert_eq!(image.as_bytes(0), Some([255, 128, 0, 255].as_slice()));
        assert!(
            icon_render_image(&IconData {
                width: 1,
                height: 1,
                rgba: vec![0; 2],
            })
            .is_none()
        );
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "BC7 icon encoding is Windows-only")]
    fn bc7_desktop_icon_payload_is_directly_renderable() {
        let icon = IconData {
            width: 4,
            height: 4,
            rgba: vec![128; 4 * 4 * 4],
        };
        let image = bc7_render_image(&icon).unwrap();
        assert!(image.compressed_raster().is_some());
        assert_eq!(image.as_bytes(0).unwrap().len(), 16);
    }

    #[test]
    fn context_menu_invocation_uses_the_same_typed_command_for_pointer_and_keyboard() {
        use shell_provider_protocol::{CommandDescriptor, CommandId, CommandRisk, MenuEnumeration};
        let invoked = Rc::new(Cell::new(0));
        let invoked_for_action = Rc::clone(&invoked);
        let mut view = DesktopView::new(vec![node("item")], false)
            .with_context_menu_action(Rc::new(|stable_id| {
                MenuModel::new(MenuEnumeration {
                    generation: 1,
                    selection_fingerprint: stable_id.into(),
                    commands: vec![CommandDescriptor {
                        id: CommandId("typed-open".into()),
                        label: "Open".into(),
                        enabled: true,
                        risk: CommandRisk::Normal,
                        children: Vec::new(),
                    }],
                    optional_enrichment_complete: false,
                })
                .ok()
            }))
            .with_context_invoke_action(Rc::new(|invocation| {
                (invocation.token == "typed-open").then(|| "open".into())
            }))
            .with_item_action(Rc::new(move |_| {
                invoked_for_action.set(invoked_for_action.get() + 1)
            }));
        view.open_context_menu("item");
        view.invoke_context(Some(0));
        view.open_context_menu("item");
        view.invoke_context(None);
        assert_eq!(invoked.get(), 2);
    }

    #[test]
    fn context_menu_keeps_pointer_anchor_and_uses_mouse_up_source_contract() {
        use shell_provider_protocol::{CommandDescriptor, CommandId, CommandRisk, MenuEnumeration};
        let mut view = DesktopView::new(vec![node("item")], false).with_context_menu_action(
            Rc::new(|stable_id| {
                MenuModel::new(MenuEnumeration {
                    generation: 1,
                    selection_fingerprint: stable_id.into(),
                    commands: vec![CommandDescriptor {
                        id: CommandId("open".into()),
                        label: "Open".into(),
                        enabled: true,
                        risk: CommandRisk::Normal,
                        children: Vec::new(),
                    }],
                    optional_enrichment_complete: true,
                })
                .ok()
            }),
        );
        view.open_context_menu_at("item", Some((321.0, 654.0)));
        assert_eq!(view.context_anchor, Some((321.0, 654.0)));
        view.invoke_context(Some(0));
        assert_eq!(view.context_anchor, None);
        let source = include_str!("view.rs").replace("\r\n", "\n");
        assert!(source.contains(".on_mouse_up(\n                MouseButton::Right"));
        assert!(source.contains(".left(px(context_left))"));
        assert!(!source.contains(".id(\"desktop-context-menu\")\n            .role(gpui::Role::Menu)\n            .absolute()\n            .right_4()"));
    }
}
