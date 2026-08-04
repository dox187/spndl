//! A tiny self-playing ASCII platformer shown in the rip panel while a game
//! disc is being copied. The whole scene is a pure function of the tick
//! counter (same trick as the demo synth), so there's no state to carry:
//! terrain segments are hashed from their index, and the runner's jump arcs
//! are computed analytically from where the obstacles are.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};

use crate::demo::splitmix64;
use crate::theme::Theme;

/// Scene height in rows: 3 of parallax sky, 5 of play space.
pub const HEIGHT: u16 = 8;

/// Columns per terrain segment.
const SEG: i64 = 16;
/// The runner stays on this screen column; the world scrolls past.
const PLAYER_COL: i64 = 10;
/// Ticks (frames) per column of scroll.
const SPEED: u64 = 3;

#[derive(Clone, Copy, PartialEq)]
enum Seg {
    Flat,
    Gap,
    Raised,
    Crate,
}

fn seg_kind(s: i64) -> Seg {
    if s < 1 {
        return Seg::Flat; // gentle start
    }
    match splitmix64(s as u64 ^ 0x00C0_FFEE) % 10 {
        0..=3 => Seg::Flat,
        4..=5 => Seg::Gap,
        6..=7 => Seg::Raised,
        _ => Seg::Crate,
    }
}

/// Terrain height in blocks at world column c; 0 = water pit.
fn ground(c: i64) -> i64 {
    let (s, lx) = (c.div_euclid(SEG), c.rem_euclid(SEG));
    match seg_kind(s) {
        Seg::Flat => 1,
        Seg::Gap => {
            if (6..10).contains(&lx) {
                0
            } else {
                1
            }
        }
        Seg::Raised => {
            if (6..12).contains(&lx) {
                3
            } else {
                1
            }
        }
        Seg::Crate => {
            if lx == 8 {
                2
            } else {
                1
            }
        }
    }
}

fn is_crate(c: i64) -> bool {
    seg_kind(c.div_euclid(SEG)) == Seg::Crate && c.rem_euclid(SEG) == 8
}

/// Coins float over flat ground.
fn coin_at(c: i64) -> bool {
    let (s, lx) = (c.div_euclid(SEG), c.rem_euclid(SEG));
    s >= 1 && seg_kind(s) == Seg::Flat && matches!(lx, 5 | 7 | 9)
}

/// The runner's height above the h=1 baseline and whether it's airborne, at
/// fractional world position x. Arcs are placed so it clears every obstacle
/// the terrain generator can produce.
fn player_pos(x: f64) -> (f64, bool) {
    let s = (x / SEG as f64).floor() as i64;
    let lx = x - (s * SEG) as f64;
    match seg_kind(s) {
        Seg::Flat => (0.0, false),
        Seg::Gap => {
            if (4.0..11.0).contains(&lx) {
                let t = (lx - 4.0) / 7.0;
                (11.2 * t * (1.0 - t), true)
            } else {
                (0.0, false)
            }
        }
        Seg::Raised => {
            if (3.5..6.0).contains(&lx) {
                let t = (lx - 3.5) / 2.5;
                (2.0 * t + 1.0 * t * (1.0 - t), true)
            } else if (6.0..12.0).contains(&lx) {
                (2.0, false)
            } else if (12.0..14.0).contains(&lx) {
                let t = (lx - 12.0) / 2.0;
                (2.0 * (1.0 - t * t), true)
            } else {
                (0.0, false)
            }
        }
        Seg::Crate => {
            if (6.0..10.5).contains(&lx) {
                let t = (lx - 6.0) / 4.5;
                (9.6 * t * (1.0 - t), true)
            } else {
                (0.0, false)
            }
        }
    }
}

pub fn draw(buf: &mut Buffer, theme: &Theme, area: Rect, tick: u64) {
    if area.width < 24 || area.height < HEIGHT {
        return;
    }
    let base = area.y + area.height - 1; // bottom (ground) row
    let wx = (tick / SPEED) as i64; // world column at the left edge
    let dim = Style::new().fg(theme.dim);
    let px = wx + PLAYER_COL; // runner's world column

    for col in 0..area.width {
        let x = area.x + col;

        // Parallax stars, scrolling at half speed.
        for row in 0..3u16 {
            let sx = (wx / 2 + col as i64) as u64;
            let h = splitmix64(sx.wrapping_mul(31).wrapping_add(row as u64 * 7919));
            if h.is_multiple_of(19) {
                let star = if h.is_multiple_of(57) { "✦" } else { "·" };
                buf.set_string(x, area.y + row, star, dim);
            }
        }

        // Terrain: gradient blocks, water in the pits, crates to hop.
        let c = wx + col as i64;
        let g = ground(c);
        if g == 0 {
            let shimmer = if (c + tick as i64 / 4) % 2 == 0 {
                "≈"
            } else {
                "~"
            };
            buf.set_string(x, base, shimmer, Style::new().fg(theme.border));
        } else {
            let style = Style::new().fg(theme.gradient_at(col as f32 / area.width as f32));
            for k in 0..g {
                let y = base - k as u16;
                if k == 1 && is_crate(c) {
                    buf.set_string(x, y, "▣", Style::new().fg(theme.accent));
                } else {
                    buf.set_string(x, y, "█", style);
                }
            }
        }

        // Coins ahead of the runner; a brief sparkle where it just passed.
        if coin_at(c) {
            let y = base - 3;
            if c > px {
                buf.set_string(x, y, "○", Style::new().fg(theme.accent));
            } else if c > px - 3 {
                buf.set_string(x, y, "✧", dim);
            }
        }
    }

    // The runner.
    let (lift, air) = player_pos(tick as f64 / SPEED as f64 + PLAYER_COL as f64);
    let feet = base as i64 - 1 - lift.round() as i64;
    let sprite: [&str; 3] = if air {
        ["\\o/", " | ", "/ \\"]
    } else if (tick / SPEED).is_multiple_of(2) {
        [" o ", "/|\\", "/ \\"]
    } else {
        [" o ", "/|\\", " /\\"]
    };
    let style = Style::new().fg(theme.accent).add_modifier(Modifier::BOLD);
    for (i, row) in sprite.iter().enumerate() {
        let y = feet - 2 + i as i64;
        if y >= area.y as i64 && y <= base as i64 {
            buf.set_string(area.x + PLAYER_COL as u16 - 1, y as u16, row, style);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runner_clears_every_obstacle() {
        // March a long way through generated terrain and check the runner
        // never clips into blocks and is always airborne over water.
        for step in 0..20_000 {
            let x = step as f64 * 0.1;
            let (lift, air) = player_pos(x);
            let g = ground(x.floor() as i64);
            if g == 0 {
                assert!(air, "swimming at x={x}");
            } else if !air {
                // Standing: feet exactly on top of the ground stack.
                assert_eq!(lift.round() as i64, g - 1, "clipping at x={x}");
            } else {
                // Airborne: at or above the terrain under it.
                assert!(lift.round() as i64 >= g - 1, "inside a block at x={x}");
            }
        }
    }

    #[test]
    fn terrain_is_walkable_at_boundaries() {
        // Segment edges always meet at height 1 so transitions never trap.
        for s in 0..500i64 {
            assert_eq!(ground(s * SEG), 1);
            assert_eq!(ground(s * SEG + SEG - 1), 1);
        }
    }
}
