//! Half-tile 3D `(x, y, z)` layout definitions (`144` tiles each, `z` in `0..=4`)
//! for `Turtle`, `Fortress`, `Bridge`, and `Pyramid`.
//!
//! Each tile spans `[x, x + 2)` horizontally and `[y, y + 2)` vertically in half-tile units.
//! Coordinates returned by [`build_layout_coords`] are sorted in strict Painter's order
//! `(z ASC, y ASC, x ASC)`.

pub const TILE_COUNT: usize = 144;

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayoutKind {
    Turtle = 0,
    Fortress = 1,
    Bridge = 2,
    Pyramid = 3,
}

impl LayoutKind {
    pub const ALL: [Self; 4] = [Self::Turtle, Self::Fortress, Self::Bridge, Self::Pyramid];

    #[inline]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Turtle),
            1 => Some(Self::Fortress),
            2 => Some(Self::Bridge),
            3 => Some(Self::Pyramid),
            _ => None,
        }
    }

    #[inline]
    pub const fn title(self, uk: bool) -> &'static str {
        match (self, uk) {
            (Self::Turtle, false) => "Turtle",
            (Self::Turtle, true) => "Черепаха",
            (Self::Fortress, false) => "Fortress",
            (Self::Fortress, true) => "Фортеця",
            (Self::Bridge, false) => "Bridge",
            (Self::Bridge, true) => "Міст",
            (Self::Pyramid, false) => "Pyramid",
            (Self::Pyramid, true) => "Піраміда",
        }
    }

    #[inline]
    pub const fn cycle(self, dir: i32) -> Self {
        match (self as i32 + dir).rem_euclid(4) {
            0 => Self::Turtle,
            1 => Self::Fortress,
            2 => Self::Bridge,
            _ => Self::Pyramid,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TileCoord {
    pub x: u8,
    pub y: u8,
    pub z: u8,
}

fn push_row(out: &mut Vec<TileCoord>, x_start: u8, x_end_incl: u8, y: u8, z: u8) {
    let mut x = x_start;
    while x <= x_end_incl {
        out.push(TileCoord { x, y, z });
        x += 2;
    }
}

fn push_rect(
    out: &mut Vec<TileCoord>,
    x_start: u8,
    x_end_incl: u8,
    y_start: u8,
    y_end_incl: u8,
    z: u8,
) {
    let mut y = y_start;
    while y <= y_end_incl {
        push_row(out, x_start, x_end_incl, y, z);
        y += 2;
    }
}

pub fn build_layout_coords(kind: LayoutKind) -> [TileCoord; TILE_COUNT] {
    let mut v = Vec::with_capacity(TILE_COUNT);
    match kind {
        LayoutKind::Turtle => {
            // z = 0 (87 tiles)
            push_row(&mut v, 2, 24, 0, 0); // 12
            push_row(&mut v, 6, 20, 2, 0); // 8
            push_row(&mut v, 4, 22, 4, 0); // 10
            v.push(TileCoord { x: 0, y: 7, z: 0 }); // 1 (left tail)
            push_row(&mut v, 2, 24, 6, 0); // 12
            push_row(&mut v, 2, 24, 8, 0); // 12
            v.push(TileCoord { x: 26, y: 7, z: 0 }); // 1 (right neck)
            v.push(TileCoord { x: 28, y: 7, z: 0 }); // 1 (right head)
            push_row(&mut v, 4, 22, 10, 0); // 10
            push_row(&mut v, 6, 20, 12, 0); // 8
            push_row(&mut v, 2, 24, 14, 0); // 12
            // z = 1 (36 tiles)
            push_rect(&mut v, 8, 18, 2, 12, 1);
            // z = 2 (16 tiles)
            push_rect(&mut v, 10, 16, 4, 10, 2);
            // z = 3 (4 tiles)
            push_rect(&mut v, 12, 14, 6, 8, 3);
            // z = 4 (1 cap tile)
            v.push(TileCoord { x: 13, y: 7, z: 4 });
        }
        LayoutKind::Fortress => {
            // z = 0 (80 tiles): 8x10 keep minus 2x2 inner courtyard + 4 outer gate buttresses
            for y in (0..=14u8).step_by(2) {
                for x in (4..=22u8).step_by(2) {
                    if (x == 12 || x == 14) && (y == 6 || y == 8) {
                        continue;
                    }
                    v.push(TileCoord { x, y, z: 0 });
                }
            }
            for &(x, y) in &[(2, 4), (2, 10), (24, 4), (24, 10)] {
                v.push(TileCoord { x, y, z: 0 });
            }
            // z = 1 (40 tiles): four 3x3 corner bastions + north/south battlements
            push_rect(&mut v, 4, 8, 0, 4, 1);
            push_rect(&mut v, 18, 22, 0, 4, 1);
            push_rect(&mut v, 4, 8, 10, 14, 1);
            push_rect(&mut v, 18, 22, 10, 14, 1);
            for &(x, y) in &[(12, 0), (14, 0), (12, 14), (14, 14)] {
                v.push(TileCoord { x, y, z: 1 });
            }
            // z = 2 (20 tiles): four 2x2 corner turrets + 4 inner watchposts
            push_rect(&mut v, 4, 6, 0, 2, 2);
            push_rect(&mut v, 20, 22, 0, 2, 2);
            push_rect(&mut v, 4, 6, 12, 14, 2);
            push_rect(&mut v, 20, 22, 12, 14, 2);
            for &(x, y) in &[(8, 4), (18, 4), (8, 10), (18, 10)] {
                v.push(TileCoord { x, y, z: 2 });
            }
            // z = 3 (4 tiles): 4 corner turret peaks
            for &(x, y) in &[(5, 1), (21, 1), (5, 13), (21, 13)] {
                v.push(TileCoord { x, y, z: 3 });
            }
        }
        LayoutKind::Bridge => {
            // z = 0 (80 tiles): left bank (32) + right bank (32) + central river span (16)
            push_rect(&mut v, 2, 8, 0, 14, 0);
            push_rect(&mut v, 18, 24, 0, 14, 0);
            push_rect(&mut v, 10, 16, 4, 10, 0);
            // z = 1 (44 tiles): left ramp (14) + right ramp (14) + elevated deck (16)
            push_rect(&mut v, 4, 8, 4, 10, 1);
            v.push(TileCoord { x: 8, y: 2, z: 1 });
            v.push(TileCoord { x: 8, y: 12, z: 1 });
            push_rect(&mut v, 18, 22, 4, 10, 1);
            v.push(TileCoord { x: 18, y: 2, z: 1 });
            v.push(TileCoord { x: 18, y: 12, z: 1 });
            push_rect(&mut v, 10, 16, 4, 10, 1);
            // z = 2 (14 tiles): arch span (12) + side piers (2)
            push_rect(&mut v, 8, 18, 6, 8, 2);
            v.push(TileCoord { x: 6, y: 7, z: 2 });
            v.push(TileCoord { x: 20, y: 7, z: 2 });
            // z = 3 (4 tiles): central arch crest
            push_rect(&mut v, 12, 14, 6, 8, 3);
            // z = 4 (2 tiles): twin suspension towers
            v.push(TileCoord { x: 12, y: 7, z: 4 });
            v.push(TileCoord { x: 14, y: 7, z: 4 });
        }
        LayoutKind::Pyramid => {
            // z = 0 (74 tiles): stepped diamond base + East/West apexes
            push_row(&mut v, 8, 18, 0, 0); // 6
            push_row(&mut v, 6, 20, 2, 0); // 8
            push_row(&mut v, 4, 22, 4, 0); // 10
            v.push(TileCoord { x: 0, y: 7, z: 0 }); // 1
            push_row(&mut v, 2, 24, 6, 0); // 12
            push_row(&mut v, 2, 24, 8, 0); // 12
            v.push(TileCoord { x: 26, y: 7, z: 0 }); // 1
            push_row(&mut v, 4, 22, 10, 0); // 10
            push_row(&mut v, 6, 20, 12, 0); // 8
            push_row(&mut v, 8, 18, 14, 0); // 6
            // z = 1 (40 tiles)
            push_row(&mut v, 10, 16, 2, 1); // 4
            push_row(&mut v, 8, 18, 4, 1); // 6
            push_row(&mut v, 4, 22, 6, 1); // 10
            push_row(&mut v, 4, 22, 8, 1); // 10
            push_row(&mut v, 8, 18, 10, 1); // 6
            push_row(&mut v, 10, 16, 12, 1); // 4
            // z = 2 (20 tiles)
            push_row(&mut v, 10, 16, 4, 2); // 4
            push_row(&mut v, 8, 18, 6, 2); // 6
            push_row(&mut v, 8, 18, 8, 2); // 6
            push_row(&mut v, 10, 16, 10, 2); // 4
            // z = 3 (9 tiles): 3x3 upper terrace centered at (13, 7)
            push_rect(&mut v, 11, 15, 5, 9, 3);
            // z = 4 (1 tile): pyramid capstone
            v.push(TileCoord { x: 13, y: 7, z: 4 });
        }
    }

    debug_assert_eq!(v.len(), TILE_COUNT);
    v.sort_by_key(|c| (c.z, c.y, c.x));
    let mut out = [TileCoord::default(); TILE_COUNT];
    out.copy_from_slice(&v[..TILE_COUNT]);
    out
}
