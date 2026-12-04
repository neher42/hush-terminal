//! macOS's own tooltips, for the title bar. gpui opens its tooltips under the
//! pointer, which in the title bar is where macOS's tab bar lies over gpui's view
//! and hides them. AppKit draws its tooltips in a window of their own.

use std::cell::RefCell;
use std::collections::HashMap;

use gpui::{canvas, prelude::*, Bounds, Pixels, Window};
use objc2::rc::Retained;
use objc2_app_kit::NSToolTipTag;
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};

use crate::tabs::ns_view;

struct Tip {
    rect: NSRect,
    tag: NSToolTipTag,
    /// AppKit asks it for the text, and doesn't keep it.
    _text: Retained<NSString>,
    /// Whether this frame drew it.
    drawn: bool,
}

thread_local! {
    /// Each view's tooltips, by their text.
    static TIPS: RefCell<HashMap<usize, HashMap<&'static str, Tip>>> = RefCell::default();
}

/// Call before drawing a window's tooltips: removes those the last frame didn't draw.
pub fn begin_frame(window: &Window) {
    let Some(view) = ns_view(window) else {
        return;
    };
    TIPS.with(|tips| {
        let mut tips = tips.borrow_mut();
        let tips = tips.entry(view as *const _ as usize).or_default();
        tips.retain(|_, tip| {
            if !tip.drawn {
                view.removeToolTip(tip.tag);
            }
            std::mem::take(&mut tip.drawn)
        });
    });
}

/// Fills its parent, which must be `relative()`, and gives it the tooltip `text`.
pub fn native_tooltip(text: &'static str) -> impl IntoElement {
    canvas(
        move |bounds, window, _| show(window, bounds, text),
        |_, _, _, _| {},
    )
    .absolute()
    .inset_0()
}

fn show(window: &Window, bounds: Bounds<Pixels>, text: &'static str) {
    let Some(view) = ns_view(window) else {
        return;
    };
    // The view counts y up from the bottom.
    let rect = NSRect::new(
        NSPoint::new(
            bounds.origin.x.to_f64(),
            view.bounds().size.height - bounds.bottom().to_f64(),
        ),
        NSSize::new(bounds.size.width.to_f64(), bounds.size.height.to_f64()),
    );
    TIPS.with(|tips| {
        let mut tips = tips.borrow_mut();
        let tips = tips.entry(view as *const _ as usize).or_default();
        if let Some(tip) = tips.get_mut(text) {
            tip.drawn = true;
            if tip.rect == rect {
                // Left alone, so redrawing doesn't start the tooltip's delay over.
                return;
            }
            view.removeToolTip(tip.tag);
        }
        let owner = NSString::from_str(text);
        // SAFETY: AppKit shows a string owner's description, the string itself.
        let tag = unsafe { view.addToolTipRect_owner_userData(rect, &owner, std::ptr::null_mut()) };
        tips.insert(
            text,
            Tip {
                rect,
                tag,
                _text: owner,
                drawn: true,
            },
        );
    });
}
