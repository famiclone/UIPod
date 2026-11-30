//! Classic `Klondike` (`Draw 1` & `Draw 3`) engine with multi-card stack moves,
//! smart auto-move (`X`), 64-step `Undo`, and animated `Auto-Complete` (`R1`).

use crate::cards::{shuffled_deck, BinReader, BinWriter, Card};

pub const MAX_UNDO: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TableauCard {
    pub card: Card,
    pub face_up: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KlondikeCursor {
    /// `0 = Stock`, `1 = Waste`, `2..=5 = Foundations 0..3`
    Top(usize),
    /// `col` in `0..7`, `card_idx` within `tableau[col]` (or `0` when empty)
    Tableau { col: usize, card_idx: usize },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GrabSource {
    Waste,
    Foundation(usize),
    Tableau { col: usize, start_idx: usize },
}

#[derive(Clone, Debug)]
struct KlondikeSnapshot {
    stock: Vec<Card>,
    waste: Vec<Card>,
    foundations: [Vec<Card>; 4],
    tableau: [Vec<TableauCard>; 7],
    score: u32,
    moves: u32,
    cursor: KlondikeCursor,
}

#[derive(Clone, Debug)]
pub struct KlondikeGame {
    pub draw_count: u8, // 1 or 3
    pub stock: Vec<Card>,
    pub waste: Vec<Card>,
    pub foundations: [Vec<Card>; 4],
    pub tableau: [Vec<TableauCard>; 7],
    pub cursor: KlondikeCursor,
    pub grabbed: Option<GrabSource>,
    pub score: u32,
    pub moves: u32,
    pub won: bool,
    pub autocompleting: bool,
    pub shake_ms: u32,
    undo_stack: Vec<KlondikeSnapshot>,
}

impl KlondikeGame {
    pub fn new(draw_count: u8, seed: u64) -> Self {
        let dc = if draw_count >= 3 { 3 } else { 1 };
        let deck = shuffled_deck(seed);
        let mut idx = 0usize;
        let mut tableau: [Vec<TableauCard>; 7] = Default::default();
        for (col, pile) in tableau.iter_mut().enumerate() {
            for r in 0..=col {
                pile.push(TableauCard {
                    card: deck[idx],
                    face_up: r == col,
                });
                idx += 1;
            }
        }
        // Remaining 24 cards in stock (top of stock is `stock.last()`)
        let stock: Vec<Card> = deck[idx..52].to_vec();
        Self {
            draw_count: dc,
            stock,
            waste: Vec::with_capacity(24),
            foundations: Default::default(),
            tableau,
            cursor: KlondikeCursor::Tableau { col: 0, card_idx: 0 },
            grabbed: None,
            score: 0,
            moves: 0,
            won: false,
            autocompleting: false,
            shake_ms: 0,
            undo_stack: Vec::with_capacity(MAX_UNDO),
        }
    }

    fn snapshot(&self) -> KlondikeSnapshot {
        KlondikeSnapshot {
            stock: self.stock.clone(),
            waste: self.waste.clone(),
            foundations: self.foundations.clone(),
            tableau: self.tableau.clone(),
            score: self.score,
            moves: self.moves,
            cursor: self.cursor,
        }
    }

    fn push_undo(&mut self) {
        if self.undo_stack.len() >= MAX_UNDO {
            self.undo_stack.remove(0);
        }
        let snap = self.snapshot();
        self.undo_stack.push(snap);
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn undo(&mut self) -> bool {
        let Some(snap) = self.undo_stack.pop() else {
            return false;
        };
        self.stock = snap.stock;
        self.waste = snap.waste;
        self.foundations = snap.foundations;
        self.tableau = snap.tableau;
        self.score = snap.score;
        self.moves = snap.moves;
        self.cursor = snap.cursor;
        self.grabbed = None;
        self.autocompleting = false;
        self.won = self.is_completed();
        self.clamp_cursor();
        true
    }

    pub fn is_completed(&self) -> bool {
        self.foundations.iter().map(Vec::len).sum::<usize>() == 52
    }

    /// Returns `true` when every face-down card in all 7 Tableau piles has been revealed.
    pub fn all_tableau_revealed(&self) -> bool {
        !self.won
            && self
                .tableau
                .iter()
                .all(|col| col.iter().all(|tc| tc.face_up))
    }

    #[inline]
    pub fn can_place_on_foundation(&self, f_idx: usize, card: Card) -> bool {
        let pile = &self.foundations[f_idx];
        match pile.last() {
            None => card.rank() == 1,
            Some(&top) => top.suit() == card.suit() && card.rank() == top.rank() + 1,
        }
    }

    #[inline]
    pub fn can_place_on_tableau(&self, col: usize, bottom_card: Card) -> bool {
        match self.tableau[col].last() {
            None => bottom_card.rank() == 13,
            Some(top) => {
                top.face_up
                    && top.card.is_red() != bottom_card.is_red()
                    && top.card.rank() == bottom_card.rank() + 1
            }
        }
    }

    fn first_face_up_idx(&self, col: usize) -> usize {
        self.tableau[col]
            .iter()
            .position(|tc| tc.face_up)
            .unwrap_or_else(|| self.tableau[col].len().saturating_sub(1))
    }

    pub fn clamp_cursor(&mut self) {
        match &mut self.cursor {
            KlondikeCursor::Top(s) => {
                *s = (*s).min(5);
            }
            KlondikeCursor::Tableau { col, card_idx } => {
                *col = (*col).min(6);
                let len = self.tableau[*col].len();
                if len == 0 {
                    *card_idx = 0;
                } else {
                    let min_up = self.tableau[*col]
                        .iter()
                        .position(|tc| tc.face_up)
                        .unwrap_or(len - 1);
                    *card_idx = (*card_idx).clamp(min_up, len - 1);
                }
            }
        }
    }

    fn add_score(&mut self, delta: i32) {
        if delta >= 0 {
            self.score = self.score.saturating_add(delta as u32);
        } else {
            self.score = self.score.saturating_sub((-delta) as u32);
        }
    }

    fn reveal_exposed_tableau(&mut self, col: usize) {
        if let Some(last) = self.tableau[col].last_mut() {
            if !last.face_up {
                last.face_up = true;
                self.add_score(5);
            }
        }
    }

    /// Draws `1` or `3` cards from Stock onto Waste, or recycles Waste back into Stock.
    pub fn draw_or_recycle_stock(&mut self) -> bool {
        if self.stock.is_empty() && self.waste.is_empty() {
            self.shake_ms = 160;
            return false;
        }
        self.push_undo();
        self.grabbed = None;
        if !self.stock.is_empty() {
            let n = (self.draw_count as usize).min(self.stock.len());
            for _ in 0..n {
                if let Some(c) = self.stock.pop() {
                    self.waste.push(c);
                }
            }
        } else {
            // Recycle waste in reverse so first drawn card returns to top of stock
            while let Some(c) = self.waste.pop() {
                self.stock.push(c);
            }
            if self.draw_count == 1 {
                self.add_score(-20);
            }
        }
        self.moves += 1;
        true
    }

    pub fn grabbed_cards(&self) -> Vec<Card> {
        match self.grabbed {
            None => Vec::new(),
            Some(GrabSource::Waste) => self.waste.last().copied().into_iter().collect(),
            Some(GrabSource::Foundation(f)) => {
                self.foundations[f].last().copied().into_iter().collect()
            }
            Some(GrabSource::Tableau { col, start_idx }) => self.tableau[col]
                .get(start_idx..)
                .map(|sl| sl.iter().map(|tc| tc.card).collect())
                .unwrap_or_default(),
        }
    }

    /// Moves cursor via D-pad.
    pub fn move_cursor(&mut self, dx: i32, dy: i32) {
        if dx != 0 {
            match self.cursor {
                KlondikeCursor::Top(s) => {
                    let next = (s as i32 + dx).rem_euclid(6) as usize;
                    self.cursor = KlondikeCursor::Top(next);
                }
                KlondikeCursor::Tableau { col, .. } => {
                    let ncol = (col as i32 + dx).rem_euclid(7) as usize;
                    let card_idx = self.tableau[ncol].len().saturating_sub(1);
                    self.cursor = KlondikeCursor::Tableau {
                        col: ncol,
                        card_idx,
                    };
                }
            }
            return;
        }

        if dy < 0 {
            match self.cursor {
                KlondikeCursor::Top(_) => {}
                KlondikeCursor::Tableau { col, card_idx } => {
                    if self.grabbed.is_some() || self.tableau[col].is_empty() {
                        let top_slot = match col {
                            0 => 0,
                            1 | 2 => 1,
                            c => (c - 1).min(5),
                        };
                        self.cursor = KlondikeCursor::Top(top_slot);
                    } else {
                        let min_up = self.first_face_up_idx(col);
                        if card_idx > min_up {
                            self.cursor = KlondikeCursor::Tableau {
                                col,
                                card_idx: card_idx - 1,
                            };
                        } else {
                            let top_slot = match col {
                                0 => 0,
                                1 | 2 => 1,
                                c => (c - 1).min(5),
                            };
                            self.cursor = KlondikeCursor::Top(top_slot);
                        }
                    }
                }
            }
        } else if dy > 0 {
            match self.cursor {
                KlondikeCursor::Top(slot) => {
                    let col = match slot {
                        0 => 0,
                        1 => 1,
                        f => f + 1, // Foundations 2..=5 align over Tableau cols 3..=6
                    };
                    let card_idx = self.tableau[col].len().saturating_sub(1);
                    self.cursor = KlondikeCursor::Tableau { col, card_idx };
                }
                KlondikeCursor::Tableau { col, card_idx } => {
                    let len = self.tableau[col].len();
                    if len > 0 && card_idx + 1 < len && self.grabbed.is_none() {
                        self.cursor = KlondikeCursor::Tableau {
                            col,
                            card_idx: card_idx + 1,
                        };
                    }
                }
            }
        }
    }

    /// Primary `A` action: draw from Stock, pick up card/stack, or drop onto valid target.
    pub fn press_primary(&mut self) -> bool {
        if self.won {
            return false;
        }
        if let Some(src) = self.grabbed {
            // Pressing A on Stock while holding cancels grab and draws
            if self.cursor == KlondikeCursor::Top(0) {
                self.grabbed = None;
                return self.draw_or_recycle_stock();
            }
            // Cancel if pressing A on the exact source
            let same_source = match (src, self.cursor) {
                (GrabSource::Waste, KlondikeCursor::Top(1)) => true,
                (GrabSource::Foundation(f), KlondikeCursor::Top(s)) if s == f + 2 => true,
                (GrabSource::Tableau { col: c1, .. }, KlondikeCursor::Tableau { col: c2, .. })
                    if c1 == c2 =>
                {
                    true
                }
                _ => false,
            };
            if same_source {
                self.grabbed = None;
                return false;
            }
            return self.try_drop_grabbed_at_cursor();
        }

        match self.cursor {
            KlondikeCursor::Top(0) => self.draw_or_recycle_stock(),
            KlondikeCursor::Top(1) => {
                if !self.waste.is_empty() {
                    self.grabbed = Some(GrabSource::Waste);
                } else {
                    self.shake_ms = 140;
                }
                false
            }
            KlondikeCursor::Top(s) => {
                let f = (s - 2).min(3);
                if !self.foundations[f].is_empty() {
                    self.grabbed = Some(GrabSource::Foundation(f));
                } else {
                    self.shake_ms = 140;
                }
                false
            }
            KlondikeCursor::Tableau { col, card_idx } => {
                let len = self.tableau[col].len();
                if len == 0 {
                    self.shake_ms = 140;
                    return false;
                }
                let start = card_idx.min(len - 1);
                if self.tableau[col][start].face_up {
                    self.grabbed = Some(GrabSource::Tableau {
                        col,
                        start_idx: start,
                    });
                } else if start + 1 == len {
                    self.push_undo();
                    self.tableau[col][start].face_up = true;
                    self.add_score(5);
                    return true;
                }
                false
            }
        }
    }

    fn try_drop_grabbed_at_cursor(&mut self) -> bool {
        let Some(src) = self.grabbed else {
            return false;
        };
        let cards = self.grabbed_cards();
        let Some(&head) = cards.first() else {
            self.grabbed = None;
            return false;
        };

        match self.cursor {
            KlondikeCursor::Top(s) if (2..=5).contains(&s) => {
                let f = s - 2;
                if cards.len() == 1 && self.can_place_on_foundation(f, head) {
                    self.execute_move(src, MoveDest::Foundation(f));
                    return true;
                }
            }
            KlondikeCursor::Tableau { col, .. } => {
                if self.can_place_on_tableau(col, head) {
                    self.execute_move(src, MoveDest::Tableau(col));
                    return true;
                }
            }
            _ => {}
        }
        self.shake_ms = 170;
        false
    }

    fn execute_move(&mut self, src: GrabSource, dst: MoveDest) {
        self.push_undo();
        let moved: Vec<Card> = match src {
            GrabSource::Waste => self.waste.pop().into_iter().collect(),
            GrabSource::Foundation(f) => self.foundations[f].pop().into_iter().collect(),
            GrabSource::Tableau { col, start_idx } => self.tableau[col]
                .drain(start_idx..)
                .map(|tc| tc.card)
                .collect(),
        };

        match dst {
            MoveDest::Foundation(f) => {
                for c in moved {
                    self.foundations[f].push(c);
                }
                if !matches!(src, GrabSource::Foundation(_)) {
                    self.add_score(10);
                }
            }
            MoveDest::Tableau(dst_col) => {
                for c in moved {
                    self.tableau[dst_col].push(TableauCard {
                        card: c,
                        face_up: true,
                    });
                }
                match src {
                    GrabSource::Waste => self.add_score(5),
                    GrabSource::Foundation(_) => self.add_score(-15),
                    GrabSource::Tableau { .. } => {}
                }
                self.cursor = KlondikeCursor::Tableau {
                    col: dst_col,
                    card_idx: self.tableau[dst_col].len().saturating_sub(1),
                };
            }
        }

        if let GrabSource::Tableau { col: src_col, .. } = src {
            self.reveal_exposed_tableau(src_col);
        }

        self.grabbed = None;
        self.moves += 1;
        self.won = self.is_completed();
        if self.won {
            self.autocompleting = false;
        }
        self.clamp_cursor();
    }

    /// `X`: Smart Auto-Move of grabbed or cursor-highlighted card/stack to Foundation or Tableau.
    pub fn smart_auto_move(&mut self) -> bool {
        if self.won {
            return false;
        }
        let candidate_src: Option<GrabSource> = if self.grabbed.is_some() {
            self.grabbed
        } else {
            match self.cursor {
                KlondikeCursor::Top(0) => return self.draw_or_recycle_stock(),
                KlondikeCursor::Top(1) => (!self.waste.is_empty()).then_some(GrabSource::Waste),
                KlondikeCursor::Top(s) => {
                    let f = (s - 2).min(3);
                    (!self.foundations[f].is_empty()).then_some(GrabSource::Foundation(f))
                }
                KlondikeCursor::Tableau { col, card_idx } => {
                    let len = self.tableau[col].len();
                    if len == 0 {
                        None
                    } else {
                        let start = card_idx.min(len - 1);
                        self.tableau[col][start]
                            .face_up
                            .then_some(GrabSource::Tableau {
                                col,
                                start_idx: start,
                            })
                    }
                }
            }
        };

        let Some(src) = candidate_src else {
            self.shake_ms = 150;
            return false;
        };

        let cards: Vec<Card> = match src {
            GrabSource::Waste => self.waste.last().copied().into_iter().collect(),
            GrabSource::Foundation(f) => self.foundations[f].last().copied().into_iter().collect(),
            GrabSource::Tableau { col, start_idx } => self.tableau[col][start_idx..]
                .iter()
                .map(|tc| tc.card)
                .collect(),
        };
        let Some(&head) = cards.first() else {
            return false;
        };

        // 1. Prefer Foundation if moving a single card (unless coming from Foundation)
        if cards.len() == 1 && !matches!(src, GrabSource::Foundation(_)) {
            for f in 0..4 {
                if self.can_place_on_foundation(f, head) {
                    self.execute_move(src, MoveDest::Foundation(f));
                    return true;
                }
            }
        }

        // 2. Otherwise prefer non-empty Tableau column, then empty Tableau column for Kings
        for prefer_non_empty in [true, false] {
            for dst_col in 0..7 {
                if matches!(src, GrabSource::Tableau { col, .. } if col == dst_col) {
                    continue;
                }
                let is_empty = self.tableau[dst_col].is_empty();
                if prefer_non_empty == is_empty {
                    continue;
                }
                // Avoid pointless King shuffle from index 0 of one column onto another empty column
                if is_empty {
                    if let GrabSource::Tableau { start_idx: 0, .. } = src {
                        continue;
                    }
                }
                if self.can_place_on_tableau(dst_col, head) {
                    self.execute_move(src, MoveDest::Tableau(dst_col));
                    return true;
                }
            }
        }

        // 3. If user had cursor at bottom card of Tableau, also check moving the full face-up run!
        if self.grabbed.is_none() {
            if let GrabSource::Tableau { col, start_idx } = src {
                let top_up = self.first_face_up_idx(col);
                if top_up < start_idx {
                    let run_head = self.tableau[col][top_up].card;
                    let full_src = GrabSource::Tableau {
                        col,
                        start_idx: top_up,
                    };
                    for dst_col in 0..7 {
                        if dst_col == col {
                            continue;
                        }
                        if self.tableau[dst_col].is_empty() && top_up == 0 {
                            continue;
                        }
                        if self.can_place_on_tableau(dst_col, run_head) {
                            self.execute_move(full_src, MoveDest::Tableau(dst_col));
                            return true;
                        }
                    }
                }
            }
        }

        self.shake_ms = 160;
        false
    }

    /// Triggers animated Auto-Complete (`R1`) when all Tableau face-down cards are revealed.
    pub fn start_autocomplete(&mut self) -> bool {
        if self.all_tableau_revealed() {
            self.grabbed = None;
            self.autocompleting = true;
            true
        } else {
            self.shake_ms = 150;
            false
        }
    }

    /// Executes a single step of the animated Auto-Complete cascade into Foundations.
    pub fn step_autocomplete(&mut self) -> bool {
        if !self.autocompleting || self.won {
            self.autocompleting = false;
            return false;
        }
        // 1. Try any Tableau top card -> Foundation
        for col in 0..7 {
            if let Some(&tc) = self.tableau[col].last() {
                for f in 0..4 {
                    if self.can_place_on_foundation(f, tc.card) {
                        let start_idx = self.tableau[col].len() - 1;
                        self.execute_move(
                            GrabSource::Tableau { col, start_idx },
                            MoveDest::Foundation(f),
                        );
                        if !self.won {
                            self.autocompleting = true;
                        }
                        return true;
                    }
                }
            }
        }
        // 2. Try Waste top card -> Foundation
        if let Some(&wc) = self.waste.last() {
            for f in 0..4 {
                if self.can_place_on_foundation(f, wc) {
                    self.execute_move(GrabSource::Waste, MoveDest::Foundation(f));
                    if !self.won {
                        self.autocompleting = true;
                    }
                    return true;
                }
            }
        }
        // 3. Draw/recycle Stock up to a bounded pass if cards remain
        if !self.stock.is_empty() || !self.waste.is_empty() {
            let total = self.stock.len() + self.waste.len();
            for _ in 0..=total {
                let _ = self.draw_or_recycle_stock();
                if let Some(&wc) = self.waste.last() {
                    for f in 0..4 {
                        if self.can_place_on_foundation(f, wc) {
                            self.execute_move(GrabSource::Waste, MoveDest::Foundation(f));
                            if !self.won {
                                self.autocompleting = true;
                            }
                            return true;
                        }
                    }
                }
            }
        }
        self.autocompleting = false;
        false
    }

    pub fn write_bin(&self, w: &mut BinWriter) {
        w.u8(self.draw_count);
        w.cards(&self.stock);
        w.cards(&self.waste);
        for f in &self.foundations {
            w.cards(f);
        }
        for col in &self.tableau {
            w.u8(col.len() as u8);
            for tc in col {
                w.u8(tc.card.0);
                w.bool(tc.face_up);
            }
        }
        match self.cursor {
            KlondikeCursor::Top(s) => {
                w.u8(0);
                w.u8(s as u8);
                w.u8(0);
            }
            KlondikeCursor::Tableau { col, card_idx } => {
                w.u8(1);
                w.u8(col as u8);
                w.u8(card_idx as u8);
            }
        }
        w.u32(self.score);
        w.u32(self.moves);
        w.bool(self.won);
    }

    pub fn read_bin(r: &mut BinReader<'_>) -> Option<Self> {
        let dc = r.u8()?;
        if dc != 1 && dc != 3 {
            return None;
        }
        let stock = r.cards(52)?;
        let waste = r.cards(52)?;
        let mut foundations: [Vec<Card>; 4] = Default::default();
        for f in &mut foundations {
            *f = r.cards(13)?;
        }
        let mut tableau: [Vec<TableauCard>; 7] = Default::default();
        for col in &mut tableau {
            let n = r.u8()? as usize;
            if n > 24 {
                return None;
            }
            let mut v = Vec::with_capacity(n);
            for _ in 0..n {
                let card = Card::from_raw(r.u8()?)?;
                let face_up = r.bool()?;
                v.push(TableauCard { card, face_up });
            }
            *col = v;
        }
        let c_kind = r.u8()?;
        let c_a = r.u8()? as usize;
        let c_b = r.u8()? as usize;
        let cursor = if c_kind == 0 {
            KlondikeCursor::Top(c_a.min(5))
        } else {
            KlondikeCursor::Tableau {
                col: c_a.min(6),
                card_idx: c_b,
            }
        };
        let score = r.u32()?;
        let moves = r.u32()?;
        let won = r.bool()?;

        // Verify exact 52-card conservation
        let total = stock.len()
            + waste.len()
            + foundations.iter().map(Vec::len).sum::<usize>()
            + tableau.iter().map(Vec::len).sum::<usize>();
        if total != 52 {
            return None;
        }

        let mut g = Self {
            draw_count: dc,
            stock,
            waste,
            foundations,
            tableau,
            cursor,
            grabbed: None,
            score,
            moves,
            won,
            autocompleting: false,
            shake_ms: 0,
            undo_stack: Vec::new(),
        };
        g.clamp_cursor();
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
            w.cards(&snap.stock);
            w.cards(&snap.waste);
            for f in &snap.foundations {
                w.cards(f);
            }
            for col in &snap.tableau {
                w.u8(col.len() as u8);
                for tc in col {
                    w.u8(tc.card.0);
                    w.bool(tc.face_up);
                }
            }
            match snap.cursor {
                KlondikeCursor::Top(s) => {
                    w.u8(0);
                    w.u8(s as u8);
                    w.u8(0);
                }
                KlondikeCursor::Tableau { col, card_idx } => {
                    w.u8(1);
                    w.u8(col as u8);
                    w.u8(card_idx as u8);
                }
            }
            w.u32(snap.score);
            w.u32(snap.moves);
        }
    }

    pub fn read_undo_bin(&mut self, r: &mut BinReader<'_>) -> Option<()> {
        let cnt = (r.u16()? as usize).min(MAX_UNDO);
        let mut out = Vec::with_capacity(cnt);
        for _ in 0..cnt {
            let stock = r.cards(52)?;
            let waste = r.cards(52)?;
            let mut foundations: [Vec<Card>; 4] = Default::default();
            for f in &mut foundations {
                *f = r.cards(13)?;
            }
            let mut tableau: [Vec<TableauCard>; 7] = Default::default();
            for col in &mut tableau {
                let n = r.u8()? as usize;
                if n > 24 {
                    return None;
                }
                let mut v = Vec::with_capacity(n);
                for _ in 0..n {
                    let card = Card::from_raw(r.u8()?)?;
                    let face_up = r.bool()?;
                    v.push(TableauCard { card, face_up });
                }
                *col = v;
            }
            let ck = r.u8()?;
            let ca = r.u8()? as usize;
            let cb = r.u8()? as usize;
            let cursor = if ck == 0 {
                KlondikeCursor::Top(ca.min(5))
            } else {
                KlondikeCursor::Tableau {
                    col: ca.min(6),
                    card_idx: cb,
                }
            };
            let score = r.u32()?;
            let moves = r.u32()?;
            let total = stock.len()
                + waste.len()
                + foundations.iter().map(Vec::len).sum::<usize>()
                + tableau.iter().map(Vec::len).sum::<usize>();
            if total != 52 {
                return None;
            }
            out.push(KlondikeSnapshot {
                stock,
                waste,
                foundations,
                tableau,
                score,
                moves,
                cursor,
            });
        }
        self.undo_stack = out;
        Some(())
    }
}

#[derive(Clone, Copy)]
enum MoveDest {
    Foundation(usize),
    Tableau(usize),
}
