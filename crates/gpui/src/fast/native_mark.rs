//! Moving focus into a native view may happen from a text callback. The
//! platform lends that callback the input handler until after effects flush.
//! Track its focus id so a replacement editor never gets the old unmark.
use crate::{App, FocusId, Window};

#[derive(Default)]
pub(crate) struct Pending(Option<FocusId>);

pub(crate) fn queue(window: &mut Window, cx: &mut App) {
    if window.native_mark.0.is_some() || window.focus.is_none() {
        return;
    }
    window.native_mark.0 = window.focus;
    window.defer(cx, |window, cx| {
        let Some(owner) = window.native_mark.0.take() else { return };
        if window.focus == Some(owner) {
            return;
        }
        if let Some(mut input) = window.platform_window.take_input_handler() {
            if input.focus_id() == Some(owner) {
                input.unmark_text_during_update(window, cx);
                window.refresh();
            }
            window.platform_window.set_input_handler(input);
        } else {
            window.native_mark.0 = Some(owner);
            window.refresh();
        }
    });
}

/// Drawing takes the platform handler back into the old frame and may move
/// it to the new one through paint reuse. Finish before either slot is lost.
/// Take the request first so a nested focus change queues its own effect.
pub(crate) fn before_handoff(window: &mut Window, cx: &mut App) -> bool {
    let Some(owner) = window.native_mark.0.take() else { return false };
    if window.focus == Some(owner) {
        return false;
    }
    for next in [true, false] {
        let frame = if next { &mut window.next_frame } else { &mut window.rendered_frame };
        if let Some(index) = frame.input_handlers.iter().position(|slot| {
            slot.as_ref().is_some_and(|input| input.focus_id() == Some(owner))
        }) {
            let mut input = frame.input_handlers[index].take().expect("matched handler");
            input.unmark_text_during_update(window, cx);
            let frame = if next { &mut window.next_frame } else { &mut window.rendered_frame };
            frame.input_handlers[index] = Some(input);
            return true;
        }
    }
    false
}
