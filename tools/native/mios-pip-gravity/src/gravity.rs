// AI-hint: Pure geometry + spring physics for PiP gravity (no I/O). Computes magnetic flank-rail targets packed across both rails (top/bottom rails on portrait outputs), a motion-anchored rail choice, magnet-resize against non-PiP windows, HUD avoidance/magnetism, aspect-aware size clamping with min/launch/max size magnets, the inertia or flick mass model, an exact integer fixed-point plan from natural sizes (a settled layout never moves again), and a damped-spring step. Fully unit-tested.
// AI-related: tools/native/mios-pip-gravity/src/main.rs, usr/share/mios/mios.toml [desktop.pip_gravity]

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    pub fn new(x: f64, y: f64, w: f64, h: f64) -> Self {
        Rect { x, y, w, h }
    }
    pub fn right(&self) -> f64 {
        self.x + self.w
    }
    pub fn bottom(&self) -> f64 {
        self.y + self.h
    }
    pub fn cx(&self) -> f64 {
        self.x + self.w / 2.0
    }
    pub fn cy(&self) -> f64 {
        self.y + self.h / 2.0
    }
}

#[derive(Clone, Debug)]
pub struct Params {
    pub left: bool,
    pub right: bool,
    pub margin: f64,
    pub gap: f64,
    pub hud_gap: f64,
    pub attract: f64,
    pub min_w_frac: f64,
    pub max_w_frac: f64,
    pub snap_width: f64,
    /// Absolute smallest PiP width (logical px); a smaller resize springs back to it.
    pub min_w_px: f64,
    /// Size magnet range: within this many px of the minimum, launch (flank) or maximum width the size snaps exactly.
    pub size_snap: f64,
}

/// How a pane's size enters its handling (`[desktop.pip_gravity].mass_model`).
#[derive(Clone, Debug, PartialEq)]
pub enum MassModel {
    /// A released throw carries farther the larger the pane (`throw_projection`); the rail choice, the magnet pull and
    /// the settle spring do not depend on size.
    Inertia,
    /// Larger panes swap rails on less flick and settle softer; smaller panes pull and spring snappier. No throw
    /// projection: the drag speed enters the rail choice directly.
    Flick(Flick),
}

/// `[desktop.pip_gravity.flick]`. Every factor is `a + b / m`, with `m` the pane's area over the output's, clamped
/// to `[min_mass, 1]`.
#[derive(Clone, Debug, PartialEq)]
pub struct Flick {
    pub min_mass: f64,
    /// Drag speed (px/s) toward the other rail that swaps rails.
    pub swap_speed: [f64; 2],
    /// Factor on the rail-swap drag distance.
    pub swap_distance: [f64; 2],
    /// Factor on `attract` (the magnet range of the stack lines).
    pub pull: [f64; 2],
    /// Factor on the settle spring's stiffness.
    pub stiffness: [f64; 2],
    /// Weight of the newest drag sample in the drag-speed estimate (1 = the newest sample only).
    pub velocity_smoothing: f64,
}

/// Drag handling: magnet-resize against non-PiP windows, the motion-anchored rail choice and the mass model.
#[derive(Clone, Debug, PartialEq)]
pub struct Handling {
    /// A PiP's free edge within this many px of a non-PiP window edge (or of the work area) snaps to it, `gap` off a
    /// facing edge or aligned with a parallel one; 0 = off.
    pub resize_snap: f64,
    /// A drag this far from where it started toward the other rail (capped at `rail_swap_travel_frac` of the pane's
    /// free travel) swaps rails before the centre line; 0 = the rail is the nearer half only.
    pub rail_swap: f64,
    pub rail_swap_travel_frac: f64,
    pub mass: MassModel,
}

impl Default for Handling {
    /// Everything off: nearer-half rails, no magnet-resize, the inertia model (the behaviour before these keys).
    fn default() -> Self {
        Handling {
            resize_snap: 0.0,
            rail_swap: 0.0,
            rail_swap_travel_frac: 0.0,
            mass: MassModel::Inertia,
        }
    }
}

/// One PiP's drag state for the rail choice: the geometry its current drag started from (None when no drag is in
/// progress), the rail it started on or last settled on (`true` = right, or bottom on a portrait output), and its
/// drag velocity (px/s).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Motion {
    pub anchor: Option<Rect>,
    pub anchor_rail: Option<bool>,
    pub velocity: [f64; 2],
}

/// A portrait output stacks PiPs on top/bottom rails (in left/right columns); a landscape one on left/right rails.
pub fn portrait(mon: Rect) -> bool {
    mon.h > mon.w
}

/// The rail half a rect sits in: right of the centre (landscape) or below it (portrait).
pub fn rail_side(r: Rect, mon: Rect) -> bool {
    if portrait(mon) {
        r.cy() >= mon.cy()
    } else {
        r.cx() >= mon.cx()
    }
}

/// Normalized mass `m` of the flick model: the pane's area over the output's, clamped to `[min_mass, 1]`.
pub fn mass_factor(w: f64, h: f64, mon: Rect, min_mass: f64) -> f64 {
    ((w * h).max(0.0) / (mon.w * mon.h).max(1.0)).clamp(min_mass.clamp(f64::MIN_POSITIVE, 1.0), 1.0)
}

fn inverse_mass(c: [f64; 2], m: f64) -> f64 {
    c[0] + c[1] / m
}

impl Handling {
    fn flick(&self, w: f64, h: f64, mon: Rect) -> Option<(&Flick, f64)> {
        match &self.mass {
            MassModel::Flick(f) => Some((f, mass_factor(w, h, mon, f.min_mass))),
            MassModel::Inertia => None,
        }
    }
    /// The inertia model projects a released throw (`throw_projection`); the flick model does not.
    pub fn throws(&self) -> bool {
        matches!(self.mass, MassModel::Inertia)
    }
    /// Weight of the newest drag sample in the drag-speed estimate.
    pub fn velocity_smoothing(&self) -> f64 {
        match &self.mass {
            MassModel::Flick(f) => f.velocity_smoothing,
            MassModel::Inertia => 1.0,
        }
    }
    /// Drag distance toward the other rail that swaps rails for `cur` with `travel` px of free travel; None = off.
    pub fn swap_distance(&self, cur: Rect, mon: Rect, travel: f64) -> Option<f64> {
        if self.rail_swap <= 0.0 || self.rail_swap_travel_frac <= 0.0 {
            return None;
        }
        let base = self
            .rail_swap
            .min(self.rail_swap_travel_frac * travel.max(1.0));
        Some(match self.flick(cur.w, cur.h, mon) {
            Some((f, m)) => base * inverse_mass(f.swap_distance, m),
            None => base,
        })
    }
    /// Drag speed toward the other rail that swaps rails (the flick model only).
    pub fn swap_speed(&self, cur: Rect, mon: Rect) -> Option<f64> {
        self.flick(cur.w, cur.h, mon)
            .map(|(f, m)| inverse_mass(f.swap_speed, m))
    }
    /// The stack-line magnet range for a pane of this size.
    pub fn pull(&self, attract: f64, w: f64, h: f64, mon: Rect) -> f64 {
        self.flick(w, h, mon)
            .map_or(attract, |(f, m)| attract * inverse_mass(f.pull, m))
    }
    /// The settle spring's stiffness for a pane of this size.
    pub fn stiffness(&self, k: f64, w: f64, h: f64, mon: Rect) -> f64 {
        self.flick(w, h, mon)
            .map_or(k, |(f, m)| k * inverse_mass(f.stiffness, m))
    }
}

/// Fill the flank left by the canonical centered opening rectangle, with the shared margin on both sides.
pub fn flank_width(monitor_width: f64, opening_width: f64, margin: f64) -> f64 {
    ((monitor_width - opening_width) / 2.0 - 2.0 * margin).max(0.0)
}

/// First PiP slot: right rail on landscape, top rail on portrait, inset by the shared margin.
/// Uses the output's logical size so 1080p, 1440p and 4K land on the same relative rail.
pub fn launch_anchor(mon: Rect, width: f64, height: f64, margin: f64) -> (f64, f64) {
    let w = width.max(1.0);
    let h = height.max(1.0);
    let m = margin.max(0.0);
    let (x, y) = if portrait(mon) {
        (mon.x + m, mon.y + m)
    } else {
        (mon.x + mon.w - m - w, mon.y + m)
    };
    (
        x.clamp(mon.x, (mon.right() - w).max(mon.x)),
        y.clamp(mon.y, (mon.bottom() - h).max(mon.y)),
    )
}

/// Aspect-aware size clamp: width bounded by the minimum (absolute px and monitor fraction) and the maximum (monitor
/// fraction and the largest aspect-true size inside the usable area); height follows the content aspect and is bounded
/// by the same fraction of the output height (a tall pane on a portrait output). Inside `size_snap` of the minimum,
/// the launch (flank) width or the maximum, the width snaps exactly to it.
pub fn clamp_size(cur: Rect, mon: Rect, p: &Params) -> (f64, f64) {
    let aspect = if cur.h > 0.0 && cur.w > 0.0 {
        cur.w / cur.h
    } else {
        16.0 / 9.0
    };
    let max_h = (p.max_w_frac * mon.h).min((mon.h - 2.0 * p.margin).max(1.0));
    let max_w = (p.max_w_frac * mon.w)
        .min((mon.w - 2.0 * p.margin).max(1.0))
        .min(max_h * aspect)
        .max(1.0);
    let min_w = (p.min_w_frac * mon.w).max(p.min_w_px).min(max_w);
    let mut w = cur.w.clamp(min_w, max_w);
    let magnets = [min_w, p.snap_width, max_w];
    if let Some(m) = magnets
        .iter()
        .copied()
        .filter(|m| *m > 0.0 && (w - m).abs() <= p.size_snap)
        .min_by(|a, b| (w - a).abs().total_cmp(&(w - b).abs()))
    {
        w = m.clamp(min_w, max_w);
    }
    (w, (w / aspect).clamp(1.0, max_h.max(1.0)))
}

/// Released drag velocity projected through size-dependent inertia. A launch-width pane has unit mass;
/// area (same aspect) scales the stopping distance, so small panes are lighter and large panes carry farther.
pub fn throw_projection(
    cur: Rect,
    velocity: [f64; 2],
    reference_width: f64,
    min_speed: f64,
    max_speed: f64,
    deceleration: f64,
) -> Rect {
    let speed = velocity[0].hypot(velocity[1]);
    if !speed.is_finite()
        || speed < min_speed
        || speed == 0.0
        || min_speed <= 0.0
        || max_speed <= 0.0
        || deceleration <= 0.0
        || reference_width <= 0.0
    {
        return cur;
    }
    let mass = (cur.w / reference_width).powi(2);
    let distance = speed.min(max_speed).powi(2) * mass / (2.0 * deceleration);
    Rect::new(
        cur.x + velocity[0] / speed * distance,
        cur.y + velocity[1] / speed * distance,
        cur.w,
        cur.h,
    )
}

/// Bound every animation frame to real usable output geometry and the HUDs intersecting that frame.
/// Inertia may overshoot a rail, but never carries the pane off-screen or behind the bars.
pub fn bound_frame(cur: Rect, mon: Rect, huds: &[Rect], p: &Params) -> Rect {
    let scale = (mon.w / cur.w.max(1.0))
        .min(mon.h / cur.h.max(1.0))
        .min(1.0);
    let (mut w, mut h) = (cur.w * scale, cur.h * scale);
    let mut x = cur.x.clamp(mon.x, (mon.right() - w).max(mon.x));
    let (top, bottom) = column_bounds(x, w, h, mon, huds, p);
    if h > bottom - top {
        let scale = ((bottom - top) / h).clamp(0.0, 1.0);
        w *= scale;
        h *= scale;
        x = x.clamp(mon.x, (mon.right() - w).max(mon.x));
    }
    Rect::new(
        x,
        cur.y.clamp(top, (bottom - h).max(top)),
        w.max(1.0),
        h.max(1.0),
    )
}

/// The rail a PiP takes on one axis (`vertical`: top/bottom on a portrait output), `true` = right/bottom. A single
/// configured flank forces the horizontal side. Otherwise the rail is the nearer half, unless a drag is in progress
/// (`motion` carries the rail it started on): then a drag of `Handling::swap_distance` from where it started toward
/// the other rail, or (flick model) a drag speed of `Handling::swap_speed` toward it, swaps rails before the centre.
fn pick_rail(
    cur: Rect,
    motion: Option<&Motion>,
    mon: Rect,
    p: &Params,
    h: &Handling,
    vertical: bool,
) -> bool {
    if !vertical {
        match (p.left, p.right) {
            (true, false) => return false,
            (false, true) => return true,
            _ => {}
        }
    }
    let (pos, size, span, centre, mid, axis) = if vertical {
        (cur.y, cur.h, mon.h, cur.cy(), mon.cy(), 1)
    } else {
        (cur.x, cur.w, mon.w, cur.cx(), mon.cx(), 0)
    };
    let nearer = centre >= mid;
    let Some((mot, on_far)) = motion.and_then(|m| m.anchor_rail.map(|r| (m, r))) else {
        return nearer;
    };
    let crossed = nearer != on_far;
    // Displacement only exists while a drag is in progress: a settled pane (no anchor) keeps its rail unless it
    // crossed the centre, so a stacked pane that sits away from its rail slot is never swapped by its stack offset.
    let toward = mot.anchor.map_or(0.0, |a| {
        let start = if vertical { a.y } else { a.x };
        if on_far {
            start - pos
        } else {
            pos - start
        }
    });
    let travel = (span - 2.0 * p.margin - size).max(1.0);
    let by_distance = mot.anchor.is_some()
        && h.swap_distance(cur, mon, travel)
            .is_some_and(|d| toward >= d);
    let speed = if on_far {
        -mot.velocity[axis]
    } else {
        mot.velocity[axis]
    };
    let by_speed = h.swap_speed(cur, mon).is_some_and(|v| speed >= v);
    if crossed || by_distance || by_speed {
        !on_far
    } else {
        on_far
    }
}

/// Vertical bounds for a column at [x, x+w): HUD rects overlapping the column push the bounds in.
fn column_bounds(x: f64, w: f64, h: f64, mon: Rect, huds: &[Rect], p: &Params) -> (f64, f64) {
    let _ = h;
    let mut top = mon.y + p.margin;
    let mut bottom = mon.bottom() - p.margin;
    for r in huds {
        if r.right() <= x || r.x >= x + w {
            continue;
        }
        if r.cy() < mon.cy() {
            top = top.max(r.bottom() + p.hud_gap);
        } else {
            bottom = bottom.min(r.y - p.hud_gap);
        }
    }
    (top, bottom)
}

/// A planned rect within this many logical px (each of x, y, w, h) of the current one counts as settled.
pub const SETTLE_PX: f64 = 3.0;

/// Passes `plan` iterates at most before taking the last one (positions settle in a few).
const PLAN_PASSES: usize = 64;

/// Magnet-resize: the free edges of `cur` within `prox` px of a target snap to it -- the work area (inside the HUD
/// bars), a non-PiP window's facing edge `p.gap` off it, or its parallel edge aligned with it -- while the opposite
/// edge stays put. `prev` names the edges a resize moved; without it the edge resting on a rail stays and the other
/// one is free (both are free when the pane spans the whole width or height). A snap that would make it smaller than
/// the minimum width (or that width's height at the pane's aspect) is not taken.
pub fn snap_resize_edges(
    cur: Rect,
    prev: Option<Rect>,
    mon: Rect,
    huds: &[Rect],
    others: &[Rect],
    p: &Params,
    prox: f64,
) -> Rect {
    if prox <= 0.0 {
        return cur;
    }
    let gap = p.gap;
    let min_w = p.min_w_px.max(1.0);
    let min_h = if cur.w > 0.0 {
        (min_w * cur.h / cur.w).max(1.0)
    } else {
        min_w
    };
    let mut r = cur;
    let (work_l, work_r) = (mon.x + p.margin, mon.right() - p.margin);
    let (work_t, work_b) = (mon.y + p.margin, mon.bottom() - p.margin);
    // The HUD bars overlapping the pane's columns move the top and bottom lines in.
    let (mut top_line, mut bottom_line) = (work_t, work_b);
    for h in huds
        .iter()
        .filter(|h| cur.x < h.right() + prox && cur.right() > h.x - prox)
    {
        if h.cy() < mon.cy() {
            top_line = top_line.max(h.bottom() + p.hud_gap);
        } else {
            bottom_line = bottom_line.min(h.y - p.hud_gap);
        }
    }
    let (l_moved, r_moved, t_moved, b_moved) = if let Some(p0) = prev {
        (
            (cur.x - p0.x).abs() >= SETTLE_PX,
            (cur.right() - p0.right()).abs() >= SETTLE_PX,
            (cur.y - p0.y).abs() >= SETTLE_PX,
            (cur.bottom() - p0.bottom()).abs() >= SETTLE_PX,
        )
    } else {
        let near_r = (cur.right() - work_r).abs() <= prox;
        let near_l = (cur.x - work_l).abs() <= prox;
        let near_t = (cur.y - top_line).abs() <= prox;
        let near_b = (cur.bottom() - bottom_line).abs() <= prox;
        if near_r && !near_l {
            (true, false, false, false)
        } else if near_l && !near_r {
            (false, true, false, false)
        } else if near_b && !near_t {
            (false, false, true, false)
        } else if near_t && !near_b {
            (false, false, false, true)
        } else {
            (true, true, true, true)
        }
    };
    // The nearest target within prox of `edge` and inside [lo, hi] (the work area, clear of the HUD bars), among the
    // area line(s) and each overlapping window's two edges: a window reaching past the area never pulls a PiP out.
    let nearest = |edge: f64,
                   lines: &[f64],
                   windows: &mut dyn Iterator<Item = [f64; 2]>,
                   lo: f64,
                   hi: f64|
     -> Option<f64> {
        lines
            .iter()
            .copied()
            .chain(windows.flatten())
            .filter(|t| (edge - t).abs() <= prox && *t >= lo && *t <= hi)
            .min_by(|a, b| (edge - a).abs().total_cmp(&(edge - b).abs()))
    };
    let y_overlap = |o: &&Rect| cur.y < o.bottom() + prox && cur.bottom() > o.y - prox;
    let left = || {
        nearest(
            cur.x,
            &[work_l],
            &mut others
                .iter()
                .filter(y_overlap)
                .map(|o| [o.right() + gap, o.x]),
            work_l,
            work_r,
        )
    };
    let right = || {
        nearest(
            cur.right(),
            &[work_r],
            &mut others
                .iter()
                .filter(y_overlap)
                .map(|o| [o.x - gap, o.right()]),
            work_l,
            work_r,
        )
    };
    // A snap that would shrink the pane below its minimum is not taken (it would push the anchored edge out).
    match (l_moved, r_moved) {
        (true, false) => {
            let anchor = prev.map_or(cur.right(), |p0| p0.right());
            if let Some(t) = left().filter(|t| anchor - t >= min_w) {
                r.x = t;
                r.w = anchor - t;
            }
        }
        (false, true) => {
            let anchor = prev.map_or(cur.x, |p0| p0.x);
            if let Some(t) = right().filter(|t| t - anchor >= min_w) {
                r.x = anchor;
                r.w = t - anchor;
            }
        }
        (true, true) => {
            let (x0, x1) = (left().unwrap_or(cur.x), right().unwrap_or(cur.right()));
            if x1 - x0 >= min_w {
                r.x = x0;
                r.w = x1 - x0;
            }
        }
        (false, false) => {}
    }
    let placed = r;
    let x_overlap = |o: &&Rect| placed.x < o.right() + prox && placed.right() > o.x - prox;
    let top = || {
        nearest(
            cur.y,
            &[top_line],
            &mut others
                .iter()
                .filter(x_overlap)
                .map(|o| [o.bottom() + gap, o.y]),
            top_line,
            bottom_line,
        )
    };
    let bottom = || {
        nearest(
            cur.bottom(),
            &[bottom_line],
            &mut others
                .iter()
                .filter(x_overlap)
                .map(|o| [o.y - gap, o.bottom()]),
            top_line,
            bottom_line,
        )
    };
    match (t_moved, b_moved) {
        (true, false) => {
            let anchor = prev.map_or(cur.bottom(), |p0| p0.bottom());
            if let Some(t) = top().filter(|t| anchor - t >= min_h) {
                r.y = t;
                r.h = anchor - t;
            }
        }
        (false, true) => {
            let anchor = prev.map_or(cur.y, |p0| p0.y);
            if let Some(t) = bottom().filter(|t| t - anchor >= min_h) {
                r.y = anchor;
                r.h = t - anchor;
            }
        }
        (true, true) => {
            let (y0, y1) = (top().unwrap_or(cur.y), bottom().unwrap_or(cur.bottom()));
            if y1 - y0 >= min_h {
                r.y = y0;
                r.h = y1 - y0;
            }
        }
        (false, false) => {}
    }
    r
}

/// Targets for all PiPs on one monitor (same order as input): `plan_with_motion` with no drag in progress, no non-PiP
/// windows and the handling switched off.
#[cfg(test)]
pub fn plan(pips: &[Rect], mon: Rect, huds: &[Rect], p: &Params) -> Vec<Rect> {
    plan_with_motion(pips, &[], mon, huds, &[], p, &Handling::default())
}

/// Targets for all PiPs on one monitor (same order as input). `pips` carry each PiP's current POSITION and its
/// NATURAL size: the size the operator (or the client) chose, never a size the plan squeezed or magnet-resized it to.
/// Clamping, the size magnets, the overfull squeeze and the magnet-resize against `others` (the non-PiP windows on the
/// output's active workspace) always start from the natural size, so a squeezed or snapped width can never drift into
/// a magnet and snap a settled layout on a later tick. `motions` (by index; missing = no drag) feed the rail choice.
/// Only positions are iterated, to their exact fixed point (stacking and rail choice depend on the planned positions);
/// passes that cycle return one canonical member of the cycle, which every member re-plans to. Output is integer
/// geometry, so re-planning the applied output with the same natural sizes reproduces it exactly.
pub fn plan_with_motion(
    pips: &[Rect],
    motions: &[Motion],
    mon: Rect,
    huds: &[Rect],
    others: &[Rect],
    p: &Params,
    h: &Handling,
) -> Vec<Rect> {
    let same = |a: &[Rect], b: &[Rect]| {
        a.iter().zip(b).all(|(a, b)| {
            (a.x - b.x).abs() < 1e-3
                && (a.y - b.y).abs() < 1e-3
                && (a.w - b.w).abs() < 1e-3
                && (a.h - b.h).abs() < 1e-3
        })
    };
    let key = |s: &[Rect]| {
        s.iter()
            .fold((0.0, 0.0, 0.0), |k, r| (k.0 + r.y, k.1 + r.x, k.2 + r.w))
    };
    let at = |out: &[Rect]| -> Vec<Rect> {
        out.iter()
            .zip(pips)
            .map(|(o, n)| Rect::new(o.x, o.y, n.w, n.h))
            .collect()
    };
    let mut seen = vec![plan_once(pips, motions, mon, huds, others, p, h)];
    for _ in 0..PLAN_PASSES {
        let last = seen.last().expect("one pass");
        let next = plan_once(&at(last), motions, mon, huds, others, p, h);
        if same(&next, last) {
            return next;
        }
        if let Some(j) = seen.iter().position(|s| same(s, &next)) {
            let cycle = seen.split_off(j);
            return cycle
                .into_iter()
                .min_by(|a, b| {
                    key(a)
                        .partial_cmp(&key(b))
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .expect("cycle member");
        }
        seen.push(next);
    }
    seen.pop().expect("one pass")
}

/// The next tick's planning input for a settled layout: the integer geometry the daemon applied (positions) with the
/// PiPs' unchanged natural sizes.
#[cfg(test)]
pub fn replan_input(applied: &[Rect], natural: &[Rect]) -> Vec<Rect> {
    applied
        .iter()
        .zip(natural)
        .map(|(a, n)| Rect::new(a.x.round(), a.y.round(), n.w, n.h))
        .collect()
}

fn plan_once(
    pips: &[Rect],
    motions: &[Motion],
    mon: Rect,
    huds: &[Rect],
    others: &[Rect],
    p: &Params,
    h: &Handling,
) -> Vec<Rect> {
    let tall = portrait(mon);
    let mut out: Vec<Rect> = pips.to_vec();
    let mut sizes = Vec::with_capacity(pips.len());
    let mut rails = Vec::with_capacity(pips.len());
    // Portrait outputs: each PiP also takes the top (false) or bottom (true) rail of its column.
    let mut bottoms = Vec::with_capacity(pips.len());
    for (i, r) in pips.iter().enumerate() {
        sizes.push(clamp_size(*r, mon, p));
        let motion = motions.get(i);
        if tall {
            rails.push(pick_rail(*r, None, mon, p, h, false));
            bottoms.push(pick_rail(*r, motion, mon, p, h, true));
        } else {
            rails.push(pick_rail(*r, motion, mon, p, h, false));
            bottoms.push(false);
        }
    }
    // Use the other flank before squeezing an overfull column. Preserve the operator's side when it fits.
    if p.left && p.right {
        let capacity = (mon.h - 2.0 * p.margin).max(1.0);
        for side in [false, true] {
            let total = |side: bool, rails: &[bool]| {
                let idx: Vec<_> = (0..pips.len()).filter(|i| rails[*i] == side).collect();
                idx.iter().map(|i| sizes[*i].1).sum::<f64>()
                    + p.gap * idx.len().saturating_sub(1) as f64
            };
            while total(side, &rails) > capacity {
                let other = total(!side, &rails);
                let candidate = (0..pips.len()).rev().find(|i| {
                    rails[*i] == side
                        && other + sizes[*i].1 + if other > 0.0 { p.gap } else { 0.0 } <= capacity
                });
                let Some(i) = candidate else { break };
                rails[i] = !side;
            }
        }
    }
    for side_right in [false, true] {
        let mut idx: Vec<usize> = (0..pips.len())
            .filter(|&i| rails[i] == side_right)
            .collect();
        idx.sort_by(|&a, &b| pips[a].y.partial_cmp(&pips[b].y).unwrap());
        // Once both flanks are packed, stack at a uniformly smaller scale instead of overlapping.
        let available = idx
            .iter()
            .map(|i| {
                let (w, ht) = sizes[*i];
                let x = if side_right {
                    mon.right() - p.margin - w
                } else {
                    mon.x + p.margin
                };
                let (top, bottom) = column_bounds(x, w, ht, mon, huds, p);
                (bottom - top).max(1.0)
            })
            .reduce(f64::min)
            .unwrap_or(mon.h);
        let sum = idx.iter().map(|i| sizes[*i].1).sum::<f64>();
        let scale = if sum > 0.0 {
            ((available - p.gap * idx.len().saturating_sub(1) as f64).max(1.0) / sum).min(1.0)
        } else {
            1.0
        };
        for &i in &idx {
            sizes[i].0 *= scale;
            sizes[i].1 *= scale;
        }
        let mut bounds = Vec::new();
        for &i in &idx {
            let (w, ht) = sizes[i];
            let x = if side_right {
                mon.right() - p.margin - w
            } else {
                mon.x + p.margin
            };
            bounds.push(column_bounds(x, w, ht, mon, huds, p));
            let y = match (tall, bottoms[i]) {
                (false, _) => pips[i].y,
                (true, false) => mon.y + p.margin,
                (true, true) => mon.bottom() - p.margin - ht,
            };
            out[i] = Rect::new(x, y, w, ht);
        }
        // forward pass: magnetise + resolve overlap downwards
        let mut prev_bottom: Option<f64> = None;
        for (k, &i) in idx.iter().enumerate() {
            let (top, bottom) = bounds[k];
            let ht = out[i].h;
            let mut y = out[i].y.max(top);
            let mut lines = vec![top, bottom - ht];
            if let Some(pb) = prev_bottom {
                lines.push(pb + p.gap);
            }
            let attract = h.pull(p.attract, out[i].w, ht, mon);
            for l in lines {
                if (y - l).abs() <= attract {
                    y = l;
                    break;
                }
            }
            if let Some(pb) = prev_bottom {
                y = y.max(pb + p.gap);
            }
            out[i].y = y;
            prev_bottom = Some(y + ht);
        }
        // backward pass: pull the stack up from the bottom bound
        let mut next_top: Option<f64> = None;
        for (k, &i) in idx.iter().enumerate().rev() {
            let (top, bottom) = bounds[k];
            let ht = out[i].h;
            let limit = match next_top {
                Some(nt) => (nt - p.gap).min(bottom),
                None => bottom,
            };
            if out[i].y + ht > limit {
                out[i].y = (limit - ht).max(top);
            }
            next_top = Some(out[i].y);
        }
    }
    // A manually enlarged PiP can span both flanks. Resolve those collisions vertically too, inside the HUD bounds.
    let overlaps = |a: Rect, b: Rect| {
        a.x < b.right() - 0.5
            && a.right() > b.x + 0.5
            && a.y < b.bottom() - 0.5
            && a.bottom() > b.y + 0.5
    };
    let mut crowded = false;
    for i in 0..out.len() {
        for j in 0..i {
            if overlaps(out[i], out[j]) {
                let proposed = out[j].bottom() + p.gap;
                let (_, bottom) = column_bounds(out[i].x, out[i].w, out[i].h, mon, huds, p);
                if proposed + out[i].h <= bottom {
                    out[i].y = proposed;
                } else {
                    crowded = true;
                }
            }
        }
    }
    crowded |= (0..out.len()).any(|i| (0..i).any(|j| overlaps(out[i], out[j])));
    // MIOS-PIP-CROWDED-BEGIN
    if crowded {
        // One shared top-to-bottom sequence (operator order) at a uniform scale, on each PiP's configured rail and
        // clear of every HUD bar that crosses either flank column.
        let mut order: Vec<usize> = (0..out.len()).collect();
        order.sort_by(|&a, &b| pips[a].y.total_cmp(&pips[b].y).then(a.cmp(&b)));
        let (mut top, mut bottom) = (mon.y + p.margin, mon.bottom() - p.margin);
        for &i in &order {
            let x = if rails[i] {
                mon.right() - p.margin - out[i].w
            } else {
                mon.x + p.margin
            };
            let (t, b) = column_bounds(x, out[i].w, out[i].h, mon, huds, p);
            top = top.max(t);
            bottom = bottom.min(b);
        }
        let sum = out.iter().map(|r| r.h).sum::<f64>();
        let fit = ((bottom - top - p.gap * out.len().saturating_sub(1) as f64).max(1.0)
            / sum.max(1.0))
        .min(1.0);
        let mut y = top;
        for &i in &order {
            let r = &mut out[i];
            r.w *= fit;
            r.h *= fit;
            r.x = if rails[i] {
                mon.right() - p.margin - r.w
            } else {
                mon.x + p.margin
            };
            r.y = y;
            y = r.bottom() + p.gap;
        }
    }
    // MIOS-PIP-CROWDED-END
    // Magnet-resize the free edge of each placed PiP against the non-PiP windows and the work area. It starts from this
    // pass's placement of the natural size, so it is a pure function of the pass input and the fixed point holds.
    // A snap that would make two PiPs collide is not taken (the packer's no-overlap invariant holds).
    if h.resize_snap > 0.0 && !others.is_empty() {
        let placed = out.clone();
        for i in 0..out.len() {
            let snapped = snap_resize_edges(placed[i], None, mon, huds, others, p, h.resize_snap);
            let collides = (0..out.len()).any(|j| {
                j != i
                    && [placed[j], out[j]]
                        .iter()
                        .any(|b| overlaps(snapped, *b) && !overlaps(placed[i], *b))
            });
            if !collides {
                out[i] = snapped;
            }
        }
    }
    // Emit the integer logical geometry the daemon applies. Magnets are thresholds: a fractional target 48.09 px from a
    // line rounds to 48 when applied and snaps on the next tick. Planning on integers makes re-planning the applied
    // geometry exact.
    for r in &mut out {
        *r = Rect::new(
            r.x.round(),
            r.y.round(),
            r.w.round().max(1.0),
            r.h.round().max(1.0),
        );
    }
    out
}

/// One semi-implicit Euler step of a damped spring; returns true once settled.
pub fn spring_step(pos: &mut f64, vel: &mut f64, target: f64, k: f64, c: f64, dt: f64) -> bool {
    let a = -k * (*pos - target) - c * *vel;
    *vel += a * dt;
    *pos += *vel * dt;
    if (*pos - target).abs() < 0.5 && vel.abs() < 2.0 {
        *pos = target;
        *vel = 0.0;
        true
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn p() -> Params {
        Params {
            left: true,
            right: true,
            margin: 16.0,
            gap: 12.0,
            hud_gap: 12.0,
            attract: 40.0,
            min_w_frac: 0.15,
            max_w_frac: 0.40,
            snap_width: 0.0,
            min_w_px: 0.0,
            size_snap: 0.0,
        }
    }
    const MON: Rect = Rect {
        x: 1920.0,
        y: 0.0,
        w: 1920.0,
        h: 1080.0,
    };

    #[test]
    fn fast_throw_crosses_rail_but_gentle_drag_and_small_pane_keep_their_side() {
        let mon = Rect::new(-1920.0, 100.0, 1920.0, 1080.0);
        let cur = Rect::new(-1800.0, 400.0, 400.0, 225.0);
        let thrown = throw_projection(cur, [2500.0, 0.0], 400.0, 400.0, 6000.0, 3200.0);
        assert!(thrown.cx() > mon.cx());
        assert!(plan(&[thrown], mon, &[], &p())[0].cx() > mon.cx());
        let gentle = throw_projection(cur, [200.0, 0.0], 400.0, 400.0, 6000.0, 3200.0);
        assert_eq!(gentle, cur);
        assert!(plan(&[gentle], mon, &[], &p())[0].cx() < mon.cx());
        let small = Rect::new(cur.x, cur.y, 200.0, 112.5);
        let light = throw_projection(small, [2500.0, 0.0], 400.0, 400.0, 6000.0, 3200.0);
        assert!(light.cx() < mon.cx(), "less area carries less momentum");
        let reverse = throw_projection(
            Rect::new(-500.0, 400.0, 400.0, 225.0),
            [-2500.0, 0.0],
            400.0,
            400.0,
            6000.0,
            3200.0,
        );
        assert!(reverse.cx() < mon.cx(), "both throw directions work");
        assert!(
            cur.cx() < mon.cx(),
            "position-only mutant cannot cross from this release"
        );
    }
    #[test]
    fn thrown_animation_is_bounded_by_offset_output_and_hud_geometry() {
        let mon = Rect::new(-1920.0, 100.0, 1920.0, 1080.0);
        let hud = Rect::new(-1920.0, 100.0, 1920.0, 60.0);
        for cur in [
            Rect::new(-3000.0, -500.0, 400.0, 225.0),
            Rect::new(8000.0, 9000.0, 400.0, 225.0),
        ] {
            let frame = bound_frame(cur, mon, &[hud], &p());
            assert!(frame.x >= mon.x && frame.right() <= mon.right());
            assert!(frame.y >= hud.bottom() + p().hud_gap && frame.bottom() <= mon.bottom());
        }
    }
    #[test]
    fn snaps_to_right_rail_and_keeps_free_y() {
        let t = plan(&[Rect::new(3000.0, 400.0, 453.0, 255.0)], MON, &[], &p());
        assert_eq!(t[0].x, 3840.0 - 16.0 - 453.0);
        assert_eq!(t[0].y, 400.0); // hover: far from any magnet line, y untouched
    }
    #[test]
    fn snaps_to_left_rail() {
        let t = plan(&[Rect::new(2100.0, 300.0, 453.0, 255.0)], MON, &[], &p());
        assert_eq!(t[0].x, 1936.0);
    }
    #[test]
    fn single_flank_config_forces_rail() {
        let mut q = p();
        q.left = false;
        let t = plan(&[Rect::new(1930.0, 300.0, 453.0, 255.0)], MON, &[], &q);
        assert_eq!(t[0].x, 3840.0 - 16.0 - 453.0);
    }
    #[test]
    fn magnetic_top_and_bottom_lines() {
        let t = plan(&[Rect::new(3300.0, 30.0, 453.0, 255.0)], MON, &[], &p());
        assert_eq!(t[0].y, 16.0);
        let t = plan(&[Rect::new(3300.0, 780.0, 453.0, 255.0)], MON, &[], &p());
        assert_eq!(t[0].y, 1080.0 - 16.0 - 255.0);
    }
    #[test]
    fn stack_never_overlaps_and_keeps_gap() {
        let a = Rect::new(3300.0, 100.0, 453.0, 255.0);
        let b = Rect::new(3300.0, 150.0, 453.0, 255.0);
        let t = plan(&[a, b], MON, &[], &p());
        assert!(t[1].y >= t[0].bottom() + 12.0 - 1e-9);
    }
    #[test]
    fn dock_pushes_column_up_and_topbar_pushes_down() {
        let dock = Rect::new(3600.0, 1016.0, 200.0, 56.0);
        let bar = Rect::new(3600.0, 8.0, 200.0, 28.0);
        let t = plan(
            &[Rect::new(3300.0, 900.0, 453.0, 255.0)],
            MON,
            &[dock],
            &p(),
        );
        assert!(t[0].bottom() <= 1016.0 - 12.0 + 1e-9);
        let t = plan(&[Rect::new(3300.0, 0.0, 453.0, 255.0)], MON, &[bar], &p());
        assert!(t[0].y >= 8.0 + 28.0 + 12.0 - 1e-9);
    }
    #[test]
    fn centered_hud_does_not_affect_flank_column() {
        let dock = Rect::new(2624.0, 1016.0, 512.0, 56.0);
        let t = plan(
            &[Rect::new(3300.0, 780.0, 453.0, 255.0)],
            MON,
            &[dock],
            &p(),
        );
        assert_eq!(t[0].y, 1080.0 - 16.0 - 255.0);
    }
    #[test]
    fn size_is_aspect_aware_and_clamped() {
        let t = plan(&[Rect::new(3000.0, 300.0, 1600.0, 900.0)], MON, &[], &p());
        assert!((t[0].w - 768.0).abs() < 1e-9);
        assert!((t[0].w / t[0].h - 1600.0 / 900.0).abs() < 1e-9);
        let t = plan(&[Rect::new(3000.0, 300.0, 100.0, 100.0)], MON, &[], &p());
        assert!((t[0].w - 288.0).abs() < 1e-9 && (t[0].h - 288.0).abs() < 1e-9);
    }
    #[test]
    fn plan_is_idempotent() {
        let a = Rect::new(3300.0, 100.0, 453.0, 255.0);
        let b = Rect::new(2100.0, 150.0, 453.0, 255.0);
        let t1 = plan(&[a, b], MON, &[], &p());
        let t2 = plan(&t1, MON, &[], &p());
        assert_eq!(t1, t2);
    }
    #[test]
    fn spring_converges_with_overshoot_bounded() {
        let (mut x, mut v) = (0.0, 0.0);
        let mut peak: f64 = 0.0;
        let mut done = false;
        for _ in 0..600 {
            done = spring_step(&mut x, &mut v, 100.0, 220.0, 18.0, 1.0 / 60.0);
            peak = peak.max(x);
            if done {
                break;
            }
        }
        assert!(done && x == 100.0);
        assert!(peak > 100.0 && peak < 125.0, "springy but bounded: {peak}");
    }
    #[test]
    fn negative_control_far_from_target_not_settled() {
        let (mut x, mut v) = (0.0, 0.0);
        assert!(!spring_step(&mut x, &mut v, 100.0, 220.0, 18.0, 1.0 / 60.0));
    }
}

#[cfg(test)]
mod flank_tests {
    use super::*;
    #[test]
    fn flank_uses_opening_geometry_and_global_margin() {
        assert_eq!(flank_width(1920.0, 960.0, 8.0), 464.0);
        assert_eq!(flank_width(3840.0, 1800.0, 16.0), 988.0);
        assert_eq!(flank_width(400.0, 400.0, 8.0), 0.0);
    }
    #[test]
    fn launch_anchor_is_resolution_aware_and_stays_on_the_rail() {
        let margin = 8.0;
        for (mw, mh) in [(1920.0, 1080.0), (2560.0, 1440.0), (3840.0, 2160.0)] {
            let mon = Rect::new(0.0, 0.0, mw, mh);
            let width = flank_width(mw, mw * 0.5, margin).max(160.0);
            let height = width * 9.0 / 16.0;
            let (x, y) = launch_anchor(mon, width, height, margin);
            assert!((x + width + margin - mw).abs() < 0.01, "{mw}x{mh} x={x}");
            assert!((y - margin).abs() < 0.01, "{mw}x{mh} y={y}");
            assert!(x >= 0.0 && y >= 0.0 && x + width <= mw && y + height <= mh);
        }
        let portrait = Rect::new(0.0, 0.0, 1080.0, 1920.0);
        let (x, y) = launch_anchor(portrait, 240.0, 426.0, 8.0);
        assert_eq!((x, y), (8.0, 8.0));
    }
    #[test]
    fn tall_content_fits_without_changing_aspect() {
        let p = Params {
            left: true,
            right: true,
            margin: 8.0,
            gap: 8.0,
            hud_gap: 8.0,
            attract: 48.0,
            min_w_frac: 0.2,
            max_w_frac: 0.4,
            snap_width: 0.0,
            min_w_px: 0.0,
            size_snap: 0.0,
        };
        let (w, h) = clamp_size(
            Rect::new(0.0, 0.0, 200.0, 1200.0),
            Rect::new(0.0, 0.0, 1920.0, 964.0),
            &p,
        );
        assert!(h <= 948.0);
        assert!((w / h - 1.0 / 6.0).abs() < 1e-9);
    }
}

#[cfg(test)]
mod collision_tests {
    use super::*;
    fn p() -> Params {
        Params {
            left: true,
            right: true,
            margin: 8.0,
            gap: 8.0,
            hud_gap: 8.0,
            attract: 48.0,
            min_w_frac: 0.24,
            max_w_frac: 0.24,
            snap_width: 0.0,
            min_w_px: 0.0,
            size_snap: 0.0,
        }
    }
    fn overlap(a: Rect, b: Rect) -> bool {
        a.x < b.right() - 0.1
            && a.right() > b.x + 0.1
            && a.y < b.bottom() - 0.1
            && a.bottom() > b.y + 0.1
    }
    #[test]
    fn crowded_column_uses_the_other_flank_then_squeezes_without_overlap() {
        let mon = Rect::new(0.0, 44.0, 1920.0, 964.0);
        for count in [2, 3, 4, 8] {
            let input = vec![Rect::new(1500.0, 200.0, 460.0, 300.0); count];
            let out = plan(&input, mon, &[], &p());
            assert_eq!(out.len(), count);
            for (i, a) in out.iter().enumerate() {
                assert!(a.y >= mon.y && a.bottom() <= mon.bottom() + 0.1);
                assert!(
                    (a.w / a.h - 460.0 / 300.0).abs() <= 1.0 / a.h + 1.0 / a.w,
                    "aspect within integer rounding: {a:?}"
                );
                for b in &out[i + 1..] {
                    assert!(!overlap(*a, *b), "{count}: {out:?}");
                }
            }
        }
    }
    #[test]
    fn moving_one_pip_changes_its_neighbors_target() {
        let mon = Rect::new(0.0, 0.0, 1920.0, 1080.0);
        let input = [
            Rect::new(1500.0, 100.0, 460.0, 260.0),
            Rect::new(1500.0, 180.0, 460.0, 260.0),
        ];
        let out = plan(&input, mon, &[], &p());
        assert!(out[1].y >= out[0].bottom() + p().gap);
        assert!(!overlap(out[0], out[1]));
    }
}

#[cfg(test)]
mod resize_tests {
    use super::*;
    #[test]
    fn smaller_and_larger_sizes_remain_free_with_a_launch_width_magnet() {
        let p = Params {
            left: true,
            right: true,
            margin: 8.0,
            gap: 8.0,
            hud_gap: 8.0,
            attract: 24.0,
            min_w_frac: 0.02,
            max_w_frac: 1.0,
            snap_width: 464.0,
            min_w_px: 0.0,
            size_snap: 24.0,
        };
        let mon = Rect::new(0.0, 44.0, 1920.0, 964.0);
        for width in [180.0, 320.0, 700.0, 1000.0] {
            let (w, h) = clamp_size(Rect::new(0.0, 0.0, width, width / 2.0), mon, &p);
            assert_eq!(w, width);
            assert_eq!(h, width / 2.0);
        }
        for width in [444.0, 464.0, 480.0] {
            assert_eq!(
                clamp_size(Rect::new(0.0, 0.0, width, width / 2.0), mon, &p).0,
                464.0
            );
        }
    }
}

#[cfg(test)]
mod enlarged_collision_tests {
    use super::*;
    #[test]
    fn manually_enlarged_windows_do_not_overlap_the_opposite_flank() {
        let p = Params {
            left: true,
            right: true,
            margin: 8.0,
            gap: 8.0,
            hud_gap: 8.0,
            attract: 24.0,
            min_w_frac: 0.02,
            max_w_frac: 1.0,
            snap_width: 464.0,
            min_w_px: 0.0,
            size_snap: 24.0,
        };
        let mon = Rect::new(0.0, 44.0, 1920.0, 964.0);
        let out = plan(
            &[
                Rect::new(0.0, 100.0, 1000.0, 620.0),
                Rect::new(900.0, 200.0, 1200.0, 700.0),
            ],
            mon,
            &[],
            &p,
        );
        let a = out[0];
        let b = out[1];
        assert!(
            a.right() <= b.x || b.right() <= a.x || a.bottom() <= b.y || b.bottom() <= a.y,
            "{out:?}"
        );
        assert!(out
            .iter()
            .all(|r| r.y >= mon.y && r.bottom() <= mon.bottom()));
    }
}

#[cfg(test)]
mod pack_tests {
    use super::*;
    fn p() -> Params {
        Params {
            left: true,
            right: true,
            margin: 8.0,
            gap: 8.0,
            hud_gap: 8.0,
            attract: 48.0,
            min_w_frac: 0.02,
            max_w_frac: 1.0,
            snap_width: 464.0,
            min_w_px: 160.0,
            size_snap: 24.0,
        }
    }
    fn overlap(a: Rect, b: Rect) -> bool {
        a.x < b.right() - 0.5
            && a.right() > b.x + 0.5
            && a.y < b.bottom() - 0.5
            && a.bottom() > b.y + 0.5
    }
    fn check(out: &[Rect], mon: Rect, huds: &[Rect], q: &Params) {
        for (i, a) in out.iter().enumerate() {
            assert!(
                a.x >= mon.x + q.margin - 0.5
                    && a.right() <= mon.right() - q.margin + 0.5
                    && a.y >= mon.y + q.margin - 0.5
                    && a.bottom() <= mon.bottom() - q.margin + 0.5,
                "outside the work area: {a:?}"
            );
            let on_rail = (a.x - (mon.x + q.margin)).abs() < 0.5
                || (a.right() - (mon.right() - q.margin)).abs() < 0.5;
            assert!(on_rail, "off the rails: {a:?}");
            for h in huds {
                assert!(!overlap(*a, *h), "PiP {a:?} under HUD {h:?}");
            }
            for b in &out[..i] {
                assert!(!overlap(*a, *b), "PiPs collide: {a:?} {b:?}");
            }
        }
    }
    fn lcg(seed: &mut u64) -> f64 {
        *seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((*seed >> 33) as f64) / ((1u64 << 31) as f64)
    }
    #[test]
    fn six_pips_fill_both_rails_without_collisions() {
        let mon = Rect::new(0.0, 44.0, 1920.0, 964.0);
        let q = p();
        let pips: Vec<Rect> = (0..6)
            .map(|i| {
                Rect::new(
                    if i % 3 == 0 { 40.0 } else { 1400.0 },
                    100.0 + i as f64 * 60.0,
                    464.0,
                    261.0,
                )
            })
            .collect();
        let out = plan(&pips, mon, &[], &q);
        check(&out, mon, &[], &q);
        assert!(
            out.iter().any(|r| r.x < mon.cx()) && out.iter().any(|r| r.x > mon.cx()),
            "both rails used: {out:?}"
        );
        assert!(
            out.iter().all(|r| (r.w - 464.0).abs() < 0.5),
            "three per rail fit at the launch width: {out:?}"
        );
    }
    #[test]
    fn crowded_fallback_stays_clear_of_hud_bars_inside_the_work_area() {
        // An unreserved full-width bar inside the work area (auto-hide topbar shown) and two enlarged PiPs spanning both flanks.
        let mon = Rect::new(0.0, 0.0, 1920.0, 1080.0);
        let q = p();
        let bar = Rect::new(0.0, 0.0, 1920.0, 44.0);
        let input = [
            Rect::new(0.0, 100.0, 1000.0, 620.0),
            Rect::new(900.0, 200.0, 1200.0, 700.0),
        ];
        let out = plan(&input, mon, &[bar], &q);
        check(&out, mon, &[bar], &q);
        // Every single pass must already be clean: the fixed-point loop is capped, so a later pass cannot be relied on to
        // repair a crowded squeeze that ran under the bar (the old fallback started at mon.y+margin).
        check(
            &plan_once(&input, &[], mon, &[bar], &[], &q, &Handling::default()),
            mon,
            &[bar],
            &q,
        );
    }
    #[test]
    fn packing_is_stable_for_random_sets() {
        let mut seed = 7u64;
        for case in 0..300 {
            let mon = Rect::new(0.0, 44.0, 1920.0, 964.0);
            let q = p();
            let n = 1 + (lcg(&mut seed) * 7.0) as usize;
            let pips: Vec<Rect> = (0..n)
                .map(|_| {
                    let w = 120.0 + lcg(&mut seed) * 1300.0;
                    let a = 0.5 + lcg(&mut seed) * 1.5;
                    Rect::new(
                        lcg(&mut seed) * 1800.0,
                        44.0 + lcg(&mut seed) * 900.0,
                        w,
                        w / a,
                    )
                })
                .collect();
            let huds = [Rect::new(0.0, 44.0, 1920.0, 40.0)];
            let out = plan(&pips, mon, &huds, &q);
            check(&out, mon, &huds, &q);
            // The daemon applies integer geometry and re-plans from it (with the unchanged natural sizes) on the next tick.
            let again = plan(&replan_input(&out, &pips), mon, &huds, &q);
            // The daemon re-animates a settled PiP only when its target differs by SETTLE_PX or more.
            for (a, b) in out.iter().zip(&again) {
                assert!(
                    (a.x - b.x).abs() < SETTLE_PX
                        && (a.y - b.y).abs() < SETTLE_PX
                        && (a.w - b.w).abs() < SETTLE_PX
                        && (a.h - b.h).abs() < SETTLE_PX,
                    "case {case}: settled layout moves again {a:?} -> {b:?} (input {pips:?})"
                );
            }
        }
    }
    /// Small outputs (a phone or a squeezed nested session) with more PiPs than fit at min_width_px: the overfull squeeze
    /// wins over the minimum (no overlap, never under a HUD) and the clamp never fights it tick to tick.
    #[test]
    fn overfull_small_outputs_squeeze_below_the_minimum_without_jitter() {
        let mut seed = 23u64;
        let q = p();
        for (case, mon) in [
            Rect::new(0.0, 176.0, 900.0, 324.0),
            Rect::new(0.0, 132.0, 1288.0, 556.0),
            Rect::new(0.0, 44.0, 412.0, 800.0),
        ]
        .into_iter()
        .cycle()
        .take(240)
        .enumerate()
        {
            let n = 6 + (lcg(&mut seed) * 7.0) as usize;
            let pips: Vec<Rect> = (0..n)
                .map(|_| {
                    let w = 160.0 + lcg(&mut seed) * 400.0;
                    Rect::new(
                        lcg(&mut seed) * mon.w,
                        mon.y + lcg(&mut seed) * mon.h,
                        w,
                        w / (1.2 + lcg(&mut seed) * 1.2),
                    )
                })
                .collect();
            let huds = [Rect::new(mon.x, mon.y - 40.0, mon.w, 40.0)];
            let out = plan(&pips, mon, &huds, &q);
            check(&out, mon, &huds, &q);
            for again in [plan(&replan_input(&out, &pips), mon, &huds, &q)] {
                for (a, b) in out.iter().zip(&again) {
                    assert!(
                        (a.x - b.x).abs() < SETTLE_PX
                            && (a.y - b.y).abs() < SETTLE_PX
                            && (a.w - b.w).abs() < SETTLE_PX
                            && (a.h - b.h).abs() < SETTLE_PX,
                        "case {case}: squeezed layout moves again {a:?} -> {b:?}"
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod size_snap_tests {
    use super::*;
    fn p() -> Params {
        Params {
            left: true,
            right: true,
            margin: 8.0,
            gap: 8.0,
            hud_gap: 8.0,
            attract: 48.0,
            min_w_frac: 0.02,
            max_w_frac: 1.0,
            snap_width: 464.0,
            min_w_px: 160.0,
            size_snap: 24.0,
        }
    }
    const MON: Rect = Rect {
        x: 0.0,
        y: 44.0,
        w: 1920.0,
        h: 964.0,
    };
    #[test]
    fn smaller_than_the_minimum_springs_back_to_it() {
        let (w, h) = clamp_size(Rect::new(0.0, 0.0, 60.0, 34.0), MON, &p());
        assert_eq!(w, 160.0);
        assert!((w / h - 60.0 / 34.0).abs() < 1e-9);
    }
    #[test]
    fn near_the_minimum_snaps_to_it_and_free_sizes_stay() {
        assert_eq!(
            clamp_size(Rect::new(0.0, 0.0, 180.0, 100.0), MON, &p()).0,
            160.0
        );
        assert_eq!(
            clamp_size(Rect::new(0.0, 0.0, 200.0, 100.0), MON, &p()).0,
            200.0
        );
    }
    #[test]
    fn the_maximum_keeps_the_aspect_inside_the_work_area_and_snaps() {
        let q = p();
        let (w, h) = clamp_size(Rect::new(0.0, 0.0, 1900.0, 1069.0), MON, &q);
        assert!(
            h <= MON.h - 2.0 * q.margin + 1e-9 && (w / h - 1900.0 / 1069.0).abs() < 1e-9,
            "{w}x{h}"
        );
        let max = w;
        let (w2, _) = clamp_size(
            Rect::new(0.0, 0.0, max - 20.0, (max - 20.0) * 1069.0 / 1900.0),
            MON,
            &q,
        );
        assert!(
            (w2 - max).abs() < 1e-6,
            "inside size_snap of the maximum snaps to it: {w2} vs {max}"
        );
        let (w3, _) = clamp_size(
            Rect::new(0.0, 0.0, max - 60.0, (max - 60.0) * 1069.0 / 1900.0),
            MON,
            &q,
        );
        assert!(
            (w3 - (max - 60.0)).abs() < 1e-9,
            "outside size_snap stays free"
        );
    }
    #[test]
    fn zero_snap_range_disables_magnets() {
        let mut q = p();
        q.size_snap = 0.0;
        assert_eq!(
            clamp_size(Rect::new(0.0, 0.0, 470.0, 264.0), MON, &q).0,
            470.0
        );
    }
}

/// The behaviour merged from the mios-pip-resize-gravity branch: magnet-resize, the motion-anchored rail choice,
/// portrait rails and the flick mass model, and the fixed-point invariant they must keep.
#[cfg(test)]
mod resize_snap_and_throw_tests {
    use super::*;

    fn p() -> Params {
        Params {
            left: true,
            right: true,
            margin: 8.0,
            gap: 8.0,
            hud_gap: 8.0,
            attract: 48.0,
            min_w_frac: 0.02,
            max_w_frac: 1.0,
            snap_width: 464.0,
            min_w_px: 160.0,
            size_snap: 24.0,
        }
    }
    /// The shipped [desktop.pip_gravity] values: inertia model, magnet-resize and the anchored rail swap on.
    fn on() -> Handling {
        Handling {
            resize_snap: 32.0,
            rail_swap: 120.0,
            rail_swap_travel_frac: 0.25,
            mass: MassModel::Inertia,
        }
    }
    /// The shipped [desktop.pip_gravity.flick] values with mass_model = "flick".
    fn flick() -> Handling {
        Handling {
            mass: MassModel::Flick(Flick {
                min_mass: 0.1,
                swap_speed: [150.0, 30.0],
                swap_distance: [0.5, 0.05],
                pull: [0.6, 0.04],
                stiffness: [0.7, 0.03],
                velocity_smoothing: 0.6,
            }),
            ..on()
        }
    }
    const MON: Rect = Rect {
        x: 0.0,
        y: 44.0,
        w: 1920.0,
        h: 964.0,
    };
    const LAND: Rect = Rect {
        x: 0.0,
        y: 0.0,
        w: 1920.0,
        h: 1080.0,
    };
    const TALL: Rect = Rect {
        x: 0.0,
        y: 0.0,
        w: 1080.0,
        h: 1920.0,
    };
    fn lcg(seed: &mut u64) -> f64 {
        *seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((*seed >> 33) as f64) / ((1u64 << 31) as f64)
    }
    fn overlap(a: Rect, b: Rect) -> bool {
        a.x < b.right() - 0.5
            && a.right() > b.x + 0.5
            && a.y < b.bottom() - 0.5
            && a.bottom() > b.y + 0.5
    }

    #[test]
    fn magnetic_left_edge_snap_to_adjacent_window_8px_gap() {
        // A tiled window on the left half; the PiP's right edge rests on the right rail (1920 - 8).
        let spotify = Rect::new(0.0, 44.0, 960.0, 964.0);
        let initial = Rect::new(1448.0, 44.0, 464.0, 964.0);
        // The operator drags the left edge to 962: 6 px from 960 + 8.
        let cur = Rect::new(962.0, 44.0, 950.0, 964.0);
        let snapped = snap_resize_edges(cur, Some(initial), MON, &[], &[spotify], &p(), 32.0);
        assert_eq!(snapped.x, 968.0, "left edge snaps to other.right + gap");
        assert_eq!(snapped.right(), 1912.0, "right edge remains anchored");
        assert_eq!(snapped.w, 944.0);
        assert_eq!(
            snapped.x - spotify.right(),
            8.0,
            "inter-window margin is exactly the gap"
        );
    }

    #[test]
    fn magnetic_right_edge_snap_to_adjacent_window_8px_gap() {
        let other = Rect::new(1000.0, 44.0, 912.0, 964.0);
        let initial = Rect::new(8.0, 44.0, 464.0, 964.0);
        let cur = Rect::new(8.0, 44.0, 976.0, 964.0); // right edge 984, 8 px from 1000 - 8
        let snapped = snap_resize_edges(cur, Some(initial), MON, &[], &[other], &p(), 32.0);
        assert_eq!(snapped.x, 8.0, "left edge remains anchored");
        assert_eq!(
            snapped.right(),
            992.0,
            "right edge snaps to other.left - gap"
        );
        assert_eq!(other.x - snapped.right(), 8.0);
    }

    #[test]
    fn workarea_hud_top_and_bottom_snap() {
        let initial = Rect::new(1000.0, 200.0, 464.0, 400.0);
        let cur_top = Rect::new(1000.0, 50.0, 464.0, 550.0);
        let snapped_top = snap_resize_edges(cur_top, Some(initial), MON, &[], &[], &p(), 32.0);
        assert_eq!(
            snapped_top.y,
            MON.y + 8.0,
            "top edge snaps to the work-area margin"
        );
        assert_eq!(
            snapped_top.bottom(),
            initial.bottom(),
            "bottom edge remains anchored"
        );
        let cur_bot = Rect::new(1000.0, 200.0, 464.0, 795.0);
        let snapped_bot = snap_resize_edges(cur_bot, Some(initial), MON, &[], &[], &p(), 32.0);
        assert_eq!(snapped_bot.y, initial.y, "top edge remains anchored");
        assert_eq!(snapped_bot.bottom(), MON.bottom() - 8.0);
        // A HUD bar above the pane moves the top line below it.
        let bar = Rect::new(900.0, 44.0, 800.0, 40.0);
        let under = snap_resize_edges(
            Rect::new(1000.0, 100.0, 464.0, 500.0),
            Some(initial),
            MON,
            &[bar],
            &[],
            &p(),
            32.0,
        );
        assert_eq!(
            under.y,
            bar.bottom() + 8.0,
            "the top line sits hud_gap below the bar"
        );
    }

    #[test]
    fn negative_control_outside_proximity_or_switched_off_does_not_snap() {
        let spotify = Rect::new(0.0, 44.0, 960.0, 964.0);
        let initial = Rect::new(1448.0, 44.0, 464.0, 964.0);
        let cur = Rect::new(900.0, 44.0, 1012.0, 964.0); // 68 px from 968
        assert_eq!(
            snap_resize_edges(cur, Some(initial), MON, &[], &[spotify], &p(), 32.0),
            cur
        );
        let near = Rect::new(962.0, 44.0, 950.0, 964.0);
        assert_eq!(
            snap_resize_edges(near, Some(initial), MON, &[], &[spotify], &p(), 0.0),
            near,
            "0 = off"
        );
    }

    #[test]
    fn max_ratio_relaxation_user_resized_large_pip() {
        let q = p();
        let large = Rect::new(712.0, 44.0, 1200.0, 900.0);
        assert_eq!(
            clamp_size(large, MON, &q),
            (1200.0, 900.0),
            "a large resize is not force-shrunk"
        );
        let out = plan(&[large], MON, &[], &q);
        assert_eq!((out[0].w, out[0].h), (1200.0, 900.0));
    }

    #[test]
    fn height_is_bounded_by_the_width_fraction_of_the_output_height() {
        // A tall pane on a portrait output with max_width_frac 0.4: the height bound is 0.4 of the output height.
        let mut q = p();
        q.max_w_frac = 0.4;
        q.size_snap = 0.0;
        let (w, h) = clamp_size(Rect::new(0.0, 0.0, 600.0, 1600.0), TALL, &q);
        assert!(h <= 0.4 * TALL.h + 1e-9, "{w}x{h}");
        assert!(
            (w / h - 600.0 / 1600.0).abs() < 1e-9,
            "aspect kept: {w}x{h}"
        );
    }

    #[test]
    fn mass_scaling_flick_threshold_large_less_than_small() {
        let h = flick();
        let small = Rect::new(0.0, 0.0, 200.0, 150.0);
        let large = Rect::new(0.0, 0.0, 1200.0, 900.0);
        let mass = |r: Rect| mass_factor(r.w, r.h, LAND, 0.1);
        assert!(mass(large) > mass(small));
        let (v_small, v_large) = (
            h.swap_speed(small, LAND).unwrap(),
            h.swap_speed(large, LAND).unwrap(),
        );
        assert!(
            v_large < v_small,
            "a larger PiP swaps on less flick ({v_large} < {v_small})"
        );
        let (d_small, d_large) = (
            h.swap_distance(small, LAND, 700.0).unwrap(),
            h.swap_distance(large, LAND, 700.0).unwrap(),
        );
        assert!(
            d_large < d_small,
            "a larger PiP swaps on less drag ({d_large} < {d_small})"
        );
        // The inertia model has no speed threshold and a size-independent distance.
        let inertia = on();
        assert_eq!(inertia.swap_speed(large, LAND), None);
        assert_eq!(
            inertia.swap_distance(small, LAND, 700.0),
            inertia.swap_distance(large, LAND, 700.0)
        );
        assert_eq!(
            Handling::default().swap_distance(small, LAND, 700.0),
            None,
            "0 = position-only"
        );
    }

    #[test]
    fn gravity_snappiness_small_greater_than_large() {
        let h = flick();
        let pull_small = h.pull(48.0, 200.0, 150.0, LAND);
        let pull_large = h.pull(48.0, 1200.0, 900.0, LAND);
        assert!(pull_small > pull_large, "{pull_small} > {pull_large}");
        let k_small = h.stiffness(260.0, 200.0, 150.0, LAND);
        let k_large = h.stiffness(260.0, 1200.0, 900.0, LAND);
        assert!(k_small > k_large, "{k_small} > {k_large}");
        // The inertia model leaves both untouched.
        assert_eq!(on().pull(48.0, 200.0, 150.0, LAND), 48.0);
        assert_eq!(on().stiffness(260.0, 1200.0, 900.0, LAND), 260.0);
        assert!(
            on().throws() && !h.throws(),
            "only the inertia model projects a throw"
        );
    }

    #[test]
    fn landscape_flick_for_any_size_pip() {
        let q = p();
        let large = Rect::new(712.0, 100.0, 1200.0, 800.0); // on the right rail
        let flick_left = Motion {
            anchor: Some(large),
            anchor_rail: Some(true),
            velocity: [-250.0, 0.0],
        };
        assert!(
            !pick_rail(large, Some(&flick_left), LAND, &q, &flick(), false),
            "a leftward flick swaps"
        );
        let out = plan_with_motion(&[large], &[flick_left], LAND, &[], &[], &q, &flick());
        assert_eq!(out[0].x, LAND.x + q.margin, "lands on the left rail");
        assert_eq!(
            (out[0].w, out[0].h),
            (1200.0, 800.0),
            "the resized size is kept on landing"
        );
        // Negative controls: a weak flick keeps the rail, and the inertia model never reads the speed.
        let weak = Motion {
            velocity: [-50.0, 0.0],
            ..flick_left
        };
        assert!(pick_rail(large, Some(&weak), LAND, &q, &flick(), false));
        assert!(pick_rail(large, Some(&flick_left), LAND, &q, &on(), false));
    }

    #[test]
    fn portrait_flick_for_any_size_pip() {
        let q = p();
        let large = Rect::new(8.0, 8.0, 900.0, 600.0); // on the top rail
        let flick_down = Motion {
            anchor: Some(large),
            anchor_rail: Some(false),
            velocity: [0.0, 350.0],
        };
        assert!(
            pick_rail(large, Some(&flick_down), TALL, &q, &flick(), true),
            "a downward flick swaps to the bottom"
        );
        let out = plan_with_motion(&[large], &[flick_down], TALL, &[], &[], &q, &flick());
        assert_eq!(
            out[0].y,
            TALL.bottom() - q.margin - 600.0,
            "lands on the bottom rail"
        );
        assert_eq!((out[0].w, out[0].h), (900.0, 600.0));
        let up = Motion {
            velocity: [0.0, -350.0],
            ..flick_down
        };
        assert!(
            !pick_rail(large, Some(&up), TALL, &q, &flick(), true),
            "an upward flick on the top rail stays"
        );
    }

    #[test]
    fn portrait_outputs_stack_on_top_and_bottom_rails() {
        let q = p();
        let a = Rect::new(100.0, 300.0, 400.0, 225.0);
        let b = Rect::new(600.0, 1500.0, 400.0, 225.0);
        let out = plan(&[a, b], TALL, &[], &q);
        assert_eq!(
            (out[0].x, out[0].y),
            (8.0, 8.0),
            "upper-left half: top-left corner"
        );
        assert_eq!(
            (out[1].x, out[1].y),
            (1080.0 - 8.0 - 400.0, 1920.0 - 8.0 - 225.0),
            "bottom-right corner"
        );
        // Control: a landscape output keeps the free height.
        let free = plan(&[Rect::new(1500.0, 400.0, 400.0, 225.0)], LAND, &[], &q);
        assert_eq!(free[0].y, 400.0);
        // A single configured flank still forces the column; the top/bottom rail is independent of it.
        let mut right = q.clone();
        right.left = false;
        let out = plan(&[a, b], TALL, &[], &right);
        assert!(out.iter().all(|r| r.right() == 1080.0 - 8.0), "{out:?}");
        assert_eq!((out[0].y, out[1].y), (8.0, 1920.0 - 8.0 - 225.0));
        // A bottom-rail stack under a dock never sits under it.
        let dock = Rect::new(0.0, 1860.0, 1080.0, 60.0);
        let out = plan(&[b], TALL, &[dock], &q);
        assert!(out[0].bottom() <= dock.y - q.hud_gap, "{out:?}");
    }

    #[test]
    fn a_drag_far_enough_from_its_start_swaps_rails_under_the_default_model() {
        let q = p();
        let settled = Rect::new(1448.0, 300.0, 464.0, 261.0); // right rail of LAND
        let drag = |dx: f64| Rect::new(settled.x - dx, settled.y, settled.w, settled.h);
        let motion = Motion {
            anchor: Some(settled),
            anchor_rail: Some(true),
            velocity: [-5000.0, 0.0],
        };
        let target =
            |cur: Rect, m: &[Motion]| plan_with_motion(&[cur], m, LAND, &[], &[], &q, &on())[0];
        assert_eq!(
            target(drag(130.0), &[motion]).x,
            8.0,
            "130 px >= rail_swap_px: the left rail"
        );
        assert_eq!(
            target(drag(60.0), &[motion]).x,
            1448.0,
            "a short drag keeps the rail, whatever its speed"
        );
        assert_eq!(
            target(drag(130.0), &[]).x,
            1448.0,
            "without the drag state only the centre line counts"
        );
        // A settled pane (no anchor) is never swapped by where it sits, only by crossing the centre.
        let resting = Motion {
            anchor: None,
            ..motion
        };
        assert_eq!(target(drag(130.0), &[resting]).x, 1448.0);
        assert_eq!(
            target(drag(800.0), &[resting]).x,
            8.0,
            "crossing the centre still swaps"
        );
    }

    #[test]
    fn a_settled_stack_on_a_portrait_rail_keeps_its_rails() {
        let q = p();
        let pips = [
            Rect::new(8.0, 1300.0, 600.0, 338.0),
            Rect::new(8.0, 1574.0, 600.0, 338.0),
        ];
        let resting = [Motion {
            anchor: None,
            anchor_rail: Some(true),
            velocity: [0.0; 2],
        }; 2];
        let out = plan_with_motion(&pips, &resting, TALL, &[], &[], &q, &on());
        assert!(
            out.iter().all(|r| r.cy() > TALL.cy()),
            "both stay on the bottom rail: {out:?}"
        );
        assert!(!overlap(out[0], out[1]));
        let again = plan_with_motion(
            &replan_input(&out, &pips),
            &resting,
            TALL,
            &[],
            &[],
            &q,
            &on(),
        );
        assert_eq!(out, again);
    }

    #[test]
    fn magnet_resize_snaps_a_rail_pips_inner_edge_off_a_tiled_window() {
        let q = p();
        let tiled = Rect::new(0.0, 52.0, 970.0, 940.0); // right edge 970: the target is 978
        let natural = Rect::new(1000.0, 100.0, 930.0, 523.0); // right rail: x = 1912 - 930 = 982
        let out = plan_with_motion(&[natural], &[], MON, &[], &[tiled], &q, &on());
        assert_eq!((out[0].x, out[0].right()), (978.0, 1912.0), "{out:?}");
        assert_eq!(out[0].h, 523.0, "the snap moves one edge only");
        // Re-planning the applied geometry with the natural size reproduces it exactly.
        assert_eq!(
            plan_with_motion(
                &replan_input(&out, &[natural]),
                &[],
                MON,
                &[],
                &[tiled],
                &q,
                &on()
            ),
            out
        );
        // Negative controls: switched off, or no window near, the rail placement stands.
        let off = Handling {
            resize_snap: 0.0,
            ..on()
        };
        assert_eq!(
            plan_with_motion(&[natural], &[], MON, &[], &[tiled], &q, &off)[0].x,
            982.0
        );
        let far = Rect::new(0.0, 52.0, 900.0, 940.0);
        assert_eq!(
            plan_with_motion(&[natural], &[], MON, &[], &[far], &q, &on())[0].x,
            982.0
        );
    }

    /// The natural-size invariant with magnet-resize on: re-planning the applied geometry with the unchanged natural
    /// sizes (and the same non-PiP windows and drag state) is idempotent, exactly.
    #[test]
    fn magnet_resize_and_rail_choice_keep_replans_idempotent() {
        let q = p();
        let mut seed = 31u64;
        let (mut snapped, mut cases) = (0, 0);
        for (case, mon) in [MON, LAND, TALL, Rect::new(-1920.0, 100.0, 1920.0, 1080.0)]
            .into_iter()
            .cycle()
            .take(400)
            .enumerate()
        {
            let h = if case % 3 == 2 { flick() } else { on() };
            let n = 1 + (lcg(&mut seed) * 5.0) as usize;
            let pips: Vec<Rect> = (0..n)
                .map(|_| {
                    let w = 160.0 + lcg(&mut seed) * 900.0;
                    Rect::new(
                        mon.x + lcg(&mut seed) * mon.w,
                        mon.y + lcg(&mut seed) * mon.h,
                        w,
                        w / (0.6 + lcg(&mut seed) * 1.4),
                    )
                })
                .collect();
            let others: Vec<Rect> = (0..(lcg(&mut seed) * 4.0) as usize)
                .map(|_| {
                    let w = 200.0 + lcg(&mut seed) * mon.w * 0.6;
                    let ht = 200.0 + lcg(&mut seed) * mon.h * 0.4;
                    Rect::new(
                        mon.x + lcg(&mut seed) * (mon.w - w),
                        mon.y + lcg(&mut seed) * (mon.h - ht),
                        w,
                        ht,
                    )
                })
                .collect();
            let motions: Vec<Motion> = pips
                .iter()
                .map(|r| Motion {
                    anchor: (lcg(&mut seed) < 0.5)
                        .then(|| Rect::new(r.x + (lcg(&mut seed) - 0.5) * 600.0, r.y, r.w, r.h)),
                    anchor_rail: Some(lcg(&mut seed) < 0.5),
                    velocity: [
                        (lcg(&mut seed) - 0.5) * 2000.0,
                        (lcg(&mut seed) - 0.5) * 2000.0,
                    ],
                })
                .collect();
            let huds = [Rect::new(mon.x, mon.y, mon.w, 40.0)];
            let out = plan_with_motion(&pips, &motions, mon, &huds, &others, &q, &h);
            let again = plan_with_motion(
                &replan_input(&out, &pips),
                &motions,
                mon,
                &huds,
                &others,
                &q,
                &h,
            );
            let third = plan_with_motion(
                &replan_input(&again, &pips),
                &motions,
                mon,
                &huds,
                &others,
                &q,
                &h,
            );
            assert_eq!(
                again, out,
                "case {case}: a settled layout moves again (pips {pips:?}, others {others:?})"
            );
            assert_eq!(third, again, "case {case}");
            for o in &out {
                assert!(
                    o.x >= mon.x
                        && o.right() <= mon.right()
                        && o.y >= mon.y
                        && o.bottom() <= mon.bottom(),
                    "case {case}: {o:?} leaves the output"
                );
            }
            let plain = plan_with_motion(&pips, &motions, mon, &huds, &[], &q, &h);
            if plain != out {
                snapped += 1;
            }
            for i in 0..out.len() {
                for j in 0..i {
                    assert!(
                        overlap(plain[i], plain[j]) || !overlap(out[i], out[j]),
                        "case {case}: magnet-resize made PiPs collide: {out:?}"
                    );
                }
            }
            cases += 1;
        }
        assert!(
            snapped >= 5,
            "magnet-resize must act in the sample: {snapped}/{cases}"
        );
    }
}
