//! Offer a printable Option chord to an exact, available binding before
//! AppKit consumes it. Leave pending prefixes and ordinary typing to the IME.
use crate::{App, DispatchEventResult, Keystroke, PlatformInput, Window};
use smallvec::SmallVec;

fn printable(key: &Keystroke) -> bool {
    let m = key.modifiers;
    m.alt && !m.control && !m.function && !m.platform
        && key.key_char.as_ref().is_some_and(|s| !s.is_empty() && !s.chars().any(char::is_control))
}

pub(crate) fn dispatch(window: &mut Window, event: PlatformInput, cx: &mut App) -> DispatchEventResult {
    if cfg!(target_os = "macos")
        && let PlatformInput::KeyDown(key) = &event
        && printable(&key.keystroke)
    {
        if window.invalidator.is_dirty() {
            window.draw(cx).clear(cx);
        }
        if let Some(owner) = window.focus
            && let Some(mut input) = window.platform_window.take_input_handler()
        {
            let marked = input.focus_id() == Some(owner)
                && input.handler.marked_text_range(window, cx).is_some();
            let matched = marked && available(window, &key.keystroke, cx);
            if matched {
                input.unmark_text_during_update(window, cx);
                window.refresh();
            }
            window.platform_window.set_input_handler(input);
            if marked {
                if !matched {
                    return DispatchEventResult { propagate: true, default_prevented: false };
                }
                if window.focus != Some(owner) {
                    return DispatchEventResult::default();
                }
                let mut result = window.dispatch_event(event, cx);
                // A propagated key still belongs to the original editor.
                result.propagate &= !result.default_prevented && window.focus == Some(owner);
                return result;
            }
        }
    }
    window.dispatch_event(event, cx)
}

fn available(window: &Window, key: &Keystroke, cx: &App) -> bool {
    let tree = &window.rendered_frame.dispatch_tree;
    let Some(node) = window.focus.and_then(|id| tree.focusable_node_id(id)) else { return false };
    let mut keys: SmallVec<[Keystroke; 1]> =
        window.pending_input_keystrokes().unwrap_or_default().iter().cloned().collect();
    keys.push(key.clone());
    let (bindings, pending, _) = tree.bindings_for_input(&keys, &tree.dispatch_path(node));
    !pending && bindings.iter().any(|binding| window.is_action_available(&*binding.action, cx))
}
