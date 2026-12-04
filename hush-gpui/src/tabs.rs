//! Tabs are macOS window tabs: each tab is a window, and windows sharing
//! `TABBING_ID` are grouped by macOS, with macOS's own tab bar. Dragging tabs to
//! reorder them, out into windows of their own and into other windows is all
//! macOS's doing.
//!
//! gpui hides that tab bar, because Zed draws its own; `use_native_tabs` brings
//! it back. It sits under the title bar, over the window's content, so the
//! workspace leaves room for it (see `NativeWindow::title_bar_heights`).

use std::cell::RefCell;
use std::panic::AssertUnwindSafe;

use gpui::Window;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};
use objc2::{msg_send, sel, MainThreadMarker, Message};
use objc2_app_kit::{
    NSApplication, NSEvent, NSView, NSWindow, NSWindowOrderingMode, NSWindowStyleMask,
};
use objc2_foundation::{NSRect, NSSize};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

/// Windows with this identifier can share a tab bar.
pub const TABBING_ID: &str = "dev.hush.terminal.tabs";

/// What the tab bar's new tab button does, given the window it was clicked in.
type NewTab = Box<dyn Fn(NativeWindow)>;

thread_local! {
    static NEW_TAB: RefCell<Option<NewTab>> = RefCell::default();
}

/// Shows macOS's tab bar in Hush's windows, its new tab button calling `new_tab`
/// with the window it was clicked in. Call once, before the first window opens.
pub fn use_native_tabs(new_tab: impl Fn(NativeWindow) + 'static) {
    NEW_TAB.with(|cell| *cell.borrow_mut() = Some(Box::new(new_tab)));
    let (Some(gpui_window), Some(ns_window)) =
        (AnyClass::get(c"GPUIWindow"), AnyClass::get(c"NSWindow"))
    else {
        return;
    };
    let gpui_window = gpui_window as *const AnyClass as *mut AnyClass;

    // gpui's window class hides the tab bar when AppKit adds it to the title bar;
    // AppKit's own method doesn't.
    let add_accessory = sel!(addTitlebarAccessoryViewController:);
    if let Some(method) = ns_window.instance_method(add_accessory) {
        // SAFETY: the superclass's implementation of the same method.
        unsafe {
            objc2::ffi::class_replaceMethod(
                gpui_window,
                add_accessory,
                method.implementation(),
                c"v@:@".as_ptr(),
            );
        }
    }

    // The tab bar has a new tab button when a window answers newWindowForTab:.
    extern "C-unwind" fn new_window_for_tab(window: &NSWindow, _: Sel, _: *mut AnyObject) {
        NEW_TAB.with(|cell| {
            if let Some(new_tab) = &*cell.borrow() {
                new_tab(NativeWindow(window.retain()));
            }
        });
    }
    let new_window_for_tab: extern "C-unwind" fn(&NSWindow, Sel, *mut AnyObject) =
        new_window_for_tab;
    // SAFETY: the type encoding matches the signature: no result, self, _cmd, sender.
    unsafe {
        let imp: Imp = std::mem::transmute(new_window_for_tab);
        objc2::ffi::class_addMethod(gpui_window, sel!(newWindowForTab:), imp, c"v@:@".as_ptr());
    }
}

pub fn ns_view(window: &Window) -> Option<&NSView> {
    let RawWindowHandle::AppKit(handle) = HasWindowHandle::window_handle(window).ok()?.as_raw()
    else {
        return None;
    };
    // SAFETY: gpui hands out its window's NSView, which lives as long as the window.
    Some(unsafe { handle.ns_view.cast::<NSView>().as_ref() })
}

/// Runs an AppKit call that changes tab groups. AppKit raises an Objective-C
/// exception when it refuses one, which would otherwise unwind through gpui and
/// end the app; this logs it and carries on.
fn appkit(what: &str, call: impl FnOnce()) {
    if let Err(exception) = objc2::exception::catch(AssertUnwindSafe(call)) {
        eprintln!("hush: {what} failed: {exception:?}");
    }
}

/// Whether the left mouse button is down, wherever the pointer is.
pub fn left_button_down() -> bool {
    NSEvent::pressedMouseButtons() & 1 == 1
}

/// The AppKit window behind a gpui window: one tab.
#[derive(Clone, PartialEq)]
pub struct NativeWindow(Retained<NSWindow>);

impl NativeWindow {
    pub fn of(window: &Window) -> Option<Self> {
        ns_view(window)?.window().map(Self)
    }

    fn is_hush(&self) -> bool {
        self.0.tabbingIdentifier().to_string() == TABBING_ID
    }

    /// How many tabs the window's tab bar has.
    pub fn tab_count(&self) -> usize {
        self.0.tabbedWindows().map_or(1, |tabs| tabs.count())
    }

    pub fn size(&self) -> NSSize {
        self.0.frame().size
    }

    /// The frontmost other Hush window whose title bar or tab bar is under the
    /// pointer. None when something else is in front of them there.
    pub fn other_title_bar_under_pointer(&self) -> Option<Self> {
        let point = NSEvent::mouseLocation();
        let app = NSApplication::sharedApplication(MainThreadMarker::new()?);
        for window in app.orderedWindows() {
            let frame = window.frame();
            let inside = point.x >= frame.origin.x
                && point.x <= frame.origin.x + frame.size.width
                && point.y >= frame.origin.y
                && point.y <= frame.origin.y + frame.size.height;
            let window = Self(window);
            if !inside || !window.0.isVisible() || window.same_group(self) {
                continue;
            }
            let (title_bar, tab_bar) = window.title_bar_heights();
            let top = frame.origin.y + frame.size.height;
            let in_title_bar = point.y >= top - f64::from(title_bar + tab_bar);
            return (window.is_hush() && in_title_bar).then_some(window);
        }
        None
    }

    fn same_group(&self, other: &Self) -> bool {
        self.0 == other.0
            || (self.0.tabGroup().is_some() && self.0.tabGroup() == other.0.tabGroup())
    }

    /// Adds `tab` after this window's selected tab, unless it is in this group already
    /// (macOS does that itself when the user prefers tabs in System Settings).
    pub fn add_tab(&self, tab: &Self) {
        if !self.same_group(tab) {
            appkit("adding a tab", || {
                self.0
                    .addTabbedWindow_ordered(&tab.0, NSWindowOrderingMode::Above)
            });
        }
    }

    /// Draws the window's first frame now, so it never shows up empty. Must not run
    /// inside a gpui update: gpui draws from this call and updates the app itself.
    pub fn draw_now(&self) {
        let Some(view) = self.0.contentView().and_then(|content| {
            content
                .subviews()
                .iter()
                .find(|view| view.class().name().to_str() == Ok("GPUIView"))
        }) else {
            return;
        };
        // SAFETY: gpui's view draws its layer synchronously in displayLayer:.
        unsafe {
            let layer: *mut AnyObject = msg_send![&*view, layer];
            let _: () = msg_send![&*view, displayLayer: layer];
        }
    }

    pub fn activate(&self) {
        appkit("showing a tab", || self.0.makeKeyAndOrderFront(None));
    }

    /// How tall the title bar is, and the tab bar under it (0 when it is hidden).
    /// Both lie over the top of the window's content.
    pub fn title_bar_heights(&self) -> (f32, f32) {
        let covered = self.0.frame().size.height - self.0.contentLayoutRect().size.height;
        let Some(mtm) = MainThreadMarker::new() else {
            return (covered as f32, 0.);
        };
        let title_bar = NSWindow::frameRectForContentRect_styleMask(
            NSRect::ZERO,
            NSWindowStyleMask::Titled,
            mtm,
        )
        .size
        .height
        .min(covered);
        (title_bar as f32, (covered - title_bar) as f32)
    }
}
