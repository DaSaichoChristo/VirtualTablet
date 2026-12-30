//! Pure coordinate mapping for host pointer/tablet output and Android's
//! video-content rectangle normalization.

use crate::hyprland::Monitor;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Size {
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    pub fn right(&self) -> i32 {
        self.x.saturating_add(self.width as i32)
    }

    pub fn bottom(&self) -> i32 {
        self.y.saturating_add(self.height as i32)
    }
}

/// Inclusive logical layout bounding box in Hyprland global coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LayoutBounds {
    pub min_x: i32,
    pub min_y: i32,
    pub max_x: i32,
    pub max_y: i32,
}

impl LayoutBounds {
    pub fn from_rect(rect: Rect) -> Self {
        let width = rect.width.max(1);
        let height = rect.height.max(1);
        Self {
            min_x: rect.x,
            min_y: rect.y,
            max_x: rect.x.saturating_add(width as i32 - 1),
            max_y: rect.y.saturating_add(height as i32 - 1),
        }
    }

    pub fn span_x(&self) -> i32 {
        self.max_x.saturating_sub(self.min_x).max(0)
    }

    pub fn span_y(&self) -> i32 {
        self.max_y.saturating_sub(self.min_y).max(0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PenMapping {
    Output,
    Layout,
}

impl PenMapping {
    pub fn as_str(self) -> &'static str {
        match self {
            PenMapping::Output => "output",
            PenMapping::Layout => "layout",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct InputGeometry {
    /// Logical rect of the owned output in Hyprland global coordinates.
    pub output: Rect,
    /// Negotiated stream dimensions.
    pub stream: Size,
    /// Output-local tablet dimensions (stream size, or reported logical output
    /// size on mismatch/non-zero transform).
    pub pen_size: Size,
    pub layout: LayoutBounds,
}

/// Convert a monitor's physical pixel dimensions to Hyprland logical
/// coordinates (`physical / scale`, floored, at least 1x1). Invalid or
/// non-positive scales fall back to 1.0.
pub fn logical_size(width: u32, height: u32, scale: f64) -> Size {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let dimension = |physical: u32| -> u32 {
        ((physical as f64) / scale)
            .floor()
            .clamp(1.0, u32::MAX as f64) as u32
    };
    Size {
        width: dimension(width),
        height: dimension(height),
    }
}

impl InputGeometry {
    pub fn synthetic(width: u32, height: u32) -> Self {
        let output = Rect {
            x: 0,
            y: 0,
            width: width.max(1),
            height: height.max(1),
        };
        let size = Size {
            width: output.width,
            height: output.height,
        };
        Self {
            output,
            stream: size,
            pen_size: size,
            layout: LayoutBounds::from_rect(output),
        }
    }

    pub fn resolve_for_output(
        monitors: &[Monitor],
        output_name: &str,
        stream_w: u32,
        stream_h: u32,
    ) -> (Self, Option<String>) {
        let Some(monitor) = monitors.iter().find(|m| m.name == output_name) else {
            return (
                Self::synthetic(stream_w, stream_h),
                Some(format!("output `{output_name}` not found in monitors")),
            );
        };
        // `hyprctl -j monitors` reports physical pixel dimensions plus a
        // separate `scale`; cursor/pointer coordinates use logical space
        // (`physical / scale`).
        let logical = logical_size(monitor.width, monitor.height, monitor.scale);
        let output = Rect {
            x: monitor.x,
            y: monitor.y,
            width: logical.width,
            height: logical.height,
        };
        let mut min_x = output.x;
        let mut min_y = output.y;
        let mut max_x = output.right().saturating_sub(1);
        let mut max_y = output.bottom().saturating_sub(1);
        for m in monitors {
            if m.width == 0 || m.height == 0 {
                continue;
            }
            let size = logical_size(m.width, m.height, m.scale);
            min_x = min_x.min(m.x);
            min_y = min_y.min(m.y);
            max_x = max_x.max(m.x.saturating_add(size.width as i32 - 1));
            max_y = max_y.max(m.y.saturating_add(size.height as i32 - 1));
        }
        let layout = LayoutBounds {
            min_x,
            min_y,
            max_x,
            max_y,
        };
        let mismatch =
            logical.width != stream_w || logical.height != stream_h || monitor.transform != 0;
        let pen_size = if mismatch {
            logical
        } else {
            Size {
                width: stream_w,
                height: stream_h,
            }
        };
        let detail = mismatch.then(|| {
            format!(
                "output={} logical={}x{}@({},{}) stream={}x{} transform={} scale={}",
                monitor.name,
                logical.width,
                logical.height,
                monitor.x,
                monitor.y,
                stream_w,
                stream_h,
                monitor.transform,
                monitor.scale
            )
        });
        (
            Self {
                output,
                stream: Size {
                    width: stream_w,
                    height: stream_h,
                },
                pen_size,
                layout,
            },
            detail,
        )
    }
}

/// Pointer mapping: `floor(out.x + nx * out.width)` clamped to the output's
/// inclusive logical rect.
pub fn map_pointer(rect: Rect, nx: f64, ny: f64) -> (i32, i32) {
    let width = rect.width.max(1) as f64;
    let height = rect.height.max(1) as f64;
    let nx = finite_or_zero(nx).clamp(0.0, 1.0);
    let ny = finite_or_zero(ny).clamp(0.0, 1.0);
    let gx = (rect.x as f64 + nx * width).floor() as i64;
    let gy = (rect.y as f64 + ny * height).floor() as i64;
    let min_x = rect.x as i64;
    let max_x = rect.x as i64 + rect.width.max(1) as i64 - 1;
    let min_y = rect.y as i64;
    let max_y = rect.y as i64 + rect.height.max(1) as i64 - 1;
    (gx.clamp(min_x, max_x) as i32, gy.clamp(min_y, max_y) as i32)
}

/// Tablet output-local mapping: `floor(nx * stream.width)` clamped to
/// `0..=width-1`.
pub fn map_tablet_output_local(size: Size, nx: f64, ny: f64) -> (i32, i32) {
    let width = size.width.max(1) as f64;
    let height = size.height.max(1) as f64;
    let nx = finite_or_zero(nx).clamp(0.0, 1.0);
    let ny = finite_or_zero(ny).clamp(0.0, 1.0);
    let max_x = size.width.max(1) as i64 - 1;
    let max_y = size.height.max(1) as i64 - 1;
    let tx = (nx * width).floor() as i64;
    let ty = (ny * height).floor() as i64;
    (tx.clamp(0, max_x) as i32, ty.clamp(0, max_y) as i32)
}

/// Layout-span fallback: `(out.x - layout.min_x) + nx * out.width`, clamped
/// to the layout bounding box.
pub fn map_tablet_layout(geometry: &InputGeometry, nx: f64, ny: f64) -> (i32, i32) {
    let nx = finite_or_zero(nx).clamp(0.0, 1.0);
    let ny = finite_or_zero(ny).clamp(0.0, 1.0);
    let base_x = geometry.output.x.saturating_sub(geometry.layout.min_x) as f64;
    let base_y = geometry.output.y.saturating_sub(geometry.layout.min_y) as f64;
    let x = (base_x + nx * geometry.output.width.max(1) as f64).floor() as i64;
    let y = (base_y + ny * geometry.output.height.max(1) as f64).floor() as i64;
    (
        x.clamp(0, geometry.layout.span_x() as i64) as i32,
        y.clamp(0, geometry.layout.span_y() as i64) as i32,
    )
}

pub fn map_tablet(mapping: PenMapping, geometry: &InputGeometry, nx: f64, ny: f64) -> (i32, i32) {
    match mapping {
        PenMapping::Output => map_tablet_output_local(geometry.pen_size, nx, ny),
        PenMapping::Layout => map_tablet_layout(geometry, nx, ny),
    }
}

fn finite_or_zero(value: f64) -> f64 {
    if value.is_finite() {
        value
    } else {
        0.0
    }
}

/// Aspect-fit content rectangle inside a view (mirrors Android InputMapper).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ContentRect {
    pub left: f64,
    pub top: f64,
    pub width: f64,
    pub height: f64,
}

pub fn content_rect(
    view_width: f64,
    view_height: f64,
    stream_width: f64,
    stream_height: f64,
) -> Option<ContentRect> {
    if !view_width.is_finite()
        || !view_height.is_finite()
        || !stream_width.is_finite()
        || !stream_height.is_finite()
        || view_width <= 0.0
        || view_height <= 0.0
        || stream_width <= 0.0
        || stream_height <= 0.0
    {
        return None;
    }
    let scale = (view_width / stream_width).min(view_height / stream_height);
    let width = stream_width * scale;
    let height = stream_height * scale;
    Some(ContentRect {
        left: (view_width - width) / 2.0,
        top: (view_height - height) / 2.0,
        width,
        height,
    })
}

/// Normalize a view point, returning `None` when it lies in the letterbox
/// bars outside the content rectangle.
pub fn normalize_view_point(
    view_width: f64,
    view_height: f64,
    stream_width: f64,
    stream_height: f64,
    view_x: f64,
    view_y: f64,
) -> Option<(f64, f64)> {
    if !view_x.is_finite() || !view_y.is_finite() {
        return None;
    }
    let rect = content_rect(view_width, view_height, stream_width, stream_height)?;
    let nx = (view_x - rect.left) / rect.width;
    let ny = (view_y - rect.top) / rect.height;
    if !(0.0..=1.0).contains(&nx) || !(0.0..=1.0).contains(&ny) {
        return None;
    }
    Some((nx, ny))
}

/// Normalize a view point for an active contact, clamping edges rather than
/// dropping the event when it moves into a letterbox bar.
pub fn normalize_view_point_clamped(
    view_width: f64,
    view_height: f64,
    stream_width: f64,
    stream_height: f64,
    view_x: f64,
    view_y: f64,
) -> Option<(f64, f64)> {
    if !view_x.is_finite() || !view_y.is_finite() {
        return None;
    }
    let rect = content_rect(view_width, view_height, stream_width, stream_height)?;
    let nx = ((view_x - rect.left) / rect.width).clamp(0.0, 1.0);
    let ny = ((view_y - rect.top) / rect.height).clamp(0.0, 1.0);
    Some((nx, ny))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn geom(x: i32, y: i32, w: u32, h: u32) -> InputGeometry {
        let output = Rect {
            x,
            y,
            width: w,
            height: h,
        };
        InputGeometry {
            output,
            stream: Size {
                width: w,
                height: h,
            },
            pen_size: Size {
                width: w,
                height: h,
            },
            layout: LayoutBounds::from_rect(output),
        }
    }

    fn monitor(
        name: &str,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        scale: f64,
        transform: u32,
    ) -> Monitor {
        Monitor {
            name: name.to_string(),
            width,
            height,
            refresh_rate: 60.0,
            x,
            y,
            scale,
            transform,
        }
    }

    #[test]
    fn resolve_for_output_scale_one_matches_stream_without_mismatch() {
        let monitors = [
            monitor("DP-2", -1920, 0, 1920, 1080, 1.0, 0),
            monitor("vt-1-deadbeef", 0, 0, 1920, 1200, 1.0, 0),
        ];
        let (geometry, mismatch) =
            InputGeometry::resolve_for_output(&monitors, "vt-1-deadbeef", 1920, 1200);
        assert!(mismatch.is_none());
        assert_eq!(
            geometry.output,
            Rect {
                x: 0,
                y: 0,
                width: 1920,
                height: 1200
            }
        );
        assert_eq!(
            geometry.pen_size,
            Size {
                width: 1920,
                height: 1200
            }
        );
        assert_eq!(
            geometry.stream,
            Size {
                width: 1920,
                height: 1200
            }
        );
        assert_eq!(map_pointer(geometry.output, 0.5, 0.5), (960, 600));
        assert_eq!(map_pointer(geometry.output, 1.0, 1.0), (1919, 1199));
    }

    #[test]
    fn resolve_for_output_scale_uses_logical_size_for_mapping() {
        // Hyprland reports physical 1920x1200 with scale=1.5; logical space is
        // 1280x800, while the captured video stream stays 1920x1200.
        let monitors = [
            monitor("DP-2", -1280, 0, 1920, 1080, 1.5, 0),
            monitor("vt-1-deadbeef", 0, 0, 1920, 1200, 1.5, 0),
        ];
        let (geometry, mismatch) =
            InputGeometry::resolve_for_output(&monitors, "vt-1-deadbeef", 1920, 1200);
        assert_eq!(
            geometry.output,
            Rect {
                x: 0,
                y: 0,
                width: 1280,
                height: 800
            }
        );
        assert_eq!(
            geometry.pen_size,
            Size {
                width: 1280,
                height: 800
            }
        );
        // The video stream framing is unchanged by display scaling.
        assert_eq!(
            geometry.stream,
            Size {
                width: 1920,
                height: 1200
            }
        );
        assert_eq!(map_pointer(geometry.output, 0.5, 0.5), (640, 400));
        assert_eq!(map_pointer(geometry.output, 1.0, 1.0), (1279, 799));
        assert_eq!(
            map_tablet_output_local(geometry.pen_size, 0.5, 0.5),
            (640, 400)
        );
        assert_eq!(
            map_tablet_output_local(geometry.pen_size, 1.0, 1.0),
            (1279, 799)
        );
        let detail = mismatch.expect("logical size differs from stream size");
        assert!(detail.contains("logical=1280x800"), "{detail}");
        assert!(detail.contains("stream=1920x1200"), "{detail}");
        assert!(detail.contains("scale=1.5"), "{detail}");
        // Layout bounds use logical sizes for all monitors too.
        assert_eq!(geometry.layout.min_x, -1280);
        assert_eq!(geometry.layout.max_x, 1279);
        assert_eq!(geometry.layout.max_y, 799);
    }

    #[test]
    fn logical_size_floors_fractional_scaled_dimensions() {
        assert_eq!(
            logical_size(1920, 1200, 1.5),
            Size {
                width: 1280,
                height: 800
            }
        );
        assert_eq!(
            logical_size(1920, 1200, 1.25),
            Size {
                width: 1536,
                height: 960
            }
        );
        assert_eq!(
            logical_size(1000, 1000, 1.5),
            Size {
                width: 666,
                height: 666
            }
        );
        assert_eq!(
            logical_size(1920, 1200, 0.0),
            Size {
                width: 1920,
                height: 1200
            }
        );
        assert_eq!(
            logical_size(1920, 1200, f64::NAN),
            Size {
                width: 1920,
                height: 1200
            }
        );
    }

    #[test]
    fn pointer_mapping_handles_positive_and_negative_origins() {
        let g = geom(2500, 600, 1920, 1200);
        assert_eq!(map_pointer(g.output, 0.0, 0.0), (2500, 600));
        assert_eq!(map_pointer(g.output, 0.5, 0.5), (3460, 1200));
        assert_eq!(map_pointer(g.output, 1.0, 1.0), (4419, 1799));
        assert_eq!(map_pointer(g.output, 2.0, -1.0), (4419, 600));

        let g = geom(-900, -200, 1920, 1080);
        assert_eq!(map_pointer(g.output, 0.0, 0.0), (-900, -200));
        assert_eq!(map_pointer(g.output, 0.5, 0.5), (60, 340));
        assert_eq!(map_pointer(g.output, 1.0, 1.0), (1019, 879));
    }

    #[test]
    fn tablet_output_local_mapping() {
        let size = Size {
            width: 1920,
            height: 1200,
        };
        assert_eq!(map_tablet_output_local(size, 0.0, 0.0), (0, 0));
        assert_eq!(map_tablet_output_local(size, 0.5, 0.5), (960, 600));
        assert_eq!(map_tablet_output_local(size, 1.0, 1.0), (1919, 1199));
        assert_eq!(map_tablet_output_local(size, 1.5, -2.0), (1919, 0));
    }

    #[test]
    fn tablet_layout_span_mapping() {
        let mut g = geom(1920, 0, 1280, 800);
        g.layout = LayoutBounds {
            min_x: -1920,
            min_y: 0,
            max_x: 1920 + 1280 - 1,
            max_y: 1080 - 1,
        };
        // Output starts at layout offset 3840 in shifted coordinates.
        assert_eq!(map_tablet_layout(&g, 0.0, 0.0), (3840, 0));
        assert_eq!(map_tablet_layout(&g, 0.5, 0.5), (4480, 400));
        assert_eq!(map_tablet_layout(&g, 1.0, 1.0), (5119, 800));

        let mut g = geom(-900, 0, 1920, 1080);
        g.layout = LayoutBounds {
            min_x: -900,
            min_y: 0,
            max_x: 1920 - 900 - 1,
            max_y: 1079,
        };
        assert_eq!(map_tablet_layout(&g, 0.5, 0.5), (960, 540));
    }

    #[test]
    fn content_rect_and_letterbox_normalization() {
        // Same aspect: full view.
        let r = content_rect(1920.0, 1200.0, 1920.0, 1200.0).unwrap();
        assert_eq!(
            (r.left, r.top, r.width, r.height),
            (0.0, 0.0, 1920.0, 1200.0)
        );

        // Taller view (pillarbox bars top/bottom).
        let r = content_rect(1200.0, 1920.0, 1920.0, 1200.0).unwrap();
        assert_eq!((r.left, r.width), (0.0, 1200.0));
        assert!((r.top - 585.0).abs() < 1e-6);
        assert!((r.height - 750.0).abs() < 1e-6);
        assert!(normalize_view_point(1200.0, 1920.0, 1920.0, 1200.0, 600.0, 100.0).is_none());
        let (nx, ny) = normalize_view_point(1200.0, 1920.0, 1920.0, 1200.0, 600.0, 960.0).unwrap();
        assert!((nx - 0.5).abs() < 1e-6 && (ny - 0.5).abs() < 1e-6);

        // Wider view (letterbox bars left/right).
        let r = content_rect(2400.0, 900.0, 1920.0, 1200.0).unwrap();
        assert!((r.left - 480.0).abs() < 1e-6);
        assert!((r.width - 1440.0).abs() < 1e-6);
        assert_eq!((r.top, r.height), (0.0, 900.0));
        assert!(normalize_view_point(2400.0, 900.0, 1920.0, 1200.0, 100.0, 450.0).is_none());
        let (nx, ny) = normalize_view_point(2400.0, 900.0, 1920.0, 1200.0, 1200.0, 450.0).unwrap();
        assert!((nx - 0.5).abs() < 1e-6 && (ny - 0.5).abs() < 1e-6);

        // Active contact dragged into a bar clamps to the edge.
        let (nx, ny) =
            normalize_view_point_clamped(2400.0, 900.0, 1920.0, 1200.0, 10.0, 450.0).unwrap();
        assert_eq!((nx, ny), (0.0, 0.5));
    }
}
