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

    pub(super) fn overlaps(self, other: Self) -> bool {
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

    /// A negative entry inherits the current aspect's preset. Keep the
    /// subtitle's bottom edge independent from its side and top margins.
    pub(super) fn adjusted(mut self, margins: [i32; 5]) -> Self {
        let percent = |value: i32| f64::from(value.clamp(0, 45)) / 100.0;
        let [title, caption, baseline, right, bottom] = margins;
        if title >= 0 {
            let d = percent(title);
            self.title = Rect(d, d, 1.0 - d, 1.0 - d);
        }
        if caption >= 0 {
            let d = percent(caption);
            self.caption = Rect(d, d, 1.0 - d, self.caption.3);
        }
        if baseline >= 0 {
            self.caption.3 = 1.0 - percent(baseline);
        }
        if bottom >= 0 {
            self.control_bottom.1 = 1.0 - percent(bottom);
        }
        if right >= 0 {
            self.control_right = if right == 0 {
                Rect::default()
            } else {
                Rect(1.0 - percent(right), 0.38, 1.0, self.control_bottom.1)
            };
        } else if self.control_right != Rect::default() {
            self.control_right.3 = self.control_bottom.1;
        }
        self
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
    fn custom_margins_drive_both_guide_lines_and_occlusion() {
        let wide = Guides::for_frame((1920, 1080));
        let near_corner = Rect(0.84, 0.71, 0.88, 0.76);
        assert_eq!(wide.check(near_corner, true, true, true), Violations::default());
        let custom = wide.adjusted([15, 8, 25, 14, 20]);
        assert_eq!(
            custom.check(near_corner, true, true, true),
            Violations { title: true, caption: true, blocked: true }
        );
        assert_eq!(custom.control_right.3, custom.control_bottom.1);
        assert_eq!(custom.caption, Rect(0.08, 0.08, 0.92, 0.75));
        let tall = Guides::for_frame((1080, 1920)).adjusted([-1, -1, -1, 0, 0]);
        assert!(!tall.check(Rect(0.9, 0.7, 1.0, 1.0), false, false, true).blocked);
        assert_eq!(tall.caption, Rect(0.08, 0.08, 0.92, 0.90));
    }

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
