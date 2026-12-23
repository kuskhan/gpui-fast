//! Tests that a window and its app go on after a callback unwinds out of a
//! listener or a draw. See [`crate::fast::unwind`]. The frame oracle checks
//! what is drawn after draws that fail anywhere.

use std::cell::{Cell, RefCell};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;

use crate::{
    AnyWindowHandle, App, AppContext as _, BorrowAppContext as _, Context, DragMoveEvent, Empty,
    Entity, FocusHandle, Focusable as _, Global, InteractiveElement as _, IntoElement, Modifiers,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement as _, PlatformInput,
    Render, StatefulInteractiveElement as _, Styled as _, TestAppContext, Window, WindowHandle,
    canvas, div, point, px,
};

actions!(unwind_tests, [Fail]);

#[derive(Clone, Copy, Debug, PartialEq)]
enum Step {
    CaptureListener,
    BubbleListener,
    Render,
    Prepaint,
    Paint,
    FocusListener,
}

/// The step that fails next, once.
#[derive(Clone, Default)]
struct Fuse(Rc<Cell<Option<Step>>>);

impl Fuse {
    fn at(&self, step: Step) {
        if self.0.get() == Some(step) {
            self.0.set(None);
            panic!("{step:?} failed");
        }
    }
}

/// A child view that is drawn again from its last frame while it does not change.
struct Button {
    clicks: Rc<Cell<usize>>,
}

impl Render for Button {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let clicks = self.clicks.clone();
        div()
            .id("button")
            .size(px(50.))
            .on_mouse_down(MouseButton::Left, move |_, _, _| {
                clicks.set(clicks.get() + 1)
            })
    }
}

struct Page {
    fuse: Fuse,
    button: Entity<Button>,
    focus: FocusHandle,
    renders: usize,
}

impl Render for Page {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.renders += 1;
        self.fuse.at(Step::Render);
        let (capture, bubble) = (self.fuse.clone(), self.fuse.clone());
        let (prepaint, paint) = (self.fuse.clone(), self.fuse.clone());
        div()
            .size_full()
            .track_focus(&self.focus)
            .capture_any_mouse_down(move |_, _, _| capture.at(Step::CaptureListener))
            .on_any_mouse_down(move |_, _, _| bubble.at(Step::BubbleListener))
            .child(self.button.clone())
            .child(canvas(
                move |_, _, _| prepaint.at(Step::Prepaint),
                move |_, _, _, _| paint.at(Step::Paint),
            ))
    }
}

struct Fixture<'a> {
    cx: &'a mut TestAppContext,
    window: WindowHandle<Page>,
    fuse: Fuse,
    clicks: Rc<Cell<usize>>,
}

impl<'a> Fixture<'a> {
    fn new(cx: &'a mut TestAppContext) -> Self {
        let (fuse, clicks) = (Fuse::default(), Rc::<Cell<usize>>::default());
        let window = cx.add_window({
            let (fuse, clicks) = (fuse.clone(), clicks.clone());
            move |window, cx| {
                let focus = cx.focus_handle();
                let listener = fuse.clone();
                cx.on_focus(&focus, window, move |_, _, _| {
                    listener.at(Step::FocusListener)
                })
                .detach();
                Page {
                    fuse,
                    button: cx.new(|_| Button { clicks }),
                    focus,
                    renders: 0,
                }
            }
        });
        let mut fixture = Self {
            cx,
            window,
            fuse,
            clicks,
        };
        // Tests draw every changed window themselves; here a frame is only
        // drawn when it is asked for, as in an app.
        fixture.cx.app.borrow_mut().mode = crate::app::GpuiMode::Production;
        fixture.draw();
        fixture.draw_if_dirty();
        fixture
    }

    fn handle(&self) -> AnyWindowHandle {
        self.window.into()
    }

    fn draw(&mut self) {
        let window = self.handle();
        self.cx
            .update_window(window, |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();
    }

    /// Draws as the platform would: when the window asks for it.
    fn draw_if_dirty(&mut self) -> bool {
        let window = self.handle();
        let dirty = self
            .cx
            .update_window(window, |_, window, _| window.invalidator.is_dirty())
            .unwrap();
        if dirty {
            self.draw();
        }
        dirty
    }

    fn send(&mut self, input: PlatformInput) {
        let window = self.handle();
        self.cx
            .update_window(window, |_, window, cx| window.dispatch_event(input, cx))
            .unwrap();
    }

    fn press(&mut self) {
        self.send(PlatformInput::MouseDown(MouseDownEvent {
            button: MouseButton::Left,
            position: point(px(10.), px(10.)),
            modifiers: Modifiers::default(),
            click_count: 1,
            first_mouse: false,
        }));
    }

    /// Runs `f` with `step` failing in it.
    fn failing(&mut self, step: Step, f: impl FnOnce(&mut Self)) {
        self.fuse.0.set(Some(step));
        fails(|| f(self));
        assert_eq!(self.fuse.0.get(), None, "{step:?} ran");
    }

    fn assert_works(&mut self) {
        let clicks = self.clicks.get();
        self.press();
        assert_eq!(self.clicks.get(), clicks + 1, "the button is clicked");
        let renders = self
            .window
            .read_with(self.cx, |page, _| page.renders)
            .unwrap();
        self.window.update(self.cx, |_, _, cx| cx.notify()).unwrap();
        assert!(self.draw_if_dirty(), "a notification asks for a frame");
        let drawn = self
            .window
            .read_with(self.cx, |page, _| page.renders)
            .unwrap();
        assert_eq!(drawn, renders + 1, "and the frame renders the view");
        self.press();
        assert_eq!(self.clicks.get(), clicks + 2, "and takes input");
    }
}

fn fails(f: impl FnOnce()) {
    assert!(catch_unwind(AssertUnwindSafe(f)).is_err());
}

#[crate::test]
fn a_click_works_after_a_listener_that_failed(cx: &mut TestAppContext) {
    for step in [Step::CaptureListener, Step::BubbleListener] {
        let mut page = Fixture::new(cx);
        page.failing(step, |page| page.press());
        let clicks = page.clicks.get();
        page.press();
        assert_eq!(
            page.clicks.get(),
            clicks + 1,
            "before the window draws again"
        );

        // The page changes and the button is drawn again from its last frame.
        page.window.update(page.cx, |_, _, cx| cx.notify()).unwrap();
        page.draw_if_dirty();
        page.assert_works();
    }
}

#[crate::test]
fn a_listener_that_fails_on_release_still_ends_the_drag_and_the_capture(cx: &mut TestAppContext) {
    struct Source(Rc<Cell<bool>>);
    impl Render for Source {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let fails = self.0.clone();
            div()
                .id("source")
                .size_full()
                .on_drag((), |_, _, _, cx| cx.new(|_| Empty))
                .on_drag_move(|_: &DragMoveEvent<()>, _, _| {})
                .on_mouse_up(MouseButton::Left, move |_, _, _| {
                    if fails.replace(false) {
                        panic!("the release failed");
                    }
                })
        }
    }

    let armed = Rc::new(Cell::new(false));
    let window: AnyWindowHandle = cx
        .add_window({
            let armed = armed.clone();
            |_, _| Source(armed)
        })
        .into();
    let send = |cx: &mut TestAppContext, input| {
        cx.update_window(window, |_, window, cx| {
            window.dispatch_event(input, cx);
            window.draw(cx).clear(cx);
        })
        .unwrap();
    };
    let at = |x: f32| point(px(x), px(10.));
    let up = || {
        PlatformInput::MouseUp(MouseUpEvent {
            button: MouseButton::Left,
            position: at(60.),
            modifiers: Modifiers::default(),
            click_count: 1,
        })
    };
    cx.update_window(window, |_, window, cx| window.draw(cx).clear(cx))
        .unwrap();
    send(
        cx,
        PlatformInput::MouseDown(MouseDownEvent {
            button: MouseButton::Left,
            position: at(10.),
            modifiers: Modifiers::default(),
            click_count: 1,
            first_mouse: false,
        }),
    );
    for x in [30., 60.] {
        send(
            cx,
            PlatformInput::MouseMove(MouseMoveEvent {
                position: at(x),
                pressed_button: Some(MouseButton::Left),
                modifiers: Modifiers::default(),
            }),
        );
    }
    let (dragging, hitbox) = cx
        .update_window(window, |_, window, cx| {
            let hitbox = window.rendered_frame.hitboxes[0].id;
            window.capture_pointer(hitbox);
            (cx.has_active_drag(), hitbox)
        })
        .unwrap();
    assert!(dragging);

    armed.set(true);
    fails(|| send(cx, up()));
    assert!(!armed.get(), "the release reached the listener");
    let (dragging, captured) = cx
        .update_window(window, |_, window, cx| {
            window.draw(cx).clear(cx);
            (cx.has_active_drag(), window.captured_hitbox())
        })
        .unwrap();
    assert!(!dragging, "the drag ended");
    assert_eq!(captured, None, "{hitbox:?} no longer holds the pointer");
}

#[crate::test]
fn a_window_draws_and_takes_input_after_a_draw_that_failed(cx: &mut TestAppContext) {
    for step in [Step::Render, Step::Prepaint, Step::Paint] {
        let mut page = Fixture::new(cx);
        page.window.update(page.cx, |_, _, cx| cx.notify()).unwrap();
        page.failing(step, |page| page.draw());
        assert!(page.draw_if_dirty(), "{step:?}: a frame is asked for");
        assert!(!page.draw_if_dirty(), "{step:?}: one is enough");
        page.assert_works();

        // Input before that frame finds the window in order as well.
        page.window.update(page.cx, |_, _, cx| cx.notify()).unwrap();
        page.failing(step, |page| page.draw());
        page.press();
        page.draw_if_dirty();
        page.assert_works();
    }
}

#[crate::test]
fn a_window_draws_and_takes_input_after_a_focus_listener_that_failed(cx: &mut TestAppContext) {
    let mut page = Fixture::new(cx);
    page.cx
        .update_window(page.window.into(), |_, window, _| window.active.set(true))
        .unwrap();
    page.window
        .update(page.cx, |page, window, cx| window.focus(&page.focus, cx))
        .unwrap();
    page.failing(Step::FocusListener, |page| page.draw());
    assert!(page.draw_if_dirty());
    page.assert_works();

    // The listener is still there: focus leaves and comes back.
    page.window
        .update(page.cx, |_, window, cx| window.blur(cx))
        .unwrap();
    page.draw_if_dirty();
    page.window
        .update(page.cx, |page, window, cx| {
            window.focus(&page.focus_handle(cx), cx)
        })
        .unwrap();
    page.failing(Step::FocusListener, |page| page.draw());
}

impl crate::Focusable for Page {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

#[crate::test]
fn a_draw_that_keeps_failing_is_not_asked_for_forever(cx: &mut TestAppContext) {
    let mut page = Fixture::new(cx);
    page.window.update(page.cx, |_, _, cx| cx.notify()).unwrap();
    page.failing(Step::Paint, |page| page.draw());
    page.failing(Step::Paint, |page| {
        page.draw_if_dirty();
    });
    assert!(!page.draw_if_dirty(), "a second failure waits for a change");
    page.window.update(page.cx, |_, _, cx| cx.notify()).unwrap();
    assert!(page.draw_if_dirty(), "which draws the window");
    page.assert_works();
}

#[crate::test]
fn a_second_borrow_that_fails_leaves_effects_flushing(cx: &mut TestAppContext) {
    let counter = cx.new(|_| 0usize);
    let seen = Rc::<Cell<usize>>::default();
    cx.update(|cx| {
        let seen = seen.clone();
        cx.observe(&counter, move |_, _| seen.set(seen.get() + 1))
            .detach();
    });
    fails(|| {
        counter.update(cx, |_, cx| {
            let counter = cx.entity();
            let app: &mut App = cx;
            let _second = app.as_mut(&counter);
        });
    });
    let before = seen.get();
    counter.update(cx, |_, cx| cx.notify());
    assert_eq!(seen.get(), before + 1);
}

struct Setting(usize);
impl Global for Setting {}

#[crate::test]
fn a_global_and_its_observers_outlive_an_update_that_failed(cx: &mut TestAppContext) {
    let seen = Rc::<Cell<usize>>::default();
    cx.update(|cx| {
        cx.set_global(Setting(1));
        let seen = seen.clone();
        cx.observe_global::<Setting>(move |_| seen.set(seen.get() + 1))
            .detach();
    });
    fails(|| {
        cx.update(|cx| {
            cx.update_global(|setting: &mut Setting, _| {
                setting.0 = 2;
                panic!("the update failed");
            })
        })
    });
    let before = seen.get();
    assert_eq!(cx.update(|cx| cx.global::<Setting>().0), 2);
    cx.update(|cx| cx.update_global(|setting: &mut Setting, _| setting.0 = 3));
    assert!(seen.get() > before);
}

#[crate::test]
fn every_observer_outlives_one_that_failed(cx: &mut TestAppContext) {
    let model = cx.new(|_| ());
    let (fails_once, seen) = (Rc::new(Cell::new(true)), Rc::<RefCell<Vec<u8>>>::default());
    cx.update(|cx| {
        for name in [1, 2, 3] {
            let (fails_once, seen) = (fails_once.clone(), seen.clone());
            cx.observe(&model, move |_, _| {
                if name == 2 && fails_once.replace(false) {
                    panic!("an observer failed");
                }
                seen.borrow_mut().push(name);
            })
            .detach();
        }
    });
    fails(|| model.update(cx, |_, cx| cx.notify()));
    seen.borrow_mut().clear();
    model.update(cx, |_, cx| cx.notify());
    assert_eq!(*seen.borrow(), [1, 2, 3]);
}

#[crate::test]
fn app_wide_actions_outlive_one_that_failed(cx: &mut TestAppContext) {
    let runs = Rc::<Cell<usize>>::default();
    cx.update(|cx| {
        let runs = runs.clone();
        cx.on_action(move |_: &Fail, _| {
            runs.set(runs.get() + 1);
            if runs.get() == 1 {
                panic!("the action failed");
            }
        });
    });
    fails(|| cx.update(|cx| cx.dispatch_action(&Fail)));
    cx.update(|cx| cx.dispatch_action(&Fail));
    assert_eq!(runs.get(), 2);
}

#[crate::test]
fn callbacks_after_one_that_failed_run_on_the_next_frame(cx: &mut TestAppContext) {
    let mut page = Fixture::new(cx);
    let ran = Rc::<Cell<bool>>::default();
    page.window
        .update(page.cx, |_, window, _| {
            window.on_next_frame(|_, _| panic!("a frame callback failed"));
            let ran = ran.clone();
            window.on_next_frame(move |_, _| ran.set(true));
        })
        .unwrap();
    let frame = |page: &mut Fixture| {
        let window = page.handle();
        page.cx
            .update_window(window, |_, window, cx| {
                let callbacks = window.next_frame_callbacks.take();
                crate::fast::unwind::run_frame_callbacks(callbacks, window, cx);
            })
            .unwrap();
    };
    fails(|| frame(&mut page));
    assert!(!ran.get());
    frame(&mut page);
    assert!(ran.get());
}
