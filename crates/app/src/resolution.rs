//! 3D scene buffer size from the display backing store.
//!
//! Display size is physical pixels. egui and the window stay at that size;
//! this helper only chooses the proportional 3D target.

/// Maximum 3D pixel count (1920×1080).
const SCENE_AREA: f32 = 2_073_600.0;

/// Physical 3D size for `display`.
///
/// `pixels_per_point` is physical pixels per logical pixel. When
/// `ratio_limit > 0`, the result is the display scaled uniformly to the
/// tightest of: the display itself, `ratio_limit` pixels per logical pixel,
/// and [`SCENE_AREA`]. Each axis is rounded to the nearest pixel, kept at
/// least 1, and never larger than the display. Otherwise the display size is
/// returned. Non-finite or non-positive `ratio_limit` leaves the display
/// unchanged. Invalid `pixels_per_point` is treated as 1.
pub(crate) fn scene_size(display: [u32; 2], pixels_per_point: f32, ratio_limit: f32) -> [u32; 2] {
    if !(ratio_limit.is_finite() && ratio_limit > 0.0) {
        return display;
    }

    let width = display[0];
    let height = display[1];
    if width == 0 || height == 0 {
        return [width.max(1), height.max(1)];
    }

    let ppp = if pixels_per_point.is_finite() && pixels_per_point > 0.0 {
        pixels_per_point
    } else {
        1.0
    };

    let display_w = width as f32;
    let display_h = height as f32;
    let mut target_w = (display_w / ppp * ratio_limit).min(display_w);
    let mut target_h = (display_h / ppp * ratio_limit).min(display_h);

    let target_area = target_w * target_h;
    if target_area > SCENE_AREA {
        let scale = (SCENE_AREA / target_area).sqrt();
        target_w *= scale;
        target_h *= scale;
    }

    [
        nearest_pixel(target_w, width),
        nearest_pixel(target_h, height),
    ]
}

fn nearest_pixel(value: f32, display: u32) -> u32 {
    value.round().clamp(1.0, display as f32) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unlimited_or_invalid_ratio_returns_display() {
        let display = [2560, 1440];
        assert_eq!(scene_size(display, 2.0, 0.0), display);
        assert_eq!(scene_size(display, 2.0, -1.0), display);
        assert_eq!(scene_size(display, 2.0, f32::NAN), display);
        assert_eq!(scene_size(display, 2.0, f32::INFINITY), display);
        assert_eq!(scene_size([3840, 2160], 1.0, 0.0), [3840, 2160]);
    }

    #[test]
    fn dpr2_1440p_ratio_limits() {
        let display = [2560, 1440];
        assert_eq!(scene_size(display, 2.0, 0.8), [1024, 576]);
        assert_eq!(scene_size(display, 2.0, 1.0), [1280, 720]);
        assert_eq!(scene_size(display, 2.0, 1.25), [1600, 900]);
    }

    #[test]
    fn dpr2_1440p_native_hits_area_cap() {
        assert_eq!(scene_size([2560, 1440], 2.0, 2.0), [1920, 1080]);
        assert_eq!(scene_size([2560, 1440], 2.0, 4.0), [1920, 1080]);
    }

    #[test]
    fn four_k_native_and_dpr2() {
        assert_eq!(scene_size([3840, 2160], 1.0, 1.0), [1920, 1080]);
        assert_eq!(scene_size([3840, 2160], 1.0, 0.8), [1920, 1080]);
        assert_eq!(scene_size([3840, 2160], 1.0, 1.25), [1920, 1080]);
        assert_eq!(scene_size([3840, 2160], 2.0, 0.8), [1536, 864]);
        assert_eq!(scene_size([3840, 2160], 2.0, 1.0), [1920, 1080]);
        assert_eq!(scene_size([3840, 2160], 2.0, 1.25), [1920, 1080]);
        assert_eq!(scene_size([3840, 2160], 2.0, 2.0), [1920, 1080]);
    }

    #[test]
    fn fractional_scale_and_rounding() {
        assert_eq!(scene_size([1920, 1080], 1.25, 1.0), [1536, 864]);
        assert_eq!(scene_size([1920, 1080], 1.25, 0.8), [1229, 691]);
        assert_eq!(scene_size([1920, 1080], 1.25, 1.25), [1920, 1080]);
        assert_eq!(scene_size([2560, 1440], 1.25, 1.0), [1920, 1080]);
        assert_eq!(scene_size([1000, 1000], 1.5, 1.0), [667, 667]);
    }

    #[test]
    fn never_upscales_and_keeps_at_least_one_pixel() {
        assert_eq!(scene_size([800, 600], 1.0, 2.0), [800, 600]);
        assert_eq!(scene_size([640, 480], 2.0, 8.0), [640, 480]);
        assert_eq!(scene_size([1, 1], 2.0, 0.8), [1, 1]);
        assert_eq!(scene_size([2, 2], 2.0, 0.1), [1, 1]);
        assert_eq!(scene_size([0, 1440], 2.0, 1.0), [1, 1440]);
        assert_eq!(scene_size([0, 0], 2.0, 1.0), [1, 1]);
    }

    #[test]
    fn invalid_pixels_per_point_falls_back_to_one() {
        assert_eq!(scene_size([2560, 1440], 0.0, 1.0), [1920, 1080]);
        assert_eq!(scene_size([2560, 1440], -2.0, 1.0), [1920, 1080]);
        assert_eq!(scene_size([2560, 1440], f32::NAN, 1.0), [1920, 1080]);
        assert_eq!(scene_size([800, 600], f32::INFINITY, 0.5), [400, 300]);
    }
}
