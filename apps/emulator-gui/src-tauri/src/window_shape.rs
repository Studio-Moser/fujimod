//! Measure the monitor for Actual size. AppKit owns window sizing.
use objc2::msg_send;
use objc2::runtime::{AnyClass, AnyObject};
use objc2_foundation::{NSRect, NSSize};

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    /// A display's physical size in millimetres, or zero when unknown.
    fn CGDisplayScreenSize(display: u32) -> NSSize;
}

/// Points per inch on the screen showing `ns_window`, from the screen's
/// width in points and its physical width.
pub fn points_per_inch(ns_window: *mut std::ffi::c_void) -> Option<f64> {
    let window = unsafe { ns_window.cast::<AnyObject>().as_ref() }?;
    let screen: *mut AnyObject = unsafe { msg_send![window, screen] };
    let screen = unsafe { screen.as_ref() }?;
    let frame: NSRect = unsafe { msg_send![screen, frame] };
    let description: *mut AnyObject = unsafe { msg_send![screen, deviceDescription] };
    let description = unsafe { description.as_ref() }?;
    let string = AnyClass::get(c"NSString")?;
    let key: *mut AnyObject =
        unsafe { msg_send![string, stringWithUTF8String: c"NSScreenNumber".as_ptr()] };
    let number: *mut AnyObject = unsafe { msg_send![description, objectForKey: key] };
    let number = unsafe { number.as_ref() }?;
    let display: u32 = unsafe { msg_send![number, unsignedIntValue] };
    let millimetres = unsafe { CGDisplayScreenSize(display) };
    (millimetres.width > 0.0 && frame.size.width > 0.0)
        .then(|| frame.size.width / (millimetres.width / 25.4))
}
