// Included in the native-view fixture alongside its private input handler.
fn fast_option_mark(view: &TestView) -> Option<Range<usize>> {
    (view.fast_option_mark && view.unmark_count == 0).then_some(0..1)
}

#[cfg(target_os = "macos")]
actions!(option_tests, [Forward]);

#[cfg(target_os = "macos")]
#[gpui::test]
fn option_shortcuts_commit_only_for_available_actions(cx: &mut TestAppContext) {
    use crate::PlatformInput;
    use std::cell::Cell;
    let forwards = Rc::new(Cell::new(0));
    cx.update(|cx| {
        let count = forwards.clone();
        cx.on_action(move |_: &Forward, cx| {
            count.set(count.get() + 1);
            cx.propagate();
        });
        cx.bind_keys([
            KeyBinding::new("alt-m", Ordinary, None),
            KeyBinding::new("alt-n", Forward, None),
            KeyBinding::new("alt-p a", Ordinary, None),
        ]);
    });
    let handle = open_window(cx);
    handle.update(cx, |view, window, cx| window.focus(&view.other_focus, cx)).unwrap();
    cx.run_until_parked();

    for (key, commits, propagate) in [("alt-k", 0, true), ("alt-p", 0, true), ("alt-m", 1, false), ("alt-n", 1, true)] {
        handle.update(cx, |view, _, _| {
            view.fast_option_mark = true;
            view.actions.clear();
            view.unmark_count = 0;
        }).unwrap();
        let mut keystroke = Keystroke::parse(key).unwrap();
        keystroke.key_char = Some(key[4..].into());
        let event = PlatformInput::KeyDown(KeyDownEvent { keystroke, is_held: false, prefer_character_input: false });
        let any: crate::AnyWindowHandle = handle.into();
        let result = any.update(cx, |_, window, cx| crate::fast::option_shortcut::dispatch(window, event, cx)).unwrap();
        assert_eq!(result.propagate, propagate, "{key}");
        handle.update(cx, |view, _, _| {
            assert_eq!(view.unmark_count, commits, "{key}");
            assert_eq!(view.actions.len(), usize::from(key == "alt-m"), "{key}");
        }).unwrap();
    }
    assert_eq!(forwards.get(), 1);
}
