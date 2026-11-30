//! Fast Arcade `TriPeaks` (`Три піки`) engine:
//! 28-card Three-Pyramids layout (`3 + 6 + 9 + 10`), 24-card Stock/Waste (`1 + 23`),
//! `±1` wrap-around (`K <-> A <-> 2`) combo streak multiplier, `+500` Peak Bonuses,
//! `+1500` Board Clear + cumulative `Next Deal` arcade runs, exposed-only D-Pad cursor,
//! and 64-step `Undo`.

use crate::cards::{ranks_adjacent_wrap, shuffled_deck, BinReader, BinWriter, Card};

pub const PYRAMID_COUNT: usize = 28;
pub const MAX_UNDO: usize = 64;

#[derive(Clone, Copy, Debug)]
pub struct PyramidSlotSpec {
    pub row: u8,
    /// Horizontal position in half-card units (`0..=18`, where 1 card width = `2` units).
    pub col_x2: u8,
    pub children: Option<(usize, usize)>,
}

pub const PYRAMID_SLOTS: [PyramidSlotSpec; PYRAMID_COUNT] = [
    // Row 0: 3 Apex Peaks (`0..=2`)
    PyramidSlotSpec { row: 0, col_x2: 3,  children: Some((3, 4)) },
    PyramidSlotSpec { row: 0, col_x2: 9,  children: Some((5, 6)) },
    PyramidSlotSpec { row: 0, col_x2: 15, children: Some((7, 8)) },
    // Row 1: 6 Cards (`3..=8`)
    PyramidSlotSpec { row: 1, col_x2: 2,  children: Some((9, 10)) },
    PyramidSlotSpec { row: 1, col_x2: 4,  children: Some((10, 11)) },
    PyramidSlotSpec { row: 1, col_x2: 8,  children: Some((12, 13)) },
    PyramidSlotSpec { row: 1, col_x2: 10, children: Some((13, 14)) },
    PyramidSlotSpec { row: 1, col_x2: 14, children: Some((15, 16)) },
    PyramidSlotSpec { row: 1, col_x2: 16, children: Some((16, 17)) },
    // Row 2: 9 Cards (`9..=17`)
    PyramidSlotSpec { row: 2, col_x2: 1,  children: Some((18, 19)) },
    PyramidSlotSpec { row: 2, col_x2: 3,  children: Some((19, 20)) },
    PyramidSlotSpec { row: 2, col_x2: 5,  children: Some((20, 21)) },
    PyramidSlotSpec { row: 2, col_x2: 7,  children: Some((21, 22)) },
    PyramidSlotSpec { row: 2, col_x2: 9,  children: Some((22, 23)) },
    PyramidSlotSpec { row: 2, col_x2: 11, children: Some((23, 24)) },
    PyramidSlotSpec { row: 2, col_x2: 13, children: Some((24, 25)) },
    PyramidSlotSpec { row: 2, col_x2: 15, children: Some((25, 26)) },
    PyramidSlotSpec { row: 2, col_x2: 17, children: Some((26, 27)) },
    // Row 3: 10 Base Cards (`18..=27`, initially exposed & face-up)
    PyramidSlotSpec { row: 3, col_x2: 0,  children: None },
    PyramidSlotSpec { row: 3, col_x2: 2,  children: None },
    PyramidSlotSpec { row: 3, col_x2: 4,  children: None },
    PyramidSlotSpec { row: 3, col_x2: 6,  children: None },
    PyramidSlotSpec { row: 3, col_x2: 8,  children: None },
    PyramidSlotSpec { row: 3, col_x2: 10, children: None },
    PyramidSlotSpec { row: 3, col_x2: 12, children: None },
    PyramidSlotSpec { row: 3, col_x2: 14, children: None },
    PyramidSlotSpec { row: 3, col_x2: 16, children: None },
    PyramidSlotSpec { row: 3, col_x2: 18, children: None },
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PyramidNode {
    pub card: Card,
    pub face_up: bool,
    pub removed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TriPeaksCursor {
    Pyramid(usize),
    Stock,
}

#[derive(Clone, Debug)]
struct TriPeaksSnapshot {
    nodes: [PyramidNode; PYRAMID_COUNT],
    stock: Vec<Card>,
    waste: Vec<Card>,
    score: u32,
    streak: u32,
    moves: u32,
    peaks_cleared: u8,
    cursor: TriPeaksCursor,
}

#[derive(Clone, Debug)]
pub struct TriPeaksGame {
    pub nodes: [PyramidNode; PYRAMID_COUNT],
    pub stock: Vec<Card>,
    pub waste: Vec<Card>,
    pub cursor: TriPeaksCursor,
    pub score: u32,
    pub streak: u32,
    pub best_streak: u32,
    pub deal_number: u32,
    pub moves: u32,
    pub peaks_cleared: u8,
    pub round_cleared: bool,
    pub no_more_moves: bool,
    pub banner_text_en: String,
    pub banner_text_uk: String,
    pub banner_ms: u32,
    pub shake_ms: u32,
    undo_stack: Vec<TriPeaksSnapshot>,
}

impl TriPeaksGame {
    pub fn new(seed: u64) -> Self {
        Self::new_deal(seed, 0, 1)
    }

    pub fn new_deal(seed: u64, carry_score: u32, deal_number: u32) -> Self {
        let deck = shuffled_deck(seed);
        let mut nodes = [PyramidNode {
            card: Card(0),
            face_up: false,
            removed: false,
        }; PYRAMID_COUNT];
        for i in 0..PYRAMID_COUNT {
            nodes[i] = PyramidNode {
                card: deck[i],
                face_up: PYRAMID_SLOTS[i].children.is_none(),
                removed: false,
            };
        }
        // Card 28 starts flipped onto Waste; cards 29..52 (23 cards) remain in Stock
        let waste = vec![deck[28]];
        let stock = deck[29..52].to_vec();
        let mut g = Self {
            nodes,
            stock,
            waste,
            cursor: TriPeaksCursor::Pyramid(18),
            score: carry_score,
            streak: 0,
            best_streak: 0,
            deal_number: deal_number.max(1),
            moves: 0,
            peaks_cleared: 0,
            round_cleared: false,
            no_more_moves: false,
            banner_text_en: String::new(),
            banner_text_uk: String::new(),
            banner_ms: 0,
            shake_ms: 0,
            undo_stack: Vec::with_capacity(MAX_UNDO),
        };
        g.snap_cursor_to_nearest(9);
        g.refresh_end_state();
        g
    }

    fn snapshot(&self) -> TriPeaksSnapshot {
        TriPeaksSnapshot {
            nodes: self.nodes,
            stock: self.stock.clone(),
            waste: self.waste.clone(),
            score: self.score,
            streak: self.streak,
            moves: self.moves,
            peaks_cleared: self.peaks_cleared,
            cursor: self.cursor,
        }
    }

    fn push_undo(&mut self) {
        if self.undo_stack.len() >= MAX_UNDO {
            self.undo_stack.remove(0);
        }
        let s = self.snapshot();
        self.undo_stack.push(s);
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn undo(&mut self) -> bool {
        let Some(s) = self.undo_stack.pop() else {
            return false;
        };
        self.nodes = s.nodes;
        self.stock = s.stock;
        self.waste = s.waste;
        self.score = s.score;
        self.streak = s.streak;
        self.moves = s.moves;
        self.peaks_cleared = s.peaks_cleared;
        self.cursor = s.cursor;
        self.round_cleared = false;
        self.banner_ms = 0;
        self.ensure_valid_cursor();
        self.refresh_end_state();
        true
    }

    #[inline]
    pub fn active_waste_card(&self) -> Option<Card> {
        self.waste.last().copied()
    }

    /// True if node `idx` is still in the pyramid and has no remaining children covering it.
    pub fn is_exposed(&self, idx: usize) -> bool {
        if idx >= PYRAMID_COUNT || self.nodes[idx].removed {
            return false;
        }
        match PYRAMID_SLOTS[idx].children {
            None => true,
            Some((c0, c1)) => self.nodes[c0].removed && self.nodes[c1].removed,
        }
    }

    /// Returns all currently exposed pyramid card indices ordered left-to-right (`col_x2`, then `row`).
    pub fn exposed_indices(&self) -> Vec<usize> {
        let mut list: Vec<usize> = (0..PYRAMID_COUNT).filter(|&i| self.is_exposed(i)).collect();
        list.sort_by_key(|&i| (PYRAMID_SLOTS[i].col_x2, PYRAMID_SLOTS[i].row));
        list
    }

    #[inline]
    pub fn is_playable(&self, idx: usize) -> bool {
        let Some(top) = self.active_waste_card() else {
            return false;
        };
        self.is_exposed(idx)
            && self.nodes[idx].face_up
            && ranks_adjacent_wrap(self.nodes[idx].card.rank(), top.rank())
    }

    pub fn remaining_pyramid_cards(&self) -> usize {
        self.nodes.iter().filter(|n| !n.removed).count()
    }

    fn sync_uncovered_faces(&mut self) {
        for i in 0..PYRAMID_COUNT {
            if !self.nodes[i].removed && self.is_exposed(i) {
                self.nodes[i].face_up = true;
            }
        }
    }

    pub fn refresh_end_state(&mut self) {
        if self.remaining_pyramid_cards() == 0 {
            self.round_cleared = true;
            self.no_more_moves = false;
            return;
        }
        self.round_cleared = false;
        let any_legal = (0..PYRAMID_COUNT).any(|i| self.is_playable(i));
        self.no_more_moves = self.stock.is_empty() && !any_legal;
    }

    fn ensure_valid_cursor(&mut self) {
        match self.cursor {
            TriPeaksCursor::Stock => {}
            TriPeaksCursor::Pyramid(idx) => {
                if !self.is_exposed(idx) {
                    let ref_x2 = if idx < PYRAMID_COUNT {
                        PYRAMID_SLOTS[idx].col_x2
                    } else {
                        9
                    };
                    self.snap_cursor_to_nearest(ref_x2);
                }
            }
        }
    }

    /// Snaps cursor to the nearest playable (`±1`) exposed card, or nearest exposed card, or Stock.
    pub fn snap_cursor_to_nearest(&mut self, ref_x2: u8) {
        let exposed = self.exposed_indices();
        if exposed.is_empty() {
            self.cursor = TriPeaksCursor::Stock;
            return;
        }
        if let Some(&best_playable) = exposed
            .iter()
            .filter(|&&i| self.is_playable(i))
            .min_by_key(|&&i| (PYRAMID_SLOTS[i].col_x2 as i32 - ref_x2 as i32).abs())
        {
            self.cursor = TriPeaksCursor::Pyramid(best_playable);
            return;
        }
        if let Some(&nearest) = exposed
            .iter()
            .min_by_key(|&&i| (PYRAMID_SLOTS[i].col_x2 as i32 - ref_x2 as i32).abs())
        {
            self.cursor = TriPeaksCursor::Pyramid(nearest);
        } else {
            self.cursor = TriPeaksCursor::Stock;
        }
    }

    pub fn move_cursor(&mut self, dx: i32, dy: i32) {
        let exposed = self.exposed_indices();
        if dy > 0 {
            self.cursor = TriPeaksCursor::Stock;
            return;
        }
        if dy < 0 {
            if matches!(self.cursor, TriPeaksCursor::Stock) && !exposed.is_empty() {
                self.snap_cursor_to_nearest(9);
            }
            return;
        }
        if dx != 0 {
            if exposed.is_empty() {
                self.cursor = TriPeaksCursor::Stock;
                return;
            }
            match self.cursor {
                TriPeaksCursor::Stock => {
                    if dx > 0 {
                        self.cursor = TriPeaksCursor::Pyramid(exposed[0]);
                    } else {
                        self.cursor = TriPeaksCursor::Pyramid(*exposed.last().unwrap());
                    }
                }
                TriPeaksCursor::Pyramid(cur) => {
                    let pos = exposed.iter().position(|&i| i == cur).unwrap_or(0);
                    let next = (pos as i32 + dx).rem_euclid(exposed.len() as i32) as usize;
                    self.cursor = TriPeaksCursor::Pyramid(exposed[next]);
                }
            }
        }
    }

    /// Plays exposed pyramid card `idx` onto Waste if `±1` legal.
    pub fn play_pyramid_card(&mut self, idx: usize) -> bool {
        if self.round_cleared || !self.is_playable(idx) {
            self.shake_ms = 160;
            return false;
        }
        let ref_x2 = PYRAMID_SLOTS[idx].col_x2;
        self.push_undo();

        let card = self.nodes[idx].card;
        self.nodes[idx].removed = true;
        self.waste.push(card);
        self.moves += 1;
        self.streak += 1;
        self.best_streak = self.best_streak.max(self.streak);
        self.score = self.score.saturating_add(100 * self.streak);

        self.sync_uncovered_faces();

        // Apex peak bonus (`idx` in `0..=2`)
        if idx < 3 {
            self.peaks_cleared += 1;
            self.score = self.score.saturating_add(500);
            self.banner_text_en = format!("PEAK {} CLEARED! +500", self.peaks_cleared);
            self.banner_text_uk = format!("ПІК {} ОЧИЩЕНО! +500", self.peaks_cleared);
            self.banner_ms = 1400;
        }

        if self.remaining_pyramid_cards() == 0 {
            let stock_bonus = (self.stock.len() as u32) * 100;
            self.score = self.score.saturating_add(1500 + stock_bonus);
            self.round_cleared = true;
            self.no_more_moves = false;
            self.banner_text_en = format!("ALL 3 PEAKS CLEARED! +{}", 1500 + stock_bonus);
            self.banner_text_uk = format!("УСІ 3 ПІКИ ВЗЯТО! +{}", 1500 + stock_bonus);
            self.banner_ms = 2200;
        } else {
            self.snap_cursor_to_nearest(ref_x2);
            self.refresh_end_state();
        }
        true
    }

    /// Draws the next card from Stock onto Waste and resets `Streak = 0`.
    pub fn draw_from_stock(&mut self) -> bool {
        if self.round_cleared || self.stock.is_empty() {
            self.shake_ms = 160;
            return false;
        }
        self.push_undo();
        if let Some(c) = self.stock.pop() {
            self.waste.push(c);
        }
        self.streak = 0;
        self.moves += 1;
        self.refresh_end_state();
        true
    }

    pub fn press_primary(&mut self) -> bool {
        match self.cursor {
            TriPeaksCursor::Stock => self.draw_from_stock(),
            TriPeaksCursor::Pyramid(idx) => self.play_pyramid_card(idx),
        }
    }

    pub fn write_bin(&self, w: &mut BinWriter) {
        for n in &self.nodes {
            w.u8(n.card.0);
            w.bool(n.face_up);
            w.bool(n.removed);
        }
        w.cards(&self.stock);
        w.cards(&self.waste);
        match self.cursor {
            TriPeaksCursor::Pyramid(i) => {
                w.u8(0);
                w.u8(i as u8);
            }
            TriPeaksCursor::Stock => {
                w.u8(1);
                w.u8(0);
            }
        }
        w.u32(self.score);
        w.u32(self.streak);
        w.u32(self.best_streak);
        w.u32(self.deal_number);
        w.u32(self.moves);
        w.u8(self.peaks_cleared);
    }

    pub fn read_bin(r: &mut BinReader<'_>) -> Option<Self> {
        let mut nodes = [PyramidNode {
            card: Card(0),
            face_up: false,
            removed: false,
        }; PYRAMID_COUNT];
        let mut in_pyramid = 0usize;
        for slot in &mut nodes {
            let card = Card::from_raw(r.u8()?)?;
            let face_up = r.bool()?;
            let removed = r.bool()?;
            if !removed {
                in_pyramid += 1;
            }
            *slot = PyramidNode {
                card,
                face_up,
                removed,
            };
        }
        let stock = r.cards(24)?;
        let waste = r.cards(52)?;
        if in_pyramid + stock.len() + waste.len() != 52 || waste.is_empty() {
            return None;
        }
        let ck = r.u8()?;
        let cv = r.u8()? as usize;
        let cursor = if ck == 0 {
            TriPeaksCursor::Pyramid(cv.min(PYRAMID_COUNT - 1))
        } else {
            TriPeaksCursor::Stock
        };
        let score = r.u32()?;
        let streak = r.u32()?;
        let best_streak = r.u32()?;
        let deal_number = r.u32()?.max(1);
        let moves = r.u32()?;
        let peaks_cleared = r.u8()?;

        let mut g = Self {
            nodes,
            stock,
            waste,
            cursor,
            score,
            streak,
            best_streak,
            deal_number,
            moves,
            peaks_cleared,
            round_cleared: false,
            no_more_moves: false,
            banner_text_en: String::new(),
            banner_text_uk: String::new(),
            banner_ms: 0,
            shake_ms: 0,
            undo_stack: Vec::new(),
        };
        g.sync_uncovered_faces();
        g.ensure_valid_cursor();
        g.refresh_end_state();
        Some(g)
    }

    #[inline]
    pub fn undo_depth(&self) -> usize {
        self.undo_stack.len()
    }

    pub fn write_undo_bin(&self, w: &mut BinWriter) {
        let cnt = self.undo_stack.len().min(MAX_UNDO);
        w.u16(cnt as u16);
        let skip = self.undo_stack.len().saturating_sub(cnt);
        for snap in &self.undo_stack[skip..] {
            for n in &snap.nodes {
                w.u8(n.card.0);
                w.bool(n.face_up);
                w.bool(n.removed);
            }
            w.cards(&snap.stock);
            w.cards(&snap.waste);
            match snap.cursor {
                TriPeaksCursor::Pyramid(i) => {
                    w.u8(0);
                    w.u8(i as u8);
                }
                TriPeaksCursor::Stock => {
                    w.u8(1);
                    w.u8(0);
                }
            }
            w.u32(snap.score);
            w.u32(snap.streak);
            w.u32(snap.moves);
            w.u8(snap.peaks_cleared);
        }
    }

    pub fn read_undo_bin(&mut self, r: &mut BinReader<'_>) -> Option<()> {
        let cnt = (r.u16()? as usize).min(MAX_UNDO);
        let mut out = Vec::with_capacity(cnt);
        for _ in 0..cnt {
            let mut nodes = [PyramidNode {
                card: Card(0),
                face_up: false,
                removed: false,
            }; PYRAMID_COUNT];
            let mut in_pyramid = 0usize;
            for slot in &mut nodes {
                let card = Card::from_raw(r.u8()?)?;
                let face_up = r.bool()?;
                let removed = r.bool()?;
                if !removed {
                    in_pyramid += 1;
                }
                *slot = PyramidNode {
                    card,
                    face_up,
                    removed,
                };
            }
            let stock = r.cards(24)?;
            let waste = r.cards(52)?;
            if in_pyramid + stock.len() + waste.len() != 52 || waste.is_empty() {
                return None;
            }
            let ck = r.u8()?;
            let cv = r.u8()? as usize;
            let cursor = if ck == 0 {
                TriPeaksCursor::Pyramid(cv.min(PYRAMID_COUNT - 1))
            } else {
                TriPeaksCursor::Stock
            };
            let score = r.u32()?;
            let streak = r.u32()?;
            let moves = r.u32()?;
            let peaks_cleared = r.u8()?;
            out.push(TriPeaksSnapshot {
                nodes,
                stock,
                waste,
                score,
                streak,
                moves,
                peaks_cleared,
                cursor,
            });
        }
        self.undo_stack = out;
        Some(())
    }
}
