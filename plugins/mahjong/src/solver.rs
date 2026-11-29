//! 144-tile Shanghai Mahjong Solitaire rules, Flower/Season wildcard matching,
//! `is_tile_free` 3D overlap & left/right adjacency checks, Reverse-Peel Guaranteed-Solvable
//! deal/shuffle generator, and smart spatial 2D D-pad free-tile navigation.

use crate::layouts::{TileCoord, TILE_COUNT};

/// Compact `0..42` representation of the 42 distinct faces in a standard 144-tile Mahjong set:
/// - `0..9`:   Dots `1..=9` (`4` copies each = `36`)
/// - `9..18`:  Bamboo `1..=9` (`4` copies each = `36`)
/// - `18..27`: Characters `1..=9` (`4` copies each = `36`)
/// - `27..31`: Winds `E, S, W, N` (`4` copies each = `16`)
/// - `31..34`: Dragons `D1 (Red), D2 (Green), D3 (White)` (`4` copies each = `12`)
/// - `34..38`: Flowers `FL 1..4` (`1` copy each = `4`, any Flower matches any Flower!)
/// - `38..42`: Seasons `SN 1..4` (`1` copy each = `4`, any Season matches any Season!)
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TileKind(pub u8);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SuitVisual {
    Dots(u8),       // 1..=9
    Bamboo(u8),     // 1..=9
    Characters(u8), // 1..=9
    Wind(u8),       // 0=E, 1=S, 2=W, 3=N
    Dragon(u8),     // 0=D1, 1=D2, 2=D3
    Flower(u8),     // 1..=4
    Season(u8),     // 1..=4
}

impl TileKind {
    pub const NUM_KINDS: u8 = 42;

    #[inline]
    pub const fn from_u8(v: u8) -> Option<Self> {
        if v < Self::NUM_KINDS {
            Some(Self(v))
        } else {
            None
        }
    }

    /// Equivalence class (`0..36`) for legal pair removal:
    /// `0..34` match exact kind; `34..38` (Flowers) share group `34`; `38..42` (Seasons) share group `35`.
    #[inline]
    pub const fn match_group(self) -> u8 {
        if self.0 < 34 {
            self.0
        } else if self.0 < 38 {
            34
        } else {
            35
        }
    }

    #[inline]
    pub const fn matches(self, other: Self) -> bool {
        self.match_group() == other.match_group()
    }

    pub const fn visual(self) -> SuitVisual {
        match self.0 {
            0..=8 => SuitVisual::Dots(self.0 + 1),
            9..=17 => SuitVisual::Bamboo(self.0 - 9 + 1),
            18..=26 => SuitVisual::Characters(self.0 - 18 + 1),
            27..=30 => SuitVisual::Wind(self.0 - 27),
            31..=33 => SuitVisual::Dragon(self.0 - 31),
            34..=37 => SuitVisual::Flower(self.0 - 34 + 1),
            _ => SuitVisual::Season(self.0 - 38 + 1),
        }
    }

    /// Crisp top-left rank/type micro-badge text so zero tiles are ambiguous on 4-shade monochrome.
    pub const fn micro_badge(self) -> &'static str {
        match self.0 {
            0 => "1●",
            1 => "2●",
            2 => "3●",
            3 => "4●",
            4 => "5●",
            5 => "6●",
            6 => "7●",
            7 => "8●",
            8 => "9●",
            9 => "1║",
            10 => "2║",
            11 => "3║",
            12 => "4║",
            13 => "5║",
            14 => "6║",
            15 => "7║",
            16 => "8║",
            17 => "9║",
            18 => "1◆",
            19 => "2◆",
            20 => "3◆",
            21 => "4◆",
            22 => "5◆",
            23 => "6◆",
            24 => "7◆",
            25 => "8◆",
            26 => "9◆",
            27 => "E",
            28 => "S",
            29 => "W",
            30 => "N",
            31 => "D1",
            32 => "D2",
            33 => "D3",
            34..=37 => "FL",
            _ => "SN",
        }
    }
}

/// Builds the canonical 144-tile Shanghai set.
pub fn full_144_deck() -> [TileKind; TILE_COUNT] {
    let mut out = [TileKind(0); TILE_COUNT];
    let mut idx = 0usize;
    for k in 0..34u8 {
        for _ in 0..4 {
            out[idx] = TileKind(k);
            idx += 1;
        }
    }
    for k in 34..42u8 {
        out[idx] = TileKind(k);
        idx += 1;
    }
    debug_assert_eq!(idx, TILE_COUNT);
    out
}

/// Returns `true` iff present tile `idx` has:
/// 1. **Zero** overlapping present tiles on any higher layer (`bz > z`, `|bx - x| < 2 && |by - y| < 2`), AND
/// 2. At least one open horizontal side on the same layer (`bz == z`, touching at `bx == x - 2` or
///    `bx == x + 2` with vertical overlap `|by - y| < 2`).
pub fn is_tile_free(coords: &[TileCoord; TILE_COUNT], present: &[bool; TILE_COUNT], idx: usize) -> bool {
    if !present[idx] {
        return false;
    }
    let me = coords[idx];
    let mut blocked_left = false;
    let mut blocked_right = false;

    for (j, &other) in coords.iter().enumerate() {
        if j == idx || !present[j] {
            continue;
        }
        if other.z > me.z {
            if other.x.abs_diff(me.x) < 2 && other.y.abs_diff(me.y) < 2 {
                return false;
            }
        } else if other.z == me.z && other.y.abs_diff(me.y) < 2 {
            if other.x + 2 == me.x {
                blocked_left = true;
            } else if me.x + 2 == other.x {
                blocked_right = true;
            }
        }
    }

    !blocked_left || !blocked_right
}

pub fn compute_free_mask(
    coords: &[TileCoord; TILE_COUNT],
    present: &[bool; TILE_COUNT],
) -> [bool; TILE_COUNT] {
    let mut out = [false; TILE_COUNT];
    for i in 0..TILE_COUNT {
        if present[i] {
            out[i] = is_tile_free(coords, present, i);
        }
    }
    out
}

/// Lists all currently playable matching pairs `(i, j)` (`i < j`).
pub fn open_matching_pairs(
    coords: &[TileCoord; TILE_COUNT],
    tiles: &[TileKind; TILE_COUNT],
    present: &[bool; TILE_COUNT],
) -> Vec<(usize, usize)> {
    let free = compute_free_mask(coords, present);
    let free_indices: Vec<usize> = (0..TILE_COUNT).filter(|&i| free[i]).collect();
    let mut pairs = Vec::new();
    for a_pos in 0..free_indices.len() {
        let i = free_indices[a_pos];
        for &j in &free_indices[(a_pos + 1)..] {
            if tiles[i].matches(tiles[j]) {
                pairs.push((i, j));
            }
        }
    }
    pairs
}

struct XorShift64(u64);

impl XorShift64 {
    #[inline]
    fn new(seed: u64) -> Self {
        Self(seed | 1)
    }

    #[inline]
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    #[inline]
    fn range(&mut self, n: usize) -> usize {
        if n <= 1 {
            0
        } else {
            (self.next_u64() as usize) % n
        }
    }

    fn shuffle<T>(&mut self, slice: &mut [T]) {
        for i in (1..slice.len()).rev() {
            let j = self.range(i + 1);
            slice.swap(i, j);
        }
    }
}

/// Partitions an even multiset of `TileKind`s (whose `match_group` counts are all even)
/// into shuffled matching pairs.
fn pair_up_tile_multiset(pool: &[TileKind], rng: &mut XorShift64) -> Vec<(TileKind, TileKind)> {
    let mut work = pool.to_vec();
    rng.shuffle(&mut work);
    work.sort_by_key(|t| t.match_group());
    let mut pairs = Vec::with_capacity(work.len() / 2);
    let mut i = 0usize;
    while i + 1 < work.len() {
        debug_assert!(work[i].matches(work[i + 1]));
        pairs.push((work[i], work[i + 1]));
        i += 2;
    }
    rng.shuffle(&mut pairs);
    pairs
}

/// Finds a valid complete pair-removal sequence `[(u_0, v_0), ..., (u_{k-1}, v_{k-1})]`
/// peeling `present_init` down to `0` tiles using elevated-layer + row-span priority so
/// tall stacks and long rows never strand into a 1-free-tile vertical pillar.
fn find_peel_sequence(
    coords: &[TileCoord; TILE_COUNT],
    present_init: &[bool; TILE_COUNT],
    rng: &mut XorShift64,
) -> Option<Vec<(usize, usize)>> {
    let total_active = present_init.iter().filter(|&&b| b).count();
    if total_active % 2 != 0 {
        return None;
    }
    let pairs_needed = total_active / 2;
    if pairs_needed == 0 {
        return Some(Vec::new());
    }

    for _attempt in 0..512 {
        let mut present = *present_init;
        let mut seq = Vec::with_capacity(pairs_needed);
        let mut ok = true;

        for _step in 0..pairs_needed {
            let mut free_scored: Vec<(usize, u32)> = Vec::with_capacity(48);
            for i in 0..TILE_COUNT {
                if present[i] && is_tile_free(coords, &present, i) {
                    let c = coords[i];
                    // Prefer higher `z` layers and outer horizontal edges + random jitter
                    let h_dist = (c.x as i32 - 13).unsigned_abs();
                    let weight = (c.z as u32) * 140 + h_dist * 6 + ((rng.next_u64() & 63) as u32);
                    free_scored.push((i, weight));
                }
            }
            if free_scored.len() < 2 {
                ok = false;
                break;
            }
            free_scored.sort_by(|a, b| b.1.cmp(&a.1));
            let win_a = free_scored.len().min(6);
            let pick_a = rng.range(win_a);
            let u = free_scored.remove(pick_a).0;

            let win_b = free_scored.len().min(6);
            let pick_b = rng.range(win_b);
            let v = free_scored[pick_b].0;

            present[u] = false;
            present[v] = false;
            seq.push((u, v));
        }

        if ok && seq.len() == pairs_needed {
            return Some(seq);
        }
    }

    None
}

/// **Reverse-Peel Solvable Generator:** Constructs a 144-tile deal by peeling valid free pairs
/// down to empty and assigning matching pairs in reverse order so **100% of generated boards
/// have a provable 72-step solution to `0` tiles**.
pub fn generate_solvable_deal(
    coords: &[TileCoord; TILE_COUNT],
    seed: u64,
) -> ([TileKind; TILE_COUNT], Vec<(usize, usize)>) {
    let mut rng = XorShift64::new(seed ^ 0x4D41_484A_2026_0144);
    let present_all = [true; TILE_COUNT];
    let deck = full_144_deck();
    let pairs = pair_up_tile_multiset(&deck, &mut rng);
    let seq = find_peel_sequence(coords, &present_all, &mut rng)
        .expect("144-tile Mahjong layout must always admit a full 72-pair peel");

    let mut board = [TileKind(0); TILE_COUNT];
    // Assign in reverse peel order (from foundation pair `k-1` back to surface pair `0`)
    for (&(u, v), &(ta, tb)) in seq.iter().rev().zip(pairs.iter().rev()) {
        if (rng.next_u64() & 1) == 0 {
            board[u] = ta;
            board[v] = tb;
        } else {
            board[u] = tb;
            board[v] = ta;
        }
    }
    (board, seq)
}

/// Solvable mid-game `Shuffle`: preserves the **exact remaining tile multiset** while re-dealing
/// remaining tiles via Reverse-Peel so the board is guaranteed solvable from the current state.
pub fn shuffle_remaining_solvable(
    coords: &[TileCoord; TILE_COUNT],
    tiles: &mut [TileKind; TILE_COUNT],
    present: &mut [bool; TILE_COUNT],
    seed: u64,
) -> bool {
    let remaining: Vec<TileKind> = (0..TILE_COUNT)
        .filter(|&i| present[i])
        .map(|i| tiles[i])
        .collect();
    if remaining.len() < 2 || remaining.len() % 2 != 0 {
        return false;
    }

    let mut rng = XorShift64::new(seed ^ 0x5348_5546_9E37_79B9);
    let pairs = pair_up_tile_multiset(&remaining, &mut rng);

    // 1. Try peeling the exact current occupied coordinates first
    if let Some(seq) = find_peel_sequence(coords, present, &mut rng) {
        for (&(u, v), &(ta, tb)) in seq.iter().rev().zip(pairs.iter().rev()) {
            tiles[u] = ta;
            tiles[v] = tb;
        }
        return true;
    }

    // 2. Degenerate topology fallback (e.g. only 2 tiles left stacked vertically one atop the other):
    //    relocate onto the first `remaining.len()` floor-first layout slots while preserving the exact multiset.
    let mut fallback_present = [false; TILE_COUNT];
    for slot in fallback_present.iter_mut().take(remaining.len()) {
        *slot = true;
    }
    if let Some(seq) = find_peel_sequence(coords, &fallback_present, &mut rng) {
        *present = fallback_present;
        for (&(u, v), &(ta, tb)) in seq.iter().rev().zip(pairs.iter().rev()) {
            tiles[u] = ta;
            tiles[v] = tb;
        }
        return true;
    }

    false
}

/// Smart spatial 2D D-pad navigation jumping smoothly to the nearest **free** tile in `(dx, dy)`,
/// falling back to the nearest overall free tile in that half-plane (and wrapping at extreme edges)
/// so **no free tile is ever unreachable**.
pub fn step_free_cursor(
    coords: &[TileCoord; TILE_COUNT],
    present: &[bool; TILE_COUNT],
    cur_idx: usize,
    dx: i32,
    dy: i32,
) -> Option<usize> {
    let free = compute_free_mask(coords, present);
    let free_list: Vec<usize> = (0..TILE_COUNT).filter(|&i| free[i]).collect();
    if free_list.is_empty() {
        return None;
    }
    if !present[cur_idx] || !free[cur_idx] {
        return Some(free_list[0]);
    }
    if free_list.len() == 1 {
        return Some(free_list[0]);
    }

    let c0 = coords[cur_idx];
    let cx = c0.x as f32 - (c0.z as f32) * 0.18;
    let cy = c0.y as f32 - (c0.z as f32) * 0.18;
    let fdx = dx as f32;
    let fdy = dy as f32;

    // Pass 1: Directional corridor (`along > 0.1` and `perp <= along * 1.45 + 1.2`)
    let mut best_cone: Option<(usize, f32)> = None;
    // Pass 2: Full half-plane fallback (`along > 0.01`)
    let mut best_half: Option<(usize, f32)> = None;
    // Pass 3: Edge wrap-around along same row/column axis
    let mut best_wrap: Option<(usize, f32)> = None;

    for &cand in &free_list {
        if cand == cur_idx {
            continue;
        }
        let tc = coords[cand];
        let tx = tc.x as f32 - (tc.z as f32) * 0.18;
        let ty = tc.y as f32 - (tc.z as f32) * 0.18;
        let vx = tx - cx;
        let vy = ty - cy;

        let along = vx * fdx + vy * fdy;
        let perp = (vx * fdy - vy * fdx).abs();

        if along > 0.1 {
            if perp <= along * 1.45 + 1.2 {
                let score = along + perp * 1.85;
                if best_cone.map_or(true, |(_, bs)| score < bs) {
                    best_cone = Some((cand, score));
                }
            }
            let hp_score = along * 0.8 + perp * 1.75;
            if best_half.map_or(true, |(_, bs)| hp_score < bs) {
                best_half = Some((cand, hp_score));
            }
        } else {
            let wrap_score = perp * 2.2 + along; // most negative `along` = opposite board edge
            if best_wrap.map_or(true, |(_, bs)| wrap_score < bs) {
                best_wrap = Some((cand, wrap_score));
            }
        }
    }

    best_cone
        .or(best_half)
        .or(best_wrap)
        .map(|(idx, _)| idx)
}
