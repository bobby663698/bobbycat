// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

//! Scalar keyframes, easing and fades shared by native and WebAssembly clients.

/// How a key is approached from the one before it: a CSS timing function,
/// as its two control points.
///
/// Four numbers rather than a handful of named shapes, because the named
/// shapes are four numbers each and a curve editor is not - the panel hands
/// people a bezier to drag, and the presets below are what its chips write.
/// The endpoints are pinned at (0,0) and (1,1), so only the middle two
/// points are stored, and `x` is clamped into `0..=1` where a legal timing
/// function keeps it.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Ease {
    /// First control point's x, `0..=1`.
    pub x1: f64,
    /// First control point's y; may overshoot.
    pub y1: f64,
    /// Second control point's x, `0..=1`.
    pub x2: f64,
    /// Second control point's y; may overshoot.
    pub y2: f64,
}

impl Default for Ease {
    fn default() -> Self {
        Ease::LINEAR
    }
}

impl Ease {
    /// A straight line.
    pub const LINEAR: Ease = Ease::new(0.0, 0.0, 1.0, 1.0);
    /// Starts slow, arrives fast. CSS `ease-in`.
    pub const IN: Ease = Ease::new(0.42, 0.0, 1.0, 1.0);
    /// Starts fast, arrives slow. CSS `ease-out`.
    pub const OUT: Ease = Ease::new(0.0, 0.0, 0.58, 1.0);
    /// Slow at both ends. CSS `ease-in-out`.
    pub const IN_OUT: Ease = Ease::new(0.42, 0.0, 0.58, 1.0);

    /// The four control-point numbers, as given.
    pub const fn new(x1: f64, y1: f64, x2: f64, y2: f64) -> Ease {
        Ease { x1, y1, x2, y2 }
    }

    /// Whether this is the straight line, to within a hair. What lets the
    /// mixer skip resampling a ride that has nothing to resample.
    pub fn is_linear(self) -> bool {
        (self.x1 - self.y1).abs() < 1e-6 && (self.x2 - self.y2).abs() < 1e-6
    }

    /// The eased fraction for a linear one.
    pub fn apply(self, t: f64) -> f64 {
        if self.is_linear() {
            return t.clamp(0.0, 1.0);
        }
        bezier_y_at_x(self.x1, self.y1, self.x2, self.y2, t)
    }
}

/// x of a cubic bezier with endpoints pinned at 0 and 1, at parameter `t`.
fn bezier_axis(p1: f64, p2: f64, t: f64) -> f64 {
    let u = 1.0 - t;
    3.0 * u * u * t * p1 + 3.0 * u * t * t * p2 + t * t * t
}

fn bezier_axis_slope(p1: f64, p2: f64, t: f64) -> f64 {
    let u = 1.0 - t;
    3.0 * u * u * p1 + 6.0 * u * t * (p2 - p1) + 3.0 * t * t * (1.0 - p2)
}

/// Solve a CSS cubic-bezier for y at a given x: Newton first, bisection as
/// the fallback where the curve is flat enough that Newton stalls.
///
/// The one solver. The window's `Curves.ease` global reaches it through
/// `format::bezier_y_at_x`, because Slint's expression language has no loops
/// and so cannot do this itself; the engine reaches it through `Ease::apply`
/// on every frame of every keyed property. Two callers, one definition -
/// which matters here more than most, because a preview whose easing
/// disagreed with the export's would disagree invisibly.
pub fn bezier_y_at_x(x1: f64, y1: f64, x2: f64, y2: f64, x: f64) -> f64 {
    let x = x.clamp(0.0, 1.0);
    let mut t = x;

    for _ in 0..8 {
        let error = bezier_axis(x1, x2, t) - x;
        if error.abs() < 1e-7 {
            return bezier_axis(y1, y2, t);
        }
        let slope = bezier_axis_slope(x1, x2, t);
        if slope.abs() < 1e-9 {
            break;
        }
        t -= error / slope;
    }

    let (mut lo, mut hi) = (0.0_f64, 1.0_f64);
    t = x;
    for _ in 0..32 {
        let at = bezier_axis(x1, x2, t);
        if (at - x).abs() < 1e-7 {
            break;
        }
        if at > x {
            hi = t;
        } else {
            lo = t;
        }
        t = (lo + hi) / 2.0;
    }
    bezier_axis(y1, y2, t)
}

/// One key of one property.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Key {
    /// Fraction of clip duration. Trimmed keys may sit outside the clip.
    pub at: f64,
    /// The value there, in the property's relative terms.
    pub value: f64,
    /// How this key is approached from the previous one.
    pub ease: Ease,
}

/// How the left key reaches the next key. Absent on legacy tracks.
#[derive(Clone, Copy, PartialEq, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Segment {
    /// Keep the left value until the next key.
    Hold,
    /// Interpolate at a constant rate.
    Linear,
    /// Use the left outgoing and right incoming control points.
    Spline,
}

/// Behaviour outside a track's keyed interval.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Extrapolation {
    /// Keep the nearest endpoint.
    #[default]
    Hold,
    /// Repeat the interval.
    Loop,
    /// Alternate forwards and backwards.
    PingPong,
}

/// Per-key metadata. Control points live in the segment's unit square;
/// their y values may overshoot. A missing segment keeps the right key's ease.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(default)
)]
pub struct Curve {
    /// How to leave this key.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub segment: Option<Segment>,
    /// End control point for the preceding segment.
    #[cfg_attr(
        feature = "serde",
        serde(rename = "in", skip_serializing_if = "Option::is_none")
    )]
    pub incoming: Option<[f64; 2]>,
    /// Start control point for the following segment.
    #[cfg_attr(
        feature = "serde",
        serde(rename = "out", skip_serializing_if = "Option::is_none")
    )]
    pub outgoing: Option<[f64; 2]>,
    /// The first key decides the left side.
    pub before: Extrapolation,
    /// The last key decides the right side.
    pub after: Extrapolation,
}

impl Curve {
    /// A legacy key needs no additional fields in the document.
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// Fill missing handles on explicitly requested spline segments at edit time.
/// The input is sorted by time, one property at a time. Existing handles stay fixed.
pub fn resolve_auto(keys: &mut [(Key, Curve)]) {
    fn slope(a: Key, b: Key) -> f64 {
        let rate = (b.value - a.value) / (b.at - a.at);
        if b.at > a.at && rate.is_finite() {
            rate
        } else {
            0.0
        }
    }
    // Harmonic mean of adjacent secants, flat at endpoints and extrema.
    // Its magnitude is at most twice the smaller slope, keeping each cubic monotone.
    fn handle(previous: f64, current: f64) -> f64 {
        if previous == 0.0 || current == 0.0 || previous.signum() != current.signum() {
            0.0
        } else {
            (2.0 / 3.0) / (1.0 + current / previous)
        }
    }
    let mut previous = 0.0;
    for i in 1..keys.len() {
        let rate = slope(keys[i - 1].0, keys[i].0);
        if keys[i - 1].1.segment == Some(Segment::Spline) {
            let next = keys.get(i + 1).map_or(0.0, |k| slope(keys[i].0, k.0));
            keys[i - 1]
                .1
                .outgoing
                .get_or_insert([1.0 / 3.0, handle(previous, rate)]);
            keys[i]
                .1
                .incoming
                .get_or_insert([2.0 / 3.0, 1.0 - handle(next, rate)]);
        }
        previous = rate;
    }
}

/// Product of the incoming and outgoing fades. Audio uses squared ramps;
/// picture opacity uses straight ramps.
pub fn envelope(local: f64, duration: f64, fade_in: f64, fade_out: f64, squared: bool) -> f64 {
    if !(0.0..=duration).contains(&local) {
        return 0.0;
    }
    let ramp = |elapsed: f64, fade: f64| {
        if fade > 0.0 {
            (elapsed / fade).clamp(0.0, 1.0)
        } else {
            1.0
        }
    };
    let gain = ramp(local, fade_in) * ramp(duration - local, fade_out);
    if squared { gain * gain } else { gain }
}

/// One property in chronological order. The parallel metadata is empty for legacy keys.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Track {
    keys: Vec<Key>,
    curves: Box<[Curve]>,
}

impl Track {
    /// Legacy input: discard non-finite keys and constrain times to the clip.
    pub fn new(mut keys: Vec<Key>) -> Self {
        keys.retain(|key| key.at.is_finite() && key.value.is_finite());
        for key in &mut keys {
            key.at = key.at.clamp(0.0, 1.0);
        }
        keys.sort_by(|a, b| a.at.total_cmp(&b.at));
        Self {
            keys,
            ..Self::default()
        }
    }

    /// Sort keys together with their stored handles. Keep finite keys beyond a trim.
    pub fn with_curves(mut rows: Vec<(Key, Curve)>) -> Self {
        rows.retain(|(key, _)| key.at.is_finite() && key.value.is_finite());
        rows.sort_by(|a, b| a.0.at.total_cmp(&b.0.at));
        let curves = if rows.iter().any(|(_, curve)| !curve.is_default()) {
            rows.iter().map(|(_, curve)| *curve).collect()
        } else {
            Box::default()
        };
        Self {
            keys: rows.into_iter().map(|(key, _)| key).collect(),
            curves,
        }
    }

    /// The keys, sorted.
    pub fn keys(&self) -> &[Key] {
        &self.keys
    }

    /// Stored options for a sorted key, or the legacy default.
    pub fn curve(&self, index: usize) -> Curve {
        self.curves.get(index).copied().unwrap_or_default()
    }

    /// True with no keys: the property's constant applies.
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    /// Rebase time for a slice without changing which keys determine the curve.
    pub fn slice(&self, x0: f64, x1: f64) -> Self {
        if self.is_empty() {
            return Self::default();
        }
        if x1 <= x0 {
            return Self::new(vec![Key {
                at: 0.0,
                value: self.value_at(x0, 0.0),
                ease: Ease::LINEAR,
            }]);
        }
        let mut result = self.clone();
        for key in &mut result.keys {
            key.at = (key.at - x0) / (x1 - x0);
        }
        result
    }

    // None is a step. Explicit straight segments override even a legacy ease.
    fn ease(&self, left: usize) -> Option<Ease> {
        let legacy = self.keys[left + 1].ease;
        if self.curves.is_empty() {
            return Some(legacy);
        }
        let a = self.curves[left];
        let b = self.curves[left + 1];
        match a.segment {
            Some(Segment::Hold) => None,
            Some(Segment::Linear) => Some(Ease::LINEAR),
            _ => {
                let [x1, y1] = a.outgoing.unwrap_or([legacy.x1, legacy.y1]);
                let [x2, y2] = b.incoming.unwrap_or([legacy.x2, legacy.y2]);
                Some(Ease::new(x1.clamp(0.0, 1.0), y1, x2.clamp(0.0, 1.0), y2))
            }
        }
    }

    /// Resolve a clip-relative time. Exact endpoint keys win before wrapping.
    pub fn value_at(&self, mut x: f64, rest: f64) -> f64 {
        let Some(first) = self.keys.first() else {
            return rest;
        };
        let last = self.keys[self.keys.len() - 1];
        if x < first.at || x > last.at {
            let mode = if x < first.at {
                self.curve(0).before
            } else {
                self.curve(self.keys.len() - 1).after
            };
            let span = last.at - first.at;
            if span > 0.0 && span.is_finite() && x.is_finite() {
                match mode {
                    Extrapolation::Hold => (),
                    Extrapolation::Loop => x = first.at + (x - first.at).rem_euclid(span),
                    Extrapolation::PingPong => {
                        let phase = (x - first.at).rem_euclid(2.0 * span);
                        x = first.at + phase.min(2.0 * span - phase);
                    }
                }
            }
        }
        if x <= first.at {
            return first.value;
        }
        let right = self.keys.partition_point(|k| k.at < x);
        if right == 0 || right == self.keys.len() {
            return last.value;
        }
        let (a, b) = (self.keys[right - 1], self.keys[right]);
        if x == b.at || b.at <= a.at {
            return b.value;
        }
        let Some(ease) = self.ease(right - 1) else {
            return a.value;
        };
        a.value + (b.value - a.value) * ease.apply((x - a.at) / (b.at - a.at))
    }

    /// Sample cubic segments once. Retain exact step boundaries and extrapolation
    /// instead of approximating jumps or expanding every repetition into keys.
    pub fn resample(&self, steps: usize) -> Self {
        if self.keys.len() < 2
            || self.curves.is_empty() && self.keys.iter().all(|k| k.ease.is_linear())
        {
            return self.clone();
        }
        let mut out = vec![(
            Key {
                ease: Ease::LINEAR,
                ..self.keys[0]
            },
            Curve {
                before: self.curve(0).before,
                ..Curve::default()
            },
        )];
        for (i, pair) in self.keys.windows(2).enumerate() {
            let (a, b) = (pair[0], pair[1]);
            match self.ease(i) {
                None => out.last_mut().unwrap().1.segment = Some(Segment::Hold),
                Some(ease) if b.at > a.at && !ease.is_linear() => {
                    for step in 1..steps {
                        let t = step as f64 / steps as f64;
                        out.push((
                            Key {
                                at: a.at + (b.at - a.at) * t,
                                value: a.value + (b.value - a.value) * ease.apply(t),
                                ease: Ease::LINEAR,
                            },
                            Curve::default(),
                        ));
                    }
                }
                _ => (),
            }
            out.push((
                Key {
                    ease: Ease::LINEAR,
                    ..b
                },
                Curve::default(),
            ));
        }
        out.last_mut().unwrap().1.after = self.curve(self.keys.len() - 1).after;
        Self::with_curves(out)
    }
}
