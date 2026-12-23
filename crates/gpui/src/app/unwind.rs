//! Keeps `App` usable after a callback unwinds out of an update.
//!
//! A platform callback may catch a Rust panic or an Objective-C exception and
//! drop that event (on macOS, `gpui_platform_macos`'s `fast::guarded`). The
//! unwind passes through `App::update`, `update_window_erased` and
//! `update_entity_erased` first. Left alone, the update count stays raised, so
//! effects never flush again; the window being updated, taken out of
//! `App::windows`, is dropped and closes; and the entity being updated stays
//! leased out, so every later update of it panics (and an Objective-C
//! exception aborts in `LeaseInner`'s drop, which only tolerates a Rust panic).
//! These guards restore all three. They are drop guards rather than
//! `catch_unwind`, because an Objective-C exception runs Rust cleanup on its
//! way out but `catch_unwind` cannot stop it.
//!
//! The entity and window come back as the unwind left them: the dropped event's
//! changes up to that point stay, as in any partly applied event. What a window
//! was in the middle of, a draw or a dispatch, `fast/unwind.rs` puts right.

use super::{App, Window, WindowId, entity_map::LeaseInner};
use crate::EntityId;
use gpui_util::ResultExt as _;

/// Lowers `App::pending_updates` when dropped, on the normal path after
/// effects have flushed and on an unwind without flushing them.
pub(super) struct UpdateCount<'a> {
    pub(super) cx: &'a mut App,
}

impl Drop for UpdateCount<'_> {
    fn drop(&mut self) {
        self.cx.pending_updates -= 1;
        if self.cx.pending_updates == 0 {
            crate::fast::unwind::update_over(self.cx);
        }
    }
}

/// Holds the window taken out of `App::windows` for an update. The normal
/// path takes it back with [`WindowLease::finish`]; dropped still holding it,
/// as on an unwind, it unwinds this update's entries in the window update
/// stack and puts the window back.
pub(super) struct WindowLease<'a> {
    pub(super) cx: &'a mut App,
    pub(super) window: Option<Box<Window>>,
    window_id: WindowId,
    stack_depth: usize,
}

impl<'a> WindowLease<'a> {
    /// Leases `window` for an update; call before pushing its entry on the
    /// window update stack.
    pub(super) fn new(cx: &'a mut App, window: Box<Window>, window_id: WindowId) -> Self {
        let stack_depth = cx.window_update_stack.len();
        Self {
            cx,
            window: Some(window),
            window_id,
            stack_depth,
        }
    }

    /// Ends the lease on the normal path, handing the window back to the caller.
    pub(super) fn finish(mut self) -> Option<Box<Window>> {
        self.window.take()
    }
}

impl Drop for WindowLease<'_> {
    fn drop(&mut self) {
        let Some(mut window) = self.window.take() else {
            return;
        };
        while self.cx.window_update_stack.len() > self.stack_depth {
            if let Some(entry) = self.cx.window_update_stack.pop() {
                for image in entry.pending_image_drops {
                    window.drop_image(image).log_err();
                }
            }
        }
        crate::fast::unwind::interrupted(&mut window);
        if let Some(slot) = self.cx.windows.get_mut(self.window_id) {
            slot.replace(window);
        }
    }
}

/// Holds an entity leased out of `App::entities` for an update and ends the
/// lease when dropped, on the normal path and on an unwind alike.
pub(super) struct EntityLease<'a> {
    pub(super) cx: &'a mut App,
    pub(super) lease: Option<LeaseInner>,
    entity_id: EntityId,
}

impl<'a> EntityLease<'a> {
    pub(super) fn new(cx: &'a mut App, lease: LeaseInner, entity_id: EntityId) -> Self {
        Self {
            cx,
            lease: Some(lease),
            entity_id,
        }
    }
}

impl Drop for EntityLease<'_> {
    fn drop(&mut self) {
        if let Some(lease) = self.lease.take() {
            self.cx.entities.end_lease_erased(self.entity_id, lease);
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::{AppContext as _, Context, Entity, EmptyView, TestAppContext};
    use std::panic::{AssertUnwindSafe, catch_unwind};

    struct Counter(usize);

    fn counter_with_observer(cx: &mut TestAppContext) -> (Entity<Counter>, Entity<usize>) {
        let counter: Entity<Counter> = cx.new(|_| Counter(0));
        let seen = cx.new(|_| 0usize);
        cx.update(|cx| {
            let seen = seen.clone();
            cx.observe(&counter, move |_, cx| seen.update(cx, |seen, _| *seen += 1))
                .detach();
        });
        (counter, seen)
    }

    fn bump(counter: &Entity<Counter>, cx: &mut TestAppContext) -> usize {
        counter.update(cx, |counter, cx: &mut Context<Counter>| {
            counter.0 += 1;
            cx.notify();
            counter.0
        })
    }

    #[crate::test]
    fn a_window_update_that_panics_keeps_the_window_and_its_root_view(cx: &mut TestAppContext) {
        let window = cx.add_window(|_, _| EmptyView);
        let (counter, seen) = counter_with_observer(cx);

        let dropped = catch_unwind(AssertUnwindSafe(|| {
            window.update(cx, |_, _, _| panic!("a callback panicked")).ok();
        }));
        assert!(dropped.is_err());

        assert!(
            window.update(cx, |_, _, _| ()).is_ok(),
            "the window and its root view survive the panic"
        );
        bump(&counter, cx);
        assert_eq!(seen.read_with(cx, |seen, _| *seen), 1, "effects flush after the panic");
    }

    #[crate::test]
    fn an_entity_update_that_panics_ends_its_lease(cx: &mut TestAppContext) {
        let (counter, seen) = counter_with_observer(cx);

        let dropped = catch_unwind(AssertUnwindSafe(|| {
            counter.update(cx, |counter, _| {
                counter.0 += 1;
                panic!("an update panicked")
            })
        }));
        assert!(dropped.is_err());

        assert_eq!(bump(&counter, cx), 2, "the entity keeps the change made before the panic");
        assert_eq!(seen.read_with(cx, |seen, _| *seen), 1, "effects flush after the panic");
    }
}
