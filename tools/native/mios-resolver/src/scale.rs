// AI-hint: The output scale grid shared by the scale keys (mios-gen session-scale), the automatic scale policy and the Displays app: 1/120 steps (wp_fractional_scale_v1), which of them give a whole logical size, and whether the compositor is told to accept the others ([desktop.hyprland.config.debug].disable_scale_checks). Pure, no I/O.
// AI-related: tools/native/mios-gen/src/session_scale.rs, tools/native/mios-gen/src/display_scale.rs, tools/native/mios-displays/src/model.rs, usr/share/mios/mios.toml [desktop.scaling]
//! Hyprland 0.57 keeps a scale only when width / scale and height / scale are whole, else it picks the nearest one that
//! is: 13 scales between 66.7 % and 300 % at 2560x1440. With `debug.disable_scale_checks` it keeps any scale and rounds the
//! logical size, so a screen edge can be off by up to half a logical pixel. 1/120 is finer than one percent, so every whole
//! percent is a scale of its own.

use toml::Value;

/// Scales are multiples of 1/GRID.
pub const GRID: i64 = 120;

/// The compositor accepts every 1/120 scale, not only those with a whole logical size.
pub fn any_scale(doc: &Value) -> bool {
    ["desktop", "hyprland", "config", "debug", "disable_scale_checks"]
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
    fn every_percent_from_two_thirds_to_three_is_one_step_up_and_back_down() {
        let (mut k, mut seen) = (80, vec![80]);
        while let Some(next) = ladder(reported(k), 1, 0.01, 0.667, 3.0) {
            assert!(next > k, "{k} -> {next}");
            assert!(next - k <= 2, "a step is one percent: {k} -> {next}");
            k = next;
            seen.push(k);
        }
        assert_eq!((k, seen.len()), (360, 234), "66.7, 68 .. 300");
        assert!(seen.contains(&120) && seen.contains(&121) && seen.contains(&122));
        while let Some(next) = ladder(reported(k), -1, 0.01, 0.667, 3.0) {
            seen.pop();
            assert_eq!(Some(&next), seen.last(), "down is the way up, backwards");
            k = next;
        }
        assert_eq!(k, 80);
    }

    #[test]
    fn a_batch_of_steps_equals_the_steps_one_by_one() {
        assert_eq!(ladder(1.0, 7, 0.01, 0.667, 3.0), Some(nearest(1.07)));
        assert_eq!(ladder(1.0, -50, 0.01, 0.667, 3.0), Some(80), "stops at the end");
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
        for off in ["", "[desktop.hyprland.config.debug]\ndisable_scale_checks = false"] {
            assert!(!any_scale(&toml::from_str::<Value>(off).unwrap()));
        }
    }
}
