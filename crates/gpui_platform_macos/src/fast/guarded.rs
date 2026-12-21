//! AppKit callbacks kept from unwinding into AppKit.
//!
//! AppKit calls the window's `extern "C"` methods (events, `displayLayer:`, the display link's
//! step, `resetCursorRects`). An Objective-C exception or a Rust panic that reaches one of those
//! frames aborts the app: macOS 26 and 27 throw "unrecognized selector" from private `NSCursor`
//! methods that still answer `respondsToSelector:` (quiet-md #688), and a panic anywhere in a
//! frame or an event handler takes the app down with it. Here the window's callback runs inside
//! objc2's exception catch within `catch_unwind`: the event or frame is logged and dropped, and the
//! app keeps running.
//!
//! The callback is borrowed, never moved, so the window keeps its frame and event callbacks after
//! a dropped call. Each drop is logged at error level with the target [`LOG_TARGET`]; the message
//! starts with what was running and then says `panic` or `Objective-C exception`. A panic has
//! already been through the panic hook by then.

use gpui::{DispatchEventResult, PlatformInput, RequestFrameOptions};
use std::panic::{AssertUnwindSafe, catch_unwind};

/// The `log` target of a dropped callback, for an app that keeps its own record of them.
pub(crate) const LOG_TARGET: &str = "gpui_platform_macos::guarded";

/// What one guarded call ended with.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Dropped {
    /// A Rust panic, caught by `catch_unwind`.
    Panic,
    /// An Objective-C exception, with its description.
    Exception(String),
}

/// Runs `body`; on an Objective-C exception or a panic, logs it as `what` and returns `dropped()`.
pub(crate) fn guarded<T>(what: &str, dropped: impl FnOnce() -> T, body: impl FnOnce() -> T) -> T {
    match run(body) {
        Ok(value) => value,
        Err(reason) => {
            report(what, &reason);
            dropped()
        }
    }
}

/// Runs `body` with the Objective-C catch innermost: a foreign exception that reached
/// `catch_unwind` would abort, and a panic passes objc2's catch unchanged to stop at
/// `catch_unwind`.
pub(crate) fn run<T>(body: impl FnOnce() -> T) -> Result<T, Dropped> {
    let body = AssertUnwindSafe(body);
    match catch_unwind(AssertUnwindSafe(|| objc2::exception::catch(body))) {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(exception)) => Err(Dropped::Exception(match exception {
            Some(exception) => format!("{exception:?}"),
            None => "nil".to_string(),
        })),
        Err(_) => Err(Dropped::Panic),
    }
}

fn report(what: &str, reason: &Dropped) {
    match reason {
        Dropped::Panic => log::error!(target: LOG_TARGET, "{what}: panic, dropped"),
        Dropped::Exception(description) => {
            log::error!(target: LOG_TARGET, "{what}: Objective-C exception, dropped: {description}")
        }
    }
}

/// The window's event callback for one event. A dropped event is reported unhandled, so AppKit's
/// own handling still runs.
pub(crate) fn input(
    callback: &mut dyn FnMut(PlatformInput) -> DispatchEventResult,
    event: PlatformInput,
) -> DispatchEventResult {
    guarded(
        "event",
        || DispatchEventResult { propagate: true, default_prevented: false },
        || callback(event),
    )
}

/// The window's frame callback for one frame.
pub(crate) fn frame(callback: &mut dyn FnMut(RequestFrameOptions), options: RequestFrameOptions) {
    guarded("frame", || (), || callback(options))
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2::{class, msg_send, runtime::AnyObject};

    fn throw() {
        // SAFETY: an empty NSArray; reading past its end raises NSRangeException.
        unsafe {
            let empty: *mut AnyObject = msg_send![class!(NSArray), array];
            let _: *mut AnyObject = msg_send![empty, objectAtIndex: 7usize];
        }
    }

    #[test]
    fn a_panic_is_dropped() {
        assert_eq!(run(|| -> u8 { panic!("guarded test") }), Err(Dropped::Panic));
        assert_eq!(guarded("test", || 7, || -> u8 { panic!("guarded test") }), 7);
    }

    #[test]
    fn an_objective_c_exception_is_dropped() {
        match run(throw) {
            Err(Dropped::Exception(description)) => {
                assert!(description.contains("NSRangeException"), "{description}")
            }
            other => panic!("expected an exception, got {other:?}"),
        }
        assert_eq!(guarded("test", || 3, || { throw(); 1 }), 3);
    }

    #[test]
    fn a_value_passes_through() {
        assert_eq!(guarded("test", || 0, || 5), 5);
    }

    #[test]
    fn a_dropped_event_is_unhandled_and_the_callback_survives() {
        let mut calls = 0;
        let mut callback = |_: PlatformInput| -> DispatchEventResult {
            calls += 1;
            if calls == 1 {
                panic!("first event");
            }
            DispatchEventResult::default()
        };
        let event = || PlatformInput::ModifiersChanged(Default::default());
        let first = input(&mut callback, event());
        assert!(first.propagate);
        let second = input(&mut callback, event());
        assert!(!second.propagate);
        assert_eq!(calls, 2);
    }
}
