use super::*;
use std::{cell::Cell, rc::Rc};

// GPUI supplies the pointer offset at the start of the drag. Keep the actual
// panel in its normal layer so expanding it never creates a second preview.
#[derive(Default, Clone)]
struct DragAnchor(Rc<Cell<Point<Pixels>>>);

impl Render for DragAnchor {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size(px(0.))
    }
}

fn drag_handle(element: Stateful<Div>) -> Stateful<Div> {
    element.on_drag(DragAnchor::default(), |anchor, offset, _, cx| {
        anchor.0.set(offset);
        cx.new(|_| DragAnchor::default())
    })
}

fn thumb_geometry(handle: &ScrollHandle) -> Option<(Pixels, Pixels)> {
    let height = handle.bounds().size.height;
    let overflow = handle.max_offset().height;
    if overflow <= px(0.) || height <= px(32.) {
        return None;
    }
    let length = (height * (height / (height + overflow))).max(px(30.));
    let top = (height - length) * (-handle.offset().y / overflow).clamp(0., 1.);
    Some((top, length))
}

fn seek(handle: &ScrollHandle, y: Pixels, grab: Option<Pixels>, window: &mut Window) {
    if let Some((_, length)) = thumb_geometry(handle) {
        let bounds = handle.bounds();
        let travel = bounds.size.height - length;
        let fraction = (y - bounds.top() - grab.unwrap_or(length * 0.5)) / travel;
        handle.set_offset(point(
            px(0.),
            -handle.max_offset().height * fraction.clamp(0., 1.),
        ));
        window.refresh();
    }
}

pub(super) fn scroll_view(
    id: &'static str,
    handle: &ScrollHandle,
    content: Vec<AnyElement>,
    padding: Pixels,
) -> Div {
    let paint_handle = handle.clone();
    let click_handle = handle.clone();
    let drag_handle_ref = handle.clone();
    let start_handle = handle.clone();
    let track = div()
        .id(SharedString::from(format!("{id}-bar")))
        .absolute()
        .right_0()
        .top_0()
        .bottom_0()
        .w(px(10.))
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, move |event, window, _| {
            if let Some((top, length)) = thumb_geometry(&click_handle) {
                let relative = event.position.y - click_handle.bounds().top();
                if relative < top || relative > top + length {
                    seek(&click_handle, event.position.y, None, window);
                }
            }
        })
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    if let Some((top, length)) = thumb_geometry(&paint_handle) {
                        window.paint_quad(fill(
                            Bounds::new(
                                point(bounds.left() + px(3.), bounds.top() + top),
                                size(px(4.), length),
                            ),
                            rgb(0x536172),
                        ));
                    }
                },
            )
            .size_full(),
        );
    div()
        .relative()
        .flex_1()
        .min_h(px(0.))
        .overflow_hidden()
        .flex()
        .flex_col()
        .child(
            div()
                .id(id)
                .flex_1()
                .min_h(px(0.))
                .overflow_y_scroll()
                .track_scroll(handle)
                .child(
                    div()
                        .flex_none()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .p_3()
                        .pb(padding)
                        .children(content),
                ),
        )
        .child(
            track
                .on_drag(DragAnchor::default(), move |anchor, offset, _, cx| {
                    if let Some((top, length)) = thumb_geometry(&start_handle) {
                        anchor
                            .0
                            .set(point(px(0.), (offset.y - top).clamp(px(0.), length)));
                    }
                    cx.new(|_| DragAnchor::default())
                })
                .on_drag_move::<DragAnchor>(move |event, window, cx| {
                    seek(
                        &drag_handle_ref,
                        event.event.position.y,
                        Some(event.drag(cx).0.get().y),
                        window,
                    );
                }),
        )
}

pub(super) struct AgentWindow {
    pub expanded: bool,
    position: Option<Point<Pixels>>,
    scroll: ScrollHandle,
}

impl Default for AgentWindow {
    fn default() -> Self {
        Self {
            expanded: false,
            position: None,
            scroll: ScrollHandle::new(),
        }
    }
}

fn fit_position(
    position: Point<Pixels>,
    viewport: Size<Pixels>,
    panel: Size<Pixels>,
) -> Point<Pixels> {
    point(
        position
            .x
            .clamp(px(0.), (viewport.width - panel.width).max(px(0.))),
        position.y.clamp(
            px(32.),
            (viewport.height - panel.height - px(26.)).max(px(32.)),
        ),
    )
}

impl TimelapseApp {
    pub(super) fn agent_window(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let viewport = window.viewport_size();
        let expanded = self.agent_window.expanded;
        let panel = if expanded {
            size(px(368.), (viewport.height - px(90.)).min(px(530.)))
        } else {
            size(px(if self.agent_running { 170. } else { 116. }), px(38.))
        };
        let bottom_right = point(
            viewport.width - panel.width - px(16.),
            viewport.height - panel.height - px(38.),
        );
        let pos = fit_position(
            self.agent_window.position.unwrap_or(bottom_right),
            viewport,
            panel,
        );
        let title = if self.agent_running {
            "智能体运行中"
        } else {
            "智能体"
        };
        let drag = drag_handle(
            div()
                .id("agent-drag")
                .h_full()
                .flex_1()
                .flex()
                .items_center()
                .gap_2()
                .pl_3()
                .cursor_move()
                .child(
                    div()
                        .size(px(7.))
                        .rounded_full()
                        .bg(rgb(if self.agent_running { SUCCESS } else { ACCENT })),
                )
                .child(label(title, 13., TEXT).font_weight(FontWeight::SEMIBOLD)),
        )
        .on_drag_move::<DragAnchor>(cx.listener(
            move |this, event: &DragMoveEvent<DragAnchor>, window, cx| {
                let origin = event.event.position - event.drag(cx).0.get();
                this.agent_window.position =
                    Some(fit_position(origin, window.viewport_size(), panel));
                cx.notify();
            },
        ))
        .on_click(cx.listener(|this, event: &ClickEvent, _, cx| {
            if !this.agent_window.expanded || event.click_count() == 2 {
                this.agent_window.expanded = !this.agent_window.expanded;
                cx.notify();
            }
        }));
        div()
            .id("floating-agent")
            .absolute()
            .left(pos.x)
            .top(pos.y)
            .w(panel.width)
            .h(panel.height)
            .occlude()
            .overflow_hidden()
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(if expanded { BORDER } else { 0x395270 }))
            .rounded_lg()
            .shadow_lg()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_none()
                    .h(px(36.))
                    .flex()
                    .items_center()
                    .bg(rgb(CONTROL))
                    .pr_1()
                    .child(drag)
                    .when(expanded, |el| {
                        el.child(
                            button("agent-settings", "API 设置", false)
                                .h(px(26.))
                                .text_xs()
                                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                    this.open_settings(settings::Page::Api, window, cx);
                                })),
                        )
                    })
                    .child(
                        div()
                            .id("agent-expand")
                            .size(px(28.))
                            .rounded_sm()
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(SURFACE)))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(label(if expanded { "−" } else { "＋" }, 15., ACCENT))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.agent_window.expanded = !this.agent_window.expanded;
                                cx.notify();
                            })),
                    ),
            )
            .when(expanded, |el| {
                el.child(
                    scroll_view(
                        "agent-scroll",
                        &self.agent_window.scroll,
                        self.agent_tab(cx),
                        px(12.),
                    )
                    .with_animation("agent-body", ease_out(150), |body, t| body.opacity(t)),
                )
            })
    }

    pub(super) fn agent_padding(&self) -> Pixels {
        if self.agent_window.position.is_none() && !self.agent_window.expanded {
            px(64.)
        } else {
            px(12.)
        }
    }
}
