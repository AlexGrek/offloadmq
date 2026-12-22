//! Build inpainting masks from shape descriptions, for clients that cannot upload
//! a PNG (the MCP tool). Output matches what the web mask editor writes: an 8-bit
//! grayscale PNG at the source's size where 255 = regenerate, 0 = keep, and grey =
//! partial blend.

use serde::Deserialize;

use crate::error::AppError;

/// Most shapes one call may paint.
const MAX_REGIONS: usize = 64;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Shape {
    Rect,
    Ellipse,
}

/// One painted shape. Coordinates are fractions of the image (0 = left/top, 1 = right/bottom).
#[derive(Clone, Debug, Deserialize)]
pub struct MaskRegion {
    pub shape: Shape,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    /// Soft edge, 0 (hard, default) to 1 (fades from the edge all the way to the centre).
    #[serde(default)]
    pub feather: f64,
    /// Peak opacity 0..1 (default 1 = fully regenerate).
    #[serde(default = "one")]
    pub strength: f64,
    /// Erase instead of paint: keeps these pixels (applied after the painted shapes, in order).
    #[serde(default)]
    pub erase: bool,
}

fn one() -> f64 {
    1.0
}

fn check_fraction(name: &str, v: f64) -> Result<(), AppError> {
    if v.is_finite() && (0.0..=1.0).contains(&v) {
        Ok(())
    } else {
        Err(AppError::BadRequest(format!(
            "mask region {name} must be between 0 and 1"
        )))
    }
}

/// Render `regions` into grayscale mask bytes (`width * height`, row-major). Painted
/// shapes combine with max so overlaps never build up; `erase` shapes subtract.
pub fn render_mask(
    width: u32,
    height: u32,
    regions: &[MaskRegion],
    invert: bool,
) -> Result<Vec<u8>, AppError> {
    if regions.is_empty() {
        return Err(AppError::BadRequest(
            "mask_regions must not be empty".into(),
        ));
    }
    if regions.len() > MAX_REGIONS {
        return Err(AppError::BadRequest(format!(
            "at most {MAX_REGIONS} mask regions"
        )));
    }
    for r in regions {
        for (name, v) in [
            ("x", r.x),
            ("y", r.y),
            ("width", r.width),
            ("height", r.height),
            ("feather", r.feather),
            ("strength", r.strength),
        ] {
            check_fraction(name, v)?;
        }
        if r.width == 0.0 || r.height == 0.0 {
            return Err(AppError::BadRequest(
                "mask region width and height must be above 0".into(),
            ));
        }
    }
    let (w, h) = (width as usize, height as usize);
    let mut px = vec![0u8; w * h];
    for r in regions {
        let (fw, fh) = (f64::from(width), f64::from(height));
        let (x0, y0) = (r.x * fw, r.y * fh);
        let (x1, y1) = (
            (r.x + r.width).min(1.0) * fw,
            (r.y + r.height).min(1.0) * fh,
        );
        let (cx, cy) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0);
        let (rx, ry) = ((x1 - x0) / 2.0, (y1 - y0) / 2.0);
        let ramp_px = r.feather * rx.min(ry);
        let strength = (r.strength * 255.0).round() as u8;
        let (ix0, iy0) = (x0.floor() as usize, y0.floor() as usize);
        let (ix1, iy1) = ((x1.ceil() as usize).min(w), (y1.ceil() as usize).min(h));
        for y in iy0..iy1 {
            for x in ix0..ix1 {
                // Pixel centre.
                let (fx, fy) = (x as f64 + 0.5, y as f64 + 0.5);
                // Distance inside the shape's edge, in pixels (<= 0: outside).
                let depth = match r.shape {
                    Shape::Rect => (fx - x0).min(x1 - fx).min(fy - y0).min(y1 - fy),
                    Shape::Ellipse => {
                        let d = (((fx - cx) / rx).powi(2) + ((fy - cy) / ry).powi(2)).sqrt();
                        (1.0 - d) * rx.min(ry)
                    }
                };
                if depth <= 0.0 {
                    continue;
                }
                let cover = if ramp_px > 0.0 {
                    (depth / ramp_px).min(1.0)
                } else {
                    1.0
                };
                let value = (cover * f64::from(strength)).round() as u8;
                let cell = &mut px[y * w + x];
                *cell = if r.erase {
                    cell.saturating_sub(value)
                } else {
                    (*cell).max(value)
                };
            }
        }
    }
    if invert {
        px.iter_mut().for_each(|v| *v = 255 - *v);
    }
    Ok(px)
}

pub fn encode_png(width: u32, height: u32, pixels: &[u8]) -> Result<Vec<u8>, AppError> {
    let fail = |e: png::EncodingError| AppError::BadRequest(format!("mask encode failed: {e}"));
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, width, height);
    encoder.set_color(png::ColorType::Grayscale);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(fail)?;
    writer.write_image_data(pixels).map_err(fail)?;
    writer.finish().map_err(fail)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f64, y: f64, w: f64, h: f64) -> MaskRegion {
        MaskRegion {
            shape: Shape::Rect,
            x,
            y,
            width: w,
            height: h,
            feather: 0.0,
            strength: 1.0,
            erase: false,
        }
    }

    #[test]
    fn rect_paints_only_its_area() {
        let m = render_mask(10, 10, &[rect(0.5, 0.0, 0.5, 1.0)], false).unwrap();
        assert_eq!(m[0], 0);
        assert_eq!(m[4], 0);
        assert_eq!(m[5], 255);
        assert_eq!(m[99], 255);
    }

    #[test]
    fn invert_flips_keep_and_regenerate() {
        let m = render_mask(10, 10, &[rect(0.0, 0.0, 0.5, 1.0)], true).unwrap();
        assert_eq!((m[0], m[9]), (0, 255));
    }

    #[test]
    fn ellipse_leaves_corners_alone() {
        let e = MaskRegion {
            shape: Shape::Ellipse,
            ..rect(0.0, 0.0, 1.0, 1.0)
        };
        let m = render_mask(20, 20, &[e], false).unwrap();
        assert_eq!(m[0], 0);
        assert_eq!(m[10 * 20 + 10], 255);
    }

    #[test]
    fn feather_and_strength_give_grey() {
        let r = MaskRegion {
            feather: 1.0,
            strength: 0.5,
            ..rect(0.0, 0.0, 1.0, 1.0)
        };
        let m = render_mask(11, 11, &[r], false).unwrap();
        assert!(m[0] > 0 && m[0] < 40, "edge nearly keeps: {}", m[0]);
        assert_eq!(m[5 * 11 + 5], 128, "centre = strength");
    }

    #[test]
    fn overlaps_do_not_accumulate_and_erase_subtracts() {
        let r = rect(0.0, 0.0, 1.0, 1.0);
        let hole = MaskRegion {
            erase: true,
            ..rect(0.0, 0.0, 0.5, 1.0)
        };
        let m = render_mask(10, 10, &[r.clone(), r, hole], false).unwrap();
        assert_eq!((m[0], m[9]), (0, 255));
    }

    #[test]
    fn rejects_bad_input() {
        assert!(render_mask(4, 4, &[], false).is_err());
        assert!(render_mask(4, 4, &[rect(0.0, 0.0, 0.0, 1.0)], false).is_err());
        assert!(render_mask(4, 4, &[rect(1.5, 0.0, 0.5, 1.0)], false).is_err());
    }

    #[test]
    fn png_has_the_right_header() {
        let png = encode_png(3, 2, &[0; 6]).unwrap();
        assert!(png.starts_with(&[0x89, b'P', b'N', b'G']));
    }
}
