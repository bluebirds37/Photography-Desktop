use super::model::Adjustments;
use image::{imageops, DynamicImage, RgbaImage};

pub fn crop(img: DynamicImage, a: &Adjustments) -> DynamicImage {
    if a.crop == 0.0 && a.angle == 0.0 {
        return img;
    }
    let (w, h) = (img.width(), img.height());
    let (sin, cos) = a.angle.to_radians().sin_cos();
    let scale = (1.0 - a.crop.clamp(0., 75.) / 100.)
        / (cos.abs() + sin.abs() * w.max(h) as f32 / w.min(h) as f32);
    let (nw, nh) = (
        ((w as f32 * scale).floor() as u32).max(1),
        ((h as f32 * scale).floor() as u32).max(1),
    );
    if a.angle == 0.0 {
        return img.crop_imm((w - nw) / 2, (h - nh) / 2, nw, nh);
    }
    let src = img.into_rgba8();
    DynamicImage::ImageRgba8(RgbaImage::from_fn(nw, nh, |x, y| {
        let dx = x as f32 - (nw - 1) as f32 * 0.5;
        let dy = y as f32 - (nh - 1) as f32 * 0.5;
        let sx = (dx * cos + dy * sin + (w - 1) as f32 * 0.5).clamp(0., (w - 1) as f32);
        let sy = (dy * cos - dx * sin + (h - 1) as f32 * 0.5).clamp(0., (h - 1) as f32);
        image::imageops::interpolate_bilinear(&src, sx, sy)
            .unwrap_or(*src.get_pixel(sx as u32, sy as u32))
    }))
}

fn hue_rgb(h: f32) -> [f32; 3] {
    [0., 4., 2.].map(|offset| (((h / 60. + offset).rem_euclid(6.) - 3.).abs() - 1.).clamp(0., 1.))
}

fn mix_hsl(rgb: [f32; 3], bands: &[[f32; 3]; 8]) -> [f32; 3] {
    let [r, g, b] = rgb;
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let delta = max - min;
    if delta < 0.0001 {
        return rgb;
    }
    let hue = 60.
        * if max == r {
            (g - b) / delta
        } else if max == g {
            2. + (b - r) / delta
        } else {
            4. + (r - g) / delta
        };
    let h = hue.rem_euclid(360.);
    let centers = [0., 30., 60., 120., 180., 240., 280., 320., 360.];
    // A tiny negative hue can round to 360 after rem_euclid on f32.
    let i = (centers.partition_point(|&c| c <= h) - 1).min(7);
    let t = (h - centers[i]) / (centers[i + 1] - centers[i]);
    let [shift, sat, lum] =
        std::array::from_fn(|j| bands[i][j] * (1. - t) + bands[(i + 1) % 8][j] * t);
    let l = (max + min) * 0.5;
    let light = (l + lum * 0.004 * delta.min(0.5) * 2.).clamp(0., 1.);
    let chroma = (delta * (1. + sat / 100.)).clamp(0., 2. * light.min(1. - light));
    hue_rgb(h + shift * 0.6).map(|v| light + (v - 0.5) * chroma)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn near_red_wraps_to_first_band() {
        let mut bands = [[0.0; 3]; 8];
        bands[0][1] = -100.;
        let rgb = mix_hsl([1., 0., 0.00000001], &bands);
        assert_eq!(rgb, [0.5; 3]);
    }
}

fn luma(rgb: [f32; 3]) -> f32 {
    rgb[0] * 0.2126 + rgb[1] * 0.7152 + rgb[2] * 0.0722
}

pub struct Grade<'a> {
    a: &'a Adjustments,
    hsl: bool,
    curve: [f32; 256],
    wheels: [[f32; 3]; 3],
}

impl<'a> Grade<'a> {
    pub fn new(a: &'a Adjustments) -> Self {
        let points = [
            0.,
            a.curve_shadows,
            a.curve_darks,
            a.curve_lights,
            a.curve_highlights,
            0.,
        ];
        let curve = std::array::from_fn(|i| {
            let x = i as f32 / 255.;
            let pos = x * 5.;
            let j = (pos as usize).min(4);
            let t = pos - j as f32;
            let shift = points[j] * (1. - t) + points[j + 1] * t;
            (x + shift * 0.0015).clamp(0., 1.)
        });
        let wheels = [
            (a.shadow_hue, a.shadow_sat),
            (a.mid_hue, a.mid_sat),
            (a.light_hue, a.light_sat),
        ]
        .map(|(h, s)| {
            let color = hue_rgb(h);
            color.map(|c| (c - luma(color)) * s * 0.003)
        });
        Self {
            a,
            hsl: a.hsl.iter().flatten().any(|v| *v != 0.),
            curve,
            wheels,
        }
    }

    pub fn color(&self, mut rgb: [f32; 3]) -> [f32; 3] {
        let a = self.a;
        if a.dehaze != 0. {
            let haze = a.dehaze * 0.003;
            rgb = rgb.map(|v| v + (v - 0.75) * haze * (1. - v));
        }
        rgb = rgb.map(|v| {
            let p = v.clamp(0., 1.) * 255.;
            let i = (p as usize).min(254);
            self.curve[i] + (p - i as f32) * (self.curve[i + 1] - self.curve[i])
        });
        if self.hsl {
            rgb = mix_hsl(rgb, &a.hsl);
        }
        if a.shadow_sat != 0. || a.mid_sat != 0. || a.light_sat != 0. {
            let l = (luma(rgb) + a.balance * 0.003).clamp(0., 1.);
            let weights = [
                (1. - l).powi(2) * (l * 8.).min(1.),
                4. * l * (1. - l),
                l * l,
            ];
            for (wheel, weight) in self.wheels.iter().zip(weights) {
                for c in 0..3 {
                    rgb[c] += wheel[c] * weight;
                }
            }
        }
        rgb
    }
}

pub fn finish(img: &mut RgbaImage, a: &Adjustments) {
    let (w, h) = img.dimensions();
    if a.noise != 0. || a.color_noise != 0. {
        let smooth = imageops::blur(img, 1.2);
        for (p, q) in img.pixels_mut().zip(smooth.pixels()) {
            let diff = std::array::from_fn(|c| q[c] as f32 - p[c] as f32);
            let lum = luma(diff);
            let light = lum * a.noise * 0.01 * (1. - lum.abs() / 40.).max(0.);
            for c in 0..3 {
                p[c] = (p[c] as f32 + light + (diff[c] - lum) * a.color_noise * 0.01)
                    .clamp(0., 255.) as u8;
            }
        }
    }
    for (amount, radius) in [
        (a.texture, 1.5),
        (a.clarity, (w.min(h) as f32 / 160.).clamp(2., 12.)),
        (a.sharpen, 0.9),
    ] {
        if amount == 0. {
            continue;
        }
        let blurred = imageops::blur(img, radius);
        for (p, q) in img.pixels_mut().zip(blurred.pixels()) {
            let delta = luma(std::array::from_fn(|c| p[c] as f32 - q[c] as f32));
            for c in 0..3 {
                p[c] = (p[c] as f32 + delta * amount * 0.01).clamp(0., 255.) as u8;
            }
        }
    }
    if a.vignette == 0. && a.grain == 0. {
        return;
    }
    for (x, y, p) in img.enumerate_pixels_mut() {
        let r = (x as f32 * 2. / w as f32 - 1.).powi(2) + (y as f32 * 2. / h as f32 - 1.).powi(2);
        let gain = 1. + a.vignette * 0.007 * ((r - 0.2) / 1.5).clamp(0., 1.);
        let mut hash = x.wrapping_mul(0x45d9f3b) ^ y.wrapping_mul(0x27d4eb2d);
        hash = (hash ^ (hash >> 16)).wrapping_mul(0x45d9f3b);
        let grain = (hash as f32 / u32::MAX as f32 - 0.5) * a.grain * 0.4;
        for c in 0..3 {
            p[c] = (p[c] as f32 * gain + grain).clamp(0., 255.) as u8;
        }
    }
}
