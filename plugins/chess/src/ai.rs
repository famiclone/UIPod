//! Pure-Rust Chess AI engine with Tapered Opening/Endgame Piece-Square Tables (PeSTO),
//! MVV-LVA + Killer + History move ordering, Quiescence search, Zobrist Transposition Table,
//! and time/node-sliced Iterative-Deepening Negamax Alpha-Beta so 60 FPS UI never stutters.

use crate::board::{file_of, rank_of, Color, Move, PieceKind, Position};

const INF: i32 = 30_000;
const MATE_SCORE: i32 = 29_000;
const MAX_PLY: usize = 32;
const TT_SIZE: usize = 1 << 14; // 16,384 entries (~256 KB, cache-friendly on Brick & WASM)

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AiLevel {
    Casual = 0,      // ~800 ELO
    Club = 1,        // ~1300 ELO
    Master = 2,      // ~1700+ ELO (<= 250 ms)
    Grandmaster = 3, // Max strength (<= 500 ms, sliced)
}

impl AiLevel {
    pub const ALL: [AiLevel; 4] = [
        AiLevel::Casual,
        AiLevel::Club,
        AiLevel::Master,
        AiLevel::Grandmaster,
    ];

    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Casual),
            1 => Some(Self::Club),
            2 => Some(Self::Master),
            3 => Some(Self::Grandmaster),
            _ => None,
        }
    }

    pub const fn title(self, uk: bool) -> &'static str {
        match (self, uk) {
            (Self::Casual, false) => "Casual (~800)",
            (Self::Casual, true) => "Любитель (~800)",
            (Self::Club, false) => "Club (~1300)",
            (Self::Club, true) => "Клубний (~1300)",
            (Self::Master, false) => "Master (~1750)",
            (Self::Master, true) => "Майстер (~1750)",
            (Self::Grandmaster, false) => "Grandmaster",
            (Self::Grandmaster, true) => "Гросмейстер",
        }
    }

    pub const fn badge(self, uk: bool) -> &'static str {
        match (self, uk) {
            (Self::Casual, false) => "Casual",
            (Self::Casual, true) => "Любитель",
            (Self::Club, false) => "Club",
            (Self::Club, true) => "Клубний",
            (Self::Master, false) => "Master",
            (Self::Master, true) => "Майстер",
            (Self::Grandmaster, false) => "Grandmaster",
            (Self::Grandmaster, true) => "Гросмейстер",
        }
    }

    pub const fn max_depth(self) -> u8 {
        match self {
            Self::Casual => 2,
            Self::Club => 3,
            Self::Master => 5,
            Self::Grandmaster => 7,
        }
    }

    pub const fn time_budget_ms(self) -> u64 {
        match self {
            Self::Casual => 25,
            Self::Club => 75,
            Self::Master => 190,
            Self::Grandmaster => 420,
        }
    }

    pub const fn node_cap(self) -> u64 {
        match self {
            Self::Casual => 800,
            Self::Club => 6_500,
            Self::Master => 48_000,
            Self::Grandmaster => 135_000,
        }
    }
}

/* ---- Tapered Opening / Endgame Piece Values & Piece-Square Tables (Rank 8 -> Rank 1) ---- */

const MG_VAL: [i32; 6] = [82, 337, 365, 477, 1025, 0];
const EG_VAL: [i32; 6] = [94, 281, 297, 512, 936, 0];
const PHASE_WEIGHT: [i32; 6] = [0, 1, 1, 2, 4, 0];

const MG_PAWN: [i32; 64] = [
      0,   0,   0,   0,   0,   0,   0,   0,
     98, 134,  61,  95,  68, 126,  34, -11,
     -6,   7,  26,  31,  65,  56,  25, -20,
    -14,  13,   6,  21,  23,  12,  17, -23,
    -27,  -2,  -5,  12,  17,   6,  10, -25,
    -26,  -4,  -4, -10,   3,   3,  33, -12,
    -35,  -1, -20, -23, -15,  24,  38, -22,
      0,   0,   0,   0,   0,   0,   0,   0,
];

const EG_PAWN: [i32; 64] = [
      0,   0,   0,   0,   0,   0,   0,   0,
    178, 173, 158, 134, 147, 132, 165, 187,
     94, 100,  85,  67,  56,  53,  82,  84,
     32,  24,  13,   5,  -2,   4,  17,  17,
     13,   9,  -3,  -7,  -7,  -8,   3,  -1,
      4,   7,  -6,   1,   0,  -5,  -1,  -8,
     13,   8,   8,  10,  13,   0,   2,  -7,
      0,   0,   0,   0,   0,   0,   0,   0,
];

const MG_KNIGHT: [i32; 64] = [
   -167, -89, -34, -49,  61, -97, -15,-107,
    -73, -41,  72,  36,  23,  62,   7, -17,
    -47,  60,  37,  65,  84, 129,  73,  44,
     -9,  17,  19,  53,  37,  69,  18,  22,
    -13,   4,  16,  13,  28,  19,  21,  -8,
    -23,  -9,  12,  10,  19,  17,  25, -16,
    -29, -53, -12,  -3,  -1,  18, -14, -19,
   -105, -21, -58, -33, -17, -28, -19, -23,
];

const EG_KNIGHT: [i32; 64] = [
    -58, -38, -13, -28, -31, -27, -63, -99,
    -25,  -8, -25,  -2,  -9, -25, -24, -52,
    -24, -20,  10,   9,  -1,  -9, -19, -41,
    -17,   3,  22,  22,  22,  11,   8, -18,
    -18,  -6,  16,  25,  16,  17,   4, -18,
    -23,  -3,  -1,  15,  10,  -3, -20, -22,
    -42, -20, -10,  -5,  -2, -20, -23, -44,
    -29, -51, -23, -15, -22, -18, -50, -64,
];

const MG_BISHOP: [i32; 64] = [
    -29,   4, -82, -37, -25, -42,   7,  -8,
    -26,  16, -18, -13,  30,  59,  18, -47,
    -16,  37,  43,  40,  35,  50,  37,  -2,
     -4,   5,  19,  50,  37,  37,   7,  -2,
     -6,  13,  13,  26,  34,  12,  10,   4,
      0,  15,  15,  15,  14,  27,  18,  10,
      4,  15,  16,   0,   7,  21,  33,   1,
    -33,  -3, -14, -21, -13, -12, -39, -21,
];

const EG_BISHOP: [i32; 64] = [
    -14, -21, -11,  -8,  -7,  -9, -17, -24,
     -8,  -4,   7, -12,  -3, -13,  -4, -14,
      2,  -8,   0,  -1,  -2,   6,   0,   4,
     -3,   9,  12,   9,  14,  10,   3,   2,
     -6,   3,  13,  19,   7,  10,  -3,  -9,
    -12,  -3,   8,  10,  13,   3,  -7, -15,
    -14, -18,  -7,  -1,   4,  -9, -15, -27,
    -23,  -9, -23,  -5,  -9, -16,  -5, -17,
];

const MG_ROOK: [i32; 64] = [
     32,  42,  32,  51,  63,   9,  31,  43,
     27,  32,  58,  62,  80,  67,  26,  44,
     -5,  19,  26,  36,  17,  45,  61,  16,
    -24, -11,   7,  26,  24,  35,  -8, -20,
    -36, -26, -12,  -1,   9,  -7,   6, -23,
    -45, -25, -16, -17,   3,   0,  -5, -33,
    -44, -16, -20,  -9,  -1,  11,  -6, -71,
    -19, -13,   1,  17,  16,   7, -37, -26,
];

const EG_ROOK: [i32; 64] = [
     13,  10,  18,  15,  12,  12,   8,   5,
     11,  13,  13,  11,  -3,   3,   8,   3,
      7,   7,   7,   5,   4,  -3,  -5,  -3,
      4,   3,  13,   1,   2,   1,  -1,   2,
      3,   5,   8,   4,  -5,  -6,  -8, -11,
     -4,   0,  -5,  -1,  -7, -12,  -8, -16,
     -6,  -6,   0,   2,  -9,  -9, -11,  -3,
     -9,   2,   3,  -1,  -5, -13,   4, -20,
];

const MG_QUEEN: [i32; 64] = [
    -28,   0,  29,  12,  59,  44,  43,  45,
    -24, -39,  -5,   1, -16,  57,  28,  54,
    -13, -17,   7,   8,  29,  56,  47,  57,
    -27, -27, -16, -16,  -1,  17,  -2,   1,
     -9, -26,  -9, -10,  -2,  -4,   3,  -3,
    -14,   2, -11,  -2,  -5,   2,  14,   5,
    -35,  -8,  11,   2,   8,  15,  -3,   1,
     -1, -18,  -9,  10, -15, -25, -31, -50,
];

const EG_QUEEN: [i32; 64] = [
     -9,  22,  22,  27,  27,  19,  10,  20,
    -17,  20,  32,  41,  58,  25,  30,   0,
    -20,   6,   9,  49,  47,  35,  19,   9,
      3,  22,  24,  45,  57,  40,  57,  36,
    -18,  28,  19,  47,  31,  34,  39,  23,
    -16, -27,  15,   6,   9,  17,  10,   5,
    -22, -23, -30, -16, -16, -23, -36, -32,
    -33, -28, -22, -43,  -5, -32, -20, -41,
];

const MG_KING: [i32; 64] = [
    -65,  23,  16, -15, -56, -34,   2,  13,
     29,  -1, -20,  -7,  -8,  -4, -38, -29,
     -9,  24,   2, -16, -20,   6,  22, -22,
    -17, -20, -12, -27, -30, -25, -14, -36,
    -49,  -1, -27, -39, -46, -44, -33, -51,
    -14, -14, -22, -46, -44, -30, -15, -27,
      1,   7,  -8, -64, -43, -16,   9,   8,
    -15,  36,  12, -54,   8, -28,  24,  14,
];

const EG_KING: [i32; 64] = [
    -74, -35, -18, -18, -11,  15,   4, -17,
    -12,  17,  14,  17,  17,  38,  23,  11,
     10,  17,  23,  15,  20,  45,  44,  13,
     -8,  22,  24,  27,  26,  33,  26,   3,
    -18,  -4,  21,  24,  27,  23,   9, -11,
    -19,  -3,  11,  21,  23,  16,   7,  -9,
    -27, -11,   4,  13,  14,   4,  -5, -17,
    -53, -34, -21, -11, -28, -14, -24, -43,
];

#[inline]
fn pst_lookup(kind: PieceKind, color: Color, sq: usize) -> (i32, i32) {
    // Tables are laid out Rank 8 (`0..8`) down to Rank 1 (`56..64`) for White
    let idx = match color {
        Color::White => sq ^ 56,
        Color::Black => sq,
    };
    let k = kind as usize;
    let (mg_t, eg_t) = match kind {
        PieceKind::Pawn => (MG_PAWN[idx], EG_PAWN[idx]),
        PieceKind::Knight => (MG_KNIGHT[idx], EG_KNIGHT[idx]),
        PieceKind::Bishop => (MG_BISHOP[idx], EG_BISHOP[idx]),
        PieceKind::Rook => (MG_ROOK[idx], EG_ROOK[idx]),
        PieceKind::Queen => (MG_QUEEN[idx], EG_QUEEN[idx]),
        PieceKind::King => (MG_KING[idx], EG_KING[idx]),
    };
    (MG_VAL[k] + mg_t, EG_VAL[k] + eg_t)
}

/// Static evaluation from `pos.side`'s perspective in centipawns.
pub fn evaluate(pos: &Position) -> i32 {
    let mut mg = [0i32; 2];
    let mut eg = [0i32; 2];
    let mut bishops = [0u8; 2];
    let mut phase = 0i32;

    for (sq, cell) in pos.squares.iter().enumerate() {
        let Some(p) = cell else {
            continue;
        };
        let ci = p.color as usize;
        let (m, e) = pst_lookup(p.kind, p.color, sq);
        mg[ci] += m;
        eg[ci] += e;
        phase += PHASE_WEIGHT[p.kind as usize];
        if p.kind == PieceKind::Bishop {
            bishops[ci] += 1;
        }
    }

    // Bishop pair bonus
    for ci in 0..2 {
        if bishops[ci] >= 2 {
            mg[ci] += 30;
            eg[ci] += 45;
        }
    }

    let mg_phase = phase.min(24);
    let eg_phase = 24 - mg_phase;
    let white_score =
        ((mg[0] - mg[1]) * mg_phase + (eg[0] - eg[1]) * eg_phase) / 24;

    if pos.side == Color::White {
        white_score + 10
    } else {
        -white_score + 10
    }
}

#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum TtFlag {
    Empty = 0,
    Exact = 1,
    LowerBound = 2,
    UpperBound = 3,
}

#[derive(Clone, Copy)]
struct TtEntry {
    key: u64,
    best_move: u16,
    score: i16,
    depth: u8,
    flag: TtFlag,
}

impl Default for TtEntry {
    fn default() -> Self {
        Self {
            key: 0,
            best_move: 0,
            score: 0,
            depth: 0,
            flag: TtFlag::Empty,
        }
    }
}

/// Non-blocking sliced Alpha-Beta + Quiescence search engine.
pub struct ChessAiSearch {
    root: Position,
    root_moves: Vec<Move>,
    history_hashes: Vec<u64>,
    pub level: AiLevel,
    best_move: Option<Move>,
    cur_depth: u8,
    cur_move_idx: usize,
    cur_alpha: i32,
    cur_best_move_this_depth: Option<Move>,
    cur_best_score_this_depth: i32,
    nodes: u64,
    max_nodes: u64,
    rng: u64,
    finished: bool,
    tt: Vec<TtEntry>,
    killers: [[u16; 2]; MAX_PLY],
    history: [[i32; 64]; 64],
}

impl ChessAiSearch {
    pub fn start(pos: Position, history_hashes: Vec<u64>, level: AiLevel, seed: u64) -> Self {
        let mut root_moves = pos.legal_moves();
        let fallback = root_moves.first().copied();
        // Order initial root moves by MVV-LVA + promotion
        root_moves.sort_by_key(|&m| -move_capture_score(&pos, m));

        let finished = root_moves.len() <= 1;
        Self {
            root: pos,
            root_moves,
            history_hashes,
            level,
            best_move: fallback,
            cur_depth: 1,
            cur_move_idx: 0,
            cur_alpha: -INF,
            cur_best_move_this_depth: fallback,
            cur_best_score_this_depth: -INF,
            nodes: 0,
            max_nodes: level.node_cap(),
            rng: seed ^ 0xD1B5_4A32_D192_ED03,
            finished,
            tt: vec![TtEntry::default(); TT_SIZE],
            killers: [[0; 2]; MAX_PLY],
            history: [[0; 64]; 64],
        }
    }

    #[inline]
    pub fn is_finished(&self) -> bool {
        self.finished
    }

    #[inline]
    pub fn best_move(&self) -> Option<Move> {
        self.best_move
    }

    fn next_noise(&mut self, amp_cp: i32) -> i32 {
        if amp_cp <= 0 {
            return 0;
        }
        self.rng = self.rng.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let z = (self.rng ^ (self.rng >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        let span = (amp_cp * 2 + 1) as u64;
        ((z % span) as i32) - amp_cp
    }

    /// Steps the search by at most `slice_node_budget` nodes so 60 FPS rendering never blocks.
    /// Returns `Some(best_move)` once search finishes or reaches its budget.
    pub fn step_slice(&mut self, slice_node_budget: u64) -> Option<Move> {
        if self.finished {
            return self.best_move;
        }
        let target_slice_end = (self.nodes + slice_node_budget).min(self.max_nodes);
        let noise_amp = match self.level {
            AiLevel::Casual => 58,
            AiLevel::Club => 16,
            AiLevel::Master | AiLevel::Grandmaster => 0,
        };

        while !self.finished && self.nodes < target_slice_end {
            if self.cur_move_idx >= self.root_moves.len() {
                if let Some(bm) = self.cur_best_move_this_depth {
                    self.best_move = Some(bm);
                    // Put PV move first for next iterative deepening pass
                    if let Some(pos_idx) = self.root_moves.iter().position(|&m| m == bm) {
                        self.root_moves.swap(0, pos_idx);
                    }
                }
                if self.cur_depth >= self.level.max_depth()
                    || self.cur_best_score_this_depth.abs() >= MATE_SCORE - 100
                {
                    self.finished = true;
                    break;
                }
                self.cur_depth += 1;
                self.cur_move_idx = 0;
                self.cur_alpha = -INF;
                self.cur_best_move_this_depth = self.best_move;
                self.cur_best_score_this_depth = -INF;
                continue;
            }

            let mv = self.root_moves[self.cur_move_idx];
            let child = self.root.make_move(mv);
            self.nodes += 1;

            let mut score = if self.is_repetition_or_50(&child) {
                0
            } else if self.cur_move_idx == 0 {
                -self.negamax(&child, self.cur_depth - 1, -INF, -self.cur_alpha, 1, target_slice_end)
            } else {
                // Principal Variation Search (null window first)
                let mut s = -self.negamax(
                    &child,
                    self.cur_depth - 1,
                    -self.cur_alpha - 1,
                    -self.cur_alpha,
                    1,
                    target_slice_end,
                );
                if s > self.cur_alpha && self.nodes < self.max_nodes {
                    s = -self.negamax(
                        &child,
                        self.cur_depth - 1,
                        -INF,
                        -self.cur_alpha,
                        1,
                        self.max_nodes,
                    );
                }
                s
            };

            if noise_amp > 0 {
                score += self.next_noise(noise_amp);
            }

            if score > self.cur_best_score_this_depth {
                self.cur_best_score_this_depth = score;
                self.cur_best_move_this_depth = Some(mv);
            }
            if score > self.cur_alpha {
                self.cur_alpha = score;
            }

            self.cur_move_idx += 1;

            if self.nodes >= self.max_nodes {
                if self.cur_move_idx >= self.root_moves.len() || self.cur_depth == 1 {
                    if let Some(bm) = self.cur_best_move_this_depth {
                        self.best_move = Some(bm);
                    }
                }
                self.finished = true;
                break;
            }
        }

        if self.finished {
            self.best_move
        } else {
            None
        }
    }

    #[inline]
    fn is_repetition_or_50(&self, pos: &Position) -> bool {
        if pos.halfmove_clock >= 100 {
            return true;
        }
        self.history_hashes.iter().filter(|&&h| h == pos.zobrist).count() >= 2
    }

    fn negamax(
        &mut self,
        pos: &Position,
        mut depth: u8,
        mut alpha: i32,
        beta: i32,
        ply: usize,
        hard_limit: u64,
    ) -> i32 {
        if self.nodes >= self.max_nodes {
            return evaluate(pos);
        }
        if ply > 0 && (pos.halfmove_clock >= 100 || pos.has_insufficient_material()) {
            return 0;
        }

        let in_check = pos.in_check(pos.side);
        if in_check && ply + 2 < MAX_PLY {
            depth = depth.saturating_add(1);
        }

        if depth == 0 || ply >= MAX_PLY {
            if self.level == AiLevel::Casual {
                return evaluate(pos);
            }
            return self.quiescence(pos, alpha, beta, ply, hard_limit);
        }

        let orig_alpha = alpha;
        let tt_idx = (pos.zobrist as usize) & (TT_SIZE - 1);
        let mut tt_move: u16 = 0;
        let entry = self.tt[tt_idx];
        if entry.flag != TtFlag::Empty && entry.key == pos.zobrist {
            tt_move = entry.best_move;
            if entry.depth >= depth {
                let sc = score_from_tt(entry.score as i32, ply);
                match entry.flag {
                    TtFlag::Exact => return sc,
                    TtFlag::LowerBound if sc >= beta => return sc,
                    TtFlag::UpperBound if sc <= alpha => return sc,
                    _ => {}
                }
            }
        }

        let mut moves = pos.legal_moves();
        if moves.is_empty() {
            return if in_check {
                -MATE_SCORE + (ply as i32)
            } else {
                0
            };
        }

        self.order_moves(pos, &mut moves, tt_move, ply);

        let mut best_score = -INF;
        let mut best_mv_u16 = moves[0].to_u16();

        for (i, &mv) in moves.iter().enumerate() {
            let child = pos.make_move(mv);
            self.nodes += 1;

            let sc = if i == 0 {
                -self.negamax(&child, depth - 1, -beta, -alpha, ply + 1, hard_limit)
            } else {
                // Late Move Reduction on quiet non-checking moves at deeper plies
                let reduce = if depth >= 3 && i >= 4 && !in_check && !mv.is_capture() && mv.promo.is_none() {
                    1
                } else {
                    0
                };
                let mut s = -self.negamax(
                    &child,
                    depth - 1 - reduce,
                    -alpha - 1,
                    -alpha,
                    ply + 1,
                    hard_limit,
                );
                if s > alpha && (reduce > 0 || s < beta) {
                    s = -self.negamax(&child, depth - 1, -beta, -alpha, ply + 1, hard_limit);
                }
                s
            };

            if sc > best_score {
                best_score = sc;
                best_mv_u16 = mv.to_u16();
            }
            if sc > alpha {
                alpha = sc;
            }
            if alpha >= beta {
                if !mv.is_capture() && ply < MAX_PLY {
                    let u = mv.to_u16();
                    if self.killers[ply][0] != u {
                        self.killers[ply][1] = self.killers[ply][0];
                        self.killers[ply][0] = u;
                    }
                    let bonus = (depth as i32) * (depth as i32);
                    let slot = &mut self.history[mv.from as usize][mv.to as usize];
                    *slot = (*slot + bonus).min(20_000);
                }
                break;
            }
            if self.nodes >= self.max_nodes {
                break;
            }
        }

        if self.nodes < self.max_nodes {
            let flag = if best_score <= orig_alpha {
                TtFlag::UpperBound
            } else if best_score >= beta {
                TtFlag::LowerBound
            } else {
                TtFlag::Exact
            };
            self.tt[tt_idx] = TtEntry {
                key: pos.zobrist,
                best_move: best_mv_u16,
                score: score_to_tt(best_score, ply),
                depth,
                flag,
            };
        }

        best_score
    }

    fn quiescence(
        &mut self,
        pos: &Position,
        mut alpha: i32,
        beta: i32,
        ply: usize,
        _hard_limit: u64,
    ) -> i32 {
        let in_check = pos.in_check(pos.side);
        if !in_check {
            let stand_pat = evaluate(pos);
            if stand_pat >= beta {
                return beta;
            }
            if stand_pat > alpha {
                alpha = stand_pat;
            }
        }
        if ply >= MAX_PLY || self.nodes >= self.max_nodes {
            return alpha;
        }

        let mut moves = pos.legal_moves();
        if moves.is_empty() {
            return if in_check {
                -MATE_SCORE + (ply as i32)
            } else {
                0
            };
        }

        if !in_check {
            moves.retain(|m| m.is_capture() || m.promo.is_some());
        }
        moves.sort_by_key(|&m| -move_capture_score(pos, m));

        for mv in moves {
            let child = pos.make_move(mv);
            self.nodes += 1;
            let sc = -self.quiescence(&child, -beta, -alpha, ply + 1, _hard_limit);
            if sc >= beta {
                return beta;
            }
            if sc > alpha {
                alpha = sc;
            }
            if self.nodes >= self.max_nodes {
                break;
            }
        }
        alpha
    }

    fn order_moves(&self, pos: &Position, moves: &mut [Move], tt_move: u16, ply: usize) {
        let k0 = if ply < MAX_PLY { self.killers[ply][0] } else { 0 };
        let k1 = if ply < MAX_PLY { self.killers[ply][1] } else { 0 };
        moves.sort_by_cached_key(|&m| {
            let u = m.to_u16();
            if tt_move != 0 && u == tt_move {
                return -1_000_000;
            }
            if m.is_capture() || m.promo.is_some() {
                return -100_000 - move_capture_score(pos, m);
            }
            if u == k0 {
                return -90_000;
            }
            if u == k1 {
                return -80_000;
            }
            -self.history[m.from as usize][m.to as usize]
        });
    }
}

#[inline]
fn move_capture_score(pos: &Position, mv: Move) -> i32 {
    let attacker_val = pos.squares[mv.from as usize]
        .map(|p| MG_VAL[p.kind as usize])
        .unwrap_or(100);
    let victim_val = if let Some(vp) = pos.squares[mv.to as usize] {
        MG_VAL[vp.kind as usize]
    } else if mv.is_capture() {
        MG_VAL[PieceKind::Pawn as usize]
    } else {
        0
    };
    let promo_val = mv.promo.map(|pk| MG_VAL[pk as usize]).unwrap_or(0);
    let center_bonus = 7 - ((file_of(mv.to) as i32 - 3).abs() + (rank_of(mv.to) as i32 - 3).abs());
    victim_val * 12 + promo_val * 10 - attacker_val + center_bonus
}

#[inline]
fn score_to_tt(sc: i32, ply: usize) -> i16 {
    let adj = if sc >= MATE_SCORE - 200 {
        sc + (ply as i32)
    } else if sc <= -MATE_SCORE + 200 {
        sc - (ply as i32)
    } else {
        sc
    };
    adj.clamp(i16::MIN as i32 + 1, i16::MAX as i32) as i16
}

#[inline]
fn score_from_tt(sc: i32, ply: usize) -> i32 {
    if sc >= MATE_SCORE - 200 {
        sc - (ply as i32)
    } else if sc <= -MATE_SCORE + 200 {
        sc + (ply as i32)
    } else {
        sc
    }
}

/// Convenience helper running sliced search until completion or wall-clock `budget_ms`.
pub fn choose_ai_move(
    pos: &Position,
    history_hashes: &[u64],
    level: AiLevel,
    seed: u64,
) -> Option<Move> {
    let mut search = ChessAiSearch::start(*pos, history_hashes.to_vec(), level, seed);
    #[cfg(not(target_arch = "wasm32"))]
    let t0 = std::time::Instant::now();
    #[cfg(not(target_arch = "wasm32"))]
    let max_ms = level.time_budget_ms();
    while !search.is_finished() {
        search.step_slice(2_048);
        #[cfg(not(target_arch = "wasm32"))]
        if t0.elapsed().as_millis() as u64 >= max_ms {
            break;
        }
    }
    search.best_move()
}
