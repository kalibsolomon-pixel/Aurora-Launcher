//! Default instance art: original 16×16 pixel blocks, painted texel by texel so they stay crisp at any size. An
//! instance without its own icon gets one picked from its name, so every instance keeps the same block.

use gpui::{App, Bounds, Hsla, IntoElement, Styled, canvas, fill, hsla, point, px, size};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Block {
    Grass,
    Stone,
    Sand,
    Nether,
    Planks,
    Ender,
    Snow,
    Moss,
}

const BLOCKS: [Block; 8] = [
    Block::Grass,
    Block::Stone,
    Block::Sand,
    Block::Nether,
    Block::Planks,
    Block::Ender,
    Block::Snow,
    Block::Moss,
];

/// Texels along each side of a block.
const TEXELS: usize = 16;

impl Block {
    /// The block an instance shows, chosen by a stable hash of its name.
    pub fn for_name(name: &str) -> Block {
        BLOCKS[(fnv(name.as_bytes()) % BLOCKS.len() as u64) as usize]
    }

    /// The color of the texel at column `x`, row `y`.
    fn texel(self, x: usize, y: usize) -> Hsla {
        let noise = (fnv(&[x as u8, y as u8, self as u8]) % 1000) as f32 / 1000.0;
        // A few texels are clearly darker or lighter, which reads as grain rather than a flat fill.
        let speckle = match fnv(&[y as u8, x as u8, self as u8, 1]) % 100 {
            0..12 => -0.12,
            92.. => 0.08,
            _ => 0.0,
        };
        let shade = |hue: f32, saturation: f32, lightness: f32, spread: f32| {
            hsla(
                hue / 360.0,
                saturation,
                (lightness + (noise - 0.5) * spread + speckle).clamp(0.0, 1.0),
                1.0,
            )
        };
        match self {
            Block::Grass | Block::Snow | Block::Moss => {
                // A top layer with a ragged lower edge over dirt.
                let edge = 3 + (fnv(&[x as u8, self as u8, 7]) % 3) as usize;
                if y < edge {
                    match self {
                        Block::Grass => shade(105.0, 0.45, 0.42, 0.14),
                        Block::Snow => shade(210.0, 0.25, 0.92, 0.08),
                        _ => shade(80.0, 0.38, 0.36, 0.14),
                    }
                } else {
                    shade(28.0, 0.38, 0.34, 0.14)
                }
            },
            Block::Stone => shade(220.0, 0.04, 0.5, 0.16),
            Block::Sand => shade(42.0, 0.56, 0.68, 0.12),
            Block::Nether => shade(358.0, 0.42, 0.32, 0.16),
            Block::Ender => shade(56.0, 0.42, 0.7, 0.12),
            Block::Planks => {
                // Four boards with a dark seam under each and staggered joints.
                let board = y / 4;
                let joint = if board % 2 == 0 { 3 } else { 11 };
                if y % 4 == 3 || x == joint {
                    hsla(28.0 / 360.0, 0.42, 0.22, 1.0)
                } else {
                    shade(32.0, 0.44, 0.46, 0.08)
                }
            },
        }
    }
}

/// Paints `block` filling its parent. Callers put it in an `icon_frame`, which gives it the bevel.
pub fn block_art(block: Block, _cx: &App) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, (), window, _| {
            let texel = bounds.size.width.min(bounds.size.height) / TEXELS as f32;
            for y in 0..TEXELS {
                for x in 0..TEXELS {
                    let origin = bounds.origin + point(texel * x as f32, texel * y as f32);
                    // A hairline of overlap keeps neighbouring texels from showing seams at fractional sizes.
                    let cell = Bounds {
                        origin,
                        size: size(texel + px(0.5), texel + px(0.5)),
                    };
                    window.paint_quad(fill(cell, block.texel(x, y)));
                }
            }
        },
    )
    .size_full()
}

/// FNV-1a, stable across builds, so an instance keeps its block.
fn fnv(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_instance_always_gets_the_same_block() {
        assert_eq!(Block::for_name("Ephemera+Aurora"), Block::for_name("Ephemera+Aurora"));
        let picked: std::collections::HashSet<_> = ["A", "B", "C", "D", "E", "F", "G", "H", "I", "J"]
            .iter()
            .map(|name| Block::for_name(name))
            .collect();
        assert!(picked.len() > 1);
    }
}
