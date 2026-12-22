//! Which key types a character on the keyboard layout in use now.
//!
//! Every other way to ask goes stale in a program whose main thread runs no
//! event loop: the system's "current layout", and the text of a key event, stay
//! at the layout of the first question. After a switch to a French keyboard,
//! cmd+a would then go out as cmd+q. The user's saved setting is always current.

use std::ffi::c_void;
use std::ptr::NonNull;

use objc2_core_foundation::{
    CFArray, CFData, CFDictionary, CFPreferencesAppSynchronize, CFPreferencesCopyAppValue, CFRetained, CFString, CFType,
};

use super::keys::CHARACTER_CODES;

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C-unwind" {
    static kTISPropertyUnicodeKeyLayoutData: &'static CFString;
    static kTISPropertyInputSourceID: &'static CFString;
    fn TISCreateInputSourceList(matching: &CFDictionary, installed: u8) -> Option<NonNull<CFArray>>;
    fn TISCopyCurrentKeyboardLayoutInputSource() -> Option<NonNull<CFType>>;
    fn TISGetInputSourceProperty(source: &CFType, key: &CFString) -> Option<NonNull<CFData>>;
    fn LMGetKbdType() -> u8;
    fn UCKeyTranslate(
        layout: *const c_void,
        code: u16,
        action: u16,
        modifiers: u32,
        keyboard: u32,
        options: u32,
        dead_keys: &mut u32,
        size: usize,
        written: &mut usize,
        text: *mut u16,
    ) -> i32;
}

const KEY_DOWN: u16 = 0;
/// An accent key gives its accent instead of waiting for a letter.
const NO_DEAD_KEYS: u32 = 1;
const PLAIN: u32 = 0;
const WITH_CMD: u32 = 1;

pub struct Layout {
    data: CFRetained<CFData>,
    keyboard: u32,
}

impl Layout {
    pub fn current() -> Option<Self> {
        let app = CFString::from_static_str("com.apple.HIToolbox");
        CFPreferencesAppSynchronize(&app);
        let id = CFPreferencesCopyAppValue(
            &CFString::from_static_str("AppleCurrentKeyboardLayoutInputSourceID"),
            &app,
        );
        // SAFETY: the declared types are the system's. A list or source it makes
        // is owned by the caller; the property belongs to the source and is
        // retained before the source goes. The keys are constants that are there
        // once Carbon is loaded.
        unsafe {
            let source = match id {
                Some(id) => {
                    let wanted = CFDictionary::<CFString, CFType>::from_slices(&[kTISPropertyInputSourceID], &[&*id]);
                    let found = CFRetained::from_raw(TISCreateInputSourceList(wanted.as_opaque(), 1)?);
                    CFRetained::cast_unchecked::<CFArray<CFType>>(found).get(0)?
                }
                // Nobody ever switched, so there is no older answer to get.
                None => CFRetained::from_raw(TISCopyCurrentKeyboardLayoutInputSource()?),
            };
            let data = TISGetInputSourceProperty(&source, kTISPropertyUnicodeKeyLayoutData)?;
            Some(Layout {
                data: CFRetained::retain(data),
                keyboard: LMGetKbdType().into(),
            })
        }
    }

    /// The key that types `c`. Some layouts change their letters while cmd is
    /// held, and one without Latin letters has them only there; shortcuts are
    /// named by those.
    pub fn code(&self, c: char, cmd: bool) -> Option<u16> {
        let order = if cmd { [WITH_CMD, PLAIN] } else { [PLAIN, WITH_CMD] };
        order
            .into_iter()
            .find_map(|with| CHARACTER_CODES.clone().find(|code| self.types(*code, with) == Some(c)))
    }

    fn types(&self, code: u16, modifiers: u32) -> Option<char> {
        let (mut text, mut written, mut dead) = ([0u16; 4], 0, 0);
        // SAFETY: the data is a key layout for as long as `self` holds it, and
        // `text` is writable for the size given.
        let status = unsafe {
            UCKeyTranslate(
                self.data.byte_ptr().cast(),
                code,
                KEY_DOWN,
                modifiers,
                self.keyboard,
                NO_DEAD_KEYS,
                &mut dead,
                text.len(),
                &mut written,
                text.as_mut_ptr(),
            )
        };
        let mut chars = char::decode_utf16(text.into_iter().take(written));
        match (status, chars.next(), chars.next()) {
            (0, Some(Ok(c)), None) => Some(c),
            _ => None,
        }
    }
}
