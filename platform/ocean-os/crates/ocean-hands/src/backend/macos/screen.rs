//! Frames with ScreenCaptureKit, displays and the window list.

use std::sync::mpsc::{SyncSender, sync_channel};
use std::time::Duration;

use block2::RcBlock;
use objc2::AnyThread;
use objc2::rc::Retained;
use objc2_core_foundation::{CFDictionary, CFNumber, CFRetained, CFString, CFType, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    CGBitmapInfo, CGDataProvider, CGDisplayBounds, CGDisplayCopyDisplayMode, CGDisplayMode, CGError,
    CGGetActiveDisplayList, CGImage, CGImageByteOrderInfo, CGRectMakeWithDictionaryRepresentation,
    CGWindowListCopyWindowInfo, CGWindowListOption, kCGWindowAlpha, kCGWindowBounds, kCGWindowLayer, kCGWindowNumber,
    kCGWindowOwnerName, kCGWindowOwnerPID,
};
use objc2_foundation::{NSArray, NSError};
use objc2_screen_capture_kit::{SCContentFilter, SCScreenshotManager, SCShareableContent, SCStreamConfiguration};

use super::proc::ProcProbe;
use super::windows::{self, Listed};
use crate::backend::pixels::{self, Canvas, PixelFormat, to_canvas, to_rgb};
use crate::core::backend::{Capture, Frame};
use crate::core::privacy::{CapturePlan, ProcessProbe, TargetBinding, WindowInfo};
use crate::core::types::DisplayInfo;

/// `kCVPixelFormatType_32BGRA`.
const BGRA: u32 = u32::from_be_bytes(*b"BGRA");
/// How long the capture service may take to answer.
const WAIT: Duration = Duration::from_secs(5);

pub struct MacCapture {
    target: Option<TargetBinding>,
}

impl MacCapture {
    pub fn new(target: Option<TargetBinding>) -> Self {
        MacCapture { target }
    }

    pub fn grab_canvas(&mut self, display: u32, plan: &CapturePlan) -> Result<(Canvas, Option<TargetBinding>), String> {
        let bounds = self.display_bounds(display).ok_or("unknown display")?;
        match (&plan.keep, self.target) {
            (None, _) => Ok((shoot(display, bounds, plan.region, None)?, None)),
            // One app: any failure means no frame, never the full screen.
            (Some(keep), Some(target)) => {
                let shot = shoot(display, bounds, plan.region, Some(target.pid))?;
                if ProcProbe.start_time(target.pid) != Some(target.start_time) {
                    return Err("the target app exited".into());
                }
                let (w, h) = (shot.width, shot.height);
                let mut canvas = Canvas::black(w, h);
                for rect in keep {
                    canvas.paste(&shot.rgb, w, h, 0, 0, to_canvas(*rect, plan.region, [w, h]));
                }
                Ok((canvas, Some(target)))
            }
            (Some(_), None) => Err("Private mode without a bound target".into()),
        }
    }
}

impl Capture for MacCapture {
    fn displays(&self) -> Vec<DisplayInfo> {
        display_ids()
            .into_iter()
            .map(|id| {
                let b = CGDisplayBounds(id);
                DisplayInfo {
                    id,
                    width_pt: b.size.width,
                    height_pt: b.size.height,
                    scale: scale(id),
                    origin: [b.origin.x, b.origin.y],
                }
            })
            .collect()
    }

    fn display_bounds(&self, display: u32) -> Option<[f64; 4]> {
        display_ids().contains(&display).then(|| rect(CGDisplayBounds(display)))
    }

    fn windows(&self) -> Vec<WindowInfo> {
        windows::owned(&window_list(), |pid| ProcProbe.start_time(pid))
    }

    fn frame_size(&self, display: u32, plan: &CapturePlan) -> Option<[u32; 2]> {
        Some(size(display, plan.region).map(|n| n as u32))
    }

    fn grab(&mut self, display: u32, plan: &CapturePlan) -> Result<Frame, String> {
        let (canvas, owner) = self.grab_canvas(display, plan)?;
        Ok(Frame {
            jpeg: canvas.jpeg(pixels::JPEG_QUALITY)?,
            width: canvas.width,
            height: canvas.height,
            owner,
        })
    }
}

fn rect(r: CGRect) -> [f64; 4] {
    [r.origin.x, r.origin.y, r.size.width, r.size.height]
}

fn display_ids() -> Vec<u32> {
    let mut ids = [0u32; 16];
    let mut n = 0;
    // SAFETY: `ids` holds as many entries as the call is told, and `n` is writable.
    let got = unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut n) };
    if got != CGError::Success {
        return Vec::new();
    }
    ids[..n as usize].to_vec()
}

/// Pixels per point.
fn scale(display: u32) -> f64 {
    let mode = CGDisplayCopyDisplayMode(display);
    let (px, pt) = (
        CGDisplayMode::pixel_width(mode.as_deref()),
        CGDisplayMode::width(mode.as_deref()),
    );
    if pt == 0 { 1.0 } else { px as f64 / pt as f64 }
}

/// The width and height of a picture of `region`.
fn size(display: u32, region: [f64; 4]) -> [usize; 2] {
    let scale = scale(display).min(pixels::MAX_FRAME_WIDTH as f64 / region[2]);
    [region[2], region[3]].map(|points| ((points * scale).round() as usize).max(1))
}

/// Every visible window, front to back.
pub fn window_list() -> Vec<Listed> {
    let options = CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements;
    let Some(list) = CGWindowListCopyWindowInfo(options, 0) else {
        return Vec::new();
    };
    // SAFETY: documented to hold one dictionary per window, with string keys.
    let list =
        unsafe { CFRetained::cast_unchecked::<objc2_core_foundation::CFArray<CFDictionary<CFString, CFType>>>(list) };
    list.iter().filter_map(|w| listed(&w)).collect()
}

fn listed(w: &CFDictionary<CFString, CFType>) -> Option<Listed> {
    let number = |key: &CFString| w.get(key)?.downcast_ref::<CFNumber>()?.as_i64();
    // SAFETY: constants the system sets before any code runs.
    let (num, pid, layer, alpha, bounds, name) = unsafe {
        (
            kCGWindowNumber,
            kCGWindowOwnerPID,
            kCGWindowLayer,
            kCGWindowAlpha,
            kCGWindowBounds,
            kCGWindowOwnerName,
        )
    };
    let alpha = w.get(alpha).and_then(|a| a.downcast_ref::<CFNumber>()?.as_f64());
    if alpha.is_some_and(|a| a <= 0.0) {
        return None;
    }
    let bounds = w.get(bounds)?;
    let mut r = CGRect::default();
    // SAFETY: `r` is writable; the call checks the dictionary itself.
    if !unsafe { CGRectMakeWithDictionaryRepresentation(bounds.downcast_ref::<CFDictionary>(), &mut r) } {
        return None;
    }
    Some(Listed {
        number: number(num)?,
        pid: number(pid)?.try_into().ok()?,
        app: w
            .get(name)
            .and_then(|n| Some(n.downcast_ref::<CFString>()?.to_string()))
            .unwrap_or_default(),
        layer: number(layer)?,
        rect: rect(r),
    })
}

/// A finished object on its way out of a completion handler's thread.
struct Handoff<T>(T);
// SAFETY: used only for `SCShareableContent` and `CGImage`, which do not change
// once made, and each is moved: the sending thread keeps no reference.
unsafe impl<T> Send for Handoff<T> {}

type Answer<T> = Result<Handoff<T>, String>;

fn reply<T>(tx: &SyncSender<Answer<T>>, got: Option<T>, error: *mut NSError) {
    // SAFETY: null, or a valid error for the length of the callback.
    let why = || match unsafe { error.as_ref() } {
        Some(e) => format!("screen capture: {}", e.localizedDescription()),
        None => "screen capture: no picture and no reason".into(),
    };
    let _ = tx.send(got.map(Handoff).ok_or_else(why));
}

fn content() -> Result<Retained<SCShareableContent>, String> {
    let (tx, rx) = sync_channel(1);
    let done = RcBlock::new(move |content: *mut SCShareableContent, error: *mut NSError| {
        // SAFETY: null, or a valid object for the length of the callback.
        reply(&tx, unsafe { Retained::retain(content) }, error);
    });
    // SAFETY: the block has the handler's signature and is copied by the callee.
    unsafe {
        SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(
            false, true, &done,
        );
    }
    Ok(rx.recv_timeout(WAIT).map_err(|_| "screen capture did not answer")??.0)
}

/// `region` (global points) of a display, or of only `app`'s windows on it.
fn shoot(display: u32, bounds: [f64; 4], region: [f64; 4], app: Option<u32>) -> Result<Canvas, String> {
    let [width, height] = size(display, region);
    let content = content()?;
    // SAFETY: every object below is valid, and the calls only read or set plain values.
    let (filter, config) = unsafe {
        let displays = content.displays();
        let on = displays
            .iter()
            .find(|d| d.displayID() == display)
            .ok_or("the display is gone")?;
        let filter = SCContentFilter::alloc();
        let filter = match app {
            None => SCContentFilter::initWithDisplay_excludingWindows(filter, &on, &NSArray::new()),
            Some(pid) => {
                let app = content
                    .applications()
                    .iter()
                    .find(|a| a.processID() as u32 == pid)
                    .ok_or("the target app has no window on the screen")?;
                SCContentFilter::initWithDisplay_includingApplications_exceptingWindows(
                    filter,
                    &on,
                    &NSArray::from_retained_slice(&[app]),
                    &NSArray::new(),
                )
            }
        };
        let config = SCStreamConfiguration::new();
        config.setWidth(width);
        config.setHeight(height);
        // In the display's own points.
        config.setSourceRect(CGRect::new(
            CGPoint::new(region[0] - bounds[0], region[1] - bounds[1]),
            CGSize::new(region[2], region[3]),
        ));
        config.setPixelFormat(BGRA);
        config.setShowsCursor(false);
        (filter, config)
    };
    let (tx, rx) = sync_channel(1);
    let done = RcBlock::new(move |image: *mut CGImage, error: *mut NSError| {
        let image = std::ptr::NonNull::new(image);
        // SAFETY: a valid image for the length of the callback.
        reply(&tx, image.map(|i| unsafe { CFRetained::retain(i) }), error);
    });
    // SAFETY: the block has the handler's signature and is copied by the callee.
    unsafe {
        SCScreenshotManager::captureImageWithFilter_configuration_completionHandler(&filter, &config, Some(&done));
    }
    let image = rx.recv_timeout(WAIT).map_err(|_| "screen capture did not answer")??.0;
    canvas(&image)
}

fn canvas(image: &CGImage) -> Result<Canvas, String> {
    let image = Some(image);
    let order = CGImage::bitmap_info(image).0 & CGBitmapInfo::ByteOrderInfoMask.0;
    if CGImage::bits_per_pixel(image) != 32 || order != CGImageByteOrderInfo::Order32Little.0 {
        return Err("screen capture: unexpected pixel layout".into());
    }
    let (width, height) = (CGImage::width(image) as u32, CGImage::height(image) as u32);
    let provider = CGImage::data_provider(image);
    let data = CGDataProvider::data(provider.as_deref()).ok_or("screen capture: no pixels")?;
    Ok(Canvas {
        width,
        height,
        rgb: to_rgb(
            &data.to_vec(),
            width,
            height,
            CGImage::bytes_per_row(image),
            PixelFormat::BGRX,
        )?,
    })
}
