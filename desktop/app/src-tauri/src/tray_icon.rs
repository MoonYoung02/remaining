use std::f64::consts::PI;
use tauri::image::Image;

const ICON_SIZE: u32 = 32;

fn color_for_remaining(percent: Option<f64>) -> [u8; 3] {
    match percent {
        Some(v) if v <= 15.0 => [186, 92, 92],
        Some(v) if v <= 35.0 => [181, 122, 61],
        Some(_) => [94, 148, 112],
        None => [133, 133, 133],
    }
}

fn blend_pixel(buf: &mut [u8], x: u32, y: u32, color: [u8; 3], alpha: f64) {
    if alpha <= 0.0 {
        return;
    }
    let idx = ((y * ICON_SIZE + x) * 4) as usize;
    let src_a = alpha.clamp(0.0, 1.0);
    let dst_a = buf[idx + 3] as f64 / 255.0;
    let out_a = src_a + dst_a * (1.0 - src_a);
    if out_a <= 0.0001 {
        return;
    }

    for c in 0..3 {
        let src_c = color[c] as f64;
        let dst_c = buf[idx + c] as f64;
        let out_c = (src_c * src_a + dst_c * dst_a * (1.0 - src_a)) / out_a;
        buf[idx + c] = out_c.round().clamp(0.0, 255.0) as u8;
    }
    buf[idx + 3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
}

fn draw_ring(
    buf: &mut [u8],
    radius: f64,
    thickness: f64,
    percent: Option<f64>,
    show_gauge: bool,
) {
    let cx = (ICON_SIZE as f64 - 1.0) / 2.0;
    let cy = (ICON_SIZE as f64 - 1.0) / 2.0;
    let half = thickness / 2.0;
    let fill_ratio = if show_gauge {
        percent.unwrap_or(0.0).clamp(0.0, 100.0) / 100.0
    } else {
        1.0
    };
    let fg_color = if show_gauge {
        color_for_remaining(percent)
    } else {
        [210, 214, 222]
    };
    let track_color = [255, 255, 255];

    for y in 0..ICON_SIZE {
        for x in 0..ICON_SIZE {
            let dx = x as f64 - cx;
            let dy = y as f64 - cy;
            let dist = (dx * dx + dy * dy).sqrt();
            let edge = half + 0.8 - (dist - radius).abs();
            if edge <= 0.0 {
                continue;
            }
            let coverage = edge.clamp(0.0, 1.0);

            // Angle starting from 12 o'clock (-PI/2), clockwise in [0, 2*PI).
            let mut angle = dy.atan2(dx) + PI / 2.0;
            if angle < 0.0 {
                angle += 2.0 * PI;
            }
            let frac = angle / (2.0 * PI);

            if show_gauge {
                blend_pixel(buf, x, y, track_color, coverage * 0.22);
                if percent.is_some() && frac <= fill_ratio {
                    blend_pixel(buf, x, y, fg_color, coverage);
                }
            } else {
                blend_pixel(buf, x, y, fg_color, coverage * 0.90);
            }
        }
    }
}

fn draw_center_dot(buf: &mut [u8], radius: f64, color: [u8; 3]) {
    let cx = (ICON_SIZE as f64 - 1.0) / 2.0;
    let cy = (ICON_SIZE as f64 - 1.0) / 2.0;
    for y in 0..ICON_SIZE {
        for x in 0..ICON_SIZE {
            let dx = x as f64 - cx;
            let dy = y as f64 - cy;
            let dist = (dx * dx + dy * dy).sqrt();
            let edge = radius + 0.6 - dist;
            if edge > 0.0 {
                blend_pixel(buf, x, y, color, edge.clamp(0.0, 1.0));
            }
        }
    }
}

pub fn render_tray_icon(
    primary_remaining: Option<f64>,
    secondary_remaining: Option<f64>,
    show_gauge: bool,
) -> Image<'static> {
    let mut buf = vec![0u8; (ICON_SIZE * ICON_SIZE * 4) as usize];

    draw_ring(&mut buf, 12.2, 3.4, primary_remaining, show_gauge);
    if secondary_remaining.is_some() || !show_gauge {
        draw_ring(&mut buf, 7.0, 2.8, secondary_remaining, show_gauge);
    }

    let dot_color = if show_gauge {
        color_for_remaining(secondary_remaining.or(primary_remaining))
    } else {
        [210, 214, 222]
    };
    draw_center_dot(&mut buf, 2.5, dot_color);

    Image::new_owned(buf, ICON_SIZE, ICON_SIZE)
}
