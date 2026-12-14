//! Offer printable Option chords once. When an action propagates, send
//! the event directly to the input context, without arming a second
//! doCommandBySelector: dispatch for the same key.
use gpui::{KeyDownEvent, PlatformInput};
use objc2::{msg_send, runtime::{AnyObject, Bool}};

pub(crate) fn offer(
    view: &AnyObject, native: *mut AnyObject, key: &KeyDownEvent, composing: bool,
    dispatch: impl FnOnce(PlatformInput) -> Bool,
) -> Option<Bool> {
    let m = key.keystroke.modifiers;
    if !m.alt || m.control || m.function || m.platform
        || !key.keystroke.key_char.as_ref().is_some_and(|s| !s.is_empty() && !s.chars().any(char::is_control))
    {
        return None;
    }
    let handled = dispatch(PlatformInput::KeyDown(key.clone()));
    // SAFETY: the key callback owns the event and view on the main thread.
    unsafe {
        let context: *mut AnyObject = msg_send![view, inputContext];
        if context.is_null() {
            return Some(handled);
        }
        if composing {
            crate::window::with_input_handler(view, |input| {
                if input.marked_text_range().is_none() {
                    // Keep the handler detached through any synchronous unmark callback.
                    let _: () = msg_send![context, discardMarkedText];
                }
            });
        }
        if handled == Bool::YES {
            return Some(handled);
        }
        Some(msg_send![context, handleEvent: native])
    }
}
