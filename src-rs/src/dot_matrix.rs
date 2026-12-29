use eframe::egui::{self, Color32, Pos2, Sense, Vec2};

use crate::engine::EngineState;

#[inline]
const fn srgba(r: u8, g: u8, b: u8, a: u8) -> Color32 {
    let pr = ((r as u16 * a as u16 + 127) / 255) as u8;
    let pg = ((g as u16 * a as u16 + 127) / 255) as u8;
    let pb = ((b as u16 * a as u16 + 127) / 255) as u8;
    Color32::from_rgba_premultiplied(pr, pg, pb, a)
}

/// Crisp 5x7 LED dot-matrix text display (Nothing OS aesthetic).
pub fn paint_dot_matrix(
    ui: &mut egui::Ui,
    text: &str,
    active_color: Color32,
    dot_size: f32,
    dot_gap: f32,
    char_gap: f32,
) {
    let upper = text.to_ascii_uppercase();
    let pitch = dot_size + dot_gap;
    let rows = 7usize;

    let mut total_w = 0.0f32;
    let chars: Vec<char> = upper.chars().collect();
    for (i, &ch) in chars.iter().enumerate() {
        let cols = char_cols(ch);
        total_w += cols as f32 * dot_size + (cols.saturating_sub(1)) as f32 * dot_gap;
        if i + 1 < chars.len() {
            total_w += char_gap;
        }
    }
    let total_h = rows as f32 * dot_size + (rows - 1) as f32 * dot_gap;

    let (rect, _) = ui.allocate_exact_size(Vec2::new(total_w.ceil(), total_h.ceil()), Sense::hover());
    let painter = ui.painter();
    // Exact WPF DotMatrixDisplay.cs InactiveBrush (#28FFFFFF in sRGB Porter-Duff space)
    let inactive = srgba(0xFF, 0xFF, 0xFF, 0x28);
    let r = dot_size * 0.5;

    let mut ox = rect.left();
    for &ch in &chars {
        let (cols, glyph) = glyph_5x7(ch);
        for (row, &bits) in glyph.iter().enumerate() {
            let cy = rect.top() + row as f32 * pitch + r;
            for col in 0..cols {
                let lit = ((bits >> (cols - 1 - col)) & 1) != 0;
                let cx = ox + col as f32 * pitch + r;
                painter.circle_filled(Pos2::new(cx, cy), r, if lit { active_color } else { inactive });
            }
        }
        ox += cols as f32 * dot_size + (cols.saturating_sub(1)) as f32 * dot_gap + char_gap;
    }
}

/// Signature 5x5 phosphor LED status matrix with animated amber afterglow wave.
pub fn paint_phosphor_led(ui: &mut egui::Ui, state: EngineState, time_secs: f64) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(22.0), Sense::hover());
    let painter = ui.painter();

    const N: usize = 5;
    let dot = 2.6f32;
    let gap = 1.8f32;
    let pitch = dot + gap;
    let total = N as f32 * dot + (N - 1) as f32 * gap;
    let ox = rect.left() + (rect.width() - total) * 0.5;
    let oy = rect.top() + (rect.height() - total) * 0.5;
    let r = dot * 0.5;

    const RUNNING_MASK: [[u8; 5]; 5] = [
        [0, 0, 1, 0, 0],
        [0, 1, 2, 1, 0],
        [1, 2, 3, 2, 1],
        [0, 1, 2, 1, 0],
        [0, 0, 1, 0, 0],
    ];
    const ERROR_MASK: [[u8; 5]; 5] = [
        [2, 0, 0, 0, 2],
        [0, 3, 0, 3, 0],
        [0, 0, 3, 0, 0],
        [0, 3, 0, 3, 0],
        [2, 0, 0, 0, 2],
    ];
    const STOPPED_MASK: [[u8; 5]; 5] = [
        [0, 1, 1, 1, 0],
        [1, 0, 0, 0, 1],
        [1, 0, 2, 0, 1],
        [1, 0, 0, 0, 1],
        [0, 1, 1, 1, 0],
    ];

    let is_working = matches!(
        state,
        EngineState::Starting | EngineState::Stopping | EngineState::Testing
    );
    let frame = ((time_secs * 10.5) as usize) % 10;

    for row in 0..N {
        for col in 0..N {
            let color = if is_working {
                match (row + col + frame) % 10 {
                    0 => Color32::from_rgb(0xFF, 0xFB, 0xEB),
                    1 => Color32::from_rgb(0xF5, 0x9E, 0x0B),
                    2 => Color32::from_rgb(0x92, 0x40, 0x0E),
                    3 => Color32::from_rgb(0x24, 0x16, 0x09),
                    _ => srgba(0xFF, 0xFF, 0xFF, 0x24),
                }
            } else {
                match state {
                    EngineState::Running => match RUNNING_MASK[row][col] {
                        3 => Color32::from_rgb(0x86, 0xEF, 0xAC),
                        2 => Color32::from_rgb(0x22, 0xC5, 0x5E),
                        1 => Color32::from_rgb(0x0F, 0x51, 0x32),
                        _ => srgba(0xFF, 0xFF, 0xFF, 0x1E),
                    },
                    EngineState::Error => match ERROR_MASK[row][col] {
                        3 => Color32::from_rgb(0xEF, 0x44, 0x44),
                        2 => Color32::from_rgb(0x99, 0x1B, 0x1B),
                        _ => srgba(0xFF, 0xFF, 0xFF, 0x1E),
                    },
                    _ => match STOPPED_MASK[row][col] {
                        2 => Color32::from_rgb(0x8E, 0x8E, 0x93),
                        1 => Color32::from_rgb(0x48, 0x48, 0x4D),
                        _ => srgba(0xFF, 0xFF, 0xFF, 0x16),
                    },
                }
            };

            let cx = ox + col as f32 * pitch + r;
            let cy = oy + row as f32 * pitch + r;
            painter.circle_filled(Pos2::new(cx, cy), r, color);
        }
    }
}

fn char_cols(ch: char) -> usize {
    if matches!(ch, ':' | '.' | ' ') { 2 } else { 5 }
}

fn glyph_5x7(ch: char) -> (usize, [u8; 7]) {
    let cols = char_cols(ch);
    let bits = match ch {
        '0' => [0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110],
        '1' => [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        '2' => [0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111],
        '3' => [0b01110, 0b10001, 0b00001, 0b00110, 0b00001, 0b10001, 0b01110],
        '4' => [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010],
        '5' => [0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110],
        '6' => [0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110],
        '7' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000],
        '8' => [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110],
        '9' => [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100],
        'A' => [0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        'C' => [0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110],
        'E' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111],
        'F' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000],
        'I' => [0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        'N' => [0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001],
        'O' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        'P' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000],
        'R' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001],
        'S' => [0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110],
        'T' => [0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100],
        'W' => [0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b11011, 0b10001],
        '%' => [0b11001, 0b11010, 0b00010, 0b00100, 0b01000, 0b01011, 0b10011],
        ':' => [0b00, 0b00, 0b10, 0b00, 0b10, 0b00, 0b00],
        '.' => [0b00, 0b00, 0b00, 0b00, 0b00, 0b00, 0b10],
        '-' => [0b00000, 0b00000, 0b00000, 0b11111, 0b00000, 0b00000, 0b00000],
        ' ' => [0b00, 0b00, 0b00, 0b00, 0b00, 0b00, 0b00],
        _ => [0b00000, 0b00000, 0b00000, 0b00100, 0b00000, 0b00000, 0b00000],
    };
    (cols, bits)
}
