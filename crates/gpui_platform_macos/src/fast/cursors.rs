//! Cursors that never throw and are never nil.
//!
//! `native_cursor` answers AppKit's `resetCursorRects`, inside its display cycle. The diagonal
//! resize cursors used to come from private `NSCursor` class methods; on macOS 26 and 27 a private
//! cursor method can answer `respondsToSelector:` and still throw "unrecognized selector"
//! (quiet-md #688). macOS 15 has public frame-resize cursors, so those come first; a private one
//! is asked for only before macOS 15, and only when `NSCursor` answers it. A nil cursor becomes the
//! arrow.

use objc2::{class, msg_send, runtime::{AnyObject, Bool, Sel}, sel};

/// `NSCursorFrameResizePositionTopLeft` (`Top | Left`).
pub(crate) const TOP_LEFT: usize = 1 << 0 | 1 << 1;
/// `NSCursorFrameResizePositionTopRight` (`Top | Right`).
pub(crate) const TOP_RIGHT: usize = 1 << 0 | 1 << 3;
/// `NSCursorFrameResizeDirectionsAll` (`Inward | Outward`).
const BOTH_WAYS: usize = 1 << 0 | 1 << 1;

/// The diagonal resize cursor for the corner at `position`: the public frame-resize cursor
/// (macOS 15), else the private `fallback` where `NSCursor` answers it, else nil.
///
/// # Safety
///
/// Must be called on the AppKit main thread; `fallback` takes no arguments and returns an object.
pub(crate) unsafe fn diagonal(position: usize, fallback: Sel) -> *mut AnyObject {
    // SAFETY: `frameResizeCursorFromPosition:inDirections:` is public API, sent only where
    // `NSCursor` answers it; the private selector likewise.
    unsafe {
        let public: Bool = msg_send![
            class!(NSCursor),
            respondsToSelector: sel!(frameResizeCursorFromPosition:inDirections:)
        ];
        if public.as_bool() {
            let cursor: *mut AnyObject = msg_send![
                class!(NSCursor),
                frameResizeCursorFromPosition: position,
                inDirections: BOTH_WAYS
            ];
            if !cursor.is_null() {
                return cursor;
            }
        }
        let private: Bool = msg_send![class!(NSCursor), respondsToSelector: fallback];
        if !private.as_bool() {
            return std::ptr::null_mut();
        }
        msg_send![class!(NSCursor), performSelector: fallback]
    }
}

/// `cursor`, or the arrow when it is nil.
///
/// # Safety
///
/// Must be called on the AppKit main thread.
pub(crate) unsafe fn or_arrow(cursor: *mut AnyObject) -> *mut AnyObject {
    if !cursor.is_null() {
        return cursor;
    }
    // SAFETY: `+[NSCursor arrowCursor]` is public and always there.
    unsafe { msg_send![class!(NSCursor), arrowCursor] }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_diagonal_cursors_exist() {
        // SAFETY: test threads may use NSCursor's class methods, which create no windows.
        unsafe {
            for (position, fallback) in [
                (TOP_LEFT, sel!(_windowResizeNorthWestSouthEastCursor)),
                (TOP_RIGHT, sel!(_windowResizeNorthEastSouthWestCursor)),
            ] {
                assert!(!diagonal(position, fallback).is_null());
            }
        }
    }

    #[test]
    fn a_nil_cursor_shows_the_arrow() {
        // SAFETY: as above.
        unsafe {
            let arrow: *mut AnyObject = msg_send![class!(NSCursor), arrowCursor];
            assert_eq!(or_arrow(std::ptr::null_mut()), arrow);
        }
    }
}
