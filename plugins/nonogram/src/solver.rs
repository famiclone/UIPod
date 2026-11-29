//! Deterministic Nonogram (Picross) clue extractor, exact bitmask DP line-propagation solver,
//! clue-run satisfaction tracker, smart row/col hint finder, and 100% line-solvable generator.

pub const MAX_DIM: usize = 20;
pub const MAX_CELLS: usize = MAX_DIM * MAX_DIM;
pub const MAX_CLUES_PER_LINE: usize = 10;

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GridSize {
    Size10 = 0,
    Size15 = 1,
    Size20 = 2,
}

impl GridSize {
    pub const ALL: [Self; 3] = [Self::Size10, Self::Size15, Self::Size20];

    #[inline]
    pub const fn dim(self) -> usize {
        match self {
            Self::Size10 => 10,
            Self::Size15 => 15,
            Self::Size20 => 20,
        }
    }

    #[inline]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Size10),
            1 => Some(Self::Size15),
            2 => Some(Self::Size20),
            _ => None,
        }
    }

    #[inline]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Size10 => "10x10",
            Self::Size15 => "15x15",
            Self::Size20 => "20x20",
        }
    }

    #[inline]
    pub const fn cycle(self, dir: i32) -> Self {
        let idx = (self as i32 + dir).rem_euclid(3);
        match idx {
            0 => Self::Size10,
            1 => Self::Size15,
            _ => Self::Size20,
        }
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CellMark {
    Empty = 0,
    Filled = 1,
    Crossed = 2,
    Tentative = 3,
}

impl CellMark {
    #[inline]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Empty),
            1 => Some(Self::Filled),
            2 => Some(Self::Crossed),
            3 => Some(Self::Tentative),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineClues {
    pub runs: [u8; MAX_CLUES_PER_LINE],
    pub len: u8,
}

impl Default for LineClues {
    fn default() -> Self {
        Self {
            runs: [0; MAX_CLUES_PER_LINE],
            len: 1,
        }
    }
}

impl LineClues {
    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        &self.runs[..self.len as usize]
    }

    #[inline]
    pub fn is_zero_line(&self) -> bool {
        self.len == 1 && self.runs[0] == 0
    }
}

#[derive(Clone, Debug)]
pub struct PuzzleClues {
    pub dim: usize,
    pub rows: [LineClues; MAX_DIM],
    pub cols: [LineClues; MAX_DIM],
}

/// Extracts contiguous filled-run lengths for a single boolean line (`[0]` when completely empty).
pub fn extract_line_clues(line: &[bool]) -> LineClues {
    let mut out = LineClues {
        runs: [0; MAX_CLUES_PER_LINE],
        len: 0,
    };
    let mut cur = 0u8;
    for &b in line {
        if b {
            cur = cur.saturating_add(1);
        } else if cur > 0 {
            if (out.len as usize) < MAX_CLUES_PER_LINE {
                out.runs[out.len as usize] = cur;
                out.len += 1;
            }
            cur = 0;
        }
    }
    if cur > 0 && (out.len as usize) < MAX_CLUES_PER_LINE {
        out.runs[out.len as usize] = cur;
        out.len += 1;
    }
    if out.len == 0 {
        out.runs[0] = 0;
        out.len = 1;
    }
    out
}

pub fn extract_puzzle_clues(solution: &[bool; MAX_CELLS], dim: usize) -> PuzzleClues {
    let mut rows = [LineClues::default(); MAX_DIM];
    let mut cols = [LineClues::default(); MAX_DIM];
    let mut buf = [false; MAX_DIM];
    for r in 0..dim {
        for c in 0..dim {
            buf[c] = solution[r * dim + c];
        }
        rows[r] = extract_line_clues(&buf[..dim]);
    }
    for c in 0..dim {
        for r in 0..dim {
            buf[r] = solution[r * dim + c];
        }
        cols[c] = extract_line_clues(&buf[..dim]);
    }
    PuzzleClues { dim, rows, cols }
}

#[inline]
const fn range_mask(start: usize, end: usize) -> u32 {
    if end <= start {
        0
    } else {
        let len = end - start;
        (((1u64 << len) - 1) as u32) << start
    }
}

#[inline]
const fn block_mask(start: usize, len: usize) -> u32 {
    range_mask(start, start + len)
}

/// Exact single-line deduction via prefix/suffix DP over `0..dim` (`dim <= 20`).
///
/// Given `must_fill` (cells known `Filled`) and `must_empty` (cells known `Empty`/`Crossed`),
/// returns `Some((forced_fill_mask, forced_empty_mask))` of ALL cells deterministically forced
/// across every valid placement of `clues`, or `None` if zero valid placements exist.
pub fn deduce_single_line(
    dim: usize,
    clues: &LineClues,
    must_fill: u32,
    must_empty: u32,
) -> Option<(u32, u32)> {
    let full_mask = range_mask(0, dim);
    if (must_fill & must_empty) != 0 {
        return None;
    }
    if clues.is_zero_line() {
        if (must_fill & full_mask) != 0 {
            return None;
        }
        return Some((0, full_mask));
    }

    let k = clues.len as usize;
    let runs = &clues.runs[..k];
    let min_span: usize = runs.iter().map(|&r| r as usize).sum::<usize>() + (k - 1);
    if min_span > dim {
        return None;
    }

    let mut fwd = [[false; MAX_DIM + 1]; MAX_CLUES_PER_LINE];
    let mut bwd = [[false; MAX_DIM + 1]; MAX_CLUES_PER_LINE];

    // 1. Forward pass: `fwd[j][s]` = runs `0..=j` valid with run `j` starting at `s`
    let l0 = runs[0] as usize;
    for s in 0..=(dim - l0) {
        let bm = block_mask(s, l0);
        if (must_empty & bm) == 0 && (must_fill & range_mask(0, s)) == 0 {
            fwd[0][s] = true;
        }
    }
    for j in 1..k {
        let lj = runs[j] as usize;
        let lp = runs[j - 1] as usize;
        for s in 0..=(dim - lj) {
            let bm = block_mask(s, lj);
            if (must_empty & bm) != 0 {
                continue;
            }
            let mut ok = false;
            if s >= lp + 1 {
                for p in 0..=(s - lp - 1) {
                    if fwd[j - 1][p] && (must_fill & range_mask(p + lp, s)) == 0 {
                        ok = true;
                        break;
                    }
                }
            }
            fwd[j][s] = ok;
        }
    }

    // 2. Backward pass: `bwd[j][s]` = runs `j..k` valid with run `j` starting at `s`
    let lk = runs[k - 1] as usize;
    for s in 0..=(dim - lk) {
        let bm = block_mask(s, lk);
        if (must_empty & bm) == 0 && (must_fill & range_mask(s + lk, dim)) == 0 {
            bwd[k - 1][s] = true;
        }
    }
    if k >= 2 {
        for j in (0..(k - 1)).rev() {
            let lj = runs[j] as usize;
            let ln = runs[j + 1] as usize;
            for s in 0..=(dim - lj) {
                let bm = block_mask(s, lj);
                if (must_empty & bm) != 0 {
                    continue;
                }
                let mut ok = false;
                let min_q = s + lj + 1;
                if min_q + ln <= dim {
                    for q in min_q..=(dim - ln) {
                        if bwd[j + 1][q] && (must_fill & range_mask(s + lj, q)) == 0 {
                            ok = true;
                            break;
                        }
                    }
                }
                bwd[j][s] = ok;
            }
        }
    }

    // 3. Intersect all valid full placements to extract `possible_fill` & `possible_empty`
    let mut any_valid = false;
    let mut possible_fill = 0u32;
    let mut possible_empty = 0u32;

    for j in 0..k {
        let lj = runs[j] as usize;
        for s in 0..=(dim - lj) {
            if !(fwd[j][s] && bwd[j][s]) {
                continue;
            }
            any_valid = true;
            possible_fill |= block_mask(s, lj);
            if j == 0 {
                possible_empty |= range_mask(0, s);
            }
            if j + 1 == k {
                possible_empty |= range_mask(s + lj, dim);
            } else {
                let ln = runs[j + 1] as usize;
                let min_q = s + lj + 1;
                if min_q + ln <= dim {
                    for q in min_q..=(dim - ln) {
                        if bwd[j + 1][q] && (must_fill & range_mask(s + lj, q)) == 0 {
                            possible_empty |= range_mask(s + lj, q);
                        }
                    }
                }
            }
        }
    }

    if !any_valid {
        return None;
    }

    let forced_fill = (possible_fill & !possible_empty) & full_mask;
    let forced_empty = (possible_empty & !possible_fill) & full_mask;
    Some((forced_fill, forced_empty))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineSolveResult {
    pub solved_complete: bool,
    pub contradiction: bool,
    pub known_count: usize,
    pub filled: [bool; MAX_CELLS],
}

/// Runs iterative deterministic row/column line propagation to a fixed point (zero guessing).
pub fn solve_puzzle_logical(clues: &PuzzleClues) -> LineSolveResult {
    let dim = clues.dim;
    let mut row_fill = [0u32; MAX_DIM];
    let mut row_empty = [0u32; MAX_DIM];
    let mut col_fill = [0u32; MAX_DIM];
    let mut col_empty = [0u32; MAX_DIM];

    let mut dirty_rows = (1u32 << dim) - 1;
    let mut dirty_cols = (1u32 << dim) - 1;

    while dirty_rows != 0 || dirty_cols != 0 {
        while dirty_rows != 0 {
            let r = dirty_rows.trailing_zeros() as usize;
            dirty_rows &= !(1u32 << r);
            let Some((ff, fe)) =
                deduce_single_line(dim, &clues.rows[r], row_fill[r], row_empty[r])
            else {
                return LineSolveResult {
                    solved_complete: false,
                    contradiction: true,
                    known_count: 0,
                    filled: [false; MAX_CELLS],
                };
            };
            let new_f = ff & !row_fill[r];
            let new_e = fe & !row_empty[r];
            if new_f != 0 || new_e != 0 {
                row_fill[r] |= new_f;
                row_empty[r] |= new_e;
                let mut changed = new_f | new_e;
                while changed != 0 {
                    let c = changed.trailing_zeros() as usize;
                    changed &= !(1u32 << c);
                    if (new_f & (1u32 << c)) != 0 {
                        col_fill[c] |= 1u32 << r;
                    } else {
                        col_empty[c] |= 1u32 << r;
                    }
                    dirty_cols |= 1u32 << c;
                }
            }
        }

        while dirty_cols != 0 {
            let c = dirty_cols.trailing_zeros() as usize;
            dirty_cols &= !(1u32 << c);
            let Some((ff, fe)) =
                deduce_single_line(dim, &clues.cols[c], col_fill[c], col_empty[c])
            else {
                return LineSolveResult {
                    solved_complete: false,
                    contradiction: true,
                    known_count: 0,
                    filled: [false; MAX_CELLS],
                };
            };
            let new_f = ff & !col_fill[c];
            let new_e = fe & !col_empty[c];
            if new_f != 0 || new_e != 0 {
                col_fill[c] |= new_f;
                col_empty[c] |= new_e;
                let mut changed = new_f | new_e;
                while changed != 0 {
                    let r = changed.trailing_zeros() as usize;
                    changed &= !(1u32 << r);
                    if (new_f & (1u32 << r)) != 0 {
                        row_fill[r] |= 1u32 << c;
                    } else {
                        row_empty[r] |= 1u32 << c;
                    }
                    dirty_rows |= 1u32 << r;
                }
            }
        }
    }

    let mut known_count = 0usize;
    let mut filled = [false; MAX_CELLS];
    for r in 0..dim {
        known_count += (row_fill[r] | row_empty[r]).count_ones() as usize;
        for c in 0..dim {
            if (row_fill[r] & (1u32 << c)) != 0 {
                filled[r * dim + c] = true;
            }
        }
    }

    LineSolveResult {
        solved_complete: known_count == dim * dim,
        contradiction: false,
        known_count,
        filled,
    }
}

#[inline]
pub fn is_line_solvable(solution: &[bool; MAX_CELLS], dim: usize) -> bool {
    let clues = extract_puzzle_clues(solution, dim);
    let res = solve_puzzle_logical(&clues);
    if !res.solved_complete || res.contradiction {
        return false;
    }
    for i in 0..(dim * dim) {
        if res.filled[i] != solution[i] {
            return false;
        }
    }
    true
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HintLine {
    Row(usize),
    Col(usize),
}

/// Finds a row or column that currently yields at least one deterministic logical deduction
/// (either filling a cell or crossing out an empty cell) from the player's current marks,
/// falling back to a line containing a player mistake if a contradiction blocks progress.
pub fn find_smart_hint_line(
    cells: &[CellMark; MAX_CELLS],
    solution: &[bool; MAX_CELLS],
    clues: &PuzzleClues,
    avoid: Option<HintLine>,
) -> Option<HintLine> {
    let dim = clues.dim;
    let mut best: Option<(HintLine, usize)> = None;

    // 1. Pure single-line logical deductions on current player board
    for r in 0..dim {
        let mut mf = 0u32;
        let mut me = 0u32;
        for c in 0..dim {
            match cells[r * dim + c] {
                CellMark::Filled => mf |= 1u32 << c,
                CellMark::Crossed => me |= 1u32 << c,
                CellMark::Empty | CellMark::Tentative => {}
            }
        }
        if let Some((ff, fe)) = deduce_single_line(dim, &clues.rows[r], mf, me) {
            let new_deductions = ((ff & !mf) | (fe & !me)).count_ones() as usize;
            if new_deductions > 0 {
                let cand = HintLine::Row(r);
                let score = new_deductions * 2 + usize::from(Some(cand) != avoid) * 100;
                if best.map_or(true, |(_, bs)| score > bs) {
                    best = Some((cand, score));
                }
            }
        }
    }

    for c in 0..dim {
        let mut mf = 0u32;
        let mut me = 0u32;
        for r in 0..dim {
            match cells[r * dim + c] {
                CellMark::Filled => mf |= 1u32 << r,
                CellMark::Crossed => me |= 1u32 << r,
                CellMark::Empty | CellMark::Tentative => {}
            }
        }
        if let Some((ff, fe)) = deduce_single_line(dim, &clues.cols[c], mf, me) {
            let new_deductions = ((ff & !mf) | (fe & !me)).count_ones() as usize;
            if new_deductions > 0 {
                let cand = HintLine::Col(c);
                let score = new_deductions * 2 + usize::from(Some(cand) != avoid) * 100;
                if best.map_or(true, |(_, bs)| score > bs) {
                    best = Some((cand, score));
                }
            }
        }
    }

    if let Some((hl, _)) = best {
        return Some(hl);
    }

    // 2. Fallback if player placed an incorrect Fill or X that caused line contradiction
    for r in 0..dim {
        for c in 0..dim {
            let m = cells[r * dim + c];
            let sol = solution[r * dim + c];
            if (m == CellMark::Filled && !sol) || (m == CellMark::Crossed && sol) {
                return Some(HintLine::Row(r));
            }
        }
    }

    None
}

/// Computes a bitmask of which individual clue runs (`bit j` for `clues.runs[j]`) are
/// currently satisfied so the left/top clue gutters auto-dim completed spans cleanly.
pub fn compute_dimmed_clues(line: &[CellMark], clues: &LineClues) -> u16 {
    let dim = line.len();
    if clues.is_zero_line() {
        let has_fill = line.contains(&CellMark::Filled);
        return if has_fill { 0 } else { 1 };
    }

    let k = clues.len as usize;
    let runs = &clues.runs[..k];

    // 1. Check if contiguous `Filled` spans on the whole line already match `runs` 1:1
    let mut actual = [0u8; MAX_CLUES_PER_LINE + 2];
    let mut act_len = 0usize;
    let mut cur = 0u8;
    for &m in line {
        if m == CellMark::Filled {
            cur = cur.saturating_add(1);
        } else if cur > 0 {
            if act_len < actual.len() {
                actual[act_len] = cur;
            }
            act_len += 1;
            cur = 0;
        }
    }
    if cur > 0 {
        if act_len < actual.len() {
            actual[act_len] = cur;
        }
        act_len += 1;
    }
    if act_len == k && actual[..k] == *runs {
        return (1u16 << k) - 1;
    }

    // 2. Prefix scan anchored from edge + `Crossed` (`X`) delimiters
    let mut dimmed = 0u16;
    let mut pos = 0usize;
    let mut cj = 0usize;
    while pos < dim && cj < k {
        while pos < dim && line[pos] == CellMark::Crossed {
            pos += 1;
        }
        if pos >= dim || line[pos] != CellMark::Filled {
            break;
        }
        let start = pos;
        while pos < dim && line[pos] == CellMark::Filled {
            pos += 1;
        }
        let span = pos - start;
        let capped = pos == dim || line[pos] == CellMark::Crossed;
        if capped && span == runs[cj] as usize {
            dimmed |= 1u16 << cj;
            cj += 1;
        } else {
            break;
        }
    }

    // 3. Suffix scan anchored from right/bottom edge + `Crossed` (`X`) delimiters
    let mut rpos = dim;
    let mut rj = k;
    while rpos > 0 && rj > 0 {
        while rpos > 0 && line[rpos - 1] == CellMark::Crossed {
            rpos -= 1;
        }
        if rpos == 0 || line[rpos - 1] != CellMark::Filled {
            break;
        }
        let end = rpos;
        while rpos > 0 && line[rpos - 1] == CellMark::Filled {
            rpos -= 1;
        }
        let span = end - rpos;
        let capped = rpos == 0 || line[rpos - 1] == CellMark::Crossed;
        if capped && span == runs[rj - 1] as usize {
            dimmed |= 1u16 << (rj - 1);
            rj -= 1;
        } else {
            break;
        }
    }

    dimmed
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
    fn range(&mut self, upper: usize) -> usize {
        if upper <= 1 {
            0
        } else {
            (self.next_u64() as usize) % upper
        }
    }
}

/// Procedural generator guaranteed to produce a non-trivial 100% line-solvable Nonogram
/// (`zero blind guessing`) for `10x10`, `15x15`, and `20x20`.
pub fn generate_solvable_puzzle(size: GridSize, seed: u64) -> ([bool; MAX_CELLS], PuzzleClues) {
    let dim = size.dim();
    let mut rng = XorShift64::new(seed ^ ((dim as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)));

    for _attempt in 0..256 {
        let mut cand = [false; MAX_CELLS];

        // Paint structured overlapping rectangles & strokes for cohesive multi-run clues
        let num_rects = dim / 2 + 2;
        for _ in 0..num_rects {
            let rw = 2 + rng.range((dim / 2).max(2));
            let rh = 2 + rng.range((dim / 2).max(2));
            let rx = rng.range(dim.saturating_sub(rw) + 1);
            let ry = rng.range(dim.saturating_sub(rh) + 1);
            let val = (rng.next_u64() & 7) != 0;
            for r in ry..(ry + rh).min(dim) {
                for c in rx..(rx + rw).min(dim) {
                    cand[r * dim + c] = val;
                }
            }
        }

        // Sprinkle fine detail to reach ~54%..64% target fill density
        for r in 0..dim {
            for c in 0..dim {
                let roll = (rng.next_u64() % 100) as u32;
                if roll < 18 {
                    cand[r * dim + c] = !cand[r * dim + c];
                }
            }
        }

        // Ensure every row & column has at least 1 filled and 1 empty cell so no line is trivial
        for r in 0..dim {
            let cnt = (0..dim).filter(|&c| cand[r * dim + c]).count();
            if cnt == 0 {
                cand[r * dim + rng.range(dim)] = true;
            } else if cnt == dim {
                cand[r * dim + rng.range(dim)] = false;
            }
        }
        for c in 0..dim {
            let cnt = (0..dim).filter(|&r| cand[r * dim + c]).count();
            if cnt == 0 {
                cand[rng.range(dim) * dim + c] = true;
            } else if cnt == dim {
                cand[rng.range(dim) * dim + c] = false;
            }
        }

        // Iteratively break any 2x2 switching components until 100% line-solvable
        for _refine in 0..10 {
            let clues = extract_puzzle_clues(&cand, dim);
            let res = solve_puzzle_logical(&clues);
            if res.solved_complete && !res.contradiction {
                let total_ones = cand[..dim * dim].iter().filter(|&&b| b).count();
                let min_ones = (dim * dim) * 35 / 100;
                let max_ones = (dim * dim) * 75 / 100;
                if (min_ones..=max_ones).contains(&total_ones) {
                    return (cand, clues);
                }
                break;
            }

            // Flip one unresolved cell toward Filled to anchor ambiguous switching squares
            let mut flipped = false;
            let start_off = rng.range(dim * dim);
            for k in 0..(dim * dim) {
                let idx = (start_off + k) % (dim * dim);
                let r = idx / dim;
                let c = idx % dim;
                // Check if `(r, c)` was left unresolved by `solve_puzzle_logical`
                // (`res.filled` is false on unresolved cells; check against `cand[idx]`)
                if cand[idx] && !res.filled[idx] {
                    // Break 2x2 diagonal `[1,0; 0,1]` by bridging a neighbor
                    let nc = if c + 1 < dim { c + 1 } else { c - 1 };
                    cand[r * dim + nc] = true;
                    flipped = true;
                    break;
                }
            }
            if !flipped {
                break;
            }
        }
    }

    // Deterministic guaranteed-solvable fallback staircase frame (never reached in practice)
    let mut fallback = [false; MAX_CELLS];
    for r in 0..dim {
        for c in 0..dim {
            fallback[r * dim + c] = c <= r || (r == 0 && c < dim / 2);
        }
    }
    let clues = extract_puzzle_clues(&fallback, dim);
    (fallback, clues)
}
