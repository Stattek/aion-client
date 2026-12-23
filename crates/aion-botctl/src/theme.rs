//! Colors: one palette, as 24-bit colors where the terminal shows them, else the nearest of the
//! 256.

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;
use ratatui::widgets::{Block, BorderType};

static FULL_COLOR: AtomicBool = AtomicBool::new(false);

pub const DIM: Style = Style::new().fg(Color::Indexed(243));
pub const KEY: Style = Style::new().fg(Color::Indexed(117)).add_modifier(Modifier::BOLD);
pub const ACCENT: Color = Color::Indexed(117);
pub const ELYOS: Color = Color::Indexed(78);
pub const ASMODIAN: Color = Color::Indexed(75);
pub const MANA: Color = Color::Indexed(69);
/// Names of group leaders and of other group members.
pub const LEADER: Color = Color::Indexed(220);
pub const MEMBER: Color = Color::Indexed(87);
pub const KINAH: Color = Color::Indexed(220);
pub const GOOD: Color = Color::Indexed(78);
pub const WARN: Color = Color::Indexed(221);
pub const BAD: Color = Color::Indexed(203);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Elyos,
    Asmodian,
}

impl Side {
    /// As `BotSummary::race` names it.
    pub fn name(self) -> &'static str {
        match self {
            Side::Elyos => "Elyos",
            Side::Asmodian => "Asmodian",
        }
    }

    pub fn color(self) -> Color {
        match self {
            Side::Elyos => ELYOS,
            Side::Asmodian => ASMODIAN,
        }
    }
}

/// `COLORTERM` as terminals with 24-bit color set it.
pub fn init(colorterm: Option<&str>) {
    FULL_COLOR.store(colorterm.is_some_and(|c| c.contains("truecolor") || c.contains("24bit")), Relaxed);
}

pub fn rgb(c: [u8; 3]) -> Color {
    if FULL_COLOR.load(Relaxed) {
        Color::Rgb(c[0], c[1], c[2])
    } else {
        Color::Indexed(nearest(c))
    }
}

/// The nearest of the 6x6x6 cube and the grey ramp of the 256-color palette.
fn nearest(c: [u8; 3]) -> u8 {
    const STEPS: [u8; 6] = [0, 95, 135, 175, 215, 255];
    let off = |a: [u8; 3]| -> i32 { a.iter().zip(c).map(|(x, y)| (*x as i32 - y as i32).pow(2)).sum() };
    let i = c.map(|v| (0..6).min_by_key(|&i| STEPS[i].abs_diff(v)).unwrap_or(0));
    let cube = (off(i.map(|i| STEPS[i])), 16 + 36 * i[0] + 6 * i[1] + i[2]);
    let grey = (0..24).map(|g| (off([8 + 10 * g as u8; 3]), 232 + g)).min().unwrap_or(cube);
    cube.min(grey).1 as u8
}

/// `rgb` for a background's faint colors. The 256 have few dark ones, and the nearest is mostly a
/// grey: here the hue counts more than the brightness.
pub fn faint_rgb(c: [u8; 3]) -> Color {
    if FULL_COLOR.load(Relaxed) {
        Color::Rgb(c[0], c[1], c[2])
    } else {
        Color::Indexed(nearest_faint(c))
    }
}

fn nearest_faint(c: [u8; 3]) -> u8 {
    // brightness, then how far each channel is from it
    let parts = |c: [i32; 3]| {
        let l = (30 * c[0] + 59 * c[1] + 11 * c[2]) / 100;
        (l, c.map(|v| v - l))
    };
    let (light, tint) = parts(c.map(i32::from));
    let off = |a: [i32; 3]| -> i32 {
        let (l, t) = parts(a);
        (l - light).pow(2) + 3 * t.iter().zip(tint).map(|(x, y)| (x - y * 3 / 2).pow(2)).sum::<i32>()
    };
    let cube = (0..27).map(|i: i32| ([i / 9, i / 3 % 3, i % 3], 16 + 36 * (i / 9) + 6 * (i / 3 % 3) + i % 3)).map(|(i, n)| (off(i.map(|i| [0, 95, 135][i as usize])), n));
    let grey = (2..11).map(|g| (off([8 + 10 * g; 3]), 232 + g));
    cube.chain(grey).min().map_or(238, |(_, n)| n as u8)
}

/// From `a` to `b`, `t` of the way (0 to 1).
pub fn mix(a: [u8; 3], b: [u8; 3], t: f32) -> [u8; 3] {
    let t = t.clamp(0.0, 1.0);
    std::array::from_fn(|i| (a[i] as f32 + (b[i] as f32 - a[i] as f32) * t).round() as u8)
}

/// A shade of a side's color, 0 pale to 3 deep, `glow` (0 to 1) of the way to white.
pub fn shade(side: Side, level: usize, glow: f32) -> Color {
    let shades: [[u8; 3]; 4] = match side {
        Side::Elyos => [[205, 255, 214], [130, 240, 160], [62, 205, 112], [24, 158, 84]],
        Side::Asmodian => [[205, 228, 255], [128, 188, 255], [66, 140, 245], [44, 96, 214]],
    };
    rgb(mix(shades[level.min(3)], [255, 255, 255], glow * 0.85))
}

/// Behind the selected row.
pub fn selected() -> Style {
    Style::new().bg(rgb([44, 56, 84])).add_modifier(Modifier::BOLD)
}

/// Behind a row something just happened to, fading out: `t` from 1 to 0.
pub fn pulse(color: [u8; 3], t: f32) -> Style {
    Style::new().bg(rgb(mix([24, 26, 34], color, t)))
}

pub fn panel(title: impl Into<String>) -> Block<'static> {
    let title = title.into();
    let block = Block::bordered().border_type(BorderType::Rounded).border_style(Style::new().fg(rgb([78, 90, 120])));
    if title.is_empty() {
        block
    } else {
        block.title(Span::styled(title, Style::new().fg(ACCENT).bold()))
    }
}

/// The filled part of a bar in eighths of a cell, on a dim track: `width` cells for 100 percent.
/// Anything above 0 shows.
pub fn bar(percent: f64, width: usize, color: Color) -> Vec<Span<'static>> {
    const PARTS: [&str; 7] = ["▏", "▎", "▍", "▌", "▋", "▊", "▉"];
    let percent = percent.clamp(0.0, 100.0);
    let mut eighths = (percent / 100.0 * (width * 8) as f64).round() as usize;
    if percent > 0.0 && width > 0 {
        eighths = eighths.max(1);
    }
    let (full, part) = (eighths / 8, eighths % 8);
    let track = Style::new().bg(rgb([46, 50, 64]));
    let mut spans = vec![Span::styled("█".repeat(full), Style::new().fg(color))];
    if part > 0 {
        spans.push(Span::styled(PARTS[part - 1], track.fg(color)));
    }
    spans.push(Span::styled(" ".repeat(width - full - usize::from(part > 0)), track));
    spans
}

/// One character per value, scaled to the biggest.
pub fn spark(values: &[f64], width: usize) -> String {
    const LEVELS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    let max = values.iter().copied().fold(0.0, f64::max);
    let shown = &values[values.len().saturating_sub(width)..];
    shown.iter().map(|v| if max > 0.0 { LEVELS[((v / max * 7.0).round() as usize).min(7)] } else { LEVELS[0] }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nearest_of_256() {
        assert_eq!(nearest([0, 0, 0]), 16);
        assert_eq!(nearest([255, 255, 255]), 231);
        assert_eq!(nearest([255, 0, 0]), 196);
        assert_eq!(nearest([48, 48, 48]), 236, "a grey");
    }

    /// Hues that `nearest` would turn grey.
    #[test]
    fn faint_of_256() {
        assert!((232..=255).contains(&nearest([68, 92, 62])));
        assert_eq!(nearest_faint([80, 80, 80]), 239, "a grey stays one");
        for (c, tinted) in [([68, 92, 62], 1), ([72, 82, 128], 2), ([128, 84, 74], 0)] {
            let n = nearest_faint(c) as usize;
            assert!((16..232).contains(&n), "{c:?}: {n}");
            let cube = [(n - 16) / 36, (n - 16) / 6 % 6, (n - 16) % 6];
            assert!((0..3).all(|i| i == tinted || cube[i] <= cube[tinted]) && cube.iter().all(|v| *v < 3), "{c:?}: {cube:?}");
        }
    }

    #[test]
    fn bars_move_in_eighths() {
        let text = |p, w| bar(p, w, GOOD).iter().map(|s| s.content.to_string()).collect::<String>();
        assert_eq!(text(100.0, 6), "██████");
        assert_eq!(text(0.0, 6), "      ");
        assert_eq!(text(1.0, 6), "▏     ");
        assert_ne!(text(1.0, 6), text(15.0, 6));
        assert_eq!(text(85.0, 5), "████▎");
        assert_eq!(text(500.0, 3), "███");
        assert_eq!(text(50.0, 0), "");
    }

    #[test]
    fn sparks() {
        assert_eq!(spark(&[0.0, 5.0, 10.0], 8), "▁▅█");
        assert_eq!(spark(&[9.0, 0.0, 1.0], 2), "▁▂", "the latest, on the scale of all");
        assert_eq!(spark(&[0.0, 0.0], 5), "▁▁");
    }
}
