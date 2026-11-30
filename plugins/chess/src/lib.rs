//! Native & Web `Chess` (`Шахи`) plugin for UIPod:
//! Full FIDE ruleset, 4-level Pure-Rust non-blocking Alpha-Beta + Quiescence + PST AI,
//! `2P Pass & Play`, SAN move history, captured pieces, multi-step `Undo`, and auto-save.

pub mod ai;
pub mod board;
pub mod render;

use std::path::Path;

use uipod_plugin_sdk::puzzle_kit::{
    fmt_clock_sec, HudAudioState, KeyRepeat, NativeMenuDesc, NativeMenuRow, PluginCanvas,
};
use uipod_plugin_sdk::ui::{
    begin_screen, label_continue, label_exit, label_help, label_new_game, run_help_modal,
    HelpControl, NativeConfirmPopup, PluginHelpContent, PluginHelpModal, PopupAction,
};
use uipod_plugin_sdk::{btn, HostContext, MenuDirOutcome, MenuItem, PluginTheme};

use crate::ai::{AiLevel, ChessAiSearch};
use crate::board::{file_of, rank_of, sq_of, Color, GameStatus, Move, Piece, PieceKind, Position};
use crate::render::{render_chess_app, ChessRenderCache};

pub const PLUGIN_ID: &str = "chess";
pub const SAVE_KEY: &str = "chess_state.bin";
const SAVE_MAGIC: &[u8; 4] = b"UCH1";

pub const CHESS_HELP: PluginHelpContent = PluginHelpContent {
    title_en: "Chess",
    title_uk: "Шахи",
    controls: &[
        HelpControl::new("D-Pad", "Хрестовина", "Move board cursor", "Перемістити курсор"),
        HelpControl::same_key("A", "Select piece / Confirm move", "Обрати фігуру / Зробити хід"),
        HelpControl::same_key("B", "Deselect piece / Menu", "Скасувати вибір / Меню"),
        HelpControl::new("Y / L1", "Y / L1", "Undo last turn", "Скасувати останній хід"),
        HelpControl::same_key("X", "Flip board orientation", "Повернути дошку"),
    ],
    rules_en: &[
        "Full FIDE ruleset including castling, en passant, and promotion.",
        "Play against 4 AI difficulty levels or 2-player Pass & Play.",
    ],
    rules_uk: &[
        "Повні правила ФІДЕ включно з рокіровкою, взяттям на проході та перетворенням.",
        "Грайте проти 4 рівнів ШІ або вдвох на одному пристрої.",
    ],
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChessMode {
    VsAi { level: AiLevel, human_color: Color },
    PassAndPlay,
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SideChoice {
    White = 0,
    Black = 1,
    Random = 2,
}

impl SideChoice {
    pub const fn cycle(self, dir: i32) -> Self {
        let next = (self as i32 + dir).rem_euclid(3);
        match next {
            0 => Self::White,
            1 => Self::Black,
            _ => Self::Random,
        }
    }

    pub const fn label(self, uk: bool) -> &'static str {
        match (self, uk) {
            (Self::White, false) => "White",
            (Self::White, true) => "Білі",
            (Self::Black, false) => "Black",
            (Self::Black, true) => "Чорні",
            (Self::Random, false) => "Random",
            (Self::Random, true) => "Випадково",
        }
    }

    pub const fn resolve(self, seed: u64) -> Color {
        match self {
            Self::White => Color::White,
            Self::Black => Color::Black,
            Self::Random => {
                if (seed & 1) == 0 {
                    Color::White
                } else {
                    Color::Black
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct PendingPromotion {
    pub from: u8,
    pub to: u8,
    pub flag: u8,
    pub sel: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChessModal {
    None,
    Pause { sel: usize },
    NewGame { sel: usize, side_choice: SideChoice },
}

#[derive(Clone, Debug)]
struct PlyHistoryEntry {
    prev_pos: Position,
    prev_last_move: Option<Move>,
    mv: Move,
    san: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepOutcome {
    Continue,
    StateMutated,
    Exit,
}

pub struct ChessApp {
    pub mode: ChessMode,
    pub side_pref: SideChoice,
    pub pos: Position,
    pub status: GameStatus,
    pub cursor_sq: u8,
    pub selected_sq: Option<u8>,
    pub pending_promo: Option<PendingPromotion>,
    pub last_move: Option<Move>,
    pub flipped: bool,
    pub san_history: Vec<String>,
    pub elapsed_sec: u32,
    pub modal: ChessModal,
    pub help_modal: PluginHelpModal,
    pub result_popup: NativeConfirmPopup,
    pub uk_locale: bool,
    history: Vec<PlyHistoryEntry>,
    hash_history: Vec<u64>,
    cached_legal: Vec<Move>,
    ai_job: Option<ChessAiSearch>,
    sec_accum_ms: u32,
    seed_counter: u64,
}

impl ChessApp {
    pub fn new(seed: u64) -> Self {
        let pos = Position::startpos();
        let legal = pos.legal_moves();
        let h0 = pos.zobrist;
        Self {
            mode: ChessMode::VsAi {
                level: AiLevel::Club,
                human_color: Color::White,
            },
            side_pref: SideChoice::White,
            pos,
            status: GameStatus::Ongoing { in_check: false },
            cursor_sq: sq_of(4, 1), // e2
            selected_sq: None,
            pending_promo: None,
            last_move: None,
            flipped: false,
            san_history: Vec::new(),
            elapsed_sec: 0,
            modal: ChessModal::None,
            help_modal: PluginHelpModal::new(),
            result_popup: NativeConfirmPopup::new(),
            uk_locale: false,
            history: Vec::new(),
            hash_history: vec![h0],
            cached_legal: legal,
            ai_job: None,
            sec_accum_ms: 0,
            seed_counter: seed | 1,
        }
    }

    pub fn set_uk(&mut self, uk: bool) {
        if self.uk_locale != uk {
            self.uk_locale = uk;
            if self.result_popup.open {
                let sel = self.result_popup.selected;
                self.open_game_over_popup();
                self.result_popup.selected = sel;
            }
        }
    }

    fn open_game_over_popup(&mut self) {
        let uk = self.uk_locale;
        let (title, verdict) = match self.status {
            GameStatus::Checkmate { winner } => (
                if uk { "Шах і мат!" } else { "Checkmate!" },
                match (winner, uk) {
                    (Color::White, false) => "White Wins (1–0)",
                    (Color::White, true) => "Перемога білих (1–0)",
                    (Color::Black, false) => "Black Wins (0–1)",
                    (Color::Black, true) => "Перемога чорних (0–1)",
                },
            ),
            GameStatus::Stalemate => (
                if uk { "Пат!" } else { "Stalemate!" },
                if uk { "Нічия (½–½)" } else { "Draw (½–½)" },
            ),
            GameStatus::DrawFiftyMove => (
                if uk { "Нічия!" } else { "Draw!" },
                if uk { "Правило 50 ходів" } else { "50-Move Rule" },
            ),
            GameStatus::DrawThreefold => (
                if uk { "Нічия!" } else { "Draw!" },
                if uk { "Триразове повторення" } else { "Threefold Repetition" },
            ),
            GameStatus::DrawInsufficientMaterial => (
                if uk { "Нічия!" } else { "Draw!" },
                if uk { "Недостатньо матеріалу" } else { "Insufficient Material" },
            ),
            GameStatus::Ongoing { .. } => return,
        };
        let clock = fmt_clock_sec(self.elapsed_sec);
        let full_mv = (self.san_history.len() + 1) / 2;
        let stats = if uk {
            format!("{verdict}  •  Хід {full_mv}  •  {clock}")
        } else {
            format!("{verdict}  •  Move {full_mv}  •  {clock}")
        };
        let buttons = vec![
            (if uk { "Реванш" } else { "Rematch" }).to_string(),
            (if uk { "Скасувати" } else { "Undo" }).to_string(),
            label_exit(uk).to_string(),
        ];
        self.result_popup.open_result(title, stats, buttons);
    }

    pub fn start_new_game(&mut self, mode: ChessMode, salt: u64) {
        self.seed_counter = self
            .seed_counter
            .wrapping_add(0x9E37_79B9_7F4A_7C15 ^ salt)
            .rotate_left(13);
        let pos = Position::startpos();
        let flipped = matches!(
            mode,
            ChessMode::VsAi {
                human_color: Color::Black,
                ..
            }
        );
        self.mode = mode;
        self.pos = pos;
        self.status = GameStatus::Ongoing { in_check: false };
        self.cursor_sq = if flipped { sq_of(4, 6) } else { sq_of(4, 1) };
        self.selected_sq = None;
        self.pending_promo = None;
        self.last_move = None;
        self.flipped = flipped;
        self.san_history.clear();
        self.history.clear();
        self.hash_history = vec![pos.zobrist];
        self.cached_legal = pos.legal_moves();
        self.ai_job = None;
        self.elapsed_sec = 0;
        self.sec_accum_ms = 0;
        self.modal = ChessModal::None;
        self.help_modal.close();
        self.result_popup.close();
    }

    pub fn mode_badge<'a>(&self, uk: bool) -> &'a str {
        match self.mode {
            ChessMode::VsAi { level, .. } => level.badge(uk),
            ChessMode::PassAndPlay => {
                if uk {
                    "2 Гравці"
                } else {
                    "2P Pass & Play"
                }
            }
        }
    }

    #[inline]
    pub fn is_ai_turn(&self) -> bool {
        !self.status.is_over()
            && matches!(
                self.mode,
                ChessMode::VsAi { human_color, .. } if human_color != self.pos.side
            )
    }

    #[inline]
    pub fn is_ai_thinking(&self) -> bool {
        self.is_ai_turn() && self.modal == ChessModal::None
    }

    pub fn captures_b_immediately(&self) -> bool {
        true
    }

    pub fn legal_for_selected(&self) -> Vec<Move> {
        let Some(sq) = self.selected_sq else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for &mv in &self.cached_legal {
            if mv.from == sq && (mv.promo.is_none() || mv.promo == Some(PieceKind::Queen)) {
                out.push(mv);
            }
        }
        out
    }

    pub fn apply_move(&mut self, mv: Move) {
        let san = self.pos.format_san(mv, &self.cached_legal);
        let prev_pos = self.pos;
        let prev_last = self.last_move;
        let next_pos = self.pos.make_move(mv);

        self.history.push(PlyHistoryEntry {
            prev_pos,
            prev_last_move: prev_last,
            mv,
            san: san.clone(),
        });
        self.san_history.push(san);
        self.pos = next_pos;
        self.last_move = Some(mv);
        self.hash_history.push(next_pos.zobrist);
        self.selected_sq = None;
        self.pending_promo = None;
        self.ai_job = None;
        self.cached_legal = self.pos.legal_moves();
        self.status = self.pos.evaluate_status(&self.hash_history);
        if self.status.is_over() {
            self.open_game_over_popup();
        }
    }

    pub fn undo(&mut self) -> bool {
        if self.history.is_empty() {
            return false;
        }
        self.ai_job = None;
        self.selected_sq = None;
        self.pending_promo = None;
        self.result_popup.close();

        // In vs-AI mode, pop back to the human's turn (usually 2 plies)
        let plies_to_pop = match self.mode {
            ChessMode::PassAndPlay => 1,
            ChessMode::VsAi { human_color, .. } => {
                if self.pos.side == human_color && self.history.len() >= 2 {
                    2
                } else {
                    1
                }
            }
        };

        for _ in 0..plies_to_pop {
            if let Some(entry) = self.history.pop() {
                self.pos = entry.prev_pos;
                self.last_move = entry.prev_last_move;
                let _ = self.san_history.pop();
                let _ = self.hash_history.pop();
            }
        }
        self.cached_legal = self.pos.legal_moves();
        self.status = self.pos.evaluate_status(&self.hash_history);
        true
    }

    pub fn captured_and_advantage(&self) -> (Vec<PieceKind>, Vec<PieceKind>, i32) {
        let initial = [8i32, 2, 2, 2, 1]; // P, N, B, R, Q
        let mut counts = [[0i32; 5]; 2];
        let mut mat = [0i32; 2];

        for p in self.pos.squares.iter().flatten() {
            let ci = p.color as usize;
            mat[ci] += p.kind.material_pawns();
            if (p.kind as usize) < 5 {
                counts[ci][p.kind as usize] += 1;
            }
        }

        // Captured by White = missing Black pieces (ordered Q, R, B, N, P)
        let order = [
            PieceKind::Queen,
            PieceKind::Rook,
            PieceKind::Bishop,
            PieceKind::Knight,
            PieceKind::Pawn,
        ];
        let mut by_white = Vec::new();
        let mut by_black = Vec::new();
        for pk in order {
            let ki = pk as usize;
            let miss_b = (initial[ki] - counts[1][ki]).max(0);
            for _ in 0..miss_b {
                by_white.push(pk);
            }
            let miss_w = (initial[ki] - counts[0][ki]).max(0);
            for _ in 0..miss_w {
                by_black.push(pk);
            }
        }
        (by_white, by_black, mat[0] - mat[1])
    }

    pub fn suspend_to_menu(&mut self) -> StepOutcome {
        self.ai_job = None;
        if !self.help_modal.open
            && !self.result_popup.open
            && self.pending_promo.is_none()
            && self.modal == ChessModal::None
        {
            self.modal = ChessModal::Pause { sel: 0 };
        }
        StepOutcome::StateMutated
    }

    #[inline]
    pub fn elapsed_total_ms(&self) -> u64 {
        (self.elapsed_sec as u64) * 1_000 + (self.sec_accum_ms as u64)
    }

    #[inline]
    pub fn undo_depth(&self) -> usize {
        self.history.len()
    }

    pub fn step(&mut self, dt_ms: u32, pressed: u32, menu_requested: bool, salt: u64) -> StepOutcome {
        if (pressed & btn::SUSPEND_MENU) != 0 {
            return self.suspend_to_menu();
        }

        if self.help_modal.open {
            if menu_requested {
                self.help_modal.close();
            } else {
                self.help_modal
                    .handle_input(pressed, &CHESS_HELP, self.uk_locale);
            }
            return StepOutcome::Continue;
        }

        if self.modal != ChessModal::None {
            return self.step_modal(pressed, menu_requested, salt);
        }

        if self.result_popup.open {
            if menu_requested || (pressed & (btn::START | btn::MENU)) != 0 {
                self.result_popup.close();
                self.modal = ChessModal::Pause { sel: 0 };
                return StepOutcome::StateMutated;
            }
            match self.result_popup.handle_input(pressed) {
                PopupAction::Selected(0) => {
                    let mode = match self.mode {
                        ChessMode::PassAndPlay => ChessMode::PassAndPlay,
                        ChessMode::VsAi { level, .. } => ChessMode::VsAi {
                            level,
                            human_color: self.side_pref.resolve(self.seed_counter ^ salt),
                        },
                    };
                    self.start_new_game(mode, salt);
                    return StepOutcome::StateMutated;
                }
                PopupAction::Selected(1) => {
                    if self.undo() {
                        return StepOutcome::StateMutated;
                    }
                    self.result_popup.close();
                    return StepOutcome::Continue;
                }
                PopupAction::Selected(_) => return StepOutcome::Exit,
                PopupAction::Cancelled => {
                    self.result_popup.close();
                    return StepOutcome::Continue;
                }
                PopupAction::Moved | PopupAction::None => return StepOutcome::Continue,
            }
        }

        if !self.status.is_over() {
            self.sec_accum_ms += dt_ms;
            while self.sec_accum_ms >= 1000 {
                self.sec_accum_ms -= 1000;
                self.elapsed_sec = self.elapsed_sec.saturating_add(1);
            }
        }

        if menu_requested || (pressed & (btn::START | btn::MENU)) != 0 {
            self.ai_job = None;
            self.modal = ChessModal::Pause { sel: 0 };
            return StepOutcome::StateMutated;
        }

        if self.status.is_over() {
            if (pressed & btn::A) != 0 {
                self.open_game_over_popup();
                return StepOutcome::Continue;
            }
            if (pressed & btn::B) != 0 {
                self.modal = ChessModal::Pause { sel: 0 };
                return StepOutcome::StateMutated;
            }
            if (pressed & (btn::Y | btn::L)) != 0 && self.undo() {
                return StepOutcome::StateMutated;
            }
            if (pressed & btn::X) != 0 {
                self.flipped = !self.flipped;
                return StepOutcome::StateMutated;
            }
            return StepOutcome::Continue;
        }

        // Promotion Picker active
        if let Some(mut promo) = self.pending_promo {
            if (pressed & btn::B) != 0 {
                self.pending_promo = None;
                return StepOutcome::Continue;
            }
            if (pressed & (btn::LEFT | btn::UP)) != 0 {
                promo.sel = (promo.sel + 3) % 4;
                self.pending_promo = Some(promo);
                return StepOutcome::Continue;
            }
            if (pressed & (btn::RIGHT | btn::DOWN)) != 0 {
                promo.sel = (promo.sel + 1) % 4;
                self.pending_promo = Some(promo);
                return StepOutcome::Continue;
            }
            if (pressed & btn::A) != 0 {
                let chosen = PieceKind::PROMO_CHOICES[promo.sel];
                if let Some(&mv) = self.cached_legal.iter().find(|m| {
                    m.from == promo.from && m.to == promo.to && m.promo == Some(chosen)
                }) {
                    self.apply_move(mv);
                    return StepOutcome::StateMutated;
                }
                self.pending_promo = None;
            }
            return StepOutcome::Continue;
        }

        // Board orientation flip & Undo work anytime (even while AI thinks!)
        if (pressed & btn::X) != 0 {
            self.flipped = !self.flipped;
            return StepOutcome::StateMutated;
        }
        if (pressed & (btn::Y | btn::L)) != 0 {
            if self.undo() {
                return StepOutcome::StateMutated;
            }
            return StepOutcome::Continue;
        }

        // Non-blocking AI slice (~2,400 nodes per 16ms frame -> buttery 60 FPS!)
        if let ChessMode::VsAi { level, human_color } = self.mode {
            if !self.status.is_over() && self.pos.side != human_color {
                if (pressed & btn::B) != 0 {
                    self.ai_job = None;
                    self.modal = ChessModal::Pause { sel: 0 };
                    return StepOutcome::StateMutated;
                }
                let job = self.ai_job.get_or_insert_with(|| {
                    ChessAiSearch::start(
                        self.pos,
                        self.hash_history.clone(),
                        level,
                        self.seed_counter ^ salt,
                    )
                });
                let slice_nodes = match level {
                    AiLevel::Casual => 800,
                    AiLevel::Club => 2_200,
                    AiLevel::Master => 4_000,
                    AiLevel::Grandmaster => 5_500,
                };
                if let Some(ai_mv) = job.step_slice(slice_nodes) {
                    self.apply_move(ai_mv);
                    return StepOutcome::StateMutated;
                }
                return StepOutcome::Continue;
            }
        }

        // Human input
        if (pressed & btn::B) != 0 {
            if self.selected_sq.is_some() {
                self.selected_sq = None;
                return StepOutcome::Continue;
            }
            self.modal = ChessModal::Pause { sel: 0 };
            return StepOutcome::StateMutated;
        }

        let mut df = 0i32;
        let mut dr = 0i32;
        if (pressed & btn::LEFT) != 0 {
            df = if self.flipped { 1 } else { -1 };
        } else if (pressed & btn::RIGHT) != 0 {
            df = if self.flipped { -1 } else { 1 };
        } else if (pressed & btn::UP) != 0 {
            dr = if self.flipped { -1 } else { 1 };
        } else if (pressed & btn::DOWN) != 0 {
            dr = if self.flipped { 1 } else { -1 };
        }
        if df != 0 || dr != 0 {
            let nf = (file_of(self.cursor_sq) as i32 + df).rem_euclid(8) as usize;
            let nr = (rank_of(self.cursor_sq) as i32 + dr).rem_euclid(8) as usize;
            self.cursor_sq = sq_of(nf, nr);
            return StepOutcome::Continue;
        }

        if (pressed & btn::A) != 0 && !self.status.is_over() {
            let target = self.cursor_sq;
            if let Some(from) = self.selected_sq {
                if from == target {
                    self.selected_sq = None;
                    return StepOutcome::Continue;
                }
                // Check if legal move from -> target
                let matching: Vec<Move> = self
                    .cached_legal
                    .iter()
                    .copied()
                    .filter(|m| m.from == from && m.to == target)
                    .collect();
                if matching.len() > 1 && matching[0].promo.is_some() {
                    self.pending_promo = Some(PendingPromotion {
                        from,
                        to: target,
                        flag: matching[0].flag,
                        sel: 0,
                    });
                    return StepOutcome::Continue;
                } else if let Some(&mv) = matching.first() {
                    self.apply_move(mv);
                    return StepOutcome::StateMutated;
                }
            }

            // Select own piece if standing on one
            if let Some(p) = self.pos.squares[target as usize] {
                if p.color == self.pos.side {
                    self.selected_sq = Some(target);
                }
            }
        }

        StepOutcome::Continue
    }

    fn step_modal(&mut self, pressed: u32, menu_requested: bool, salt: u64) -> StepOutcome {
        let count = match self.modal {
            ChessModal::None => return StepOutcome::Continue,
            ChessModal::Pause { .. } => 5,
            ChessModal::NewGame { .. } => 6,
        };

        if menu_requested || (pressed & (btn::B | btn::START | btn::MENU)) != 0 {
            self.modal = match self.modal {
                ChessModal::NewGame { .. } => ChessModal::Pause { sel: 1 },
                _ => ChessModal::None,
            };
            return StepOutcome::Continue;
        }

        if let ChessModal::NewGame {
            sel: 5,
            ref mut side_choice,
        } = self.modal
        {
            if (pressed & btn::LEFT) != 0 {
                *side_choice = side_choice.cycle(-1);
                self.side_pref = *side_choice;
                return StepOutcome::Continue;
            }
            if (pressed & btn::RIGHT) != 0 {
                *side_choice = side_choice.cycle(1);
                self.side_pref = *side_choice;
                return StepOutcome::Continue;
            }
        }

        if (pressed & (btn::UP | btn::DOWN)) != 0 {
            let delta = if (pressed & btn::UP) != 0 {
                count - 1
            } else {
                1
            };
            match &mut self.modal {
                ChessModal::Pause { sel } | ChessModal::NewGame { sel, .. } => {
                    *sel = (*sel + delta) % count;
                }
                ChessModal::None => {}
            }
            return StepOutcome::Continue;
        }

        if (pressed & btn::A) == 0 {
            return StepOutcome::Continue;
        }

        match self.modal {
            ChessModal::Pause { sel } => match sel {
                0 => {
                    self.modal = ChessModal::None;
                    StepOutcome::Continue
                }
                1 => {
                    let cur_sel = match self.mode {
                        ChessMode::VsAi { level, .. } => level as usize,
                        ChessMode::PassAndPlay => 4,
                    };
                    self.modal = ChessModal::NewGame {
                        sel: cur_sel,
                        side_choice: self.side_pref,
                    };
                    StepOutcome::Continue
                }
                2 => {
                    let ok = self.undo();
                    self.modal = ChessModal::None;
                    if ok {
                        StepOutcome::StateMutated
                    } else {
                        StepOutcome::Continue
                    }
                }
                3 => {
                    self.modal = ChessModal::None;
                    self.help_modal.open();
                    StepOutcome::Continue
                }
                _ => StepOutcome::Exit,
            },
            ChessModal::NewGame {
                sel,
                mut side_choice,
            } => {
                if sel == 5 {
                    side_choice = side_choice.cycle(1);
                    self.side_pref = side_choice;
                    self.modal = ChessModal::NewGame { sel, side_choice };
                    return StepOutcome::Continue;
                }
                self.side_pref = side_choice;
                let mode = if sel == 4 {
                    ChessMode::PassAndPlay
                } else {
                    let lv = AiLevel::from_u8(sel as u8).unwrap_or(AiLevel::Club);
                    let hc = side_choice.resolve(self.seed_counter ^ salt);
                    ChessMode::VsAi {
                        level: lv,
                        human_color: hc,
                    }
                };
                self.start_new_game(mode, salt);
                StepOutcome::StateMutated
            }
            ChessModal::None => StepOutcome::Continue,
        }
    }

    #[inline]
    pub fn is_menu_open(&self) -> bool {
        self.modal != ChessModal::None && !self.help_modal.open
    }

    pub fn set_menu_sel(&mut self, sel: usize) {
        match &mut self.modal {
            ChessModal::Pause { sel: s } => *s = sel.min(4),
            ChessModal::NewGame { sel: s, .. } => *s = sel.min(5),
            ChessModal::None => {}
        }
    }

    pub fn native_menu(&self, uk: bool) -> Option<NativeMenuDesc> {
        if self.help_modal.open {
            return None;
        }
        match self.modal {
            ChessModal::None => None,
            ChessModal::Pause { sel } => Some(NativeMenuDesc {
                title: (if uk { "Шахи" } else { "Chess" }).to_string(),
                rows: vec![
                    NativeMenuRow::action(label_continue(uk)),
                    NativeMenuRow::submenu(if uk { "Нова партія" } else { label_new_game(false) }),
                    NativeMenuRow::action(if uk { "Скасувати" } else { "Undo" }),
                    NativeMenuRow::submenu(label_help(uk)),
                    NativeMenuRow::action(label_exit(uk)),
                ],
                sel: sel.min(4),
            }),
            ChessModal::NewGame { sel, side_choice } => Some(NativeMenuDesc {
                title: (if uk {
                    "Нова партія — Режим"
                } else {
                    "New Game — Mode"
                })
                .to_string(),
                rows: vec![
                    NativeMenuRow::action(AiLevel::Casual.title(uk)),
                    NativeMenuRow::action(AiLevel::Club.title(uk)),
                    NativeMenuRow::action(AiLevel::Master.title(uk)),
                    NativeMenuRow::action(AiLevel::Grandmaster.title(uk)),
                    NativeMenuRow::action(if uk {
                        "2 Гравці (На одному пристрої)"
                    } else {
                        "2 Players (Pass & Play)"
                    }),
                    NativeMenuRow::option(
                        if uk { "Ваша сторона" } else { "Play As" },
                        side_choice.label(uk),
                    ),
                ],
                sel: sel.min(5),
            }),
        }
    }

    pub fn render(
        &self,
        canvas: &mut dyn PluginCanvas,
        theme: PluginTheme,
        audio: &HudAudioState,
        cache: &mut ChessRenderCache,
        now_ms: u64,
        uk: bool,
    ) {
        render_chess_app(canvas, theme, self, audio, cache, now_ms, uk);
    }

    /// Serializes exact game state + full move stack (allowing multi-step Undo even after reload!).
    pub fn serialize(&self) -> Vec<u8> {
        let mut b = Vec::with_capacity(512);
        b.extend_from_slice(SAVE_MAGIC);
        match self.mode {
            ChessMode::VsAi { level, human_color } => {
                b.push(0);
                b.push(level as u8);
                b.push(human_color as u8);
            }
            ChessMode::PassAndPlay => {
                b.push(1);
                b.push(0);
                b.push(0);
            }
        }
        b.push(self.side_pref as u8);
        b.push(u8::from(self.flipped));
        b.push(self.cursor_sq);
        b.extend_from_slice(&self.elapsed_sec.to_le_bytes());

        // Replayable move list from startpos! (compact 4 bytes per ply, capped to 512 plies)
        let n = self.history.len().min(512) as u16;
        // If current game started from startpos (`history.first().prev_pos == startpos()`), store replay moves;
        // also store raw current `Position` snapshot so custom board states roundtrip cleanly too!
        write_position(&mut b, &self.pos);
        b.extend_from_slice(&n.to_le_bytes());
        let skip = self.history.len().saturating_sub(n as usize);
        for entry in &self.history[skip..] {
            write_position(&mut b, &entry.prev_pos);
            b.push(entry.mv.from);
            b.push(entry.mv.to);
            b.push(entry.mv.promo.map_or(255, |p| p as u8));
            b.push(entry.mv.flag);
            let sb = entry.san.as_bytes();
            let sl = sb.len().min(15) as u8;
            b.push(sl);
            b.extend_from_slice(&sb[..sl as usize]);
        }
        b.extend_from_slice(b"UCH2");
        b.extend_from_slice(&self.sec_accum_ms.to_le_bytes());
        b
    }

    pub fn deserialize(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < 16 || &bytes[..4] != SAVE_MAGIC {
            return None;
        }
        let mut p = 4usize;
        let rd_u8 = |p: &mut usize| -> Option<u8> {
            let v = *bytes.get(*p)?;
            *p += 1;
            Some(v)
        };
        let rd_u16 = |p: &mut usize| -> Option<u16> {
            let s = bytes.get(*p..*p + 2)?;
            *p += 2;
            Some(u16::from_le_bytes([s[0], s[1]]))
        };
        let rd_u32 = |p: &mut usize| -> Option<u32> {
            let s = bytes.get(*p..*p + 4)?;
            *p += 4;
            Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
        };

        let mk = rd_u8(&mut p)?;
        let ma = rd_u8(&mut p)?;
        let mb = rd_u8(&mut p)?;
        let mode = if mk == 0 {
            ChessMode::VsAi {
                level: AiLevel::from_u8(ma)?,
                human_color: Color::from_u8(mb)?,
            }
        } else {
            ChessMode::PassAndPlay
        };
        let side_pref = match rd_u8(&mut p)? {
            0 => SideChoice::White,
            1 => SideChoice::Black,
            _ => SideChoice::Random,
        };
        let flipped = rd_u8(&mut p)? != 0;
        let cursor_sq = rd_u8(&mut p)?.min(63);
        let elapsed_sec = rd_u32(&mut p)?;

        let pos = read_position(bytes, &mut p)?;
        let hist_len = rd_u16(&mut p)? as usize;
        if hist_len > 512 {
            return None;
        }
        let mut history: Vec<PlyHistoryEntry> = Vec::with_capacity(hist_len);
        let mut san_history: Vec<String> = Vec::with_capacity(hist_len);
        let mut hash_history: Vec<u64> = Vec::with_capacity(hist_len + 1);

        for i in 0..hist_len {
            let prev_pos = read_position(bytes, &mut p)?;
            if i == 0 {
                hash_history.push(prev_pos.zobrist);
            }
            let from = rd_u8(&mut p)?;
            let to = rd_u8(&mut p)?;
            if from >= 64 || to >= 64 {
                return None;
            }
            let pr_raw = rd_u8(&mut p)?;
            let promo = if pr_raw == 255 {
                None
            } else {
                Some(PieceKind::from_u8(pr_raw)?)
            };
            let flag = rd_u8(&mut p)?;
            let sl = rd_u8(&mut p)? as usize;
            let s_bytes = bytes.get(p..p + sl)?;
            p += sl;
            let san = String::from_utf8_lossy(s_bytes).into_owned();
            let mv = Move {
                from,
                to,
                promo,
                flag,
            };
            let prev_last_move = history.last().map(|e| e.mv);
            let after_z = prev_pos.make_move(mv).zobrist;
            hash_history.push(after_z);
            san_history.push(san.clone());
            history.push(PlyHistoryEntry {
                prev_pos,
                prev_last_move,
                mv,
                san,
            });
        }
        if hash_history.is_empty() {
            hash_history.push(pos.zobrist);
        }
        let last_move = history.last().map(|e| e.mv);
        let cached_legal = pos.legal_moves();
        let status = pos.evaluate_status(&hash_history);

        let mut sec_accum_ms = 0u32;
        if bytes.len() >= p + 8 && &bytes[p..p + 4] == b"UCH2" {
            sec_accum_ms = u32::from_le_bytes([
                bytes[p + 4],
                bytes[p + 5],
                bytes[p + 6],
                bytes[p + 7],
            ])
            .min(999);
        }

        Some(Self {
            mode,
            side_pref,
            pos,
            status,
            cursor_sq,
            selected_sq: None,
            pending_promo: None,
            last_move,
            flipped,
            san_history,
            elapsed_sec,
            modal: ChessModal::None,
            help_modal: PluginHelpModal::new(),
            result_popup: NativeConfirmPopup::new(),
            uk_locale: false,
            history,
            hash_history,
            cached_legal,
            ai_job: None,
            sec_accum_ms,
            seed_counter: pos.zobrist | 1,
        })
    }
}

fn write_position(out: &mut Vec<u8>, pos: &Position) {
    for cell in &pos.squares {
        out.push(cell.map_or(0, Piece::to_byte));
    }
    out.push(pos.side as u8);
    out.push(pos.castling);
    out.push(pos.ep_sq.unwrap_or(255));
    out.extend_from_slice(&pos.halfmove_clock.to_le_bytes());
    out.extend_from_slice(&pos.fullmove_number.to_le_bytes());
}

fn read_position(bytes: &[u8], p: &mut usize) -> Option<Position> {
    let raw_sq = bytes.get(*p..*p + 64)?;
    *p += 64;
    let mut squares = [None; 64];
    for (i, &b) in raw_sq.iter().enumerate() {
        if b != 0 {
            squares[i] = Some(Piece::from_byte(b)?);
        }
    }
    let meta = bytes.get(*p..*p + 7)?;
    *p += 7;
    let side = Color::from_u8(meta[0])?;
    let castling = meta[1] & 0x0F;
    let ep_sq = if meta[2] < 64 { Some(meta[2]) } else { None };
    let halfmove_clock = u16::from_le_bytes([meta[3], meta[4]]);
    let fullmove_number = u16::from_le_bytes([meta[5], meta[6]]).max(1);
    let mut pos = Position {
        squares,
        side,
        castling,
        ep_sq,
        halfmove_clock,
        fullmove_number,
        zobrist: 0,
    };
    pos.zobrist = pos.compute_zobrist();
    Some(pos)
}

pub fn run_chess(ctx: &mut HostContext<'_>, _file: Option<&Path>) -> i32 {
    let boot_ms = ctx.ticks_ms();
    let mut app = ctx
        .load_plugin_data(PLUGIN_ID, SAVE_KEY)
        .and_then(|b| ChessApp::deserialize(&b))
        .unwrap_or_else(|| ChessApp::new(boot_ms ^ 0xC4E5_5A17_BEEF_1234));
    app.set_uk(ctx.is_ukrainian());

    let mut cache = ChessRenderCache::default();
    let mut audio = HudAudioState::default();
    let mut repeater = KeyRepeat::default();
    let mut prev_ms = boot_ms;

    loop {
        app.set_uk(ctx.is_ukrainian());
        while let Some(menu) = app.native_menu(ctx.is_ukrainian()) {
            let sdk_items: Vec<MenuItem<'_>> = menu
                .rows
                .iter()
                .map(|r| {
                    if let Some(ref v) = r.value {
                        MenuItem::option(&r.label, v)
                    } else if r.has_chevron {
                        MenuItem::submenu(&r.label)
                    } else {
                        MenuItem::action(&r.label)
                    }
                })
                .collect();
            match ctx.show_menu_dir(&menu.title, &sdk_items, menu.sel) {
                MenuDirOutcome::Activated { index, dir } => {
                    if matches!(app.modal, ChessModal::Pause { .. }) && index == 3 && dir >= 0 {
                        app.set_menu_sel(3);
                        if run_help_modal(ctx, &CHESS_HELP) {
                            let _ = ctx.save_plugin_data(PLUGIN_ID, SAVE_KEY, &app.serialize());
                            return 0;
                        }
                        prev_ms = ctx.ticks_ms();
                        repeater.reset();
                        continue;
                    }
                    app.set_menu_sel(index);
                    let mask = if dir < 0 {
                        btn::LEFT
                    } else if dir > 0 {
                        btn::RIGHT
                    } else {
                        btn::A
                    };
                    match app.step(16, mask, false, ctx.ticks_ms()) {
                        StepOutcome::Continue => {}
                        StepOutcome::StateMutated => {
                            let _ = ctx.save_plugin_data(PLUGIN_ID, SAVE_KEY, &app.serialize());
                        }
                        StepOutcome::Exit => {
                            let _ = ctx.save_plugin_data(PLUGIN_ID, SAVE_KEY, &app.serialize());
                            return 0;
                        }
                    }
                }
                MenuDirOutcome::Cancelled => {
                    if app.step(16, btn::B, false, ctx.ticks_ms()) == StepOutcome::Exit {
                        let _ = ctx.save_plugin_data(PLUGIN_ID, SAVE_KEY, &app.serialize());
                        return 0;
                    }
                }
                MenuDirOutcome::ForceExit => {
                    let _ = ctx.save_plugin_data(PLUGIN_ID, SAVE_KEY, &app.serialize());
                    return 0;
                }
            }
            prev_ms = ctx.ticks_ms();
            repeater.reset();
        }

        let now_ms = ctx.ticks_ms();
        let dt_ms = (now_ms.saturating_sub(prev_ms)).clamp(1, 100) as u32;
        prev_ms = now_ms;

        audio.sync_from_host(ctx, now_ms);
        let uk = ctx.is_ukrainian();
        app.set_uk(uk);
        let hdr_title = if app.help_modal.open {
            CHESS_HELP.header_title(uk)
        } else {
            ctx.tr("Chess", "Шахи").to_string()
        };
        let t = begin_screen(ctx, &hdr_title);
        app.render(ctx, t, &audio, &mut cache, now_ms, uk);
        ctx.present();

        // Poll quickly (4ms) while AI is computing slices, or 16ms during human turn
        let wait = if app.is_ai_thinking() { 2 } else { 16 };
        let inp = ctx.poll_input(wait);
        if inp.should_exit {
            let _ = ctx.save_plugin_data(PLUGIN_ID, SAVE_KEY, &app.serialize());
            return 0;
        }

        let eff_pressed = repeater.filter(inp.pressed, inp.held, ctx.ticks_ms(), false);
        match app.step(dt_ms, eff_pressed, inp.menu_requested, now_ms) {
            StepOutcome::Continue => {}
            StepOutcome::StateMutated => {
                let _ = ctx.save_plugin_data(PLUGIN_ID, SAVE_KEY, &app.serialize());
            }
            StepOutcome::Exit => {
                let _ = ctx.save_plugin_data(PLUGIN_ID, SAVE_KEY, &app.serialize());
                return 0;
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
uipod_plugin_sdk::uipod_declare_plugin! {
    id: "chess",
    name: "Chess",
    name_uk: "Шахи",
    author: "UIPod",
    version: "0.1.0",
    category: uipod_plugin_sdk::PluginCategory::Game,
    kind: uipod_plugin_sdk::PluginKind::MenuDriven,
    extensions: "",
    entry: run_chess,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::{choose_ai_move, AiLevel};
    use crate::board::{mv_flag, sq_of, Color, GameStatus, Piece, PieceKind, Position, CASTLE_WK, CASTLE_WQ};
    use std::time::Instant;

    fn find_mv(pos: &Position, from: (usize, usize), to: (usize, usize), promo: Option<PieceKind>) -> Move {
        let f = sq_of(from.0, from.1);
        let t = sq_of(to.0, to.1);
        pos.legal_moves()
            .into_iter()
            .find(|m| m.from == f && m.to == t && m.promo == promo)
            .expect("expected move to be legal")
    }

    #[test]
    fn startpos_perft_1_2_3_exact() {
        let start = Position::startpos();
        assert_eq!(start.perft(1), 20);
        assert_eq!(start.perft(2), 400);
        assert_eq!(start.perft(3), 8_902);
    }

    #[test]
    fn castling_en_passant_promotion_and_scholars_mate() {
        // 1. Scholar's Mate (`1. e4 e5 2. Qh5 Nc6 3. Bc4 Nf6?? 4. Qxf7#`)
        let mut app = ChessApp::new(42);
        app.start_new_game(ChessMode::PassAndPlay, 1);
        let moves = [
            ((4, 1), (4, 3)), // e2e4
            ((4, 6), (4, 4)), // e7e5
            ((3, 0), (7, 4)), // Qd1h5
            ((1, 7), (2, 5)), // Nb8c6
            ((5, 0), (2, 3)), // Bf1c4
            ((6, 7), (5, 5)), // Ng8f6
            ((7, 4), (5, 6)), // Qh5xf7#
        ];
        for (fr, to) in moves {
            let mv = find_mv(&app.pos, fr, to, None);
            app.apply_move(mv);
        }
        assert_eq!(
            app.status,
            GameStatus::Checkmate {
                winner: Color::White
            }
        );
        assert_eq!(app.san_history.last().unwrap(), "Qxf7#");

        // 2. En Passant (`1. e4 a6 2. e5 d5 3. exd6`)
        let mut p = Position::startpos();
        p = p.make_move(find_mv(&p, (4, 1), (4, 3), None));
        p = p.make_move(find_mv(&p, (0, 6), (0, 5), None));
        p = p.make_move(find_mv(&p, (4, 3), (4, 4), None));
        p = p.make_move(find_mv(&p, (3, 6), (3, 4), None));
        let ep = find_mv(&p, (4, 4), (3, 5), None);
        assert_eq!(ep.flag, mv_flag::EP_CAPTURE);
        p = p.make_move(ep);
        assert_eq!(p.squares[sq_of(3, 5) as usize], Some(Piece::new(Color::White, PieceKind::Pawn)));
        assert_eq!(p.squares[sq_of(3, 4) as usize], None);

        // 3. Kingside & Queenside Castling + transit-square attack prevention
        let mut cp = Position {
            squares: [None; 64],
            side: Color::White,
            castling: CASTLE_WK | CASTLE_WQ,
            ep_sq: None,
            halfmove_clock: 0,
            fullmove_number: 1,
            zobrist: 0,
        };
        cp.squares[sq_of(4, 0) as usize] = Some(Piece::new(Color::White, PieceKind::King));
        cp.squares[sq_of(0, 0) as usize] = Some(Piece::new(Color::White, PieceKind::Rook));
        cp.squares[sq_of(7, 0) as usize] = Some(Piece::new(Color::White, PieceKind::Rook));
        cp.squares[sq_of(4, 7) as usize] = Some(Piece::new(Color::Black, PieceKind::King));
        cp.zobrist = cp.compute_zobrist();

        let ck = find_mv(&cp, (4, 0), (6, 0), None);
        let cq = find_mv(&cp, (4, 0), (2, 0), None);
        assert_eq!(ck.flag, mv_flag::CASTLE_K);
        assert_eq!(cq.flag, mv_flag::CASTLE_Q);
        let after_ck = cp.make_move(ck);
        assert_eq!(after_ck.squares[sq_of(6, 0) as usize], Some(Piece::new(Color::White, PieceKind::King)));
        assert_eq!(after_ck.squares[sq_of(5, 0) as usize], Some(Piece::new(Color::White, PieceKind::Rook)));

        // Put Black Rook on f8 (`(5, 7)`) attacking transit square f1 (`(5, 0)`) -> O-O illegal, O-O-O still legal!
        cp.squares[sq_of(5, 7) as usize] = Some(Piece::new(Color::Black, PieceKind::Rook));
        let leg = cp.legal_moves();
        assert!(!leg.iter().any(|m| m.flag == mv_flag::CASTLE_K));
        assert!(leg.iter().any(|m| m.flag == mv_flag::CASTLE_Q));

        // 4. Pawn Promotion (all 4 choices generated & applied)
        let mut pp = Position {
            squares: [None; 64],
            side: Color::White,
            castling: 0,
            ep_sq: None,
            halfmove_clock: 0,
            fullmove_number: 1,
            zobrist: 0,
        };
        pp.squares[sq_of(4, 0) as usize] = Some(Piece::new(Color::White, PieceKind::King));
        pp.squares[sq_of(7, 7) as usize] = Some(Piece::new(Color::Black, PieceKind::King));
        pp.squares[sq_of(0, 6) as usize] = Some(Piece::new(Color::White, PieceKind::Pawn));
        pp.zobrist = pp.compute_zobrist();
        let promos: Vec<Move> = pp
            .legal_moves()
            .into_iter()
            .filter(|m| m.from == sq_of(0, 6) && m.to == sq_of(0, 7))
            .collect();
        assert_eq!(promos.len(), 4);
        let qm = find_mv(&pp, (0, 6), (0, 7), Some(PieceKind::Knight));
        let promoted = pp.make_move(qm);
        assert_eq!(
            promoted.squares[sq_of(0, 7) as usize],
            Some(Piece::new(Color::White, PieceKind::Knight))
        );
    }

    #[test]
    fn ai_all_4_levels_under_budget_and_save_roundtrip() {
        let mut app = ChessApp::new(999);
        let e2e4 = find_mv(&app.pos, (4, 1), (4, 3), None);
        app.apply_move(e2e4);

        for level in AiLevel::ALL {
            let t0 = Instant::now();
            let mv = choose_ai_move(&app.pos, &app.hash_history, level, 12345)
                .expect("AI must produce a move");
            let elapsed = t0.elapsed().as_millis();
            assert!(app.pos.legal_moves().contains(&mv));
            // Generous CI margin over 250ms/500ms even in unoptimized `cargo test` debug builds
            let max_ms = if cfg!(debug_assertions) { 1500 } else { 600 };
            assert!(
                elapsed <= max_ms,
                "AI {level:?} took {elapsed}ms (limit {max_ms}ms)"
            );
        }

        // Save/load roundtrip + Undo after reload
        let reply = choose_ai_move(&app.pos, &app.hash_history, AiLevel::Club, 77).unwrap();
        app.apply_move(reply);
        assert_eq!(app.san_history.len(), 2);

        let raw = app.serialize();
        let mut restored = ChessApp::deserialize(&raw).expect("chess roundtrip");
        assert_eq!(restored.san_history, app.san_history);
        assert_eq!(restored.pos.zobrist, app.pos.zobrist);
        assert!(restored.undo()); // Undoes full turn pair in VsAi mode!
        assert_eq!(restored.san_history.len(), 0);
        assert_eq!(restored.pos.zobrist, Position::startpos().zobrist);
    }

    #[test]
    fn centered_playfield_system_header_and_help_menu_contract() {
        use crate::render::{ChessRenderCache, LAYOUT};
        let board_left = LAYOUT.board_x;
        let board_right = LAYOUT.board_x + LAYOUT.board_px;
        assert!(
            (board_left - (1024.0 - board_right)).abs() <= 4.0,
            "Chess playfield not centered: left={board_left}, right_margin={}",
            1024.0 - board_right
        );

        let mut app = ChessApp::new(2026);
        app.step(16, btn::START, true, 1);
        let desc = app.native_menu(false).expect("pause menu open");
        assert!(desc.rows.iter().any(|r| r.label == "Help"));

        struct CheckCanvas {
            header_title: Option<String>,
            min_fsz: f32,
        }
        impl PluginCanvas for CheckCanvas {
            fn fill_rect(&mut self, _: f32, _: f32, _: f32, _: f32, _: f32, _: u32) {}
            fn stroke_rect(&mut self, _: f32, _: f32, _: f32, _: f32, _: f32, _: f32, _: u32) {}
            fn fill_circle(&mut self, _: f32, _: f32, _: f32, _: u32) {}
            fn draw_line(&mut self, _: f32, _: f32, _: f32, _: f32, _: f32, _: u32) {}
            fn draw_text(
                &mut self,
                _: f32,
                y: f32,
                text: &str,
                font_size: f32,
                _: uipod_plugin_sdk::FontWeight,
                _: uipod_plugin_sdk::TextAlign,
                _: u32,
            ) -> f32 {
                if y < 100.0 && font_size == 48.0 {
                    self.header_title = Some(text.to_string());
                }
                self.min_fsz = self.min_fsz.min(font_size);
                (text.len() as f32) * font_size * 0.5
            }
            fn measure_text(&mut self, text: &str, font_size: f32, _: uipod_plugin_sdk::FontWeight) -> f32 {
                (text.len() as f32) * font_size * 0.5
            }
            fn draw_rgba_image(&mut self, _: u64, _: u32, _: u32, _: &[u8], _: f32, _: f32, _: f32, _: f32, _: f32) {}
        }

        let app_live = ChessApp::new(2026);
        let mut canvas = CheckCanvas {
            header_title: None,
            min_fsz: 999.0,
        };
        let mut cache = ChessRenderCache::default();
        app_live.render(
            &mut canvas,
            PluginTheme { bg: 0xD8E2CE, fg: 0x162014, fg1: 0xA6B59B, fg2: 0x4E6147 },
            &HudAudioState::default(),
            &mut cache,
            0,
            false,
        );
        assert_eq!(canvas.header_title.as_deref(), Some("Chess"));
        assert!(canvas.min_fsz >= 24.0, "unexpected micro-font {}", canvas.min_fsz);
    }

    #[test]
    fn power_suspend_atomic_autosave_restores_board_move_stack_timer_and_idempotent_menu() {
        let tmp = std::env::temp_dir().join(format!(
            "uipod_chess_suspend_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let state_path = tmp.join(SAVE_KEY);

        let mut app = ChessApp::new(2026_11_30);
        app.start_new_game(ChessMode::PassAndPlay, 7);
        let start_squares = app.pos.squares;

        let mv1 = app.cached_legal[0];
        app.apply_move(mv1);
        let after_one_squares = app.pos.squares;
        let mv2 = app.cached_legal[0];
        app.apply_move(mv2);
        assert_eq!(app.step(4_320, 0, false, 8), StepOutcome::Continue);
        assert_eq!(app.undo_depth(), 2);
        assert_eq!(app.elapsed_total_ms(), 4_320);
        assert!(!app.is_menu_open());

        // Dispatch POWER pre-sleep (`btn::SUSPEND_MENU`) without exiting
        let out = app.step(16, btn::SUSPEND_MENU, false, 9);
        assert_eq!(out, StepOutcome::StateMutated);
        assert!(uipod_plugin_sdk::write_atomic_synced(
            &state_path,
            &app.serialize()
        ));
        assert!(state_path.is_file(), "chess_state.bin must exist immediately");
        assert!(!tmp.join("chess_state.bin.tmp").exists());
        assert!(app.is_menu_open());
        assert_eq!(app.elapsed_total_ms(), 4_320);

        // Idempotent second suspend while menu is already open
        assert_eq!(
            app.step(16, btn::SUSPEND_MENU, false, 10),
            StepOutcome::StateMutated
        );
        assert!(app.is_menu_open());

        let raw = std::fs::read(&state_path).unwrap();
        let mut restored = ChessApp::deserialize(&raw).expect("deserialize chess_state.bin");
        assert_eq!(restored.pos.squares, app.pos.squares);
        assert_eq!(restored.undo_depth(), 2);
        assert_eq!(restored.elapsed_total_ms(), 4_320);
        assert!(restored.undo());
        assert_eq!(restored.pos.squares, after_one_squares);
        assert!(restored.undo());
        assert_eq!(restored.pos.squares, start_squares);

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
