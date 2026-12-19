use std::time::Duration;

use super::config::{LedColor, LedEffectMode};

/// Render a per-LED RGB frame for the requested mode and elapsed time.
/// Adding future dynamic effects (Breathing, Rainbow, etc.) only requires extending this function
/// and `frame_interval` without touching hardware backends.
pub fn render_frame(
    mode: LedEffectMode,
    color: LedColor,
    brightness: u8,
    _speed: u8,
    led_count: usize,
    _elapsed_s: f64,
) -> Vec<LedColor> {
    match mode {
        LedEffectMode::Static => {
            let scaled = color.scale_brightness(brightness);
            vec![scaled; led_count]
        }
    }
}

/// Target frame interval for continuous dynamic effects; returns `None` for static modes.
pub fn frame_interval(mode: LedEffectMode) -> Option<Duration> {
    match mode {
        LedEffectMode::Static => None,
    }
}
