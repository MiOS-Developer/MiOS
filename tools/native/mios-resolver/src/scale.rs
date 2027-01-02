// AI-hint: The output scale grid shared by the scale keys (mios-gen session-scale), the automatic scale policy and the Displays app: 1/120 steps (wp_fractional_scale_v1), which of them give a whole logical size, and whether the compositor is told to accept the others ([desktop.hyprland.config.debug].disable_scale_checks). Pure, no I/O.
// AI-related: tools/native/mios-gen/src/session_scale.rs, tools/native/mios-gen/src/display_scale.rs, tools/native/mios-displays/src/model.rs, usr/share/mios/mios.toml [desktop.scaling]
//! Hyprland 0.57 keeps a scale only when width / scale and height / scale are whole, else it picks the nearest one that
//! is: 13 scales between 66.7 % and 300 % at 2560x1440. With `debug.disable_scale_checks` it keeps any scale, and the
//! MiOS compositor rounds the logical size up, so the whole screen stays covered. 1/120 is finer than one percent, so every whole
//! percent is a scale of its own.

use toml::Value;

/// Scales are multiples of 1/GRID.
pub const GRID: i64 = 120;

/// The resolutions DLSS, FSR and XeSS render at, per axis: 1.3, 1.5, 1.7, 2, 2.3 and 3 output pixels per rendered pixel.
/// DLSS and FSR call 0.667 Quality, 0.588 Balanced (DLSS: 0.58), 0.5 Performance and 0.333 Ultra Performance; XeSS calls
/// 0.769 to 0.333 Ultra Quality Plus, Ultra Quality, Quality, Balanced, Performance and Ultra Performance.
pub const RENDER_SCALES: [f64; 6] = [0.769, 0.667, 0.588, 0.5, 0.435, 0.333];

/// The quality steps from full resolution down to `min`: the usual ones above it, then `min` itself.
pub fn render_steps(min: f64) -> Vec<f64> {
    let above = |s: &&f64| **s > min * 1.05;
    let mut steps: Vec<f64> = RENDER_SCALES.iter().filter(above).copied().collect();
    steps.push(min);
    steps
}

/// The compositor accepts every 1/120 scale, not only those with a whole logical size.
pub fn any_scale(doc: &Value) -> bool {
    [
        "desktop",
        "hyprland",
        "config",
        "debug",
        "disable_scale_checks",
    ]
    .iter()
    .try_fold(doc, |t, k| t.get(k))
    .and_then(Value::as_bool)
        == Some(true)
}

/// The 120ths nearest to `scale`, at least 1.
pub fn nearest(scale: f64) -> i64 {
    ((scale * GRID as f64).round() as i64).max(1)
}

pub fn of(k: i64) -> f64 {
    k as f64 / GRID as f64
}

/// A width x height mode has a whole logical size at k / 120.
pub fn whole(width: i64, height: i64, k: i64) -> bool {
    k >= 1 && (width * GRID) % k == 0 && (height * GRID) % k == 0
}

/// The scale `steps` ladder rungs (multiples of `unit`) above (> 0) or below (< 0) `current`, kept in [min, max], in 120ths.
/// None when the range ends there. `current` may be the compositor's own report, which has two decimals: 1.01 for 121/120.
pub fn ladder(current: f64, steps: i64, unit: f64, min: f64, max: f64) -> Option<i64> {
    let at = current / unit;
    let on_rung = (at.round() * unit - current).abs() <= 0.005 + 0.5 / GRID as f64;
    let base = if on_rung {
        at.round()
    } else if steps > 0 {
        at.floor()
    } else {
        at.ceil()
    };
    let (from, k) = (
        nearest(current),
        nearest(((base + steps as f64) * unit).clamp(min, max)),
    );
    (steps != 0 && k != from && (k > from) == (steps > 0)).then_some(k)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What `hyprctl -j monitors` prints for a scale.
    fn reported(k: i64) -> f64 {
        (of(k) * 100.0).round() / 100.0
    }

    #[test]
    fn every_percent_from_a_third_to_four_is_one_step_up_and_back_down() {
        let (mut k, mut seen) = (40, vec![40]);
        while let Some(next) = ladder(reported(k), 1, 0.01, 0.333, 4.0) {
            assert!(next > k, "{k} -> {next}");
            assert!(next - k <= 2, "a step is one percent: {k} -> {next}");
            k = next;
            seen.push(k);
        }
        assert_eq!((k, seen.len()), (480, 368), "33.3, 34 .. 400");
        assert!(seen.contains(&120) && seen.contains(&121) && seen.contains(&122));
        while let Some(next) = ladder(reported(k), -1, 0.01, 0.333, 4.0) {
            seen.pop();
            assert_eq!(Some(&next), seen.last(), "down is the way up, backwards");
            k = next;
        }
        assert_eq!(k, 40);
    }

    #[test]
    fn quality_steps_are_the_usual_upscaler_resolutions() {
        for (s, ratio) in RENDER_SCALES.iter().zip([1.3, 1.5, 1.7, 2.0, 2.3, 3.0]) {
            assert!((s * ratio - 1.0).abs() < 0.0011, "{s} is 1 / {ratio}");
        }
        assert_eq!(render_steps(0.667), [0.769, 0.667]);
        assert_eq!(render_steps(0.333), RENDER_SCALES);
        assert_eq!(render_steps(0.75), [0.75], "no step next to the last one");
        assert_eq!(render_steps(0.9), [0.9]);
    }

    /// Television, CRT and early flat panel modes: every percent leaves a desktop, and its size covers the screen.
    #[test]
    fn old_modes_take_every_scale() {
        for (w, h) in [
            (256, 224),
            (320, 240),
            (512, 384),
            (640, 480),
            (720, 480),
            (720, 576),
            (800, 600),
            (1024, 768),
            (1152, 864),
            (1280, 1024),
            (1600, 1200),
            (2048, 1536),
        ] {
            for k in 40..=480 {
                for px in [w, h] {
                    // coveringSize() of hyprland-mios-resample.patch
                    let logical = (px as f64 / of(k) - 0.01).ceil();
                    assert!(logical >= 56.0, "{w}x{h} at {k}/120");
                    let past = logical * of(k) - px as f64;
                    assert!((-0.05..of(k)).contains(&past), "{w}x{h} at {k}/120: {past}");
                }
            }
        }
    }

    #[test]
    fn a_batch_of_steps_equals_the_steps_one_by_one() {
        assert_eq!(ladder(1.0, 7, 0.01, 0.667, 3.0), Some(nearest(1.07)));
        assert_eq!(
            ladder(1.0, -50, 0.01, 0.667, 3.0),
            Some(80),
            "stops at the end"
        );
        assert_eq!(ladder(3.0, 1, 0.01, 0.667, 3.0), None);
        assert_eq!(ladder(0.67, -1, 0.01, 0.667, 3.0), None);
        assert_eq!(ladder(1.5, 0, 0.01, 0.667, 3.0), None);
    }

    #[test]
    fn a_scale_between_rungs_goes_to_the_next_rung() {
        assert_eq!(ladder(1.33, 1, 0.25, 0.5, 3.0), Some(180));
        assert_eq!(ladder(1.33, -1, 0.25, 0.5, 3.0), Some(150));
        assert_eq!(ladder(1.25, 1, 0.25, 0.5, 3.0), Some(180));
    }

    #[test]
    fn whole_logical_sizes_are_few_and_the_switch_is_explicit() {
        let n = (80..=360).filter(|k| whole(2560, 1440, *k)).count();
        assert_eq!(n, 13);
        assert!(whole(2560, 1440, 150) && !whole(2560, 1440, 121) && !whole(1, 1, 0));
        let on: Value =
            toml::from_str("[desktop.hyprland.config.debug]\ndisable_scale_checks = true").unwrap();
        assert!(any_scale(&on));
        for off in [
            "",
            "[desktop.hyprland.config.debug]\ndisable_scale_checks = false",
        ] {
            assert!(!any_scale(&toml::from_str::<Value>(off).unwrap()));
        }
    }
}
