//! Vertical scrollbar overlay for a scrolling `div`.
//!
//! GPUI has no scrollbar of its own (Zed's lives in its `ui` crate). This one is
//! painted from the element's [`ScrollHandle`] after the scrolled element is laid
//! out, so it never lags a frame behind. The thumb can be dragged; clicking the
//! track jumps there.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gpui::{
    canvas, div, fill, point, prelude::*, px, rgb, Bounds, DispatchPhase, Div, ElementId, Hitbox,
    HitboxBehavior, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels,
    ScrollHandle, UniformList, UniformListScrollHandle, UniformListScrollState,
};

use crate::theme;

const WIDTH: Pixels = px(8.);
const MIN_THUMB: Pixels = px(24.);

/// Scroll position plus scrollbar drag state; one per scrolling element.
#[derive(Clone)]
pub struct ScrollState {
    handle: ScrollHandle,
    /// The same scroll position, for a `uniform_list` ([`scroll_list`]).
    list: UniformListScrollHandle,
    /// While dragging: where in the thumb it was grabbed (distance from its top).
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

/// A `uniform_list` with a scrollbar: only the visible rows are built and laid
/// out, which matters for long tables (every hover redraws the window). Size the
/// returned element (e.g. `flex_1()`); the list fills it.
pub fn scroll_list(state: &ScrollState, list: UniformList) -> Div {
    div()
        .relative()
        .min_h(px(0.))
        .child(list.size_full().track_scroll(&state.list))
        .child(scrollbar(state))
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
        .child(scrollbar(state))
}

/// Thumb geometry within a track, from the current scroll state.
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

/// Overlay scrollbar along the right edge of its parent, which must be
/// `relative()` and have the scrolled element (tracking `state.handle`) as an
/// earlier child, so that element is laid out before the scrollbar is painted.
fn scrollbar(state: &ScrollState) -> impl IntoElement {
    let handle = state.handle.clone();
    let grab = state.grab.clone();
    canvas(
        |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
        move |track: Bounds<Pixels>, hitbox: Hitbox, window, _| {
            let max_offset = f32::from(handle.max_offset().y);
            let offset = -f32::from(handle.offset().y);
            let viewport = f32::from(handle.bounds().size.height);
            let Some(geom) = thumb(f32::from(track.size.height), viewport, max_offset, offset)
            else {
                return;
            };

            let dragging = grab.get().is_some();
            let thumb_bounds = Bounds::new(
                point(track.origin.x + px(2.), track.origin.y + px(geom.top)),
                gpui::size(track.size.width - px(4.), px(geom.height)),
            );
            let color = if dragging || hitbox.is_hovered(window) {
                theme::TEXT_MUTED
            } else {
                theme::TRACK
            };
            window.paint_quad(fill(thumb_bounds, rgb(color)).corner_radii(px(3.)));

            window.on_mouse_event({
                let handle = handle.clone();
                let grab = grab.clone();
                let hitbox = hitbox.clone();
                move |ev: &MouseDownEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble
                        || ev.button != MouseButton::Left
                        || !hitbox.is_hovered(window)
                    {
                        return;
                    }
                    let y = f32::from(ev.position.y - track.origin.y);
                    let in_thumb = y >= geom.top && y < geom.top + geom.height;
                    let grabbed_at = if in_thumb {
                        y - geom.top
                    } else {
                        // Jump so the thumb is centred on the click, then drag from there.
                        let top = y - geom.height / 2.;
                        handle.set_offset(point(px(0.), -px(offset_for(geom, top, max_offset))));
                        geom.height / 2.
                    };
                    grab.set(Some(px(grabbed_at)));
                    cx.stop_propagation();
                    window.refresh();
                }
            });
            window.on_mouse_event({
                let handle = handle.clone();
                let grab = grab.clone();
                move |ev: &MouseMoveEvent, _, window, _| {
                    let Some(grabbed_at) = grab.get() else {
                        return;
                    };
                    if !ev.dragging() {
                        return;
                    }
                    let top = f32::from(ev.position.y - track.origin.y - grabbed_at);
                    handle.set_offset(point(px(0.), -px(offset_for(geom, top, max_offset))));
                    window.refresh();
                }
            });
            window.on_mouse_event(move |_: &MouseUpEvent, _, window, _| {
                if grab.take().is_some() {
                    window.refresh();
                }
            });
        },
    )
    .absolute()
    .top_0()
    .right_0()
    .h_full()
    .w(WIDTH)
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
}
