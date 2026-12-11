//! A box whose width only grows: live figures ("7%", "21%", "2.44 GHz") change
//! width with every reading, and whatever is laid out after them would move left
//! and right each second. The box keeps the widest its content has been while it
//! is shown, so the layout moves only when a figure needs more room than before.

use std::{cell::Cell, rc::Rc};

use gpui::{
    div, prelude::*, AnyElement, App, Bounds, ElementId, GlobalElementId, InspectorElementId,
    LayoutId, Pixels, Window,
};

/// Where content narrower than the widest seen sits in the box.
#[derive(Clone, Copy)]
pub enum Align {
    Start,
    End,
}

/// `child` in a box at least as wide as `child` has been in earlier frames. `id`
/// keys the remembered width, so it must be unique among the children of the
/// nearest ancestor with an id; it is forgotten once a frame lacks the element.
pub fn grow_only(id: impl Into<ElementId>, align: Align, child: impl IntoElement) -> GrowOnly {
    GrowOnly {
        id: id.into(),
        align,
        child: Some(child.into_any_element()),
    }
}

pub struct GrowOnly {
    id: ElementId,
    align: Align,
    child: Option<AnyElement>,
}

impl Element for GrowOnly {
    /// The box around the child, laid out and drawn in place of this element.
    type RequestLayoutState = AnyElement;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, AnyElement) {
        let id = id.expect("GPUI passes a global id to an element that has an id");
        let widest = window.with_element_state(id, |widest: Option<Rc<Cell<Pixels>>>, _| {
            let widest = widest.unwrap_or_default();
            (widest.clone(), widest)
        });
        let child = self
            .child
            .take()
            .expect("an element is laid out once per frame");
        let seen = widest.clone();
        let mut boxed = div()
            .flex()
            .flex_none()
            .min_w(widest.get())
            .map(|d| match self.align {
                Align::Start => d.justify_start(),
                Align::End => d.justify_end(),
            })
            .child(child)
            .on_children_prepainted(move |bounds, _, _| {
                if let Some(width) = bounds.first().map(|b| b.size.width) {
                    if width > seen.get() {
                        seen.set(width);
                    }
                }
            })
            .into_any_element();
        (boxed.request_layout(window, cx), boxed)
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        boxed: &mut AnyElement,
        window: &mut Window,
        cx: &mut App,
    ) {
        boxed.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        boxed: &mut AnyElement,
        _prepaint: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        boxed.paint(window, cx);
    }
}
