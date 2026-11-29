//! Fast bitmask + MRV `9x9` Sudoku solver, exact solution counter, conflict detector,
//! and procedural guaranteed-unique-solution puzzle generator (`Easy`..`Expert`).

const ALL_DIGITS_MASK: u16 = 0x03FE; // bits 1..=9

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Difficulty {
    Easy = 0,
    Medium = 1,
    Hard = 2,
    Expert = 3,
}

impl Difficulty {
    pub const ALL: [Difficulty; 4] = [
        Difficulty::Easy,
        Difficulty::Medium,
        Difficulty::Hard,
        Difficulty::Expert,
    ];

    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Easy),
            1 => Some(Self::Medium),
            2 => Some(Self::Hard),
            3 => Some(Self::Expert),
            _ => None,
        }
    }

    pub const fn title(self, uk: bool) -> &'static str {
        match (self, uk) {
            (Self::Easy, false) => "Easy",
            (Self::Easy, true) => "Легко",
            (Self::Medium, false) => "Medium",
            (Self::Medium, true) => "Середньо",
            (Self::Hard, false) => "Hard",
            (Self::Hard, true) => "Складно",
            (Self::Expert, false) => "Expert",
            (Self::Expert, true) => "Експерт",
        }
    }

    pub const fn target_clues(self) -> usize {
        match self {
            Self::Easy => 41,
            Self::Medium => 34,
            Self::Hard => 29,
            Self::Expert => 24,
        }
    }
}

#[derive(Clone, Copy)]
struct Rng64(u64);

impl Rng64 {
    const fn new(seed: u64) -> Self {
        Self(seed ^ 0x9E37_79B9_7F4A_7C15)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn shuffle<T>(&mut self, slice: &mut [T]) {
        for i in (1..slice.len()).rev() {
            let j = (self.next_u64() as usize) % (i + 1);
            slice.swap(i, j);
        }
    }
}

#[inline]
pub const fn box_index(r: usize, c: usize) -> usize {
    (r / 3) * 3 + (c / 3)
}

/// Returns the 20 peer cell indices sharing row, column, or `3x3` box with `idx`.
pub fn peer_indices(idx: usize) -> [usize; 20] {
    let r = idx / 9;
    let c = idx % 9;
    let br = (r / 3) * 3;
    let bc = (c / 3) * 3;
    let mut out = [0usize; 20];
    let mut n = 0usize;

    for cc in 0..9 {
        let p = r * 9 + cc;
        if p != idx {
            out[n] = p;
            n += 1;
        }
    }
    for rr in 0..9 {
        let p = rr * 9 + c;
        if p != idx {
            out[n] = p;
            n += 1;
        }
    }
    for dr in 0..3 {
        for dc in 0..3 {
            let rr = br + dr;
            let cc = bc + dc;
            if rr != r && cc != c {
                out[n] = rr * 9 + cc;
                n += 1;
            }
        }
    }
    debug_assert_eq!(n, 20);
    out
}

/// Marks every cell whose non-zero digit conflicts with an identical digit in its row, column, or `3x3` box.
pub fn compute_conflicts(grid: &[u8; 81]) -> [bool; 81] {
    let mut bad = [false; 81];
    for idx in 0..81 {
        let v = grid[idx];
        if !(1..=9).contains(&v) {
            continue;
        }
        for peer in peer_indices(idx) {
            if grid[peer] == v {
                bad[idx] = true;
                bad[peer] = true;
            }
        }
    }
    bad
}

struct MaskState {
    grid: [u8; 81],
    rows: [u16; 9],
    cols: [u16; 9],
    boxes: [u16; 9],
}

impl MaskState {
    fn from_grid(grid: &[u8; 81]) -> Option<Self> {
        let mut s = Self {
            grid: *grid,
            rows: [0; 9],
            cols: [0; 9],
            boxes: [0; 9],
        };
        for i in 0..81 {
            let v = grid[i];
            if v == 0 {
                continue;
            }
            if v > 9 {
                return None;
            }
            let bit = 1u16 << v;
            let r = i / 9;
            let c = i % 9;
            let b = box_index(r, c);
            if (s.rows[r] & bit) != 0 || (s.cols[c] & bit) != 0 || (s.boxes[b] & bit) != 0 {
                return None;
            }
            s.rows[r] |= bit;
            s.cols[c] |= bit;
            s.boxes[b] |= bit;
        }
        Some(s)
    }

    #[inline]
    fn candidates(&self, idx: usize) -> u16 {
        let r = idx / 9;
        let c = idx % 9;
        let b = box_index(r, c);
        ALL_DIGITS_MASK & !(self.rows[r] | self.cols[c] | self.boxes[b])
    }

    #[inline]
    fn place(&mut self, idx: usize, d: u8) {
        let bit = 1u16 << d;
        let r = idx / 9;
        let c = idx % 9;
        let b = box_index(r, c);
        self.grid[idx] = d;
        self.rows[r] |= bit;
        self.cols[c] |= bit;
        self.boxes[b] |= bit;
    }

    #[inline]
    fn unplace(&mut self, idx: usize, d: u8) {
        let bit = !(1u16 << d);
        let r = idx / 9;
        let c = idx % 9;
        let b = box_index(r, c);
        self.grid[idx] = 0;
        self.rows[r] &= bit;
        self.cols[c] &= bit;
        self.boxes[b] &= bit;
    }

    /// Selects the empty cell with Minimum Remaining Values (`MRV`).
    /// Returns `Ok(None)` when the grid is completely filled, `Err(())` on dead-end (`0` candidates).
    fn select_mrv_cell(&self) -> Result<Option<(usize, u16)>, ()> {
        let mut best_idx = None;
        let mut best_mask = 0u16;
        let mut best_cnt = 10u32;

        for i in 0..81 {
            if self.grid[i] != 0 {
                continue;
            }
            let m = self.candidates(i);
            let cnt = m.count_ones();
            if cnt == 0 {
                return Err(());
            }
            if cnt < best_cnt {
                best_cnt = cnt;
                best_idx = Some(i);
                best_mask = m;
                if cnt == 1 {
                    break;
                }
            }
        }
        Ok(best_idx.map(|i| (i, best_mask)))
    }
}

/// Counts exact valid completions of `grid`, stopping early once `count >= limit`.
pub fn count_solutions_capped(grid: &[u8; 81], limit: u32) -> u32 {
    if limit == 0 {
        return 0;
    }
    let Some(mut st) = MaskState::from_grid(grid) else {
        return 0;
    };
    let mut count = 0u32;
    count_dfs(&mut st, limit, &mut count);
    count
}

fn count_dfs(st: &mut MaskState, limit: u32, count: &mut u32) {
    if *count >= limit {
        return;
    }
    let next = match st.select_mrv_cell() {
        Err(()) => return,
        Ok(None) => {
            *count += 1;
            return;
        }
        Ok(Some(pair)) => pair,
    };
    let (idx, mut mask) = next;
    while mask != 0 {
        let d = mask.trailing_zeros() as u8;
        mask &= mask - 1;
        st.place(idx, d);
        count_dfs(st, limit, count);
        st.unplace(idx, d);
        if *count >= limit {
            return;
        }
    }
}

/// Solves `grid` returning a completed `9x9` grid if solvable.
pub fn solve_one(grid: &[u8; 81]) -> Option<[u8; 81]> {
    let mut st = MaskState::from_grid(grid)?;
    if solve_random_dfs(&mut st, None) {
        Some(st.grid)
    } else {
        None
    }
}

fn solve_random_dfs(st: &mut MaskState, mut rng: Option<&mut Rng64>) -> bool {
    let (idx, mask) = match st.select_mrv_cell() {
        Err(()) => return false,
        Ok(None) => return true,
        Ok(Some(p)) => p,
    };

    let mut digits = [0u8; 9];
    let mut n = 0usize;
    let mut m = mask;
    while m != 0 {
        digits[n] = m.trailing_zeros() as u8;
        n += 1;
        m &= m - 1;
    }
    if let Some(ref mut r) = rng {
        r.shuffle(&mut digits[..n]);
    }

    for &d in &digits[..n] {
        st.place(idx, d);
        if solve_random_dfs(st, rng.as_deref_mut()) {
            return true;
        }
        st.unplace(idx, d);
    }
    false
}

/// Generates a fresh `(puzzle, solution)` pair guaranteed to have **exact 1 unique solution**.
pub fn generate_unique_puzzle(difficulty: Difficulty, seed: u64) -> ([u8; 81], [u8; 81]) {
    let mut rng = Rng64::new(seed);
    let mut st = MaskState::from_grid(&[0u8; 81]).unwrap();
    let ok = solve_random_dfs(&mut st, Some(&mut rng));
    debug_assert!(ok);
    let solution = st.grid;

    let mut puzzle = solution;
    let mut clues = 81usize;
    let target = difficulty.target_clues();

    // Pass 1: Rotational symmetric pairs `(i, 80 - i)` for aesthetic grid balance
    let mut half_indices: [usize; 41] = core::array::from_fn(|i| i);
    rng.shuffle(&mut half_indices);

    for &i in &half_indices {
        if clues <= target {
            break;
        }
        let j = 80 - i;
        let remove_cnt = if i == j { 1 } else { 2 };
        if clues.saturating_sub(remove_cnt) < target {
            continue;
        }
        let save_i = puzzle[i];
        let save_j = puzzle[j];
        puzzle[i] = 0;
        puzzle[j] = 0;
        if count_solutions_capped(&puzzle, 2) == 1 {
            clues -= remove_cnt;
        } else {
            puzzle[i] = save_i;
            puzzle[j] = save_j;
        }
    }

    // Pass 2: Shuffled single-cell digging down to `target` clues while preserving uniqueness
    if clues > target {
        let mut all_cells: [usize; 81] = core::array::from_fn(|i| i);
        rng.shuffle(&mut all_cells);
        for &idx in &all_cells {
            if clues <= target {
                break;
            }
            if puzzle[idx] == 0 {
                continue;
            }
            let saved = puzzle[idx];
            puzzle[idx] = 0;
            if count_solutions_capped(&puzzle, 2) == 1 {
                clues -= 1;
            } else {
                puzzle[idx] = saved;
            }
        }
    }

    (puzzle, solution)
}
