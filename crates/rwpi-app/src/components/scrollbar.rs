//! Scrollbar overlays for scrolling elements.
//!
//! GPUI has no scrollbar of its own (Zed's lives in its `ui` crate). This one is
//! painted from the element's [`ScrollHandle`] after the scrolled element is laid
//! out, so it never lags a frame behind. The thumb can be dragged; clicking the
//! track jumps there.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gpui::{
    canvas, div, fill, point, prelude::*, px, rgb, size, Along, Axis, Bounds, DispatchPhase, Div,
    ElementId, Hitbox, HitboxBehavior, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    Pixels, Point, ScrollHandle, UniformList, UniformListScrollHandle, UniformListScrollState,
};

use crate::theme;

const WIDTH: Pixels = px(8.);
const MIN_THUMB: Pixels = px(24.);

/// Scroll position plus scrollbar drag state; one per scrolling element.
#[derive(Clone)]
pub struct ScrollState {
    handle: ScrollHandle,
    /// The same scroll position, for a `uniform_list` ([`scroll_table`]).
    list: UniformListScrollHandle,
    /// While dragging: where in the thumb it was grabbed (distance from its start).
    grab: Rc<Cell<Option<Pixels>>>,
}

impl Default for ScrollState {
    fn default() -> Self {
        let handle = ScrollHandle::new();
        Self {
            list: UniformListScrollHandle(Rc::new(RefCell::new(UniformListScrollState {
                base_handle: handle.clone(),
                ..Default::default()
            }))),
            handle,
            grab: Rc::default(),
        }
    }
}

/// A table: `header` above the rows of a `uniform_list`, which builds and lays
/// out only the visible rows (that matters for long tables: every hover redraws
/// the window). Header and rows are at least `min_width` wide and
/// scrolled horizontally together when the table is narrower; the rows also
/// scroll vertically. The vertical scrollbar stays at the table's right edge,
/// beside the rows, wherever it is scrolled horizontally. Size the returned
/// element (e.g. `flex_1()`); the table fills it.
pub fn scroll_table(
    id: impl Into<ElementId>,
    x: &ScrollState,
    y: &ScrollState,
    header: impl IntoElement,
    mut list: UniformList,
    min_width: Pixels,
) -> Div {
    // Otherwise the list turns a horizontal wheel (Shift+wheel) into a vertical
    // scroll, as the table does a vertical one into a horizontal scroll.
    list.interactivity().base_style.restrict_scroll_to_axis = Some(true);
    div()
        .relative()
        .min_w(px(0.))
        .min_h(px(0.))
        .child(
            div()
                .id(id)
                .size_full()
                .overflow_x_scroll()
                .restrict_scroll_to_axis()
                .track_scroll(&x.handle)
                .child(
                    div()
                        .w_full()
                        .min_w(min_width)
                        .h_full()
                        .flex()
                        .flex_col()
                        .child(header)
                        .child(list.w_full().flex_1().min_h(px(0.)).track_scroll(&y.list)),
                ),
        )
        .child(scrollbar(y, Axis::Vertical))
        .child(scrollbar(x, Axis::Horizontal))
}

/// `content` scrolled vertically, with a scrollbar. Size the returned element
/// (e.g. `flex_1()`); the scroll area fills it.
pub fn scroll_y(id: impl Into<ElementId>, state: &ScrollState, content: impl IntoElement) -> Div {
    div()
        .relative()
        .min_h(px(0.))
        .child(
            div()
                .id(id)
                .size_full()
                .overflow_y_scroll()
                .track_scroll(&state.handle)
                .child(content),
        )
        .child(scrollbar(state, Axis::Vertical))
}

/// Thumb geometry within a track, from the current scroll state; along the
/// scroll axis (`top` is the left end for a horizontal scrollbar).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Thumb {
    top: f32,
    height: f32,
    /// Track length the thumb top can move over.
    travel: f32,
}

fn thumb(track: f32, viewport: f32, max_offset: f32, offset: f32) -> Option<Thumb> {
    if max_offset <= 0. || track <= 0. || viewport <= 0. {
        return None;
    }
    let content = viewport + max_offset;
    let height = (track * viewport / content).clamp(f32::from(MIN_THUMB).min(track), track);
    let travel = track - height;
    let top = travel * (offset / max_offset).clamp(0., 1.);
    Some(Thumb {
        top,
        height,
        travel,
    })
}

/// Scroll offset that puts the thumb top at `top`.
fn offset_for(thumb: Thumb, top: f32, max_offset: f32) -> f32 {
    if thumb.travel <= 0. {
        return 0.;
    }
    (top / thumb.travel).clamp(0., 1.) * max_offset
}

/// The part of `bounds` that lies within `viewport` along `axis`.
fn track_bounds(
    bounds: Bounds<Pixels>,
    viewport: Bounds<Pixels>,
    axis: Axis,
) -> Option<Bounds<Pixels>> {
    let start = viewport.origin.along(axis).max(bounds.origin.along(axis));
    let end = (viewport.origin.along(axis) + viewport.size.along(axis))
        .min(bounds.origin.along(axis) + bounds.size.along(axis));
    (end > start).then(|| {
        Bounds::new(
            bounds.origin.apply_along(axis, |_| start),
            bounds.size.apply_along(axis, |_| end - start),
        )
    })
}

/// Overlay scrollbar along the right edge of its parent (the bottom edge for
/// `Axis::Horizontal`), which must be `relative()` and have the scrolled element
/// (tracking `state.handle`) in an earlier child, so that element is laid out
/// before the scrollbar. The track spans only the scrolled element's viewport
/// along `axis`, so it leaves out a table header above the rows.
fn scrollbar(state: &ScrollState, axis: Axis) -> impl IntoElement {
    let handle = state.handle.clone();
    let grab = state.grab.clone();
    let viewport = state.handle.clone();
    let bar = canvas(
        move |bounds, window, _| {
            track_bounds(bounds, viewport.bounds(), axis)
                .map(|track| (track, window.insert_hitbox(track, HitboxBehavior::Normal)))
        },
        move |_, prepainted: Option<(Bounds<Pixels>, Hitbox)>, window, _| {
            let Some((track, hitbox)) = prepainted else {
                return;
            };
            let max_offset = f32::from(handle.max_offset().along(axis));
            let offset = -f32::from(handle.offset().along(axis));
            let viewport = f32::from(handle.bounds().size.along(axis));
            let Some(geom) = thumb(
                f32::from(track.size.along(axis)),
                viewport,
                max_offset,
                offset,
            ) else {
                return;
            };
            // Scrolls so the thumb starts at `top`; the other axis keeps its offset.
            let scroll_to = {
                let handle = handle.clone();
                move |top: f32| {
                    let offset = -px(offset_for(geom, top, max_offset));
                    handle.set_offset(handle.offset().apply_along(axis, |_| offset));
                }
            };
            let along = move |position: Point<Pixels>| {
                f32::from(position.along(axis) - track.origin.along(axis))
            };

            let dragging = grab.get().is_some();
            // Inset across the axis only.
            let inset = point(px(2.), px(2.)).apply_along(axis, |_| px(0.));
            let thumb_bounds = Bounds::new(
                (track.origin + inset).apply_along(axis, |start| start + px(geom.top)),
                (track.size - size(inset.x * 2., inset.y * 2.))
                    .apply_along(axis, |_| px(geom.height)),
            );
            let color = if dragging || hitbox.is_hovered(window) {
                theme::TEXT_MUTED
            } else {
                theme::TRACK
            };
            window.paint_quad(fill(thumb_bounds, rgb(color)).corner_radii(px(3.)));

            window.on_mouse_event({
                let grab = grab.clone();
                let hitbox = hitbox.clone();
                let scroll_to = scroll_to.clone();
                move |ev: &MouseDownEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble
                        || ev.button != MouseButton::Left
                        || !hitbox.is_hovered(window)
                    {
                        return;
                    }
                    let at = along(ev.position);
                    let in_thumb = at >= geom.top && at < geom.top + geom.height;
                    let grabbed_at = if in_thumb {
                        at - geom.top
                    } else {
                        // Jump so the thumb is centred on the click, then drag from there.
                        scroll_to(at - geom.height / 2.);
                        geom.height / 2.
                    };
                    grab.set(Some(px(grabbed_at)));
                    cx.stop_propagation();
                    window.refresh();
                }
            });
            window.on_mouse_event({
                let grab = grab.clone();
                move |ev: &MouseMoveEvent, _, window, _| {
                    let Some(grabbed_at) = grab.get() else {
                        return;
                    };
                    if !ev.dragging() {
                        return;
                    }
                    scroll_to(along(ev.position) - f32::from(grabbed_at));
                    window.refresh();
                }
            });
            window.on_mouse_event(move |_: &MouseUpEvent, _, window, _| {
                if grab.take().is_some() {
                    window.refresh();
                }
            });
        },
    );
    match axis {
        Axis::Vertical => bar.absolute().top_0().right_0().h_full().w(WIDTH),
        Axis::Horizontal => bar.absolute().bottom_0().left_0().w_full().h(WIDTH),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_thumb_when_content_fits() {
        assert_eq!(thumb(100., 100., 0., 0.), None);
    }

    #[test]
    fn thumb_size_and_position_follow_content() {
        // Content is 4 viewports tall: thumb is a quarter of the track.
        let t = thumb(200., 200., 600., 0.).expect("content overflows");
        assert_eq!(t.height, 50.);
        assert_eq!(t.top, 0.);
        let end = thumb(200., 200., 600., 600.).expect("content overflows");
        assert_eq!(end.top, 150.);
    }

    #[test]
    fn thumb_has_minimum_height() {
        let t = thumb(200., 200., 100_000., 0.).expect("content overflows");
        assert_eq!(t.height, f32::from(MIN_THUMB));
    }

    #[test]
    fn offset_round_trips_through_thumb_position() {
        let t = thumb(200., 200., 600., 300.).expect("content overflows");
        assert_eq!(offset_for(t, t.top, 600.), 300.);
        assert_eq!(offset_for(t, -10., 600.), 0.);
        assert_eq!(offset_for(t, 1000., 600.), 600.);
    }

    fn bounds(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
    }

    #[test]
    fn vertical_track_leaves_out_what_is_above_the_rows() {
        // Canvas along the whole right edge; rows start under a 20 px header.
        let track = track_bounds(
            bounds(392., 0., 8., 300.),
            bounds(-150., 20., 550., 280.),
            Axis::Vertical,
        );
        assert_eq!(track, Some(bounds(392., 20., 8., 280.)));
    }

    #[test]
    fn horizontal_track_spans_the_viewport_width() {
        let track = track_bounds(
            bounds(0., 292., 400., 8.),
            bounds(0., 0., 400., 300.),
            Axis::Horizontal,
        );
        assert_eq!(track, Some(bounds(0., 292., 400., 8.)));
        // Not laid out yet: no track.
        assert_eq!(
            track_bounds(
                bounds(0., 292., 400., 8.),
                Bounds::default(),
                Axis::Horizontal
            ),
            None
        );
    }
}
