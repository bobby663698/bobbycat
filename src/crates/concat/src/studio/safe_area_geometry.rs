// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and BobbyCat contributors

/// A rectangle in fractions of the output picture, in left/top/right/bottom order.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Rect(
    pub(super) f64,
    pub(super) f64,
    pub(super) f64,
    pub(super) f64,
);

impl Rect {
    fn contains(self, inner: Self) -> bool {
        inner.0 >= self.0 && inner.1 >= self.1 && inner.2 <= self.2 && inner.3 <= self.3
    }

    fn overlaps(self, other: Self) -> bool {
        self.0 < self.2
            && self.1 < self.3
            && other.0 < self.2
            && other.2 > self.0
            && other.1 < self.3
            && other.3 > self.1
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Guides {
    pub(super) title: Rect,
    pub(super) caption: Rect,
    pub(super) control_right: Rect,
    pub(super) control_bottom: Rect,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Violations {
    pub(super) title: bool,
    pub(super) caption: bool,
    pub(super) blocked: bool,
}

impl Guides {
    /// Editor defaults. The shaded bands model reserved player controls.
    pub(super) fn for_frame((width, height): (u32, u32)) -> Self {
        if height > width {
            Self {
                title: Rect(0.10, 0.10, 0.90, 0.90),
                caption: Rect(0.08, 0.08, 0.92, 0.90),
                control_right: Rect(0.88, 0.38, 1.0, 0.84),
                control_bottom: Rect(0.0, 0.84, 1.0, 1.0),
            }
        } else {
            Self {
                title: Rect(0.10, 0.10, 0.90, 0.90),
                caption: Rect(0.06, 0.06, 0.94, 0.94),
                control_right: Rect::default(),
                control_bottom: Rect(0.0, 0.90, 1.0, 1.0),
            }
        }
    }

    pub(super) fn check(
        self,
        bounds: Rect,
        title: bool,
        caption: bool,
        controls: bool,
    ) -> Violations {
        Violations {
            title: title && !self.title.contains(bounds),
            caption: caption && !self.caption.contains(bounds),
            blocked: controls
                && (self.control_right.overlaps(bounds) || self.control_bottom.overlaps(bounds)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portrait_controls_occlude_a_position_that_is_clear_in_landscape() {
        let bounds = Rect(0.86, 0.60, 0.91, 0.67);
        let tall = Guides::for_frame((1080, 1920));
        let wide = Guides::for_frame((1920, 1080));
        assert_eq!(
            tall.check(bounds, true, true, true),
            Violations {
                title: true,
                caption: false,
                blocked: true
            }
        );
        assert!(!wide.check(bounds, false, true, true).blocked);
        assert!(!tall.check(bounds, false, true, false).blocked);
    }

    #[test]
    fn a_subtitle_near_the_portrait_bottom_hits_controls_before_the_guide() {
        let tall = Guides::for_frame((1080, 1920));
        let wide = Guides::for_frame((1920, 1080));
        let bounds = Rect(0.12, 0.83, 0.87, 0.88);
        assert_eq!(wide.check(bounds, true, true, true), Violations::default());
        assert_eq!(
            tall.check(bounds, true, true, true),
            Violations {
                blocked: true,
                ..Violations::default()
            }
        );
    }

    #[test]
    fn a_touching_edge_is_safe_but_overflow_is_reported_by_each_enabled_rule() {
        let wide = Guides::for_frame((1920, 1080));
        assert_eq!(
            wide.check(Rect(0.10, 0.10, 0.90, 0.90), true, true, true),
            Violations::default()
        );
        let overflow = Rect(-0.01, 0.25, 0.60, 0.60);
        assert_eq!(
            wide.check(overflow, true, true, true),
            Violations {
                title: true,
                caption: true,
                blocked: false
            }
        );
        assert_eq!(
            wide.check(overflow, false, false, false),
            Violations::default()
        );
    }
}
