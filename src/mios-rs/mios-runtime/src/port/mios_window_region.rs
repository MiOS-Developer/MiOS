// AI-hint: Prints the absolute x y w h of a named window-snap region, from a screen-layout JSON on stdin.
// AI-related: usr/libexec/mios/mios-window
use crate::support::{quiet_pipe, Json};
use std::io::Write;

pub const TOOLS: &[crate::Tool] = &[("mios_window_region.py", main)];

/// (x, y, w, h)
type Rect = (i128, i128, i128, i128);

/// `region` within a `w` x `h` area. The right and bottom halves take the odd pixel, so halves tile exactly.
fn region_rect(w: i128, h: i128, region: &str) -> Option<Rect> {
    let (half_w, half_h) = (w.div_euclid(2), h.div_euclid(2));
    let (rem_w, rem_h) = (w - half_w, h - half_h);
    let name = region.trim().to_lowercase().replace('_', "-");
    Some(match name.as_str() {
        "maximize" | "max" | "full" | "maximize-pos" | "fullscreen" => (0, 0, w, h),
        "left-half" | "left" => (0, 0, half_w, h),
        "right-half" | "right" => (half_w, 0, rem_w, h),
        "top-half" | "top" => (0, 0, w, half_h),
        "bottom-half" | "bottom" => (0, half_h, w, rem_h),
        "top-left" => (0, 0, half_w, half_h),
        "top-right" => (half_w, 0, rem_w, half_h),
        "bottom-left" => (0, half_h, half_w, rem_h),
        "bottom-right" => (half_w, half_h, rem_w, rem_h),
        _ => return None,
    })
}

/// Python's `int(value)`, refusing numbers beyond 64 bits.
fn int(value: &Json) -> Option<i128> {
    match value {
        Json::Int(n) => Some((*n).into()),
        Json::Bool(b) => Some((*b).into()),
        Json::Float(f) => (f.abs() < i64::MAX as f64).then_some(*f as i128),
        Json::Str(text) => text.trim().parse::<i64>().ok().map(Into::into),
        _ => None,
    }
}

/// `region` in the monitor's work area; an out-of-range monitor means the first one.
fn rect_from_layout(layout: &Json, region: &str, monitor: usize) -> Option<Rect> {
    let Json::List(screens) = layout.get("screens")? else {
        return None;
    };
    let work = screens.get(monitor).or(screens.first())?.get("work")?;
    let side = |key| work.get(key).and_then(int);
    let (left, top) = (side("x")?, side("y")?);
    let (x, y, w, h) = region_rect(side("width")?, side("height")?, region)?;
    Some((left + x, top + y, w, h))
}

/// The monitor argument; anything but plain digits means the first one.
fn monitor_index(arg: Option<&String>) -> usize {
    arg.filter(|n| n.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|n| n.parse().ok())
        .unwrap_or(0)
}

/// Exit 1: stdout failed; 2: unknown region or unusable geometry; 3: stdin is not JSON; 64: usage.
fn main(args: &[String]) -> i32 {
    quiet_pipe();
    let Some(region) = args.first() else {
        eprintln!("usage: mios_window_region.py <region> [monitor] < screen-layout.json");
        return 64;
    };
    let monitor = monitor_index(args.get(1));
    let Some(layout) = std::io::read_to_string(std::io::stdin())
        .ok()
        .and_then(|text| Json::parse(&text).ok())
    else {
        return 3;
    };
    let Some((x, y, w, h)) = rect_from_layout(&layout, region, monitor) else {
        return 2;
    };
    match writeln!(std::io::stdout(), "{x} {y} {w} {h}") {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("mios_window_region.py: {error}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LAYOUT: &str = r#"{"screens":[{"work":{"x":0,"y":0,"width":1921,"height":1041}},
        {"work":{"x":-1280,"y":40,"width":"1280","height":719.9}},{"work":{"x":0}}]}"#;

    #[test]
    fn window_regions_resolve_within_the_chosen_monitor() {
        for (layout, region, monitor, want) in [
            (LAYOUT, "LEFT_HALF", 0, Some((0, 0, 960, 1041))),
            (LAYOUT, "right", 0, Some((960, 0, 961, 1041))),
            (LAYOUT, "top", 0, Some((0, 0, 1921, 520))),
            (LAYOUT, "bottom-half", 0, Some((0, 520, 1921, 521))),
            (LAYOUT, " Top_Left ", 0, Some((0, 0, 960, 520))),
            (LAYOUT, "top-right", 0, Some((960, 0, 961, 520))),
            (LAYOUT, "bottom-left", 0, Some((0, 520, 960, 521))),
            (LAYOUT, "fullscreen", 0, Some((0, 0, 1921, 1041))),
            (LAYOUT, "max", 0, Some((0, 0, 1921, 1041))),
            (LAYOUT, "maximize", 1, Some((-1280, 40, 1280, 719))),
            (LAYOUT, "right-half", 1, Some((-640, 40, 640, 719))),
            (LAYOUT, "bottom-right", 1, Some((-640, 399, 640, 360))),
            (LAYOUT, "left", 9, Some((0, 0, 960, 1041))),
            (LAYOUT, "bogus", 0, None),
            (LAYOUT, "", 0, None),
            (LAYOUT, "left", 2, None),
            ("[]", "left", 0, None),
            ("null", "left", 0, None),
            ("{}", "left", 0, None),
            (r#"{"screens":[{"work":{}}]}"#, "left", 0, None),
            (r#"{"screens":[]}"#, "left", 0, None),
            (r#"{"screens":"ab"}"#, "left", 0, None),
            (
                r#"{"screens":[{"work":{"x":"1.5","y":0,"width":9,"height":9}}]}"#,
                "left",
                0,
                None,
            ),
            (
                r#"{"screens":[{"work":{"x":1e300,"y":0,"width":9,"height":9}}]}"#,
                "left",
                0,
                None,
            ),
        ] {
            let found = rect_from_layout(&Json::parse(layout).unwrap(), region, monitor);
            assert_eq!(found, want, "{region} on {monitor} of {layout}");
        }
        for (arg, want) in [("1", 1), ("01", 1), ("+1", 0), ("-1", 0), ("x", 0), ("", 0)] {
            assert_eq!(monitor_index(Some(&arg.into())), want, "monitor {arg:?}");
        }
        assert_eq!(monitor_index(None), 0);
    }
}
