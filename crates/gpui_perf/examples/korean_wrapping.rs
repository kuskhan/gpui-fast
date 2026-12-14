//! Compare Korean word wrapping at two widths. Pass a PNG path for an offscreen capture.
//! Run with `--features gpui_platform_fast/test-support` for the macOS capture backend.
extern crate gpui_fast as gpui;
extern crate gpui_platform_fast as gpui_platform;

use gpui::{
    App, Bounds, Context, Window, WindowBounds, WindowOptions, div, prelude::*,
    px, rgb, size,
};

struct Example;

impl Render for Example {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        // Use the same paper and ink as the rotated_text example.
        div().size_full().bg(rgb(0xffffff)).text_color(rgb(0x202020))
            .flex().flex_col().justify_center().px_6().gap_4()
            .children([216., 316.].map(|width| {
                div().w(px(width)).text_size(px(24.)).line_height(px(34.))
                    .child("한국어 문서를 편집합니다. 다음 단어를 확인하세요.")
            }))
    }
}

fn main() {
    let output = std::env::args_os().nth(1);
    gpui_platform::application().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(460.), px(290.)), cx);
        let opening = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                focus: false,
                show: output.is_none(),
                ..Default::default()
            },
            |_, cx| cx.new(|_| Example),
        );
        cx.spawn(async move |cx| {
            let handle = opening.await.expect("open example");
            if let Some(path) = output {
                handle.update(cx, |_, window, cx| {
                    window.draw(cx).clear(cx);
                    window.render_to_image().expect("render example").save(path).expect("save PNG");
                }).expect("capture window");
                cx.update(|cx| cx.quit());
            }
        }).detach();
    });
}
