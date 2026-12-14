// Included in the native-view fixture so it can keep its types private.
#[gpui::test]
fn native_focus_during_an_input_callback_retries_once(cx: &mut TestAppContext) {
    let handle = open_window(cx);
    handle.update(cx, |view, window, cx| window.focus(&view.other_focus, cx)).unwrap();
    // As in AppKit, draw only after the native callback gives the handler back.
    let platform = cx.test_window(handle.into());
    cx.app.borrow_mut().mode = crate::app::GpuiMode::Production;
    let frame = crate::RequestFrameOptions { require_presentation: true, ..Default::default() };
    platform.simulate_frame_request(frame);
    let input = handle.update(cx, |view, window, cx| {
        let input = window.platform_window.take_input_handler().unwrap();
        window.focus(&view.native_view.focus_handle(cx), cx);
        input
    }).unwrap();
    handle.update(cx, |view, window, _| {
        assert_eq!(view.unmark_count, 0);
        window.platform_window.set_input_handler(input);
    }).unwrap();
    platform.simulate_frame_request(frame);
    assert!(handle.update(cx, |_, window, _| window.invalidator.is_dirty()).unwrap());
    platform.simulate_frame_request(frame);
    assert_eq!(handle.update(cx, |view, _, _| view.unmark_count).unwrap(), 1);
}

#[gpui::test]
fn returning_to_the_input_before_effects_keeps_its_mark(cx: &mut TestAppContext) {
    let handle = open_window(cx);
    handle.update(cx, |view, window, cx| window.focus(&view.other_focus, cx)).unwrap();
    cx.run_until_parked();
    handle.update(cx, |view, window, cx| {
        window.focus(&view.native_view.focus_handle(cx), cx);
        window.focus(&view.other_focus, cx);
    }).unwrap();
    cx.run_until_parked();
    assert_eq!(handle.update(cx, |view, _, _| view.unmark_count).unwrap(), 0);
}
