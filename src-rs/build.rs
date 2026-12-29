use std::fs;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=app.manifest");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=ZAPRET_NO_MANIFEST");

    #[cfg(windows)]
    if std::env::var_os("ZAPRET_NO_MANIFEST").is_none() {
        // Generate a crisp 32x32 matte-obsidian .ico with emerald LED matrix for the exe icon
        let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap());
        let ico_path = out_dir.join("zapret.ico");
        fs::write(&ico_path, build_ico_bytes()).expect("write zapret.ico");

        let mut res = winresource::WindowsResource::new();
        res.set_manifest_file("app.manifest");
        res.set_icon(ico_path.to_str().unwrap());
        res.set("ProductName", "Zapret Tray");
        res.set("FileDescription", "Minimalist tray controller for Flowseal zapret2");
        res.compile().expect("compile Windows resources");
    }
}

/// Builds a valid 32x32 32-bit BGRA ICO file in memory (zero external icon assets needed).
fn build_ico_bytes() -> Vec<u8> {
    const W: usize = 32;
    const H: usize = 32;

    let mut pixels = vec![0u8; W * H * 4]; // BGRA, bottom-up for BMP in ICO
    let cx = 15.5f32;
    let cy = 15.5f32;

    for y in 0..H {
        for x in 0..W {
            let dx = x as f32 - cx;
            let dy = y as f32 - cy;
            let dist = (dx * dx + dy * dy).sqrt();

            let (r, g, b, a) = if dist <= 13.8 {
                if dist >= 12.2 {
                    // Subtle emerald hairline ring
                    (0x22u8, 0xC5u8, 0x5Eu8, 0xB0u8)
                } else {
                    // Matte obsidian base (#101012)
                    (0x10u8, 0x10u8, 0x12u8, 0xFFu8)
                }
            } else {
                (0, 0, 0, 0)
            };

            let bmp_y = H - 1 - y;
            let idx = (bmp_y * W + x) * 4;
            pixels[idx] = b;
            pixels[idx + 1] = g;
            pixels[idx + 2] = r;
            pixels[idx + 3] = a;
        }
    }

    // Draw 3x3 crisp emerald dot-matrix cross inside
    let origins = [9usize, 14, 19];
    for (ri, &oy) in origins.iter().enumerate() {
        for (ci, &ox) in origins.iter().enumerate() {
            let bright = ri == 1 || ci == 1;
            let (r, g, b) = if bright { (0x22, 0xC5, 0x5E) } else { (0x14, 0x53, 0x2D) };
            for dy in 0..3 {
                for dx in 0..3 {
                    let y = oy + dy;
                    let x = ox + dx;
                    let bmp_y = H - 1 - y;
                    let idx = (bmp_y * W + x) * 4;
                    pixels[idx] = b;
                    pixels[idx + 1] = g;
                    pixels[idx + 2] = r;
                    pixels[idx + 3] = 0xFF;
                }
            }
        }
    }

    let mask_size = (W / 8) * H; // 128 bytes AND mask (all 0s since alpha channel is used)
    let dib_size = 40 + pixels.len() + mask_size;

    let mut out = Vec::with_capacity(6 + 16 + dib_size);
    // ICONDIR
    out.extend_from_slice(&0u16.to_le_bytes()); // reserved
    out.extend_from_slice(&1u16.to_le_bytes()); // type = ICO
    out.extend_from_slice(&1u16.to_le_bytes()); // count = 1
    // ICONDIRENTRY
    out.push(W as u8);
    out.push(H as u8);
    out.push(0); // colors
    out.push(0); // reserved
    out.extend_from_slice(&1u16.to_le_bytes()); // planes
    out.extend_from_slice(&32u16.to_le_bytes()); // bitcount
    out.extend_from_slice(&(dib_size as u32).to_le_bytes());
    out.extend_from_slice(&(22u32).to_le_bytes()); // offset
    // BITMAPINFOHEADER (40 bytes)
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(W as i32).to_le_bytes());
    out.extend_from_slice(&((H * 2) as i32).to_le_bytes()); // XOR + AND height
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    out.extend_from_slice(&(pixels.len() as u32).to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&pixels);
    out.resize(out.len() + mask_size, 0);
    out
}
