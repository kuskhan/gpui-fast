//! Files from the browser. A browser has no paths, only `File`s: the
//! app sets a sink ([`set_file_sink`]) that puts their bytes where its own
//! file system has them and answers with their paths. With one set,
//! `prompt_for_paths` opens the browser's picker (`<input type=file>`) and
//! files dropped on the canvas arrive as a `FileDrop` of those paths.
//!
//! Also the clipboard as the app last saw it: a browser hands it over only
//! inside a `paste` event, so `read_from_clipboard` answers with what the
//! last paste brought (or the app last copied); see events.rs `register_paste`.

use anyhow::Result;
use futures::channel::oneshot;
use gpui::{ClipboardItem, PathPromptOptions};
use std::{cell::RefCell, path::PathBuf, rc::Rc};
use wasm_bindgen::prelude::*;

type Sink = Box<dyn Fn(Vec<(String, Vec<u8>)>) -> Vec<PathBuf>>;
type SaveSink = Box<dyn Fn(Option<&str>) -> Option<PathBuf>>;

thread_local! {
    static SINK: RefCell<Option<Sink>> = const { RefCell::new(None) };
    static SAVE: RefCell<Option<SaveSink>> = const { RefCell::new(None) };
    static CLIPBOARD: RefCell<Option<(ClipboardItem, bool)>> = const { RefCell::new(None) };
}

/// Where files from the browser go: given each file's name and bytes, the
/// paths they can be read at.
pub fn set_file_sink(sink: impl Fn(Vec<(String, Vec<u8>)>) -> Vec<PathBuf> + 'static) {
    SINK.with(|s| *s.borrow_mut() = Some(Box::new(sink)));
}

/// Where `prompt_for_new_path` saves: given the suggested name, a path the app
/// writes to, which the sink hands to the browser (a download) once written.
pub fn set_save_sink(sink: impl Fn(Option<&str>) -> Option<PathBuf> + 'static) {
    SAVE.with(|s| *s.borrow_mut() = Some(Box::new(sink)));
}

pub(crate) fn save_path(name: Option<&str>) -> Result<Option<PathBuf>> {
    SAVE.with(|s| s.borrow().as_ref().map(|f| f(name))).ok_or_else(|| anyhow::anyhow!("saving isn't supported on the web"))
}

pub(crate) fn has_sink() -> bool {
    SINK.with(|s| s.borrow().is_some())
}

fn sink(files: Vec<(String, Vec<u8>)>) -> Vec<PathBuf> {
    SINK.with(|s| s.borrow().as_ref().map(|f| f(files)).unwrap_or_default())
}

pub(crate) fn clipboard() -> Option<ClipboardItem> {
    CLIPBOARD.with(|c| c.borrow().as_ref().map(|(item, _)| item.clone()))
}

/// What the app copies (`pasted` false) or a paste brought.
pub(crate) fn set_clipboard(item: ClipboardItem, pasted: bool) {
    CLIPBOARD.with(|c| *c.borrow_mut() = Some((item, pasted)));
}

/// A paste brought nothing: what an earlier paste brought is not read again (the app's own
/// copy is, when the browser didn't take it). With `all`, it brought something this can't
/// read, and the app's own copy goes too.
pub(crate) fn forget_clipboard(all: bool) {
    CLIPBOARD.with(|c| { let mut c = c.borrow_mut(); if all || c.as_ref().is_some_and(|(_, pasted)| *pasted) { *c = None; } });
}

/// The files' names and bytes, then their paths from the sink.
pub(crate) async fn take(files: web_sys::FileList) -> Vec<PathBuf> {
    take_files((0..files.length()).filter_map(|i| files.get(i)).collect()).await
}

/// `take` of files held one by one (a paste's, collected inside its event).
pub(crate) async fn take_files(files: Vec<web_sys::File>) -> Vec<PathBuf> {
    let mut read = Vec::new();
    for file in files {
        match crate::platform::read_blob_bytes(&file).await {
            Ok(bytes) => read.push((file.name(), bytes)),
            Err(e) => log::error!("failed to read {}: {}", file.name(), crate::platform::js_error_message(&e)),
        }
    }
    if read.is_empty() { Vec::new() } else { sink(read) }
}

/// The browser's file picker for `prompt_for_paths`: the files picked, or
/// `None` when it is dismissed. Folders can't be picked as paths.
pub(crate) fn pick(options: PathPromptOptions, tx: oneshot::Sender<Result<Option<Vec<PathBuf>>>>) {
    if !options.files || !has_sink() {
        tx.send(Err(anyhow::anyhow!("this picker is not supported on the web"))).ok();
        return;
    }
    let input = (|| -> Option<web_sys::HtmlInputElement> {
        let doc = web_sys::window()?.document()?;
        let input: web_sys::HtmlInputElement = doc.create_element("input").ok()?.dyn_into().ok()?;
        input.set_type("file");
        input.set_multiple(options.multiple);
        if let Some(ext) = options.extensions.as_ref().filter(|e| !e.is_empty()) {
            input.set_accept(&ext.iter().map(|e| format!(".{e}")).collect::<Vec<_>>().join(","));
        }
        let _ = input.style().set_property("display", "none");
        doc.body()?.append_child(&input).ok()?;
        Some(input)
    })();
    let Some(input) = input else {
        tx.send(Err(anyhow::anyhow!("could not create the web file picker"))).ok();
        return;
    };
    let tx = Rc::new(RefCell::new(Some(tx)));
    let change = Closure::once_into_js({
        let (tx, input) = (tx.clone(), input.clone());
        move || {
            input.remove();
            let files = input.files();
            wasm_bindgen_futures::spawn_local(async move {
                let paths = match files {
                    Some(files) => take(files).await,
                    None => Vec::new(),
                };
                if let Some(tx) = tx.borrow_mut().take() { tx.send(Ok((!paths.is_empty()).then_some(paths))).ok(); }
            });
        }
    });
    let cancel = Closure::once_into_js({
        let (tx, input) = (tx, input.clone());
        move || {
            input.remove();
            if let Some(tx) = tx.borrow_mut().take() { tx.send(Ok(None)).ok(); }
        }
    });
    let _ = input.add_event_listener_with_callback("change", change.unchecked_ref());
    let _ = input.add_event_listener_with_callback("cancel", cancel.unchecked_ref());
    input.click();
}
