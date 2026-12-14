//! Move focus inside AppKit's setMarkedText callback. The last frame should
//! have no mark. Pass a directory to save the three frames on macOS with
//! --features gpui_platform_fast/test-support.
extern crate gpui_fast as gpui;
extern crate gpui_platform_fast as gpui_platform;

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("Native views require macOS.");
}

#[cfg(target_os = "macos")]
fn main() {
    mac::run();
}

#[cfg(target_os = "macos")]
mod mac {
    use cocoa::base::{id, nil};
    use cocoa::foundation::{NSRange, NSString};
    use gpui::{
        App, Bounds, Context, Entity, FocusHandle, Focusable, InputHandler, NativeView, Pixels, Point,
        UTF16Selection, Window, WindowBounds, WindowOptions, canvas, div, prelude::*, px, rgb, size,
    };
    use objc::{class, msg_send, sel, sel_impl};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use std::{ops::Range, ptr::NonNull, time::Duration};

    struct Example {
        focus: FocusHandle,
        target: NativeView,
        text: String,
        marked: bool,
    }

    impl Render for Example {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let focus = self.focus.clone();
            let input = Handler(cx.entity());
            let location = if focus.is_focused(window) { "Editor" } else { "Native view" };
            // Paper and ink from rotated_text.
            div().size_full().bg(rgb(0xffffff)).text_color(rgb(0x202020))
                .flex().flex_col().justify_center().px_6().gap_3()
                .child(format!("Focus   /   {location}"))
                .child(div().text_size(px(32.)).child(self.text.clone()))
                .child(if self.marked { "Marked text" } else { "No marked text" })
                .child(canvas(|_, _, _| {}, move |_, _, window, cx| {
                    window.handle_input(&focus, input, cx);
                }))
                .child(div().size(px(1.)).child(self.target.clone()))
        }
    }

    struct Handler(Entity<Example>);

    impl InputHandler for Handler {
        fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut App) -> Option<UTF16Selection> {
            None
        }

        fn marked_text_range(&mut self, _: &mut Window, cx: &mut App) -> Option<Range<usize>> {
            let view = self.0.read(cx);
            view.marked.then(|| 0..view.text.encode_utf16().count())
        }

        fn text_for_range(&mut self, _: Range<usize>, _: &mut Option<Range<usize>>, _: &mut Window, cx: &mut App) -> Option<String> {
            Some(self.0.read(cx).text.clone())
        }

        fn replace_text_in_range(&mut self, _: Option<Range<usize>>, text: &str, _: &mut Window, cx: &mut App) {
            self.0.update(cx, |view, cx| {
                view.text = text.to_owned();
                view.marked = false;
                cx.notify();
            });
        }

        fn replace_and_mark_text_in_range(&mut self, _: Option<Range<usize>>, text: &str, _: Option<Range<usize>>, window: &mut Window, cx: &mut App) {
            self.0.update(cx, |view, cx| {
                if view.marked {
                    window.focus(&view.target.focus_handle(cx), cx);
                }
                view.marked = true;
                view.text = text.to_owned();
                cx.notify();
            });
        }

        fn unmark_text(&mut self, _: &mut Window, cx: &mut App) {
            self.0.update(cx, |view, cx| {
                view.marked = false;
                cx.notify();
            });
        }

        fn bounds_for_range(&mut self, _: Range<usize>, _: &mut Window, _: &mut App) -> Option<Bounds<Pixels>> {
            None
        }

        fn character_index_for_point(&mut self, _: Point<Pixels>, _: &mut Window, _: &mut App) -> Option<usize> {
            None
        }
    }

    pub fn run() {
        let output = std::env::args_os().nth(1).map(std::path::PathBuf::from);
        gpui_platform::application().run(move |cx: &mut App| {
            let bounds = Bounds::centered(None, size(px(560.), px(200.)), cx);
            let opening = cx.open_window(WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                focus: false,
                show: output.is_none(),
                ..Default::default()
            }, |window, cx| cx.new(|cx| {
                let focus = cx.focus_handle();
                window.focus(&focus, cx);
                // SAFETY: a fresh unattached NSView, retained by NativeView.
                let target = unsafe {
                    let view: id = msg_send![class!(NSView), new];
                    let target = NativeView::new(NonNull::new(view.cast()).expect("view"), window, cx);
                    let _: () = msg_send![view, release];
                    target.expect("attach")
                };
                Example { focus, target, text: String::new(), marked: false }
            }));
            cx.spawn(async move |cx| {
                let handle: gpui::AnyWindowHandle = opening.await.expect("open example").into();
                for (index, text) in ["", "한  か", "한글  かな"].into_iter().enumerate() {
                    if index > 0 {
                        let view = handle.update(cx, |_, window, _| {
                            let raw = HasWindowHandle::window_handle(window).unwrap().as_raw();
                            let RawWindowHandle::AppKit(handle) = raw else { unreachable!() };
                            handle.ns_view.as_ptr() as id
                        }).expect("window");
                        // SAFETY: the window remains open on this thread throughout the call.
                        unsafe {
                            let string = NSString::alloc(nil).init_str(text);
                            let _: () = msg_send![view, setMarkedText:string
                                selectedRange:NSRange::new(text.encode_utf16().count() as _, 0)
                                replacementRange:NSRange::new(isize::MAX as _, 0)];
                            let _: () = msg_send![string, release];
                        }
                    }
                    cx.background_executor().timer(Duration::from_millis(800)).await;
                    if let Some(dir) = &output {
                        handle.update(cx, |_, window, cx| {
                            window.draw(cx).clear(cx);
                            // A handoff at the end of paint invalidates the frame just drawn.
                            window.draw(cx).clear(cx);
                            window.render_to_image().expect("render").save(dir.join(format!("{index}.png"))).expect("save");
                        }).expect("capture");
                    }
                }
                if output.is_some() { cx.update(|cx| cx.quit()); }
            }).detach();
        });
    }
}
