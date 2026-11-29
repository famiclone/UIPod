//! Complete FIDE-legal `8x8` Chess rules engine:
//! castling (with transit-square attack check), *en passant*, 4-piece pawn promotion,
//! Zobrist hashing, SAN algebraic notation, checkmate/stalemate/50-move/3-fold/insufficient
//! material draw detection, and exact `perft`.

use std::sync::OnceLock;

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Color {
    White = 0,
    Black = 1,
}

impl Color {
    #[inline]
    pub const fn opposite(self) -> Self {
        match self {
            Self::White => Self::Black,
            Self::Black => Self::White,
        }
    }

    #[inline]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::White),
            1 => Some(Self::Black),
            _ => None,
        }
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PieceKind {
    Pawn = 0,
    Knight = 1,
    Bishop = 2,
    Rook = 3,
    Queen = 4,
    King = 5,
}

impl PieceKind {
    pub const PROMO_CHOICES: [PieceKind; 4] = [
        PieceKind::Queen,
        PieceKind::Rook,
        PieceKind::Bishop,
        PieceKind::Knight,
    ];

    #[inline]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Pawn),
            1 => Some(Self::Knight),
            2 => Some(Self::Bishop),
            3 => Some(Self::Rook),
            4 => Some(Self::Queen),
            5 => Some(Self::King),
            _ => None,
        }
    }

    #[inline]
    pub const fn san_letter(self) -> &'static str {
        match self {
            Self::Pawn => "",
            Self::Knight => "N",
            Self::Bishop => "B",
            Self::Rook => "R",
            Self::Queen => "Q",
            Self::King => "K",
        }
    }

    #[inline]
    pub const fn material_pawns(self) -> i32 {
        match self {
            Self::Pawn => 1,
            Self::Knight | Self::Bishop => 3,
            Self::Rook => 5,
            Self::Queen => 9,
            Self::King => 0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Piece {
    pub color: Color,
    pub kind: PieceKind,
}

impl Piece {
    #[inline]
    pub const fn new(color: Color, kind: PieceKind) -> Self {
        Self { color, kind }
    }

    #[inline]
    pub const fn to_byte(self) -> u8 {
        1 + (self.color as u8) * 6 + (self.kind as u8)
    }

    #[inline]
    pub const fn from_byte(b: u8) -> Option<Self> {
        if b == 0 || b > 12 {
            return None;
        }
        let v = b - 1;
        let color = if v < 6 { Color::White } else { Color::Black };
        let Some(kind) = PieceKind::from_u8(v % 6) else {
            return None;
        };
        Some(Self { color, kind })
    }
}

pub mod mv_flag {
    pub const QUIET: u8 = 0;
    pub const CAPTURE: u8 = 1;
    pub const DOUBLE_PAWN: u8 = 2;
    pub const EP_CAPTURE: u8 = 3;
    pub const CASTLE_K: u8 = 4;
    pub const CASTLE_Q: u8 = 5;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Move {
    pub from: u8,
    pub to: u8,
    pub promo: Option<PieceKind>,
    pub flag: u8,
}

impl Move {
    #[inline]
    pub const fn is_capture(self) -> bool {
        self.flag == mv_flag::CAPTURE || self.flag == mv_flag::EP_CAPTURE
    }

    pub fn to_u16(self) -> u16 {
        let p = match self.promo {
            None => 0u16,
            Some(PieceKind::Queen) => 1,
            Some(PieceKind::Rook) => 2,
            Some(PieceKind::Bishop) => 3,
            Some(PieceKind::Knight) => 4,
            Some(_) => 1,
        };
        (self.from as u16) | ((self.to as u16) << 6) | (p << 12)
    }
}

pub const CASTLE_WK: u8 = 1;
pub const CASTLE_WQ: u8 = 2;
pub const CASTLE_BK: u8 = 4;
pub const CASTLE_BQ: u8 = 8;

const fn build_castle_mask() -> [u8; 64] {
    let mut m = [0x0Fu8; 64];
    m[0] &= !CASTLE_WQ;  // a1
    m[4] &= !(CASTLE_WK | CASTLE_WQ); // e1
    m[7] &= !CASTLE_WK;  // h1
    m[56] &= !CASTLE_BQ; // a8
    m[60] &= !(CASTLE_BK | CASTLE_BQ); // e8
    m[63] &= !CASTLE_BK; // h8
    m
}

const CASTLE_SQUARE_MASK: [u8; 64] = build_castle_mask();

struct ZobristKeys {
    piece_sq: [[u64; 64]; 12],
    side_black: u64,
    castling: [u64; 16],
    ep_file: [u64; 8],
}

fn zobrist_keys() -> &'static ZobristKeys {
    static KEYS: OnceLock<ZobristKeys> = OnceLock::new();
    KEYS.get_or_init(|| {
        let mut s = 0x243F_6A88_85A3_08D3u64;
        let mut next = || -> u64 {
            s = s.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = s;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        };
        let mut piece_sq = [[0u64; 64]; 12];
        for p in &mut piece_sq {
            for sq in p.iter_mut() {
                *sq = next();
            }
        }
        let side_black = next();
        let mut castling = [0u64; 16];
        for c in &mut castling {
            *c = next();
        }
        let mut ep_file = [0u64; 8];
        for f in &mut ep_file {
            *f = next();
        }
        ZobristKeys {
            piece_sq,
            side_black,
            castling,
            ep_file,
        }
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GameStatus {
    Ongoing { in_check: bool },
    Checkmate { winner: Color },
    Stalemate,
    DrawFiftyMove,
    DrawThreefold,
    DrawInsufficientMaterial,
}

impl GameStatus {
    #[inline]
    pub const fn is_over(self) -> bool {
        !matches!(self, Self::Ongoing { .. })
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Position {
    pub squares: [Option<Piece>; 64],
    pub side: Color,
    pub castling: u8,
    pub ep_sq: Option<u8>,
    pub halfmove_clock: u16,
    pub fullmove_number: u16,
    pub zobrist: u64,
}

impl Default for Position {
    fn default() -> Self {
        Self::startpos()
    }
}

#[inline]
pub const fn sq_of(file: usize, rank: usize) -> u8 {
    (rank * 8 + file) as u8
}

#[inline]
pub const fn file_of(sq: u8) -> usize {
    (sq & 7) as usize
}

#[inline]
pub const fn rank_of(sq: u8) -> usize {
    (sq >> 3) as usize
}

pub fn sq_name(sq: u8) -> String {
    let f = (b'a' + (sq & 7)) as char;
    let r = (b'1' + (sq >> 3)) as char;
    format!("{f}{r}")
}

impl Position {
    pub fn startpos() -> Self {
        let mut squares = [None; 64];
        let back = [
            PieceKind::Rook,
            PieceKind::Knight,
            PieceKind::Bishop,
            PieceKind::Queen,
            PieceKind::King,
            PieceKind::Bishop,
            PieceKind::Knight,
            PieceKind::Rook,
        ];
        for (f, &k) in back.iter().enumerate() {
            squares[sq_of(f, 0) as usize] = Some(Piece::new(Color::White, k));
            squares[sq_of(f, 1) as usize] = Some(Piece::new(Color::White, PieceKind::Pawn));
            squares[sq_of(f, 6) as usize] = Some(Piece::new(Color::Black, PieceKind::Pawn));
            squares[sq_of(f, 7) as usize] = Some(Piece::new(Color::Black, k));
        }
        let mut p = Self {
            squares,
            side: Color::White,
            castling: CASTLE_WK | CASTLE_WQ | CASTLE_BK | CASTLE_BQ,
            ep_sq: None,
            halfmove_clock: 0,
            fullmove_number: 1,
            zobrist: 0,
        };
        p.zobrist = p.compute_zobrist();
        p
    }

    pub fn compute_zobrist(&self) -> u64 {
        let zk = zobrist_keys();
        let mut h = 0u64;
        for (sq, cell) in self.squares.iter().enumerate() {
            if let Some(p) = cell {
                let pi = (p.color as usize) * 6 + (p.kind as usize);
                h ^= zk.piece_sq[pi][sq];
            }
        }
        if self.side == Color::Black {
            h ^= zk.side_black;
        }
        h ^= zk.castling[(self.castling & 0x0F) as usize];
        if let Some(ep) = self.ep_sq {
            h ^= zk.ep_file[(ep & 7) as usize];
        }
        h
    }

    pub fn king_square(&self, color: Color) -> Option<u8> {
        for (i, cell) in self.squares.iter().enumerate() {
            if *cell == Some(Piece::new(color, PieceKind::King)) {
                return Some(i as u8);
            }
        }
        None
    }

    #[inline]
    pub fn in_check(&self, color: Color) -> bool {
        match self.king_square(color) {
            Some(ksq) => self.is_square_attacked(ksq, color.opposite()),
            None => false,
        }
    }

    /// Returns `true` if square `sq` is attacked by any piece of `by_color`.
    pub fn is_square_attacked(&self, sq: u8, by_color: Color) -> bool {
        let f = file_of(sq) as i32;
        let r = rank_of(sq) as i32;

        // 1. Pawn attacks
        match by_color {
            Color::White => {
                if r >= 1 {
                    for df in [-1i32, 1] {
                        let nf = f + df;
                        if (0..8).contains(&nf)
                            && self.squares[((r - 1) * 8 + nf) as usize]
                                == Some(Piece::new(Color::White, PieceKind::Pawn))
                        {
                            return true;
                        }
                    }
                }
            }
            Color::Black => {
                if r <= 6 {
                    for df in [-1i32, 1] {
                        let nf = f + df;
                        if (0..8).contains(&nf)
                            && self.squares[((r + 1) * 8 + nf) as usize]
                                == Some(Piece::new(Color::Black, PieceKind::Pawn))
                        {
                            return true;
                        }
                    }
                }
            }
        }

        // 2. Knight jumps
        const KNIGHT_DELTAS: [(i32, i32); 8] = [
            (-2, -1), (-2, 1), (-1, -2), (-1, 2),
            (1, -2),  (1, 2),  (2, -1),  (2, 1),
        ];
        for (df, dr) in KNIGHT_DELTAS {
            let nf = f + df;
            let nr = r + dr;
            if (0..8).contains(&nf)
                && (0..8).contains(&nr)
                && self.squares[(nr * 8 + nf) as usize]
                    == Some(Piece::new(by_color, PieceKind::Knight))
            {
                return true;
            }
        }

        // 3. Adjacent King
        for dr in -1..=1 {
            for df in -1..=1 {
                if df == 0 && dr == 0 {
                    continue;
                }
                let nf = f + df;
                let nr = r + dr;
                if (0..8).contains(&nf)
                    && (0..8).contains(&nr)
                    && self.squares[(nr * 8 + nf) as usize]
                        == Some(Piece::new(by_color, PieceKind::King))
                {
                    return true;
                }
            }
        }

        // 4. Orthogonal Rays (Rook / Queen)
        for (df, dr) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
            let mut nf = f + df;
            let mut nr = r + dr;
            while (0..8).contains(&nf) && (0..8).contains(&nr) {
                if let Some(p) = self.squares[(nr * 8 + nf) as usize] {
                    if p.color == by_color
                        && matches!(p.kind, PieceKind::Rook | PieceKind::Queen)
                    {
                        return true;
                    }
                    break;
                }
                nf += df;
                nr += dr;
            }
        }

        // 5. Diagonal Rays (Bishop / Queen)
        for (df, dr) in [(1, 1), (1, -1), (-1, 1), (-1, -1)] {
            let mut nf = f + df;
            let mut nr = r + dr;
            while (0..8).contains(&nf) && (0..8).contains(&nr) {
                if let Some(p) = self.squares[(nr * 8 + nf) as usize] {
                    if p.color == by_color
                        && matches!(p.kind, PieceKind::Bishop | PieceKind::Queen)
                    {
                        return true;
                    }
                    break;
                }
                nf += df;
                nr += dr;
            }
        }

        false
    }

    pub fn generate_pseudo_moves(&self, out: &mut Vec<Move>) {
        out.clear();
        let us = self.side;
        let them = us.opposite();

        for sq in 0..64u8 {
            let Some(p) = self.squares[sq as usize] else {
                continue;
            };
            if p.color != us {
                continue;
            }
            let f = file_of(sq) as i32;
            let r = rank_of(sq) as i32;

            match p.kind {
                PieceKind::Pawn => {
                    let (dir, start_rank, promo_rank) = match us {
                        Color::White => (1i32, 1i32, 7i32),
                        Color::Black => (-1i32, 6i32, 0i32),
                    };
                    let nr = r + dir;
                    if (0..8).contains(&nr) {
                        let fwd_sq = (nr * 8 + f) as u8;
                        if self.squares[fwd_sq as usize].is_none() {
                            if nr == promo_rank {
                                for pk in PieceKind::PROMO_CHOICES {
                                    out.push(Move {
                                        from: sq,
                                        to: fwd_sq,
                                        promo: Some(pk),
                                        flag: mv_flag::QUIET,
                                    });
                                }
                            } else {
                                out.push(Move {
                                    from: sq,
                                    to: fwd_sq,
                                    promo: None,
                                    flag: mv_flag::QUIET,
                                });
                                if r == start_rank {
                                    let dbl_sq = ((r + dir * 2) * 8 + f) as u8;
                                    if self.squares[dbl_sq as usize].is_none() {
                                        out.push(Move {
                                            from: sq,
                                            to: dbl_sq,
                                            promo: None,
                                            flag: mv_flag::DOUBLE_PAWN,
                                        });
                                    }
                                }
                            }
                        }

                        // Diagonal captures & en passant
                        for df in [-1i32, 1] {
                            let nf = f + df;
                            if !(0..8).contains(&nf) {
                                continue;
                            }
                            let cap_sq = (nr * 8 + nf) as u8;
                            if let Some(target) = self.squares[cap_sq as usize] {
                                if target.color == them {
                                    if nr == promo_rank {
                                        for pk in PieceKind::PROMO_CHOICES {
                                            out.push(Move {
                                                from: sq,
                                                to: cap_sq,
                                                promo: Some(pk),
                                                flag: mv_flag::CAPTURE,
                                            });
                                        }
                                    } else {
                                        out.push(Move {
                                            from: sq,
                                            to: cap_sq,
                                            promo: None,
                                            flag: mv_flag::CAPTURE,
                                        });
                                    }
                                }
                            } else if self.ep_sq == Some(cap_sq) {
                                out.push(Move {
                                    from: sq,
                                    to: cap_sq,
                                    promo: None,
                                    flag: mv_flag::EP_CAPTURE,
                                });
                            }
                        }
                    }
                }
                PieceKind::Knight => {
                    const DELTAS: [(i32, i32); 8] = [
                        (-2, -1), (-2, 1), (-1, -2), (-1, 2),
                        (1, -2),  (1, 2),  (2, -1),  (2, 1),
                    ];
                    for (df, dr) in DELTAS {
                        let nf = f + df;
                        let nr = r + dr;
                        if !(0..8).contains(&nf) || !(0..8).contains(&nr) {
                            continue;
                        }
                        let to = (nr * 8 + nf) as u8;
                        match self.squares[to as usize] {
                            None => out.push(Move {
                                from: sq,
                                to,
                                promo: None,
                                flag: mv_flag::QUIET,
                            }),
                            Some(tp) if tp.color == them => out.push(Move {
                                from: sq,
                                to,
                                promo: None,
                                flag: mv_flag::CAPTURE,
                            }),
                            _ => {}
                        }
                    }
                }
                PieceKind::Bishop | PieceKind::Rook | PieceKind::Queen => {
                    let dirs: &[(i32, i32)] = match p.kind {
                        PieceKind::Bishop => &[(1, 1), (1, -1), (-1, 1), (-1, -1)],
                        PieceKind::Rook => &[(1, 0), (-1, 0), (0, 1), (0, -1)],
                        _ => &[
                            (1, 0), (-1, 0), (0, 1), (0, -1),
                            (1, 1), (1, -1), (-1, 1), (-1, -1),
                        ],
                    };
                    for &(df, dr) in dirs {
                        let mut nf = f + df;
                        let mut nr = r + dr;
                        while (0..8).contains(&nf) && (0..8).contains(&nr) {
                            let to = (nr * 8 + nf) as u8;
                            match self.squares[to as usize] {
                                None => out.push(Move {
                                    from: sq,
                                    to,
                                    promo: None,
                                    flag: mv_flag::QUIET,
                                }),
                                Some(tp) => {
                                    if tp.color == them {
                                        out.push(Move {
                                            from: sq,
                                            to,
                                            promo: None,
                                            flag: mv_flag::CAPTURE,
                                        });
                                    }
                                    break;
                                }
                            }
                            nf += df;
                            nr += dr;
                        }
                    }
                }
                PieceKind::King => {
                    for dr in -1..=1 {
                        for df in -1..=1 {
                            if df == 0 && dr == 0 {
                                continue;
                            }
                            let nf = f + df;
                            let nr = r + dr;
                            if !(0..8).contains(&nf) || !(0..8).contains(&nr) {
                                continue;
                            }
                            let to = (nr * 8 + nf) as u8;
                            match self.squares[to as usize] {
                                None => out.push(Move {
                                    from: sq,
                                    to,
                                    promo: None,
                                    flag: mv_flag::QUIET,
                                }),
                                Some(tp) if tp.color == them => out.push(Move {
                                    from: sq,
                                    to,
                                    promo: None,
                                    flag: mv_flag::CAPTURE,
                                }),
                                _ => {}
                            }
                        }
                    }

                    // Castling (checks empty path, king not in check, transit & target not attacked)
                    match us {
                        Color::White if sq == 4 => {
                            if (self.castling & CASTLE_WK) != 0
                                && self.squares[5].is_none()
                                && self.squares[6].is_none()
                                && self.squares[7]
                                    == Some(Piece::new(Color::White, PieceKind::Rook))
                                && !self.is_square_attacked(4, Color::Black)
                                && !self.is_square_attacked(5, Color::Black)
                                && !self.is_square_attacked(6, Color::Black)
                            {
                                out.push(Move {
                                    from: 4,
                                    to: 6,
                                    promo: None,
                                    flag: mv_flag::CASTLE_K,
                                });
                            }
                            if (self.castling & CASTLE_WQ) != 0
                                && self.squares[1].is_none()
                                && self.squares[2].is_none()
                                && self.squares[3].is_none()
                                && self.squares[0]
                                    == Some(Piece::new(Color::White, PieceKind::Rook))
                                && !self.is_square_attacked(4, Color::Black)
                                && !self.is_square_attacked(3, Color::Black)
                                && !self.is_square_attacked(2, Color::Black)
                            {
                                out.push(Move {
                                    from: 4,
                                    to: 2,
                                    promo: None,
                                    flag: mv_flag::CASTLE_Q,
                                });
                            }
                        }
                        Color::Black if sq == 60 => {
                            if (self.castling & CASTLE_BK) != 0
                                && self.squares[61].is_none()
                                && self.squares[62].is_none()
                                && self.squares[63]
                                    == Some(Piece::new(Color::Black, PieceKind::Rook))
                                && !self.is_square_attacked(60, Color::White)
                                && !self.is_square_attacked(61, Color::White)
                                && !self.is_square_attacked(62, Color::White)
                            {
                                out.push(Move {
                                    from: 60,
                                    to: 62,
                                    promo: None,
                                    flag: mv_flag::CASTLE_K,
                                });
                            }
                            if (self.castling & CASTLE_BQ) != 0
                                && self.squares[57].is_none()
                                && self.squares[58].is_none()
                                && self.squares[59].is_none()
                                && self.squares[56]
                                    == Some(Piece::new(Color::Black, PieceKind::Rook))
                                && !self.is_square_attacked(60, Color::White)
                                && !self.is_square_attacked(59, Color::White)
                                && !self.is_square_attacked(58, Color::White)
                            {
                                out.push(Move {
                                    from: 60,
                                    to: 58,
                                    promo: None,
                                    flag: mv_flag::CASTLE_Q,
                                });
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    pub fn make_move(&self, mv: Move) -> Self {
        let mut next = *self;
        let mover = next.squares[mv.from as usize].expect("piece on mv.from");
        next.squares[mv.from as usize] = None;

        if mv.flag == mv_flag::EP_CAPTURE {
            let cap_sq = sq_of(file_of(mv.to), rank_of(mv.from));
            next.squares[cap_sq as usize] = None;
        }

        let placed_kind = mv.promo.unwrap_or(mover.kind);
        next.squares[mv.to as usize] = Some(Piece::new(mover.color, placed_kind));

        match mv.flag {
            mv_flag::CASTLE_K => {
                let (rf, rt) = if mover.color == Color::White {
                    (7usize, 5usize)
                } else {
                    (63usize, 61usize)
                };
                next.squares[rt] = next.squares[rf].take();
            }
            mv_flag::CASTLE_Q => {
                let (rf, rt) = if mover.color == Color::White {
                    (0usize, 3usize)
                } else {
                    (56usize, 59usize)
                };
                next.squares[rt] = next.squares[rf].take();
            }
            _ => {}
        }

        next.castling &=
            CASTLE_SQUARE_MASK[mv.from as usize] & CASTLE_SQUARE_MASK[mv.to as usize];
        next.ep_sq = if mv.flag == mv_flag::DOUBLE_PAWN {
            Some(((mv.from as u16 + mv.to as u16) / 2) as u8)
        } else {
            None
        };

        if mover.kind == PieceKind::Pawn || mv.is_capture() {
            next.halfmove_clock = 0;
        } else {
            next.halfmove_clock = next.halfmove_clock.saturating_add(1);
        }

        if mover.color == Color::Black {
            next.fullmove_number = next.fullmove_number.saturating_add(1);
        }
        next.side = mover.color.opposite();
        next.zobrist = next.compute_zobrist();
        next
    }

    pub fn legal_moves(&self) -> Vec<Move> {
        let mut pseudo = Vec::with_capacity(48);
        self.generate_pseudo_moves(&mut pseudo);
        let us = self.side;
        pseudo
            .into_iter()
            .filter(|&mv| !self.make_move(mv).in_check(us))
            .collect()
    }

    pub fn perft(&self, depth: u8) -> u64 {
        if depth == 0 {
            return 1;
        }
        let moves = self.legal_moves();
        if depth == 1 {
            return moves.len() as u64;
        }
        let mut nodes = 0u64;
        for mv in moves {
            nodes += self.make_move(mv).perft(depth - 1);
        }
        nodes
    }

    pub fn has_insufficient_material(&self) -> bool {
        let mut minor_bishops: Vec<(Color, u8)> = Vec::new();
        let mut knights = 0usize;
        for (sq, cell) in self.squares.iter().enumerate() {
            let Some(p) = cell else {
                continue;
            };
            match p.kind {
                PieceKind::King => {}
                PieceKind::Pawn | PieceKind::Rook | PieceKind::Queen => return false,
                PieceKind::Knight => knights += 1,
                PieceKind::Bishop => {
                    let sq_parity = ((sq >> 3) ^ (sq & 7)) as u8 & 1;
                    minor_bishops.push((p.color, sq_parity));
                }
            }
        }
        let total_minors = knights + minor_bishops.len();
        if total_minors <= 1 {
            return true; // K vs K, K+N vs K, K+B vs K
        }
        if total_minors == 2
            && knights == 0
            && minor_bishops[0].0 != minor_bishops[1].0
            && minor_bishops[0].1 == minor_bishops[1].1
        {
            return true; // K+B vs K+B on same-colored squares
        }
        false
    }

    pub fn evaluate_status(&self, history_hashes: &[u64]) -> GameStatus {
        let legal = self.legal_moves();
        let check = self.in_check(self.side);
        if legal.is_empty() {
            return if check {
                GameStatus::Checkmate {
                    winner: self.side.opposite(),
                }
            } else {
                GameStatus::Stalemate
            };
        }
        if self.halfmove_clock >= 100 {
            return GameStatus::DrawFiftyMove;
        }
        let reps = history_hashes
            .iter()
            .filter(|&&h| h == self.zobrist)
            .count();
        if reps >= 3 {
            return GameStatus::DrawThreefold;
        }
        if self.has_insufficient_material() {
            return GameStatus::DrawInsufficientMaterial;
        }
        GameStatus::Ongoing { in_check: check }
    }

    /// Formats `mv` in FIDE Standard Algebraic Notation (`SAN`).
    pub fn format_san(&self, mv: Move, legal: &[Move]) -> String {
        let next = self.make_move(mv);
        let next_legal = next.legal_moves();
        let next_check = next.in_check(next.side);
        let suffix = if next_check && next_legal.is_empty() {
            "#"
        } else if next_check {
            "+"
        } else {
            ""
        };

        if mv.flag == mv_flag::CASTLE_K {
            return format!("O-O{suffix}");
        }
        if mv.flag == mv_flag::CASTLE_Q {
            return format!("O-O-O{suffix}");
        }

        let Some(mover) = self.squares[mv.from as usize] else {
            return sq_name(mv.to);
        };
        let mut s = String::with_capacity(8);
        if mover.kind == PieceKind::Pawn {
            if mv.is_capture() {
                s.push((b'a' + (mv.from & 7)) as char);
                s.push('x');
            }
            s.push_str(&sq_name(mv.to));
            if let Some(pk) = mv.promo {
                s.push('=');
                s.push_str(pk.san_letter());
            }
        } else {
            s.push_str(mover.kind.san_letter());
            let mut ambig_any = false;
            let mut ambig_same_file = false;
            let mut ambig_same_rank = false;
            for &other in legal {
                if other.from != mv.from
                    && other.to == mv.to
                    && self.squares[other.from as usize] == Some(mover)
                {
                    ambig_any = true;
                    if file_of(other.from) == file_of(mv.from) {
                        ambig_same_file = true;
                    }
                    if rank_of(other.from) == rank_of(mv.from) {
                        ambig_same_rank = true;
                    }
                }
            }
            if ambig_any {
                if !ambig_same_file {
                    s.push((b'a' + (mv.from & 7)) as char);
                } else if !ambig_same_rank {
                    s.push((b'1' + (mv.from >> 3)) as char);
                } else {
                    s.push_str(&sq_name(mv.from));
                }
            }
            if mv.is_capture() {
                s.push('x');
            }
            s.push_str(&sq_name(mv.to));
        }
        s.push_str(suffix);
        s
    }
}
