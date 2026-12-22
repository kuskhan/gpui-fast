//! Eases a mouse wheel's notch in over the next frames.
//!
//! A wheel without precise deltas reports whole notches, in lines, and scrolling
//! a notch at once moves the page by several rows within one frame. Here the
//! notch's lines are dispatched as fractional line scrolls over [`DURATION`]
//! instead, so every listener keeps its own position maths and ends where it
//! would have. Precise deltas (a trackpad's) pass through unchanged.
//!
//! Only macOS turns this on. Windows and X11 also report touchpads in lines, in
//! steps finer than a notch, and `ScrollEvent` cannot tell the two apart.

use std::time::Duration;

use gpui_scheduler::Instant;

use crate::{
    App, DispatchEventResult, Modifiers, Pixels, PlatformInput, Point, ScrollDelta, ScrollEvent,
    ScrollSource, TouchPhase, Window, point,
};

/// How long a notch takes, about as long as in Safari and Chrome.
pub(crate) const DURATION: Duration = Duration::from_millis(140);

/// How far into its glide a notch starts: one frame at 120 Hz. The first slice
/// is dispatched with the notch itself, so the scroll answers at once and the
/// platform learns whether anything handled it.
const HEAD_START: Duration = Duration::from_millis(8);

/// A window's gliding notches.
pub(crate) struct WheelGlide {
    pub(crate) enabled: bool,
    glide: Option<Glide>,
    /// The next scroll dispatched is a slice of the glide, not a new notch.
    stepping: bool,
    /// A next-frame callback is pending.
    scheduled: bool,
}

/// A glide in lines: from `from` at `start` to `to`, `done` of it dispatched.
struct Glide {
    modifiers: Modifiers,
    start: Instant,
    from: Point<f32>,
    to: Point<f32>,
    done: Point<f32>,
}

impl Default for WheelGlide {
    fn default() -> Self {
        Self {
            // Tests scroll a notch and look at once; those of the glide turn it on.
            enabled: cfg!(all(
                target_os = "macos",
                not(any(test, feature = "test-support"))
            )),
            glide: None,
            stepping: false,
            scheduled: false,
        }
    }
}

impl Glide {
    fn finished(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.start) >= DURATION
    }

    /// Where the glide is at `now`, along a cubic ease-out.
    fn at(&self, now: Instant) -> Point<f32> {
        if self.finished(now) {
            return self.to;
        }
        let elapsed = now.saturating_duration_since(self.start).as_secs_f32();
        let eased = 1. - (1. - elapsed / DURATION.as_secs_f32()).powi(3);
        point(
            self.from.x + (self.to.x - self.from.x) * eased,
            self.from.y + (self.to.y - self.from.y) * eased,
        )
    }

    /// Adds a notch turned at `now`. An axis turned the other way heads off from
    /// where it is, dropping what was left.
    fn add(&mut self, lines: Point<f32>, now: Instant) {
        let at = self.at(now);
        let target = |at: f32, to: f32, lines: f32| {
            let turned_back = (to - at) * lines < 0.;
            if turned_back { at + lines } else { to + lines }
        };
        self.to = point(
            target(at.x, self.to.x, lines.x),
            target(at.y, self.to.y, lines.y),
        );
        self.from = at;
        self.start = now - HEAD_START;
    }
}

/// Takes a wheel's notch, dispatching its first slice and leaving the rest to
/// the next frames. Returns `None` for input to dispatch as it is.
pub(crate) fn dispatch(
    window: &mut Window,
    event: &PlatformInput,
    cx: &mut App,
) -> Option<DispatchEventResult> {
    let PlatformInput::Scroll(scroll) = event else {
        return None;
    };
    if std::mem::take(&mut window.wheel_glide.stepping) {
        return None;
    }
    let Some(lines) = notch(window, scroll, cx) else {
        land(window, cx);
        return None;
    };
    if lines == Point::default() {
        return None;
    }
    // Shift scrolls sideways, so what is left keeps the modifiers it began with.
    if (window.wheel_glide.glide.as_ref()).is_some_and(|glide| glide.modifiers != scroll.modifiers)
    {
        land(window, cx);
    }

    let now = cx.background_executor().now();
    let glide = window.wheel_glide.glide.get_or_insert_with(|| Glide {
        modifiers: scroll.modifiers,
        start: now,
        from: Point::default(),
        to: Point::default(),
        done: Point::default(),
    });
    glide.add(lines, now);
    let slice = glide.at(now) - glide.done;
    glide.done = glide.at(now);
    schedule(window);
    Some(dispatch_slice(
        window,
        slice,
        scroll.position,
        scroll.modifiers,
        scroll.touch_phase,
        cx,
    ))
}

/// The lines of a scroll that glides: a wheel's, unless the modifiers make it
/// zoom step by step or the user asked for less motion.
fn notch(window: &Window, scroll: &ScrollEvent, cx: &App) -> Option<Point<f32>> {
    let ScrollDelta::Lines(lines) = scroll.delta else {
        return None;
    };
    let Modifiers {
        control,
        alt,
        platform,
        ..
    } = scroll.modifiers;
    let glides = window.wheel_glide.enabled
        && scroll.source == ScrollSource::Pointer
        && !(control || alt || platform)
        && !cx.reduce_motion();
    glides.then_some(lines)
}

fn schedule(window: &mut Window) {
    if !std::mem::replace(&mut window.wheel_glide.scheduled, true) {
        window.on_next_frame(step);
    }
}

/// Dispatches the part of the glide that has passed since the last frame.
fn step(window: &mut Window, cx: &mut App) {
    window.wheel_glide.scheduled = false;
    let now = cx.background_executor().now();
    let Some(glide) = &mut window.wheel_glide.glide else {
        return;
    };
    let slice = glide.at(now) - glide.done;
    glide.done = glide.at(now);
    let modifiers = glide.modifiers;
    if glide.finished(now) {
        window.wheel_glide.glide = None;
    } else {
        schedule(window);
    }
    dispatch_later_slice(window, slice, modifiers, cx);
}

/// Dispatches all that is left of the glide.
fn land(window: &mut Window, cx: &mut App) {
    if let Some(glide) = window.wheel_glide.glide.take() {
        dispatch_later_slice(window, glide.to - glide.done, glide.modifiers, cx);
    }
}

/// Dispatches a slice under the pointer's present place. The modifiers held
/// now stay the window's own.
fn dispatch_later_slice(
    window: &mut Window,
    slice: Point<f32>,
    modifiers: Modifiers,
    cx: &mut App,
) {
    if slice == Point::default() {
        return;
    }
    let held = window.modifiers;
    let position = window.mouse_position;
    dispatch_slice(window, slice, position, modifiers, TouchPhase::Moved, cx);
    window.modifiers = held;
}

fn dispatch_slice(
    window: &mut Window,
    slice: Point<f32>,
    position: Point<Pixels>,
    modifiers: Modifiers,
    touch_phase: TouchPhase,
    cx: &mut App,
) -> DispatchEventResult {
    window.wheel_glide.stepping = true;
    window.dispatch_event(
        PlatformInput::Scroll(ScrollEvent {
            position,
            delta: ScrollDelta::Lines(slice),
            modifiers,
            touch_phase,
            source: ScrollSource::Pointer,
        }),
        cx,
    )
}
