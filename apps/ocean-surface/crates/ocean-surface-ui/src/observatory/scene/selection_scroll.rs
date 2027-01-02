//! Operator selection pans the Ocean Floor viewport so the selected station is
//! centered (reducer contract §10.3). Only a change of `selected` calls this;
//! live events, layout updates and zoom changes never re-center the viewport.

use super::StationLayout;
use crate::observatory::layout::FloorLayout;

/// Vertical distance from a station's `screen_y` to the middle of its proxy
/// (`proxy_style` places the proxy at `screen_y - 86` with a height of 110).
const PROXY_CENTER_DY: f64 = 31.0;

/// Scroll offsets that center a station's proxy in the viewport, clamped to
/// the scrollable range. The world div starts at the scroll origin and the
/// proxy sits `(value - min) * zoom` from its top-left corner.
#[allow(clippy::too_many_arguments)]
pub(super) fn station_scroll_target(
    station_x: f64,
    station_y: f64,
    min_x: f64,
    min_y: f64,
    zoom: f64,
    client: (i32, i32),
    scroll: (i32, i32),
) -> (i32, i32) {
    let axis = |value: f64, min: f64, client: i32, scroll: i32| {
        let wanted = ((value - min) * zoom - f64::from(client) / 2.0).round();
        let max = f64::from((scroll - client).max(0));
        wanted.clamp(0.0, max) as i32
    };
    (
        axis(station_x, min_x, client.0, scroll.0),
        axis(station_y - PROXY_CENTER_DY, min_y, client.1, scroll.1),
    )
}

/// Scroll `element` so the station of `execution_id` is centered. Returns
/// whether the execution has a station in the layout.
pub(super) fn scroll_to_station(
    element: &web_sys::Element,
    layout: &FloorLayout,
    execution_id: &str,
    zoom: f64,
    instant: bool,
) -> bool {
    let Some(station): Option<&StationLayout> = layout
        .stations
        .iter()
        .find(|station| station.execution_id == execution_id)
    else {
        return false;
    };
    let (left, top) = station_scroll_target(
        station.screen_x,
        station.screen_y,
        layout.min_x,
        layout.min_y,
        zoom,
        (element.client_width(), element.client_height()),
        (element.scroll_width(), element.scroll_height()),
    );
    let options = web_sys::ScrollToOptions::new();
    options.set_left(f64::from(left));
    options.set_top(f64::from(top));
    options.set_behavior(if instant {
        web_sys::ScrollBehavior::Instant
    } else {
        web_sys::ScrollBehavior::Smooth
    });
    element.scroll_to_with_scroll_to_options(&options);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn centers_station_in_viewport() {
        // Station 600px into a 2000x1500 world, 400x300 viewport.
        let target =
            station_scroll_target(700.0, 731.0, 100.0, 100.0, 1.0, (400, 300), (2000, 1500));
        assert_eq!(target, (400, 450));
    }

    #[test]
    fn clamps_at_both_ends() {
        assert_eq!(
            station_scroll_target(110.0, 100.0, 100.0, 100.0, 1.0, (400, 300), (2000, 1500)),
            (0, 0)
        );
        assert_eq!(
            station_scroll_target(2090.0, 1600.0, 100.0, 100.0, 1.0, (400, 300), (2000, 1500)),
            (1600, 1200)
        );
    }

    #[test]
    fn zoom_scales_the_station_offset() {
        let one = station_scroll_target(700.0, 731.0, 100.0, 100.0, 1.0, (400, 300), (4000, 3000));
        let two = station_scroll_target(700.0, 731.0, 100.0, 100.0, 2.0, (400, 300), (4000, 3000));
        assert_eq!(one, (400, 450));
        assert_eq!(two, (1000, 1050));
    }

    #[test]
    fn world_smaller_than_viewport_does_not_scroll() {
        assert_eq!(
            station_scroll_target(700.0, 731.0, 100.0, 100.0, 1.0, (800, 600), (800, 600)),
            (0, 0)
        );
        assert_eq!(
            station_scroll_target(700.0, 731.0, 100.0, 100.0, 1.0, (800, 600), (500, 400)),
            (0, 0)
        );
    }
}
