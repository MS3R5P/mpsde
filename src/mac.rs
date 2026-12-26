// macOS only: Cmd+H is Hide in every app's own menu, and the menu gets the keys first. MPSDE uses
// it for Replace, so Hide stays in the menu but without its key.

use objc2::MainThreadMarker;
use objc2_app_kit::NSApplication;
use objc2_foundation::NSString;

pub fn free_cmd_h() {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let Some(menu) = NSApplication::sharedApplication(mtm).mainMenu().and_then(|m| m.itemAtIndex(0)).and_then(|i| i.submenu()) else { return };
    // Hide comes first; Hide Others has the same letter with Option and keeps it
    let hide = (0..menu.numberOfItems()).filter_map(|i| menu.itemAtIndex(i)).find(|i| i.keyEquivalent().to_string() == "h");
    if let Some(hide) = hide {
        hide.setKeyEquivalent(&NSString::from_str(""));
    }
}
