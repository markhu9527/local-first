use serde::Serialize;
use windows_sys::Win32::Foundation::RECT;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "mode", rename_all = "camelCase")]
pub(super) enum Layout {
    Pending,
    Dwm { right: u32, top: u32 },
    Custom,
}

#[derive(Clone, Copy, Debug, Serialize)]
pub(crate) struct Snapshot {
    #[serde(flatten)]
    pub(super) layout: Layout,
    revision: u64,
}

impl Snapshot {
    pub(super) fn new(layout: Layout) -> Self {
        Self {
            layout,
            revision: 0,
        }
    }

    pub(super) fn update(&mut self, layout: Layout) -> Option<Self> {
        if self.layout == layout || self.layout == Layout::Custom {
            return None;
        }
        self.layout = layout;
        self.revision += 1;
        Some(*self)
    }
}

/// 全部为相对 Wry 容器左上角的物理像素。调整窗口宽高只需更新裁剪。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Geometry {
    pub width: i32,
    pub height: i32,
    pub resize: i32,
    pub left: i32,
    pub bottom: i32,
    pub top: i32,
}

impl Geometry {
    pub(super) fn measure(
        window: RECT,
        view: RECT,
        buttons: RECT,
        work_top: Option<i32>,
        resize: i32,
        dpi: u32,
    ) -> Option<Self> {
        let width = view.right - view.left;
        let height = view.bottom - view.top;
        if dpi == 0
            || buttons.left < 0
            || buttons.left >= buttons.right
            // 按钮右缘距外窗右边最多留出两侧边框的总宽。跨屏时 DWM
            // 可能仍按旧宽度定位按钮，此时等下一次测量再裁剪 WebView。
            || buttons.right < width
            || buttons.right > window.right - window.left
            || buttons.top < 0
            || buttons.top >= buttons.bottom
            || buttons.bottom > window.bottom - window.top
        {
            return None;
        }
        let left = window.left + buttons.left - view.left;
        // Windows 11 最大化时按钮的 y 从可见上沿起算，外窗上沿仍在工作区外。
        let top = work_top.unwrap_or(window.top) - view.top;
        let bottom = top + buttons.bottom;
        if left <= 0
            || left >= width
            || top < 0
            || bottom <= resize
            || bottom >= height
            || css_pixels(bottom - top, dpi) > 40
        {
            return None;
        }
        Some(Self {
            width,
            height,
            resize,
            left,
            bottom,
            top,
        })
    }

    pub(super) fn layout(self, dpi: u32) -> Layout {
        Layout::Dwm {
            right: css_pixels(self.width - self.left, dpi),
            top: css_pixels(self.top, dpi),
        }
    }
}

fn css_pixels(physical: i32, dpi: u32) -> u32 {
    (physical as u32 * 96).div_ceil(dpi)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn negative_screen_origin_and_fractional_scaling() {
        let clip = Geometry::measure(
            rect(-1840, -900, -820, -215),
            rect(-1830, -900, -830, -225),
            rect(829, 0, 1011, 38),
            None,
            5,
            120,
        )
        .unwrap();
        assert_eq!((clip.left, clip.bottom, clip.resize), (819, 38, 5));
        assert_eq!(clip.layout(120), Layout::Dwm { right: 145, top: 0 });
        assert_eq!(css_pixels(218, 144), 146);
        assert_eq!(css_pixels(290, 192), 145);
    }

    #[test]
    fn moving_to_higher_dpi_waits_for_caption_to_reach_the_new_right_edge() {
        // 100% 拖到 150% 时的实测值。按钮宽度已更新，位置仍按旧窗口计算。
        let measure = |buttons| {
            Geometry::measure(
                rect(-543, 180, 680, 1001),
                rect(-532, 180, 669, 990),
                buttons,
                None,
                6,
                144,
            )
        };
        assert!(measure(rect(585, 0, 805, 44)).is_none());
        let clip = measure(rect(993, 0, 1213, 44)).unwrap();
        assert_eq!(clip.left, 982);
        assert_eq!(clip.layout(144), Layout::Dwm { right: 146, top: 0 });
    }

    #[test]
    fn maximized_work_area_excludes_invisible_border() {
        let clip = Geometry::measure(
            rect(-8, -8, 1928, 1040),
            rect(0, -8, 1920, 1032),
            rect(1781, 0, 1927, 30),
            Some(0),
            0,
            96,
        )
        .unwrap();
        assert_eq!((clip.left, clip.bottom, clip.resize), (1773, 38, 0));
        assert_eq!(clip.layout(96), Layout::Dwm { right: 147, top: 8 });
    }

    #[test]
    fn invalid_bounds_preserve_last_layout_and_resize_is_quiet() {
        let mut state = Snapshot::new(Layout::Pending);
        let mut update = |width, buttons| {
            let clip = Geometry::measure(
                rect(0, 0, width + 16, 548),
                rect(8, 0, width + 8, 540),
                buttons,
                None,
                4,
                96,
            )?;
            state.update(clip.layout(96))
        };
        let first = update(800, rect(663, 0, 809, 30)).unwrap();
        assert_eq!(first.revision, 1);
        for invalid in [
            RECT::default(),
            rect(100, 30, 150, 0),
            rect(700, 0, 900, 30),
            rect(-1, 0, 95, 30),
        ] {
            assert!(update(800, invalid).is_none());
        }
        assert!(update(540, rect(403, 0, 549, 30)).is_none());
        assert_eq!(update(540, rect(401, 0, 549, 30)).unwrap().revision, 2);
        assert_eq!(state.update(Layout::Custom).unwrap().revision, 3);
        assert!(state.update(first.layout).is_none());
    }
}
