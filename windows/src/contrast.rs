//! Values come from GetSysColor, never from assumptions about black/white themes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Contrast {
    pub window: u32,
    pub text: u32,
    pub selection: u32,
    pub selection_text: u32,
    pub disabled: u32,
}

pub fn from_colorref(bgr: u32) -> u32 {
    (bgr & 0xFF) << 16 | (bgr & 0xFF00) | (bgr >> 16 & 0xFF)
}

impl Contrast {
    pub fn surface(self, selected: bool) -> u32 {
        if selected { self.selection } else { self.window }
    }
    pub fn ink(self, selected: bool) -> u32 {
        if selected { self.selection_text } else { self.text }
    }
    /// Flatten old translucent glass paints while preserving explicit semantic pairs.
    pub fn fill(self, argb: u32) -> u32 {
        if (argb >> 24) < 200 { self.window } else { argb & 0x00ff_ffff }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn arbitrary_custom_colors_keep_the_users_pairs() {
        let t = Contrast { window: 0x202020, text: 0xeeee66, selection: 0xddaaee, selection_text: 0x111133, disabled: 0x777777 };
        assert_eq!(from_colorref(0x99cc22), 0x22cc99);
        assert_eq!((t.surface(false), t.ink(false)), (t.window, t.text));
        assert_eq!((t.surface(true), t.ink(true)), (t.selection, t.selection_text));
        assert_eq!(t.fill(0x2affffff), t.window);
        assert_eq!(t.fill(0xffddaaee), t.selection);
    }
}
