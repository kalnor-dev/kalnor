//! Frame -> PNG, mit Verkleinerung unter die Gateway-Grenze (5 MiB roh).

use crate::fehler::{Ergebnis, fehler};

/// Pixelformate, die der Grab aushandelt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pixel {
    /// 32 Bit: Blau, Gruen, Rot, Fuellbyte (Alpha wird auf 255 gesetzt).
    Bgrx,
    /// 32 Bit: Blau, Gruen, Rot, Alpha.
    Bgra,
    /// 32 Bit: Rot, Gruen, Blau, Fuellbyte (Alpha wird auf 255 gesetzt).
    Rgbx,
    /// 32 Bit: Rot, Gruen, Blau, Alpha.
    Rgba,
    /// 24 Bit: Rot, Gruen, Blau (Alpha wird auf 255 gesetzt).
    Rgb,
    /// 24 Bit: Blau, Gruen, Rot (Alpha wird auf 255 gesetzt).
    Bgr,
}

impl Pixel {
    /// Bytes je Pixel fuer dieses Format (`3` oder `4`).
    #[must_use]
    pub fn bytes(self) -> usize {
        match self {
            Self::Rgb | Self::Bgr => 3,
            _ => 4,
        }
    }
}

/// Obergrenze fuer das PNG (Gateway lehnt ueber 5 MiB ab).
pub const PNG_MAX: usize = 4_500_000;

/// Wandelt einen Frame in tightly packed RGBA (alpha immer 255 bei `x`-Formaten).
///
/// # Errors
///
/// Liefert `Fehler`, wenn Breite oder Hoehe `0` sind, `stride` kleiner als
/// `b * f.bytes()` ist oder `daten` fuer den angegebenen Frame zu kurz ist.
pub fn zu_rgba(f: Pixel, b: usize, h: usize, stride: usize, daten: &[u8]) -> Ergebnis<Vec<u8>> {
    let bpp = f.bytes();
    if b == 0 || h == 0 || stride < b * bpp || daten.len() < stride * (h - 1) + b * bpp {
        return Err(fehler("Frame does not match size/stride"));
    }
    let mut aus = Vec::with_capacity(b * h * 4);
    for zeile in 0..h {
        let z = &daten[zeile * stride..zeile * stride + b * bpp];
        for p in z.chunks_exact(bpp) {
            let (r, g, bl, a) = match f {
                Pixel::Bgrx => (p[2], p[1], p[0], 255),
                Pixel::Bgra => (p[2], p[1], p[0], p[3]),
                Pixel::Rgbx => (p[0], p[1], p[2], 255),
                Pixel::Rgba => (p[0], p[1], p[2], p[3]),
                Pixel::Rgb => (p[0], p[1], p[2], 255),
                Pixel::Bgr => (p[2], p[1], p[0], 255),
            };
            aus.extend_from_slice(&[r, g, bl, a]);
        }
    }
    Ok(aus)
}

fn png_kodieren(rgba: &[u8], b: usize, h: usize) -> Ergebnis<Vec<u8>> {
    let mut aus = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut aus, b as u32, h as u32);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut w = enc
            .write_header()
            .map_err(|e| fehler(format!("PNG-Kopf: {e}")))?;
        w.write_image_data(rgba)
            .map_err(|e| fehler(format!("PNG-Daten: {e}")))?;
    }
    Ok(aus)
}

/// Schneidet `(x, y, b, h)` aus einem dichten RGBA-Bild; ausserhalb des Bildes ist ein Fehler.
///
/// # Errors
///
/// Liefert `Fehler`, wenn der Zuschnitt leer ist, ausserhalb von `(fb, fh)` liegt
/// oder `rgba` zu kurz ist.
pub fn zuschneiden(
    rgba: &[u8],
    (fb, fh): (usize, usize),
    (x, y, b, h): (usize, usize, usize, usize),
) -> Ergebnis<crate::sitzung::Frame> {
    if b == 0 || h == 0 || x + b > fb || y + h > fh || rgba.len() < fb * fh * 4 {
        return Err(fehler("Crop region is outside the monitor frame"));
    }
    let mut aus = Vec::with_capacity(b * h * 4);
    for zeile in y..y + h {
        let start = (zeile * fb + x) * 4;
        aus.extend_from_slice(&rgba[start..start + b * 4]);
    }
    Ok(crate::sitzung::Frame {
        rgba: aus,
        breite: b,
        hoehe: h,
    })
}

/// Halbiert Breite und Hoehe (Boxfilter 2x2).
fn halbieren(rgba: &[u8], b: usize, h: usize) -> (Vec<u8>, usize, usize) {
    let (nb, nh) = ((b / 2).max(1), (h / 2).max(1));
    let mut aus = Vec::with_capacity(nb * nh * 4);
    for y in 0..nh {
        for x in 0..nb {
            for k in 0..4 {
                let mut s = 0u32;
                let mut n = 0u32;
                for (dy, dx) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
                    let (sx, sy) = (x * 2 + dx, y * 2 + dy);
                    if sx < b && sy < h {
                        s += u32::from(rgba[(sy * b + sx) * 4 + k]);
                        n += 1;
                    }
                }
                aus.push((s / n.max(1)) as u8);
            }
        }
    }
    (aus, nb, nh)
}

/// PNG (breite, hoehe, bytes); wird halbiert, solange es `max` ueberschreitet.
///
/// # Errors
///
/// Liefert `Fehler`, wenn die PNG-Kodierung fehlschlaegt oder selbst ein
/// 1x1-Bild `max` noch ueberschreitet.
pub fn zu_png(rgba: &[u8], b: usize, h: usize, max: usize) -> Ergebnis<(Vec<u8>, usize, usize)> {
    let (mut daten, mut b, mut h) = (rgba.to_vec(), b, h);
    loop {
        let png = png_kodieren(&daten, b, h)?;
        if png.len() <= max {
            return Ok((png, b, h));
        }
        if b <= 1 && h <= 1 {
            return Err(fehler("PNG cannot be compressed under the size limit"));
        }
        (daten, b, h) = halbieren(&daten, b, h);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bgrx_wird_rgba() {
        // 2x1, Stride 8: Pixel 1 blau (B=255), Pixel 2 rot (R=255)
        let d = [255, 0, 0, 0, 0, 0, 255, 0];
        let r = zu_rgba(Pixel::Bgrx, 2, 1, 8, &d).unwrap();
        assert_eq!(r, vec![0, 0, 255, 255, 255, 0, 0, 255]);
    }

    #[test]
    fn stride_mit_rand_wird_beachtet() {
        let d = [1, 2, 3, 99, 99, 4, 5, 6];
        let r = zu_rgba(Pixel::Rgb, 1, 2, 5, &d).unwrap();
        assert_eq!(r, vec![1, 2, 3, 255, 4, 5, 6, 255]);
    }

    #[test]
    fn zuschnitt_schneidet_richtig() {
        // 4x3, Pixel-Rot = Index
        let d: Vec<u8> = (0..12u8).flat_map(|i| [i, 0, 0, 255]).collect();
        let f = zuschneiden(&d, (4, 3), (1, 1, 2, 2)).unwrap();
        assert_eq!((f.breite, f.hoehe), (2, 2));
        let rot: Vec<u8> = f.rgba.chunks(4).map(|p| p[0]).collect();
        assert_eq!(rot, vec![5, 6, 9, 10]);
        assert!(zuschneiden(&d, (4, 3), (3, 0, 2, 1)).is_err());
        assert!(zuschneiden(&d, (4, 3), (0, 0, 0, 1)).is_err());
    }

    #[test]
    fn zu_kurzer_frame_scheitert() {
        assert!(zu_rgba(Pixel::Rgba, 4, 4, 16, &[0; 10]).is_err());
    }

    #[test]
    fn png_hat_magic_und_wird_bei_grenze_halbiert() {
        let rgba: Vec<u8> = (0..64 * 64 * 4).map(|i| (i * 7 % 251) as u8).collect();
        let (p, b, h) = zu_png(&rgba, 64, 64, 1_000_000).unwrap();
        assert_eq!(&p[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!((b, h), (64, 64));
        let (p2, b2, _) = zu_png(&rgba, 64, 64, p.len() - 1).unwrap();
        assert!(b2 < 64 && p2.len() < p.len());
    }
}
