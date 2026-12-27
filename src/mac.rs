// macOS only: files opened in Finder, and a key the app's own menu takes.

use eframe::egui;
use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};
use objc2::{MainThreadMarker, ffi, sel};
use objc2_app_kit::NSApplication;
use objc2_foundation::{NSArray, NSString, NSURL};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

// Files Finder asked to open that the window has not taken yet, and the window to wake for them.
static OPENED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
// Quitting has to wait: something typed is not on the server yet. And somebody wanted to quit.
static WAIT: AtomicBool = AtomicBool::new(false);
static QUIT: AtomicBool = AtomicBool::new(false);
static WINDOW: OnceLock<egui::Context> = OnceLock::new();

// What eframe::run_native does, with `receive_files` between making the event loop and running it: a
// file that started MPSDE is handed over before there is a window.
pub fn run(name: &str, options: eframe::NativeOptions, create: eframe::AppCreator) -> eframe::Result {
    let events = winit::event_loop::EventLoop::<eframe::UserEvent>::with_user_event().build()?;
    receive_files();
    let made = Rc::new(std::cell::Cell::new(false));
    let m = made.clone();
    let mut app = eframe::create_native(name, options, Box::new(move |cc| {
        m.set(true);
        create(cc)
    }), &events);
    events.run_app(&mut app)?;
    // eframe keeps the reason to itself here
    if made.get() { Ok(()) } else { Err(eframe::Error::AppCreation("the window could not be opened".into())) }
}

// Finder does not start an app with the file as an argument, it sends application:openURLs: to the
// app's delegate. That is winit's, which has no such method: add it. Without that class (another
// winit) MPSDE works as before, only not for files from Finder.
fn receive_files() {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let Some(class) = AnyClass::get(c"WinitApplicationDelegate") else { return };
    type OpenUrls = extern "C-unwind" fn(&AnyObject, Sel, &NSApplication, &NSArray<NSURL>);
    // SAFETY: the function has the arguments the types say (nothing back; self, the selector and two
    // objects), which are those of application:openURLs:. A method that is there already stays.
    let added = unsafe {
        let method = std::mem::transmute::<OpenUrls, Imp>(open_urls);
        ffi::class_addMethod(std::ptr::from_ref(class).cast_mut(), sel!(application:openURLs:), method, c"v@:@@".as_ptr())
    };
    // Cmd+Q and Quit in the Dock end the app without a word to the window, except for this question
    type MayEnd = extern "C-unwind" fn(&AnyObject, Sel, &NSApplication) -> usize;
    // SAFETY: as above; applicationShouldTerminate: gives back an NSUInteger.
    let asks = unsafe {
        let method = std::mem::transmute::<MayEnd, Imp>(may_end);
        ffi::class_addMethod(std::ptr::from_ref(class).cast_mut(), sel!(applicationShouldTerminate:), method, c"Q@:@".as_ptr())
    };
    if !added.as_bool() && !asks.as_bool() {
        return;
    }
    // NSApplication asks a delegate only once what it can do: when it is set
    let app = NSApplication::sharedApplication(mtm);
    if let Some(d) = app.delegate() {
        app.setDelegate(None);
        app.setDelegate(Some(&d));
    }
}

extern "C-unwind" fn open_urls(_: &AnyObject, _: Sel, _: &NSApplication, urls: &NSArray<NSURL>) {
    let files = urls.iter().filter(|u| u.isFileURL()).filter_map(|u| u.path()).map(|p| PathBuf::from(p.to_string()));
    OPENED.lock().unwrap_or_else(|e| e.into_inner()).extend(files);
    if let Some(w) = WINDOW.get() {
        w.request_repaint();
    }
}

extern "C-unwind" fn may_end(_: &AnyObject, _: Sel, _: &NSApplication) -> usize {
    const CANCEL: usize = 0;
    const NOW: usize = 1;
    if !WAIT.load(Ordering::Relaxed) {
        return NOW;
    }
    QUIT.store(true, Ordering::Relaxed);
    if let Some(w) = WINDOW.get() {
        w.request_repaint();
    }
    CANCEL
}

// False: the window wants to be asked first, with `quit_asked`.
pub fn may_quit(yes: bool) {
    WAIT.store(!yes, Ordering::Relaxed);
}

pub fn quit_asked() -> bool {
    QUIT.swap(false, Ordering::Relaxed)
}

// The window is there: wake it for files from now on.
pub fn wake(ctx: &egui::Context) {
    let _ = WINDOW.set(ctx.clone());
}

pub fn opened_files() -> Vec<PathBuf> {
    std::mem::take(&mut *OPENED.lock().unwrap_or_else(|e| e.into_inner()))
}

// Cmd+H is Hide in every app's own menu, and the menu gets the keys first. MPSDE uses it for Replace,
// so Hide stays in the menu but without its key.
pub fn free_cmd_h() {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let Some(menu) = NSApplication::sharedApplication(mtm).mainMenu().and_then(|m| m.itemAtIndex(0)).and_then(|i| i.submenu()) else { return };
    // Hide comes first; Hide Others has the same letter with Option and keeps it
    let hide = (0..menu.numberOfItems()).filter_map(|i| menu.itemAtIndex(i)).find(|i| i.keyEquivalent().to_string() == "h");
    if let Some(hide) = hide {
        hide.setKeyEquivalent(&NSString::from_str(""));
    }
}
