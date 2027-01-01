use std::sync::OnceLock;

use crate::db::sanitize_hex_color;

const BRAND_PRIMARY_RGB: (u8, u8, u8) = (0x90, 0x3F, 0x00);
const BRAND_CREAM_RGB: (u8, u8, u8) = (0xFD, 0xFB, 0xF7);
const BRAND_GOLD_RGB: (u8, u8, u8) = (0xFB, 0xBF, 0x24);
const BRAND_MUTED_RGB: (u8, u8, u8) = (0xC9, 0x7A, 0x4B);
const DARK_INK_RGB: (u8, u8, u8) = (0x18, 0x18, 0x1B);

fn parse_rgb(hex: &str, fallback: (u8, u8, u8)) -> (u8, u8, u8) {
    if hex.len() == 7 && hex.starts_with('#') {
        let r = u8::from_str_radix(&hex[1..3], 16).unwrap_or(fallback.0);
        let g = u8::from_str_radix(&hex[3..5], 16).unwrap_or(fallback.1);
        let b = u8::from_str_radix(&hex[5..7], 16).unwrap_or(fallback.2);
        (r, g, b)
    } else {
        fallback
    }
}

fn mix_rgb(a: (u8, u8, u8), b: (u8, u8, u8), pct_a: u16) -> (u8, u8, u8) {
    let pct_b = 100u16.saturating_sub(pct_a);
    (
        ((u16::from(a.0) * pct_a + u16::from(b.0) * pct_b) / 100) as u8,
        ((u16::from(a.1) * pct_a + u16::from(b.1) * pct_b) / 100) as u8,
        ((u16::from(a.2) * pct_a + u16::from(b.2) * pct_b) / 100) as u8,
    )
}

fn rgb_hex(c: (u8, u8, u8)) -> String {
    format!("#{:02X}{:02X}{:02X}", c.0, c.1, c.2)
}

fn slot_pills_palette(primary_hex: &str) -> ((u8, u8, u8), (u8, u8, u8), (u8, u8, u8), (u8, u8, u8)) {
    let hex = sanitize_hex_color(primary_hex);
    if hex.eq_ignore_ascii_case("#903F00") {
        return (
            BRAND_PRIMARY_RGB,
            BRAND_CREAM_RGB,
            BRAND_GOLD_RGB,
            BRAND_MUTED_RGB,
        );
    }
    let primary = parse_rgb(&hex, BRAND_PRIMARY_RGB);
    let luma = (299 * u32::from(primary.0) + 587 * u32::from(primary.1) + 114 * u32::from(primary.2))
        / 1000;
    let (ink, active) = if luma > 165 {
        (DARK_INK_RGB, BRAND_PRIMARY_RGB)
    } else {
        (BRAND_CREAM_RGB, BRAND_GOLD_RGB)
    };
    let muted = mix_rgb(primary, ink, 58);
    (primary, ink, active, muted)
}

/// Renders the RustCal "Slot Pills" 32x32 vector favicon tinted with `primary_hex`.
pub fn render_slot_pills_favicon_svg(primary_hex: &str) -> String {
    let (primary, ink, active, muted) = slot_pills_palette(primary_hex);
    let p_hex = rgb_hex(primary);
    let i_hex = rgb_hex(ink);
    let a_hex = rgb_hex(active);
    let m_hex = rgb_hex(muted);
    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32" fill="none">
  <rect width="32" height="32" rx="7" fill="{p_hex}"/>
  <rect x="6" y="6" width="20" height="4" rx="2" fill="{i_hex}"/>
  <rect x="6" y="13" width="9" height="5" rx="2.5" fill="{a_hex}"/>
  <rect x="17" y="13" width="9" height="5" rx="2.5" fill="{i_hex}"/>
  <rect x="6" y="20" width="9" height="5" rx="2.5" fill="{i_hex}"/>
  <rect x="17" y="20" width="9" height="5" rx="2.5" fill="{m_hex}"/>
</svg>
"##
    )
}

fn in_rrect(px: f32, py: f32, x: f32, y: f32, w: f32, h: f32, r: f32) -> bool {
    if px < x || px > x + w || py < y || py > y + h {
        return false;
    }
    let cx = px.clamp(x + r, x + w - r);
    let cy = py.clamp(y + r, y + h - r);
    let dx = px - cx;
    let dy = py - cy;
    dx * dx + dy * dy <= r * r
}

fn render_slot_pills_rgba(size: u32, primary_hex: &str) -> Vec<u8> {
    let (primary, ink, active, muted) = slot_pills_palette(primary_hex);
    let mut out = vec![0u8; (size * size * 4) as usize];
    let scale = 32.0 / (size as f32);

    for y in 0..size {
        for x in 0..size {
            let mut r_acc: u32 = 0;
            let mut g_acc: u32 = 0;
            let mut b_acc: u32 = 0;
            let mut a_acc: u32 = 0;

            for sy in 0..4u32 {
                let py = (y as f32 + (sy as f32 + 0.5) * 0.25) * scale;
                for sx in 0..4u32 {
                    let px = (x as f32 + (sx as f32 + 0.5) * 0.25) * scale;
                    if !in_rrect(px, py, 0.0, 0.0, 32.0, 32.0, 7.0) {
                        continue;
                    }
                    let color = if in_rrect(px, py, 6.0, 6.0, 20.0, 4.0, 2.0)
                        || in_rrect(px, py, 17.0, 13.0, 9.0, 5.0, 2.5)
                        || in_rrect(px, py, 6.0, 20.0, 9.0, 5.0, 2.5)
                    {
                        ink
                    } else if in_rrect(px, py, 6.0, 13.0, 9.0, 5.0, 2.5) {
                        active
                    } else if in_rrect(px, py, 17.0, 20.0, 9.0, 5.0, 2.5) {
                        muted
                    } else {
                        primary
                    };
                    r_acc += u32::from(color.0);
                    g_acc += u32::from(color.1);
                    b_acc += u32::from(color.2);
                    a_acc += 1;
                }
            }

            if a_acc > 0 {
                let idx = ((y * size + x) * 4) as usize;
                let half = a_acc / 2;
                out[idx] = ((r_acc + half) / a_acc) as u8;
                out[idx + 1] = ((g_acc + half) / a_acc) as u8;
                out[idx + 2] = ((b_acc + half) / a_acc) as u8;
                out[idx + 3] = ((a_acc * 255 + 8) / 16) as u8;
            }
        }
    }
    out
}

fn crc32_ieee(bytes: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if (crc & 1) != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn push_png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let crc_start = out.len();
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let crc = crc32_ieee(&out[crc_start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

fn encode_rgba_png(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    let row_bytes = (width as usize) * 4;
    let mut raw = Vec::with_capacity((1 + row_bytes) * (height as usize));
    for y in 0..(height as usize) {
        raw.push(0u8); // Filter type 0 (None)
        let start = y * row_bytes;
        raw.extend_from_slice(&rgba[start..start + row_bytes]);
    }

    // Valid zlib stream using uncompressed DEFLATE stored blocks (BTYPE=00)
    let mut zlib = Vec::with_capacity(raw.len() + 64);
    zlib.push(0x78);
    zlib.push(0x01);

    if raw.is_empty() {
        zlib.extend_from_slice(&[0x01, 0x00, 0x00, 0xFF, 0xFF]);
    } else {
        let mut offset = 0usize;
        while offset < raw.len() {
            let chunk_len = (raw.len() - offset).min(65_535);
            let is_last = offset + chunk_len == raw.len();
            let len_u16 = chunk_len as u16;
            let nlen_u16 = !len_u16;
            zlib.push(if is_last { 0x01 } else { 0x00 });
            zlib.extend_from_slice(&len_u16.to_le_bytes());
            zlib.extend_from_slice(&nlen_u16.to_le_bytes());
            zlib.extend_from_slice(&raw[offset..offset + chunk_len]);
            offset += chunk_len;
        }
    }

    let mut s1: u32 = 1;
    let mut s2: u32 = 0;
    for &b in &raw {
        s1 = (s1 + u32::from(b)) % 65_521;
        s2 = (s2 + s1) % 65_521;
    }
    zlib.extend_from_slice(&((s2 << 16) | s1).to_be_bytes());

    let mut png = Vec::with_capacity(zlib.len() + 64);
    png.extend_from_slice(b"\x89PNG\r\n\x1a\n");

    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8; // Bit depth
    ihdr[9] = 6; // RGBA
    push_png_chunk(&mut png, b"IHDR", &ihdr);
    push_png_chunk(&mut png, b"IDAT", &zlib);
    push_png_chunk(&mut png, b"IEND", &[]);
    png
}

fn encode_png_ico_32(png_32: &[u8]) -> Vec<u8> {
    let mut ico = Vec::with_capacity(22 + png_32.len());
    // ICONDIR: reserved=0, type=1 (icon), count=1
    ico.extend_from_slice(&[0x00, 0x00, 0x01, 0x00, 0x01, 0x00]);
    // ICONDIRENTRY: 32x32, 0 palette, reserved=0, planes=1, bpp=32, size, offset=22
    ico.push(32);
    ico.push(32);
    ico.push(0);
    ico.push(0);
    ico.extend_from_slice(&1u16.to_le_bytes());
    ico.extend_from_slice(&32u16.to_le_bytes());
    ico.extend_from_slice(&(png_32.len() as u32).to_le_bytes());
    ico.extend_from_slice(&22u32.to_le_bytes());
    ico.extend_from_slice(png_32);
    ico
}

/// Cached 32x32 PNG-in-ICO bytes for `/favicon.ico`.
pub fn brand_favicon_ico_bytes() -> &'static [u8] {
    static ICO: OnceLock<Vec<u8>> = OnceLock::new();
    ICO.get_or_init(|| {
        let rgba = render_slot_pills_rgba(32, "#903F00");
        let png = encode_rgba_png(32, 32, &rgba);
        encode_png_ico_32(&png)
    })
    .as_slice()
}

/// Cached 180x180 PNG bytes for `/apple-touch-icon.png`.
pub fn brand_apple_touch_icon_bytes() -> &'static [u8] {
    static PNG: OnceLock<Vec<u8>> = OnceLock::new();
    PNG.get_or_init(|| {
        let rgba = render_slot_pills_rgba(180, "#903F00");
        encode_rgba_png(180, 180, &rgba)
    })
    .as_slice()
}
