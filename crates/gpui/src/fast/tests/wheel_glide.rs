//! Tests of a mouse wheel's notch easing in. See [`crate::fast::wheel_glide`].

use crate::{
    AppContext as _, Context, InteractiveElement as _, IntoElement, Modifiers, ParentElement as _,
    PlatformInput, Render, ScrollDelta, ScrollEvent, ScrollHandle, StatefulInteractiveElement as _,
    Styled as _, TestAppContext, Window, WindowHandle, div, fast::wheel_glide::DURATION, point,
    prelude::FluentBuilder as _, px,
};
use std::time::Duration;

const FRAME: Duration = Duration::from_millis(8);

/// A list taller than the window it scrolls in. With `takes`, a listener on it
/// stops each scroll from going further.
struct Page {
    handle: ScrollHandle,
    takes: bool,
}

impl Render for Page {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("page")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.handle)
            .when(self.takes, |page| {
                page.on_scroll(|_, _, cx| cx.stop_propagation())
            })
            .children((0..400).map(|_| div().h(px(20.))))
    }
}

struct Wheel<'a> {
    cx: &'a mut TestAppContext,
    window: WindowHandle<Page>,
    page: ScrollHandle,
}

impl<'a> Wheel<'a> {
    fn new(cx: &'a mut TestAppContext) -> Self {
        let page = ScrollHandle::new();
        let window = cx.add_window({
            let page = page.clone();
            |window, _| {
                window.wheel_glide.enabled = true;
                Page {
                    handle: page,
                    takes: false,
                }
            }
        });
        let mut wheel = Self { cx, window, page };
        wheel.draw();
        wheel
    }

    fn draw(&mut self) {
        self.cx
            .update_window(self.window.into(), |_, window, cx| {
                window.draw(cx).clear(cx)
            })
            .unwrap();
    }

    /// Sends a scroll and returns whether something handled it.
    fn scroll(&mut self, delta: ScrollDelta, modifiers: Modifiers) -> bool {
        let handled = self
            .cx
            .update_window(self.window.into(), |_, window, cx| {
                let event = ScrollEvent {
                    position: point(px(50.), px(50.)),
                    delta,
                    modifiers,
                    ..Default::default()
                };
                !window
                    .dispatch_event(PlatformInput::Scroll(event), cx)
                    .propagate
            })
            .unwrap();
        self.draw();
        handled
    }

    /// Turns the wheel; positive lines show what is further down.
    fn turn(&mut self, lines: f32) -> bool {
        self.scroll(ScrollDelta::Lines(point(0., -lines)), Modifiers::default())
    }

    /// Lets a frame pass and returns how many callbacks waited for it.
    fn frame(&mut self) -> usize {
        self.cx.executor().advance_clock(FRAME);
        let ran = self
            .cx
            .update_window(self.window.into(), |_, window, cx| {
                window.simulate_next_frame(cx)
            })
            .unwrap();
        self.draw();
        ran
    }

    fn settle(&mut self) {
        for _ in 0..=DURATION.as_millis() / FRAME.as_millis() {
            self.frame();
        }
    }

    fn y(&self) -> f32 {
        -f32::from(self.page.offset().y)
    }
}

/// How far `lines` scroll with the glide off.
fn distance(cx: &mut TestAppContext, lines: f32) -> f32 {
    let mut wheel = Wheel::new(cx);
    wheel
        .cx
        .update_window(wheel.window.into(), |_, window, _| {
            window.wheel_glide.enabled = false
        })
        .unwrap();
    wheel.turn(lines);
    wheel.y()
}

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.1
}

#[crate::test]
fn a_notch_eases_in_and_ends_where_it_would_have_jumped(cx: &mut TestAppContext) {
    let whole = distance(cx, 3.);
    let mut wheel = Wheel::new(cx);

    wheel.turn(3.);
    let mut last = wheel.y();
    assert!(
        last > 0. && last < whole / 2.,
        "it starts at once but does not jump: {last} of {whole}"
    );
    let mut frames = 0;
    while wheel.frame() > 0 {
        let y = wheel.y();
        assert!(y >= last, "it never moves back: {last} to {y}");
        last = y;
        frames += 1;
    }
    assert!(close(last, whole), "{last} of {whole}");
    assert!(FRAME * frames <= DURATION + FRAME, "{frames} frames");
}

#[crate::test]
fn notches_during_a_glide_add_up(cx: &mut TestAppContext) {
    let whole = distance(cx, 9.);
    let mut wheel = Wheel::new(cx);
    for _ in 0..3 {
        wheel.turn(3.);
        assert_eq!(
            wheel.frame(),
            1,
            "one callback a frame, however many notches"
        );
        wheel.frame();
    }
    wheel.settle();
    assert!(close(wheel.y(), whole), "{} of {whole}", wheel.y());
}

#[crate::test]
fn turning_back_heads_off_from_where_it_is(cx: &mut TestAppContext) {
    let notch = distance(cx, 3.);
    let mut wheel = Wheel::new(cx);
    wheel.turn(9.);
    wheel.settle();
    wheel.turn(3.);
    wheel.frame();
    let turned_at = wheel.y();
    wheel.turn(-3.);
    assert!(wheel.y() < turned_at, "it turns at once");
    wheel.settle();
    // The clock stood still between that frame and the notch.
    assert!(
        close(wheel.y(), turned_at - notch),
        "{} from {turned_at}",
        wheel.y()
    );
}

#[crate::test]
fn precise_deltas_pass_unchanged_after_the_rest_of_a_glide(cx: &mut TestAppContext) {
    let whole = distance(cx, 3.);
    let mut wheel = Wheel::new(cx);
    let pixels = ScrollDelta::Pixels(point(px(0.), px(-7.)));

    wheel.scroll(pixels, Modifiers::default());
    assert!(close(wheel.y(), 7.), "{}", wheel.y());
    assert_eq!(wheel.frame(), 0, "nothing glides");

    wheel.turn(3.);
    wheel.scroll(pixels, Modifiers::default());
    assert!(close(wheel.y(), 14. + whole), "{}", wheel.y());
    wheel.settle();
    assert!(close(wheel.y(), 14. + whole), "{}", wheel.y());
}

#[crate::test]
fn less_motion_and_zoom_modifiers_scroll_a_notch_at_once(cx: &mut TestAppContext) {
    let whole = distance(cx, 3.);
    for modifiers in [Modifiers::command(), Modifiers::control(), Modifiers::alt()] {
        let mut wheel = Wheel::new(cx);
        wheel.scroll(ScrollDelta::Lines(point(0., -3.)), modifiers);
        assert!(close(wheel.y(), whole), "{modifiers:?}: {}", wheel.y());
        assert_eq!(wheel.frame(), 0);
    }
    cx.update(|cx| cx.set_reduce_motion(true));
    let mut wheel = Wheel::new(cx);
    wheel.turn(3.);
    assert!(close(wheel.y(), whole), "less motion: {}", wheel.y());
}

/// A native view gets the scrolls GPUI reports unhandled, so a gliding notch
/// must report what the same notch scrolled at once would.
#[crate::test]
fn a_notch_reports_whether_it_was_handled(cx: &mut TestAppContext) {
    for takes in [false, true] {
        for glides in [false, true] {
            let mut wheel = Wheel::new(cx);
            wheel
                .cx
                .update_window(wheel.window.into(), |_, window, _| {
                    window.wheel_glide.enabled = glides
                })
                .unwrap();
            wheel
                .window
                .update(wheel.cx, |page, _, cx| {
                    page.takes = takes;
                    cx.notify();
                })
                .unwrap();
            wheel.draw();
            assert_eq!(wheel.turn(3.), takes, "glides: {glides}");
        }
    }
}

#[crate::test]
fn a_glide_keeps_the_modifiers_held_now(cx: &mut TestAppContext) {
    let mut wheel = Wheel::new(cx);
    wheel.turn(3.);
    let held = wheel
        .cx
        .update_window(wheel.window.into(), |_, window, cx| {
            window.dispatch_event(
                PlatformInput::ModifiersChanged(crate::ModifiersChangedEvent {
                    modifiers: Modifiers::shift(),
                    capslock: Default::default(),
                }),
                cx,
            );
            window.modifiers()
        })
        .unwrap();
    wheel.frame();
    let after = wheel
        .cx
        .update_window(wheel.window.into(), |_, window, _| window.modifiers())
        .unwrap();
    assert_eq!(held, Modifiers::shift());
    assert_eq!(after, held);
}

/// Two pages side by side, each scrolling on its own.
struct Panes([ScrollHandle; 2]);

impl Render for Panes {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_row()
            .children(self.0.iter().enumerate().map(|(ix, handle)| {
                div()
                    .id(ix)
                    .w(px(100.))
                    .h_full()
                    .overflow_y_scroll()
                    .track_scroll(handle)
                    .children((0..400).map(|_| div().h(px(20.)).flex_none()))
            }))
    }
}

#[crate::test]
fn a_notch_stays_in_the_pane_where_it_was_turned(cx: &mut TestAppContext) {
    let whole = distance(cx, 3.);
    let handles = [ScrollHandle::new(), ScrollHandle::new()];
    let window = cx.add_window({
        let handles = handles.clone();
        |window, _| {
            window.wheel_glide.enabled = true;
            Panes(handles)
        }
    });
    let send = |cx: &mut TestAppContext, input: PlatformInput| {
        cx.update_window(window.into(), |_, window, cx| {
            window.dispatch_event(input, cx);
            window.draw(cx).clear(cx);
        })
        .unwrap();
    };
    let turn = |x: f32| {
        PlatformInput::Scroll(ScrollEvent {
            position: point(px(x), px(50.)),
            delta: ScrollDelta::Lines(point(0., -3.)),
            ..Default::default()
        })
    };
    let frame = |cx: &mut TestAppContext| {
        cx.executor().advance_clock(FRAME);
        cx.update_window(window.into(), |_, window, cx| {
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
        })
        .unwrap();
    };
    let y = |ix: usize| -f32::from(handles[ix].offset().y);
    cx.update_window(window.into(), |_, window, cx| window.draw(cx).clear(cx))
        .unwrap();

    send(cx, turn(50.));
    frame(cx);
    let over_the_other = point(px(150.), px(50.));
    send(
        cx,
        PlatformInput::MouseMove(crate::MouseMoveEvent {
            position: over_the_other,
            pressed_button: None,
            modifiers: Modifiers::default(),
        }),
    );
    let first = y(0);
    frame(cx);
    assert!(
        y(0) > first,
        "the first pane goes on: {} from {first}",
        y(0)
    );
    assert_eq!(y(1), 0., "the one under the pointer now stays");
    let pointer = cx
        .update_window(window.into(), |_, window, _| window.mouse_position())
        .unwrap();
    assert_eq!(
        pointer, over_the_other,
        "the pointer is where the user moved it"
    );

    // A notch there glides in that pane, beside the first one's.
    send(cx, turn(150.));
    for _ in 0..=DURATION.as_millis() / FRAME.as_millis() {
        frame(cx);
    }
    assert!(close(y(0), whole), "{} of {whole}", y(0));
    assert!(close(y(1), whole), "{} of {whole}", y(1));
}

#[crate::test]
fn a_notch_turned_while_the_pointer_moves_adds_its_whole_distance(cx: &mut TestAppContext) {
    let whole = distance(cx, 9.);
    let mut wheel = Wheel::new(cx);
    for ix in 0..3 {
        wheel
            .cx
            .update_window(wheel.window.into(), |_, window, cx| {
                window.dispatch_event(
                    PlatformInput::Scroll(ScrollEvent {
                        position: point(px(50. + ix as f32), px(50.)),
                        delta: ScrollDelta::Lines(point(0., -3.)),
                        ..Default::default()
                    }),
                    cx,
                )
            })
            .unwrap();
        assert_eq!(
            wheel.frame(),
            1,
            "one callback a frame, however many glides"
        );
    }
    wheel.settle();
    assert!(close(wheel.y(), whole), "{} of {whole}", wheel.y());
}

#[crate::test]
fn a_notch_turned_back_a_little_further_on_ends_the_first(cx: &mut TestAppContext) {
    let line = distance(cx, 1.);
    let mut wheel = Wheel::new(cx);
    let turn = |wheel: &mut Wheel, x: f32, lines: f32| {
        wheel
            .cx
            .update_window(wheel.window.into(), |_, window, cx| {
                window.dispatch_event(
                    PlatformInput::Scroll(ScrollEvent {
                        position: point(px(x), px(50.)),
                        delta: ScrollDelta::Lines(point(0., lines)),
                        ..Default::default()
                    }),
                    cx,
                )
            })
            .unwrap();
        wheel.frame();
    };
    turn(&mut wheel, 50., -30.);
    let start = wheel.y();
    turn(&mut wheel, 51., 1.);
    let mut last = start;
    for _ in 0..=DURATION.as_millis() / FRAME.as_millis() {
        assert!(wheel.y() <= last, "{} after {last}", wheel.y());
        last = wheel.y();
        wheel.frame();
    }
    let back = start - wheel.y();
    assert!(close(back, line), "{back} back, of {line}");
}
