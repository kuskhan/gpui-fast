//! Keeps a window working after a listener or a draw unwinds.
//!
//! A platform callback may catch a Rust panic or an Objective-C exception and
//! drop that event or frame. `app/unwind.rs` gives back what an update leases:
//! the window, the entity, the update count. A window holds more than that
//! while it dispatches or draws: the mouse listeners are out of the frame, the
//! draw phase is set, the element stacks are part-way down the tree, state and
//! listeners have moved from one frame to the other, and what was read is
//! being recorded.
//!
//! The work is in two steps, because a second panic while unwinding aborts.
//! As the unwind passes the window's lease, [`interrupted`] only marks what
//! was going on, ends the draw phase and asks for a frame. Before the window
//! next draws or dispatches, [`recover`] throws away everything derived from
//! the draw that failed, so that the next one starts from nothing.
//!
//! A frame that fails again right away is not asked for a third time: it would
//! fail at every refresh of the display. The next change draws it.

use std::any::{Any, TypeId};
use std::mem;
use std::rc::Rc;

use crate::{Action, App, DispatchPhase, Global, MouseUpEvent, Window, window::AnyMouseListener};

/// What a window was doing, and what an unwind left it with.
#[derive(Default)]
pub(crate) struct WindowUnwind {
    drawing: bool,
    /// A mouse button's release is being dispatched, which ends a drag and a
    /// pointer capture once the listeners have run.
    releasing: bool,
    broken_draw: bool,
    broken_release: bool,
    /// Draws that failed one after the other.
    failed_draws: usize,
}

/// Called as a draw begins, before it marks the window clean.
pub(crate) fn begin_draw(window: &mut Window, cx: &mut App) {
    recover(window, cx);
    window.fast_unwind.drawing = true;
}

/// Called once a draw is over, its focus listeners included.
pub(crate) fn end_draw(window: &mut Window) {
    window.fast_unwind.drawing = false;
    window.fast_unwind.failed_draws = 0;
}

/// Called as an unwind passes `window`'s lease.
pub(crate) fn interrupted(window: &mut Window) {
    let state = &mut window.fast_unwind;
    state.broken_release |= mem::take(&mut state.releasing);
    if mem::take(&mut state.drawing) {
        state.broken_draw = true;
        state.failed_draws += 1;
        let retry = state.failed_draws == 1;
        window.invalidator.set_phase(crate::window::DrawPhase::None);
        if retry {
            window.refresh();
        }
    } else if window.fast_unwind.broken_release {
        window.refresh();
    }
}

/// Cleans up what an unwind left, if one did. Called before the window draws
/// or dispatches an event.
#[inline]
pub(crate) fn recover(window: &mut Window, cx: &mut App) {
    if window.fast_unwind.broken_draw || window.fast_unwind.broken_release {
        recover_now(window, cx);
    }
}

#[cold]
fn recover_now(window: &mut Window, cx: &mut App) {
    if mem::take(&mut window.fast_unwind.broken_release) {
        cx.active_drag = None;
        window.captured_hitbox = None;
    }
    if !mem::take(&mut window.fast_unwind.broken_draw) {
        return;
    }

    // Where the draw stood in the element tree.
    window.rem_size_override_stack.clear();
    window.element_id_stack = Default::default();
    window.text_style_stack = Default::default();
    window.rendered_entity_stack.clear();
    window.element_offset_stack.clear();
    window.element_opacity = 1.0;
    window.content_mask_stack.clear();
    window.image_cache_stack.clear();
    window.requested_autoscroll = None;
    window.fast_glyph_transformation = Default::default();
    window.fast_layout = Default::default();
    // Measuring an element takes the engine out of the window.
    window.layout_engine = Some(crate::taffy::TaffyLayoutEngine::new());

    // Element state moves from the shown frame to the next one as elements
    // take it, and so outlives the frame that failed.
    let moved = mem::take(&mut window.next_frame.element_states);
    for (key, state) in moved {
        window
            .rendered_frame
            .element_states
            .entry(key)
            .or_insert(state);
    }
    window.next_frame.clear();
    window.dirty_views.clear();

    // Nothing is drawn again from the shown frame: part of it went to the
    // frame that failed.
    crate::fast::retained::RetainedSubtrees::clear(&mut window.rendered_frame.retained);
    let view_retention = window.retained_state.view_retention;
    window.retained_state = crate::fast::retained::RetainedState::new(cx);
    window.retained_state.view_retention = view_retention;
    window.fast_layers.layers.clear();
    window.fast_layers.painting = None;
    crate::fast::a11y::abandon_frame(window);
    window.refreshing = true;

    // A draw takes the platform's input handler back before it has another.
    let handler = window.platform_window.take_input_handler().or_else(|| {
        let handlers = &mut window.rendered_frame.input_handlers;
        handlers.iter_mut().rev().find_map(Option::take)
    });
    if let Some(handler) = handler {
        crate::fast::retained::note_installed_input_handler(window, &handler);
        window.platform_window.set_input_handler(handler);
    }
}

/// Runs the shown frame's mouse listeners on `event`, which the frame gets
/// back however they end.
pub(crate) fn dispatch_to_mouse_listeners(window: &mut Window, event: &dyn Any, cx: &mut App) {
    struct Taken<'a> {
        window: &'a mut Window,
        listeners: Vec<Option<AnyMouseListener>>,
    }
    impl Drop for Taken<'_> {
        fn drop(&mut self) {
            self.window.rendered_frame.mouse_listeners = mem::take(&mut self.listeners);
        }
    }

    window.fast_unwind.releasing = event.is::<MouseUpEvent>();
    let listeners = mem::take(&mut window.rendered_frame.mouse_listeners);
    let mut taken = Taken { window, listeners };
    let Taken { window, listeners } = &mut taken;

    // Capture phase, events bubble from back to front. Handlers for this phase are used for
    // special purposes, such as detecting events outside of a given Bounds. A listener is
    // missing where a frame that failed had taken it over.
    for listener in listeners.iter_mut().flatten() {
        listener(event, DispatchPhase::Capture, window, cx);
        if !cx.propagate_event {
            break;
        }
    }

    // Bubble phase, where most normal handlers do their work.
    if crate::fast::composition::bubble_mouse(window, event, cx) {
        for listener in listeners.iter_mut().rev().flatten() {
            listener(event, DispatchPhase::Bubble, window, cx);
            if !cx.propagate_event {
                break;
            }
        }
    }
    drop(taken);
}

/// Called once the end of a drag and a pointer capture followed the listeners.
pub(crate) fn end_mouse_dispatch(window: &mut Window) {
    window.fast_unwind.releasing = false;
}

/// Runs the callbacks waiting for a frame. Those after one that unwinds wait
/// for the next frame.
pub(crate) fn run_frame_callbacks(
    callbacks: Vec<crate::window::FrameCallback>,
    window: &mut Window,
    cx: &mut App,
) {
    struct Waiting {
        callbacks: std::vec::IntoIter<crate::window::FrameCallback>,
        queue: Rc<std::cell::RefCell<Vec<crate::window::FrameCallback>>>,
    }
    impl Drop for Waiting {
        fn drop(&mut self) {
            if self.callbacks.len() > 0 {
                self.queue.borrow_mut().splice(0..0, &mut self.callbacks);
            }
        }
    }
    let mut waiting = Waiting {
        callbacks: callbacks.into_iter(),
        queue: window.next_frame_callbacks.clone(),
    };
    while let Some(callback) = waiting.callbacks.next() {
        callback(window, cx);
    }
}

/// Runs `run` on what was taken out of its place. If that unwinds, `put_back`
/// returns what is left of it.
pub(crate) fn run_taken<T>(taken: &mut T, run: impl FnOnce(&mut T), put_back: impl FnMut(&mut T)) {
    struct PutBack<'a, T, F: FnMut(&mut T)> {
        taken: &'a mut T,
        put_back: F,
        done: bool,
    }
    impl<T, F: FnMut(&mut T)> Drop for PutBack<'_, T, F> {
        fn drop(&mut self) {
            if !self.done {
                (self.put_back)(self.taken);
            }
        }
    }
    let mut guard = PutBack {
        taken,
        put_back,
        done: false,
    };
    run(guard.taken);
    guard.done = true;
}

/// [`crate::BorrowAppContext::update_global`]'s body: the global is out of the
/// app while `update` runs, and comes back however that ends.
#[track_caller]
pub(crate) fn update_global<G: Global, C: std::borrow::BorrowMut<App>, R>(
    cx: &mut C,
    update: impl FnOnce(&mut G, &mut C) -> R,
) -> R {
    struct Leased<'a, G: Global, C: std::borrow::BorrowMut<App>> {
        cx: &'a mut C,
        global: Option<crate::GlobalLease<G>>,
    }
    impl<G: Global, C: std::borrow::BorrowMut<App>> Drop for Leased<'_, G, C> {
        fn drop(&mut self) {
            if let Some(global) = self.global.take() {
                self.cx.borrow_mut().end_global_lease(global);
            }
        }
    }
    let global = cx.borrow_mut().lease_global::<G>();
    let mut leased = Leased {
        cx,
        global: Some(global),
    };
    let Leased { cx, global } = &mut leased;
    update(global.as_mut().expect("leased above"), cx)
}

type ActionListeners = Vec<Rc<dyn Fn(&dyn Any, DispatchPhase, &mut App)>>;

/// What an app has taken out of its maps while callbacks run on it.
#[derive(Default)]
pub(crate) struct AppUnwind {
    actions: Vec<(TypeId, ActionListeners)>,
}

/// Called as the app-wide listeners of an action are taken out to be run.
pub(crate) fn actions_taken(cx: &mut App, action: &dyn Action, listeners: &ActionListeners) {
    let action = action.as_any().type_id();
    cx.fast_unwind.actions.push((action, listeners.clone()));
}

/// Called once they have been put back.
pub(crate) fn actions_returned(cx: &mut App) {
    cx.fast_unwind.actions.pop();
}

/// Called as the outermost update ends, on the normal path and on an unwind.
#[inline]
pub(crate) fn update_over(cx: &mut App) {
    if !cx.fast_unwind.actions.is_empty() || cx.entities.is_recording() {
        abandon(cx);
    }
}

#[cold]
fn abandon(cx: &mut App) {
    while let Some((action, mut listeners)) = cx.fast_unwind.actions.pop() {
        let slot = cx.global_action_listeners.entry(action).or_default();
        listeners.append(slot);
        *slot = listeners;
    }
    // A recording left open would have every later change taken for part of a draw.
    cx.abandon_recordings();
}
