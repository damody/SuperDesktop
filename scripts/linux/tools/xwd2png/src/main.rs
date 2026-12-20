//! Converts a 24/32-bit ZPixmap XWD dump (xwd -root / -id) to PNG.
use std::{env, fs};

fn be32(data: &[u8], word: usize) -> u32 {
    u32::from_be_bytes(data[word * 4..word * 4 + 4].try_into().unwrap())
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let data = fs::read(&args[1]).expect("read xwd");
    let header_size = be32(&data, 0) as usize;
    let width = be32(&data, 4);
    let height = be32(&data, 5);
    let byte_order = be32(&data, 7);
    let bits_per_pixel = be32(&data, 11) as usize;
    let bytes_per_line = be32(&data, 12) as usize;
    let red_mask = be32(&data, 14);
    let colormap_entries = be32(&data, 19) as usize;
    let pixels = &data[header_size + colormap_entries * 12..];
    let step = bits_per_pixel / 8;
    let mut rgba = image::RgbaImage::new(width, height);
    for y in 0..height as usize {
        for x in 0..width as usize {
            let offset = y * bytes_per_line + x * step;
            let Some(bytes) = pixels.get(offset..offset + 3) else { continue };
            let value = if byte_order == 0 {
                u32::from(bytes[0]) | u32::from(bytes[1]) << 8 | u32::from(bytes[2]) << 16
            } else {
                u32::from(bytes[2]) | u32::from(bytes[1]) << 8 | u32::from(bytes[0]) << 16
            };
            let (r, g, b) = if red_mask == 0xff0000 {
                (value >> 16, value >> 8, value)
            } else {
                (value, value >> 8, value >> 16)
            };
            rgba.put_pixel(x as u32, y as u32, image::Rgba([r as u8, g as u8, b as u8, 255]));
        }
    }
    // Optional crop and integer zoom: x y w h zoom
    let rgba = if args.len() >= 8 {
        let n = |i: usize| args[i].parse::<u32>().expect("number");
        let cropped = image::imageops::crop_imm(&rgba, n(3), n(4), n(5), n(6)).to_image();
        image::imageops::resize(&cropped, n(5) * n(7), n(6) * n(7), image::imageops::FilterType::Nearest)
    } else {
        rgba
    };
    rgba.save(&args[2]).expect("write png");
}
