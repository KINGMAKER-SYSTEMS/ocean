//! The window server's list, and which windows count as an app's.

use crate::core::privacy::{TargetBinding, WindowInfo};

/// `kCGNormalWindowLevel`: documents, dialogs and sheets.
pub const NORMAL_LAYER: i64 = 0;
/// `kCGStatusWindowLevel`: an app's icon in the menu bar.
const STATUS_LAYER: i64 = 25;
/// No menu bar is taller, in points.
const MENU_BAR: f64 = 50.0;

/// One visible window, front to back as the system lists them.
#[derive(Debug, Clone, PartialEq)]
pub struct Listed {
    pub number: i64,
    pub pid: u32,
    /// The app's name as the user sees it.
    pub app: String,
    pub layer: i64,
    /// `[x, y, w, h]` in global points, from the top left of the main display.
    pub rect: [f64; 4],
}

/// The windows a frame of one app may show. An app counts only while it has a
/// normal window: with a menu bar icon alone there is nothing to look at. The
/// icon itself is left out, or the frame would stretch up to the menu bar.
pub fn owned(list: &[Listed], start_time: impl Fn(u32) -> Option<u64>) -> Vec<WindowInfo> {
    let mut known: Vec<(u32, Option<u64>)> = Vec::new();
    list.iter()
        .filter(|w| !(w.layer == STATUS_LAYER && w.rect[3] <= MENU_BAR))
        .filter(|w| list.iter().any(|o| o.pid == w.pid && o.layer == NORMAL_LAYER))
        .filter_map(|w| {
            let start = match known.iter().find(|(pid, _)| *pid == w.pid) {
                Some((_, start)) => *start,
                None => {
                    let start = start_time(w.pid);
                    known.push((w.pid, start));
                    start
                }
            };
            Some(WindowInfo {
                owner: TargetBinding {
                    pid: w.pid,
                    start_time: start?,
                },
                rect: w.rect,
                on_screen: true,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(number: i64, pid: u32, layer: i64, rect: [f64; 4]) -> Listed {
        Listed {
            number,
            pid,
            app: format!("app {pid}"),
            layer,
            rect,
        }
    }

    #[test]
    fn an_app_is_its_windows_and_menus_but_not_its_menu_bar_icon() {
        let list = [
            window(1, 7, 101, [10.0, 40.0, 80.0, 90.0]),
            window(2, 7, 25, [900.0, 0.0, 30.0, 34.0]),
            window(3, 8, 25, [930.0, 0.0, 30.0, 34.0]),
            window(4, 8, 101, [900.0, 34.0, 200.0, 300.0]),
            window(5, 7, 0, [10.0, 40.0, 400.0, 300.0]),
            window(6, 9, 0, [0.0, 0.0, 50.0, 50.0]),
        ];
        // 9 exited while the list was read.
        let got = owned(&list, |pid| (pid != 9).then_some(pid as u64 * 10));
        let rects: Vec<_> = got.iter().map(|w| (w.owner.pid, w.owner.start_time, w.rect)).collect();
        assert_eq!(
            rects,
            [(7, 70, [10.0, 40.0, 80.0, 90.0]), (7, 70, [10.0, 40.0, 400.0, 300.0]),]
        );
    }
}
