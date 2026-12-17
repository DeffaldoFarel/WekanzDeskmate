//! The host's displays and the geometry between them (ADR-0007).
//!
//! The viewer sees one display at a time and speaks coordinates relative to
//! it; Windows wants them relative to the virtual desktop, the rectangle that
//! spans every display and may start at negative coordinates. The conversions
//! are pure functions so they can be tested without a second monitor.

/// A rectangle in physical desktop pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    /// Is the pixel inside?
    pub fn contains(&self, (x, y): (i32, i32)) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.w && y < self.y + self.h
    }

    /// The pixel in the middle.
    pub fn center(&self) -> (i32, i32) {
        (self.x + self.w / 2, self.y + self.h / 2)
    }

    /// The nearest pixel inside.
    pub fn clamp(&self, (x, y): (i32, i32)) -> (i32, i32) {
        (
            x.clamp(self.x, self.x + (self.w - 1).max(0)),
            y.clamp(self.y, self.y + (self.h - 1).max(0)),
        )
    }

    /// The pixel at normalised coordinates (`0..=65535` across the rectangle).
    pub fn pixel_at(&self, nx: u16, ny: u16) -> (i32, i32) {
        let at = |n: u16, size: i32| ((i64::from(n) * i64::from(size)) >> 16) as i32;
        (self.x + at(nx, self.w), self.y + at(ny, self.h))
    }

    /// Normalised coordinates of a pixel, the inverse of [`Rect::pixel_at`].
    /// Aims at the middle of the pixel, so that it does not matter how exactly
    /// Windows rounds on the way back.
    pub fn normalised(&self, pixel: (i32, i32)) -> (u16, u16) {
        let (x, y) = self.clamp(pixel);
        let norm = |offset: i32, size: i32| {
            let size = i64::from(size.max(1));
            ((i64::from(offset) * 2 + 1) * 32768 / size).clamp(0, 65535) as u16
        };
        (norm(x - self.x, self.w), norm(y - self.y, self.h))
    }
}

/// One display attached to the desktop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Display {
    /// GDI device name (`\\.\DISPLAY2`): stays the same while other displays
    /// come and go, unlike an index.
    pub name: String,
    /// Where it sits on the virtual desktop.
    pub area: Rect,
    pub primary: bool,
}

/// Primary first, the others left to right, then top to bottom.
pub fn sort(displays: &mut [Display]) {
    displays.sort_by_key(|d| (!d.primary, d.area.x, d.area.y));
}

#[cfg(windows)]
pub(crate) use win::find_output;
/// Index of the display to show: the chosen one while it exists, otherwise the
/// first one, which is the primary. The choice itself is not forgotten, because
/// displays also vanish when a monitor merely sleeps.
pub fn index_of(displays: &[Display], chosen: Option<&str>) -> usize {
    chosen
        .and_then(|name| displays.iter().position(|d| d.name == name))
        .unwrap_or(0)
}

/// Rectangle around every display (the virtual desktop they form together).
/// `w == 0 && h == 0` when there are none.
pub fn union_area(displays: &[Display]) -> Rect {
    let Some(first) = displays.first() else {
        return Rect {
            x: 0,
            y: 0,
            w: 0,
            h: 0,
        };
    };
    let (mut left, mut top) = (first.area.x, first.area.y);
    let (mut right, mut bottom) = (first.area.x + first.area.w, first.area.y + first.area.h);
    for d in &displays[1..] {
        left = left.min(d.area.x);
        top = top.min(d.area.y);
        right = right.max(d.area.x + d.area.w);
        bottom = bottom.max(d.area.y + d.area.h);
    }
    Rect {
        x: left,
        y: top,
        w: right - left,
        h: bottom - top,
    }
}

/// Device name of the synthetic "All displays" entry (ADR-0008). It is never a
/// real GDI name (those look like `\\.\DISPLAY1`), so it cannot collide.
pub const ALL_DISPLAYS: &str = "all-displays";

/// The synthetic "All displays" entry: one picture around every monitor, at
/// its place on the virtual desktop. `None` with fewer than two displays.
pub fn all_entry(displays: &[Display]) -> Option<Display> {
    (displays.len() >= 2).then(|| Display {
        name: ALL_DISPLAYS.to_owned(),
        area: union_area(displays),
        primary: false,
    })
}

/// The real displays plus the synthetic "all" entry at the end when there are
/// at least two of them. This is the list a viewer chooses from.
pub fn choices(displays: &[Display]) -> Vec<Display> {
    let mut out = displays.to_vec();
    if let Some(all) = all_entry(displays) {
        out.push(all);
    }
    out
}

#[cfg(windows)]
pub use win::{DpiGuard, desktop_area, list, primary_area};

#[cfg(windows)]
mod win {
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput,
    };
    use windows::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        SetThreadDpiAwarenessContext,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXSCREEN, SM_CXVIRTUALSCREEN, SM_CYSCREEN, SM_CYVIRTUALSCREEN,
        SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    };

    use super::{Display, Rect, sort};

    /// While alive, this thread sees physical pixels, whatever the process
    /// declared: with scaled displays Windows otherwise hands out virtual
    /// coordinates that do not match the captured picture.
    pub struct DpiGuard(DPI_AWARENESS_CONTEXT);

    impl DpiGuard {
        pub fn physical() -> DpiGuard {
            // SAFETY: takes a predefined context constant and only affects the
            // calling thread; the previous context is restored in Drop.
            DpiGuard(unsafe {
                SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)
            })
        }
    }

    impl Drop for DpiGuard {
        fn drop(&mut self) {
            if !self.0.0.is_null() {
                // SAFETY: the context came from SetThreadDpiAwarenessContext.
                unsafe { SetThreadDpiAwarenessContext(self.0) };
            }
        }
    }

    fn outputs() -> Vec<(IDXGIAdapter1, IDXGIOutput, Display)> {
        let _dpi = DpiGuard::physical();
        let mut found: Vec<(IDXGIAdapter1, IDXGIOutput, Display)> = Vec::new();
        // SAFETY: plain factory creation and enumeration; every returned
        // interface is an owned reference, GetDesc returns a struct by value,
        // and enumeration past the end returns an error that ends the loops.
        unsafe {
            let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else {
                return found;
            };
            for a in 0.. {
                let Ok(adapter) = factory.EnumAdapters1(a) else {
                    break;
                };
                for o in 0.. {
                    let Ok(output) = adapter.EnumOutputs(o) else {
                        break;
                    };
                    let Ok(desc) = output.GetDesc() else { continue };
                    let r = desc.DesktopCoordinates;
                    let len = desc
                        .DeviceName
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(desc.DeviceName.len());
                    let name = String::from_utf16_lossy(&desc.DeviceName[..len]);
                    if !desc.AttachedToDesktop.as_bool()
                        || r.right <= r.left
                        || r.bottom <= r.top
                        || found.iter().any(|(_, _, d)| d.name == name)
                    {
                        continue;
                    }
                    let display = Display {
                        name,
                        area: Rect {
                            x: r.left,
                            y: r.top,
                            w: r.right - r.left,
                            h: r.bottom - r.top,
                        },
                        // The primary display defines the desktop origin.
                        primary: r.left == 0 && r.top == 0,
                    };
                    found.push((adapter.clone(), output, display));
                }
            }
        }
        found
    }

    /// Every display attached to the desktop, in [`sort`] order. Empty when
    /// Windows would not tell (callers keep what they had).
    pub fn list() -> Vec<Display> {
        let mut displays: Vec<Display> = outputs().into_iter().map(|(_, _, d)| d).collect();
        sort(&mut displays);
        displays
    }

    /// The adapter and output behind a device name.
    pub(crate) fn find_output(name: &str) -> Option<(IDXGIAdapter1, IDXGIOutput)> {
        outputs()
            .into_iter()
            .find(|(_, _, d)| d.name == name)
            .map(|(adapter, output, _)| (adapter, output))
    }

    /// The primary display.
    pub fn primary_area() -> Rect {
        let _dpi = DpiGuard::physical();
        // SAFETY: GetSystemMetrics takes an index and returns an int.
        unsafe {
            Rect {
                x: 0,
                y: 0,
                w: GetSystemMetrics(SM_CXSCREEN),
                h: GetSystemMetrics(SM_CYSCREEN),
            }
        }
    }

    /// The virtual desktop: the rectangle around all displays.
    pub fn desktop_area() -> Rect {
        let _dpi = DpiGuard::physical();
        // SAFETY: GetSystemMetrics takes an index and returns an int.
        unsafe {
            Rect {
                x: GetSystemMetrics(SM_XVIRTUALSCREEN),
                y: GetSystemMetrics(SM_YVIRTUALSCREEN),
                w: GetSystemMetrics(SM_CXVIRTUALSCREEN),
                h: GetSystemMetrics(SM_CYVIRTUALSCREEN),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PORTRAIT_LEFT: Rect = Rect {
        x: -1440,
        y: -325,
        w: 1440,
        h: 2560,
    };
    const PRIMARY: Rect = Rect {
        x: 0,
        y: 0,
        w: 2560,
        h: 1440,
    };
    const DESKTOP: Rect = Rect {
        x: -1440,
        y: -325,
        w: 4000,
        h: 2560,
    };

    #[test]
    fn normalised_coordinates_round_trip_to_the_same_pixel() {
        for area in [PORTRAIT_LEFT, PRIMARY, DESKTOP] {
            for step in 0..=200 {
                let pixel = (
                    area.x + (area.w - 1) * step / 200,
                    area.y + (area.h - 1) * step / 200,
                );
                let (nx, ny) = area.normalised(pixel);
                assert_eq!(area.pixel_at(nx, ny), pixel, "{area:?}");
            }
        }
    }

    #[test]
    fn a_display_left_of_the_primary_maps_to_negative_pixels() {
        assert_eq!(PORTRAIT_LEFT.pixel_at(0, 0), (-1440, -325));
        assert_eq!(PORTRAIT_LEFT.pixel_at(32768, 32768), (-720, 955));
        assert_eq!(PORTRAIT_LEFT.pixel_at(65535, 65535), (-1, 2234));
    }

    #[test]
    fn clamp_keeps_the_pointer_on_the_display() {
        assert_eq!(PRIMARY.clamp((-3, 700)), (0, 700));
        assert_eq!(PRIMARY.clamp((9999, 9999)), (2559, 1439));
        assert!(PRIMARY.contains((2559, 1439)) && !PRIMARY.contains((2560, 0)));
        assert!(PORTRAIT_LEFT.contains((-1, 0)) && !PORTRAIT_LEFT.contains((0, 0)));
    }

    #[test]
    fn the_primary_display_comes_first_then_left_to_right() {
        let display = |name: &str, area, primary| Display {
            name: name.to_owned(),
            area,
            primary,
        };
        let right = Rect { x: 2560, ..PRIMARY };
        let mut all = vec![
            display("right", right, false),
            display("left", PORTRAIT_LEFT, false),
            display("main", PRIMARY, true),
        ];
        sort(&mut all);
        let names: Vec<&str> = all.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["main", "left", "right"]);

        assert_eq!(index_of(&all, None), 0);
        assert_eq!(index_of(&all, Some("right")), 2);
        assert_eq!(index_of(&all[..2], Some("right")), 0, "unplugged");
    }

    #[test]
    fn the_union_area_wraps_every_display() {
        let display = |name: &str, area, primary| Display {
            name: name.to_owned(),
            area,
            primary,
        };
        let main = display("main", PRIMARY, true);
        let left = display("left", PORTRAIT_LEFT, false);
        assert_eq!(
            union_area(&[main.clone(), left.clone()]),
            Rect {
                x: -1440,
                y: -325,
                w: 4000,
                h: 2560,
            }
        );
        assert_eq!(union_area(std::slice::from_ref(&main)), PRIMARY);
        assert_eq!(
            union_area(&[]),
            Rect {
                x: 0,
                y: 0,
                w: 0,
                h: 0
            }
        );
        let _ = (main, left);
    }

    #[test]
    fn the_all_entry_needs_two_displays_and_comes_last() {
        let display = |name: &str, area, primary| Display {
            name: name.to_owned(),
            area,
            primary,
        };
        assert!(all_entry(&[]).is_none());
        let main = display("main", PRIMARY, true);
        assert!(
            all_entry(std::slice::from_ref(&main)).is_none(),
            "one monitor: no all"
        );
        let all = choices(&[main.clone(), display("left", PORTRAIT_LEFT, false)]);
        assert_eq!(all.len(), 3);
        assert_eq!(all[2].name, ALL_DISPLAYS);
        assert!(!all[2].primary);
        assert_eq!(
            all[2].area,
            Rect {
                x: -1440,
                y: -325,
                w: 4000,
                h: 2560,
            }
        );
        // The pick is found by name, like a real display.
        assert_eq!(index_of(&all, Some(ALL_DISPLAYS)), 2);
        assert_eq!(index_of(&all, None), 0);
    }

    #[cfg(windows)]
    #[test]
    fn the_real_displays_fit_the_desktop() {
        let all = list();
        if all.is_empty() {
            eprintln!("skipping: no display");
            return;
        }
        assert_eq!(all.iter().filter(|d| d.primary).count(), 1);
        assert_eq!(all[0].area, primary_area(), "primary first");
        let desktop = desktop_area();
        for d in &all {
            assert!(desktop.contains((d.area.x, d.area.y)), "{d:?}");
            assert!(find_output(&d.name).is_some());
        }
    }
}
