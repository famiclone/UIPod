//! Native & Web `Solitaire` (`Пасьянс`) plugin for UIPod:
//! `Klondike (Draw 1)`, `Klondike (Draw 3)`, and arcade `TriPeaks` (`Три піки`).

pub mod cards;
pub mod klondike;
pub mod render;
pub mod tripeaks;

use std::path::Path;

use uipod_plugin_sdk::puzzle_kit::{
    fmt_clock_sec, HudAudioState, KeyRepeat, NativeMenuDesc, NativeMenuRow, PluginCanvas,
};
use uipod_plugin_sdk::ui::{
    begin_screen, label_continue, label_exit, label_help, label_new_game, run_help_modal,
    HelpControl, NativeConfirmPopup, PluginHelpContent, PluginHelpModal, PopupAction,
};
use uipod_plugin_sdk::{btn, HostContext, MenuDirOutcome, MenuItem, PluginTheme};

use crate::cards::{BinReader, BinWriter};
use crate::klondike::KlondikeGame;
use crate::render::{render_solitaire_suite, SolitaireRenderCache};
use crate::tripeaks::TriPeaksGame;

pub const PLUGIN_ID: &str = "solitaire";
pub const SAVE_KEY: &str = "solitaire_state.bin";
const SAVE_MAGIC: &[u8; 4] = b"USL1";

pub const SOLITAIRE_HELP: PluginHelpContent = PluginHelpContent {
    title_en: "Solitaire",
    title_uk: "Пасьянс",
    controls: &[
        HelpControl::new("D-Pad", "Хрестовина", "Navigate piles & cards", "Навігація між картами"),
        HelpControl::same_key("A", "Pick / Place / Draw card", "Взяти / Покласти / З колоди"),
        HelpControl::same_key("X", "Smart Auto-Move / Draw stock", "Авто-хід / Карта з колоди"),
        HelpControl::new("Y / L1", "Y / L1", "Undo last move", "Скасувати останній хід"),
        HelpControl::same_key("R1", "Auto-Complete (Klondike)", "Автозбір (Косинка)"),
    ],
    rules_en: &[
        "Klondike: Build descending alternating-color stacks and ascending suit foundations.",
        "TriPeaks: Clear cards ±1 from the active waste card (King wraps to Ace).",
    ],
    rules_uk: &[
        "Косинка: Складайте карти за спаданням з чергуванням кольорів та в будинки за мастю.",
        "Три піки: Знімайте відкриті карти на ±1 від поточної карти (Король переходить у Туз).",
    ],
};

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SolitaireMode {
    KlondikeDraw1 = 0,
    KlondikeDraw3 = 1,
    TriPeaks = 2,
}

impl SolitaireMode {
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::KlondikeDraw1),
            1 => Some(Self::KlondikeDraw3),
            2 => Some(Self::TriPeaks),
            _ => None,
        }
    }

    pub const fn title(self, uk: bool) -> &'static str {
        match (self, uk) {
            (Self::KlondikeDraw1, false) => "Klondike — Draw 1",
            (Self::KlondikeDraw1, true) => "Косинка — По 1 карті",
            (Self::KlondikeDraw3, false) => "Klondike — Draw 3",
            (Self::KlondikeDraw3, true) => "Косинка — По 3 карти",
            (Self::TriPeaks, false) => "TriPeaks",
            (Self::TriPeaks, true) => "Три піки",
        }
    }

    pub const fn short_badge(self, uk: bool) -> &'static str {
        match (self, uk) {
            (Self::KlondikeDraw1, false) => "Klondike (1)",
            (Self::KlondikeDraw1, true) => "Косинка (1)",
            (Self::KlondikeDraw3, false) => "Klondike (3)",
            (Self::KlondikeDraw3, true) => "Косинка (3)",
            (Self::TriPeaks, false) => "TriPeaks",
            (Self::TriPeaks, true) => "Три піки",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SolitaireModal {
    None,
    Pause { sel: usize },
    NewGame { sel: usize },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SolitairePopupKind {
    None,
    KlondikeWon,
    TriPeaksCleared,
    TriPeaksDeadEnd,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepOutcome {
    Continue,
    StateMutated,
    Exit,
}

pub struct SolitaireSuite {
    pub mode: SolitaireMode,
    pub klondike: KlondikeGame,
    pub tripeaks: TriPeaksGame,
    pub high_scores: [u32; 3],
    pub elapsed_sec: u32,
    pub modal: SolitaireModal,
    pub help_modal: PluginHelpModal,
    pub result_popup: NativeConfirmPopup,
    pub uk_locale: bool,
    popup_kind: SolitairePopupKind,
    popup_dismissed: bool,
    seed_counter: u64,
    sec_accum_ms: u32,
    autocomp_accum_ms: u32,
}

impl SolitaireSuite {
    pub fn new(seed: u64) -> Self {
        let s = seed | 1;
        Self {
            mode: SolitaireMode::KlondikeDraw1,
            klondike: KlondikeGame::new(1, s),
            tripeaks: TriPeaksGame::new(s.wrapping_add(0x517C_C1B7_2722_0A95)),
            high_scores: [0; 3],
            elapsed_sec: 0,
            modal: SolitaireModal::None,
            help_modal: PluginHelpModal::new(),
            result_popup: NativeConfirmPopup::new(),
            uk_locale: false,
            popup_kind: SolitairePopupKind::None,
            popup_dismissed: false,
            seed_counter: s,
            sec_accum_ms: 0,
            autocomp_accum_ms: 0,
        }
    }

    pub fn set_uk(&mut self, uk: bool) {
        if self.uk_locale != uk {
            self.uk_locale = uk;
            if self.result_popup.open {
                let sel = self.result_popup.selected;
                self.open_popup_for_kind(self.popup_kind);
                self.result_popup.selected = sel;
            }
        }
    }

    fn desired_popup_kind(&self) -> SolitairePopupKind {
        match self.mode {
            SolitaireMode::KlondikeDraw1 | SolitaireMode::KlondikeDraw3 if self.klondike.won => {
                SolitairePopupKind::KlondikeWon
            }
            SolitaireMode::TriPeaks if self.tripeaks.round_cleared => {
                SolitairePopupKind::TriPeaksCleared
            }
            SolitaireMode::TriPeaks if self.tripeaks.no_more_moves => {
                SolitairePopupKind::TriPeaksDeadEnd
            }
            _ => SolitairePopupKind::None,
        }
    }

    fn sync_end_popup(&mut self) {
        let want = self.desired_popup_kind();
        if want == SolitairePopupKind::None {
            self.result_popup.close();
            self.popup_kind = SolitairePopupKind::None;
            self.popup_dismissed = false;
        } else if self.popup_kind != want && !self.popup_dismissed {
            self.open_popup_for_kind(want);
        }
    }

    fn open_popup_for_kind(&mut self, kind: SolitairePopupKind) {
        let uk = self.uk_locale;
        let score = self.current_score();
        let best = self.best_for(self.mode);
        let clock = fmt_clock_sec(self.elapsed_sec);
        self.popup_kind = kind;
        self.popup_dismissed = false;
        match kind {
            SolitairePopupKind::None => {
                self.result_popup.close();
            }
            SolitairePopupKind::KlondikeWon => {
                let stats = if uk {
                    format!("Рахунок: {score}  •  Рекорд: {best}  •  {clock}")
                } else {
                    format!("Score: {score}  •  Best: {best}  •  {clock}")
                };
                self.result_popup.open_result(
                    if uk { "Перемога!" } else { "Victory!" },
                    stats,
                    vec![
                        label_new_game(uk).to_string(),
                        (if uk { "Режим" } else { "Mode" }).to_string(),
                        label_exit(uk).to_string(),
                    ],
                );
            }
            SolitairePopupKind::TriPeaksCleared => {
                let stats = if uk {
                    format!(
                        "Рахунок: {score}  •  Серія x{}  •  {clock}",
                        self.tripeaks.best_streak
                    )
                } else {
                    format!(
                        "Score: {score}  •  Best x{}  •  {clock}",
                        self.tripeaks.best_streak
                    )
                };
                self.result_popup.open_result(
                    if uk {
                        "Усі 3 піки очищено!"
                    } else {
                        "All 3 Peaks Cleared!"
                    },
                    stats,
                    vec![
                        (if uk { "Далі" } else { "Next Deal" }).to_string(),
                        label_new_game(uk).to_string(),
                        label_exit(uk).to_string(),
                    ],
                );
            }
            SolitairePopupKind::TriPeaksDeadEnd => {
                let stats = if uk {
                    format!("Рахунок: {score}  •  Рекорд: {best}")
                } else {
                    format!("Score: {score}  •  Best: {best}")
                };
                self.result_popup.open_result(
                    if uk {
                        "Ходів більше немає"
                    } else {
                        "No More Moves"
                    },
                    stats,
                    vec![
                        (if uk { "Скасувати" } else { "Undo" }).to_string(),
                        label_new_game(uk).to_string(),
                        label_exit(uk).to_string(),
                    ],
                );
            }
        }
    }

    fn next_seed(&mut self, salt: u64) -> u64 {
        self.seed_counter = self
            .seed_counter
            .wrapping_add(0x9E37_79B9_7F4A_7C15 ^ salt)
            .rotate_left(17);
        self.seed_counter
    }

    pub fn start_mode(&mut self, mode: SolitaireMode, salt: u64) {
        let seed = self.next_seed(salt);
        self.mode = mode;
        self.elapsed_sec = 0;
        self.sec_accum_ms = 0;
        self.autocomp_accum_ms = 0;
        self.modal = SolitaireModal::None;
        self.help_modal.close();
        self.result_popup.close();
        self.popup_kind = SolitairePopupKind::None;
        self.popup_dismissed = false;
        match mode {
            SolitaireMode::KlondikeDraw1 => {
                self.klondike = KlondikeGame::new(1, seed);
            }
            SolitaireMode::KlondikeDraw3 => {
                self.klondike = KlondikeGame::new(3, seed);
            }
            SolitaireMode::TriPeaks => {
                self.tripeaks = TriPeaksGame::new(seed);
            }
        }
    }

    pub fn current_score(&self) -> u32 {
        match self.mode {
            SolitaireMode::KlondikeDraw1 | SolitaireMode::KlondikeDraw3 => self.klondike.score,
            SolitaireMode::TriPeaks => self.tripeaks.score,
        }
    }

    pub fn current_moves(&self) -> u32 {
        match self.mode {
            SolitaireMode::KlondikeDraw1 | SolitaireMode::KlondikeDraw3 => self.klondike.moves,
            SolitaireMode::TriPeaks => self.tripeaks.moves,
        }
    }

    pub fn best_for(&self, mode: SolitaireMode) -> u32 {
        self.high_scores[mode as usize]
    }

    fn sync_high_score(&mut self) {
        let sc = self.current_score();
        let slot = &mut self.high_scores[self.mode as usize];
        if sc > *slot {
            *slot = sc;
        }
    }

    pub fn captures_b_immediately(&self) -> bool {
        true
    }

    pub fn suspend_to_menu(&mut self) -> StepOutcome {
        self.klondike.autocompleting = false;
        self.klondike.grabbed = None;
        if !self.help_modal.open
            && !self.result_popup.open
            && self.modal == SolitaireModal::None
        {
            self.modal = self.default_menu_state();
        }
        StepOutcome::StateMutated
    }

    #[inline]
    pub fn elapsed_total_ms(&self) -> u64 {
        (self.elapsed_sec as u64) * 1_000 + (self.sec_accum_ms as u64)
    }

    #[inline]
    pub fn undo_depth(&self) -> usize {
        match self.mode {
            SolitaireMode::KlondikeDraw1 | SolitaireMode::KlondikeDraw3 => {
                self.klondike.undo_depth()
            }
            SolitaireMode::TriPeaks => self.tripeaks.undo_depth(),
        }
    }

    pub fn step(&mut self, dt_ms: u32, pressed: u32, menu_requested: bool, salt: u64) -> StepOutcome {
        if (pressed & btn::SUSPEND_MENU) != 0 {
            return self.suspend_to_menu();
        }

        // Tick animations
        self.klondike.shake_ms = self.klondike.shake_ms.saturating_sub(dt_ms);
        self.tripeaks.shake_ms = self.tripeaks.shake_ms.saturating_sub(dt_ms);
        self.tripeaks.banner_ms = self.tripeaks.banner_ms.saturating_sub(dt_ms);

        if self.help_modal.open {
            if menu_requested {
                self.help_modal.close();
            } else {
                self.help_modal
                    .handle_input(pressed, &SOLITAIRE_HELP, self.uk_locale);
            }
            return StepOutcome::Continue;
        }

        // Modal handling
        if self.modal != SolitaireModal::None {
            return self.step_modal(pressed, menu_requested, salt);
        }

        self.sync_end_popup();
        if self.result_popup.open {
            if menu_requested || (pressed & (btn::START | btn::MENU)) != 0 {
                self.result_popup.close();
                self.popup_dismissed = true;
                self.modal = SolitaireModal::Pause { sel: 0 };
                return StepOutcome::StateMutated;
            }
            match (self.popup_kind, self.result_popup.handle_input(pressed)) {
                (SolitairePopupKind::KlondikeWon, PopupAction::Selected(0)) => {
                    self.start_mode(self.mode, salt);
                    return StepOutcome::StateMutated;
                }
                (SolitairePopupKind::KlondikeWon, PopupAction::Selected(1)) => {
                    self.result_popup.close();
                    self.popup_dismissed = true;
                    self.modal = SolitaireModal::NewGame {
                        sel: self.mode as usize,
                    };
                    return StepOutcome::Continue;
                }
                (SolitairePopupKind::KlondikeWon, PopupAction::Selected(_)) => {
                    return StepOutcome::Exit;
                }
                (SolitairePopupKind::TriPeaksCleared, PopupAction::Selected(0)) => {
                    let carry = self.tripeaks.score;
                    let next_deal = self.tripeaks.deal_number.saturating_add(1);
                    let best_s = self.tripeaks.best_streak;
                    let seed = self.next_seed(salt);
                    self.tripeaks = TriPeaksGame::new_deal(seed, carry, next_deal);
                    self.tripeaks.best_streak = best_s;
                    self.result_popup.close();
                    self.popup_kind = SolitairePopupKind::None;
                    self.popup_dismissed = false;
                    return StepOutcome::StateMutated;
                }
                (SolitairePopupKind::TriPeaksCleared, PopupAction::Selected(1)) => {
                    self.start_mode(SolitaireMode::TriPeaks, salt);
                    return StepOutcome::StateMutated;
                }
                (SolitairePopupKind::TriPeaksCleared, PopupAction::Selected(_)) => {
                    return StepOutcome::Exit;
                }
                (SolitairePopupKind::TriPeaksDeadEnd, PopupAction::Selected(0)) => {
                    self.result_popup.close();
                    self.popup_kind = SolitairePopupKind::None;
                    self.popup_dismissed = false;
                    if self.tripeaks.undo() {
                        self.sync_high_score();
                        return StepOutcome::StateMutated;
                    }
                    return StepOutcome::Continue;
                }
                (SolitairePopupKind::TriPeaksDeadEnd, PopupAction::Selected(1)) => {
                    self.start_mode(SolitaireMode::TriPeaks, salt);
                    return StepOutcome::StateMutated;
                }
                (SolitairePopupKind::TriPeaksDeadEnd, PopupAction::Selected(_)) => {
                    return StepOutcome::Exit;
                }
                (_, PopupAction::Cancelled) => {
                    self.result_popup.close();
                    self.popup_dismissed = true;
                    return StepOutcome::Continue;
                }
                _ => return StepOutcome::Continue,
            }
        }

        // Advance active game clock
        let game_finished = match self.mode {
            SolitaireMode::KlondikeDraw1 | SolitaireMode::KlondikeDraw3 => self.klondike.won,
            SolitaireMode::TriPeaks => {
                self.tripeaks.round_cleared || self.tripeaks.no_more_moves
            }
        };
        if !game_finished && self.current_moves() > 0 {
            self.sec_accum_ms += dt_ms;
            while self.sec_accum_ms >= 1000 {
                self.sec_accum_ms -= 1000;
                self.elapsed_sec = self.elapsed_sec.saturating_add(1);
            }
        }

        // Animated Klondike Auto-Complete cascade
        if matches!(
            self.mode,
            SolitaireMode::KlondikeDraw1 | SolitaireMode::KlondikeDraw3
        ) && self.klondike.autocompleting
        {
            self.autocomp_accum_ms += dt_ms;
            if self.autocomp_accum_ms >= 55 {
                self.autocomp_accum_ms = 0;
                if self.klondike.step_autocomplete() {
                    self.sync_high_score();
                    self.sync_end_popup();
                    return StepOutcome::StateMutated;
                }
            }
        }

        if menu_requested || (pressed & (btn::START | btn::MENU)) != 0 {
            self.modal = SolitaireModal::Pause { sel: 0 };
            return StepOutcome::StateMutated;
        }

        let res = match self.mode {
            SolitaireMode::KlondikeDraw1 | SolitaireMode::KlondikeDraw3 => {
                self.step_klondike_input(pressed, salt)
            }
            SolitaireMode::TriPeaks => self.step_tripeaks_input(pressed, salt),
        };
        self.sync_end_popup();
        res
    }

    fn default_menu_state(&self) -> SolitaireModal {
        SolitaireModal::Pause { sel: 0 }
    }

    fn step_klondike_input(&mut self, pressed: u32, _salt: u64) -> StepOutcome {
        if (pressed & btn::B) != 0 {
            if self.klondike.autocompleting {
                self.klondike.autocompleting = false;
                return StepOutcome::Continue;
            }
            if self.klondike.grabbed.is_some() {
                self.klondike.grabbed = None;
                return StepOutcome::Continue;
            }
            self.modal = self.default_menu_state();
            return StepOutcome::StateMutated;
        }

        if self.klondike.won {
            if (pressed & btn::A) != 0 {
                self.open_popup_for_kind(SolitairePopupKind::KlondikeWon);
                return StepOutcome::Continue;
            }
            return StepOutcome::Continue;
        }

        let mut mutated = false;
        if (pressed & (btn::Y | btn::L)) != 0 {
            mutated = self.klondike.undo();
        } else if (pressed & btn::R) != 0 {
            mutated = self.klondike.start_autocomplete();
        } else if (pressed & btn::X) != 0 {
            mutated = self.klondike.smart_auto_move();
        } else if (pressed & btn::A) != 0 {
            mutated = self.klondike.press_primary();
        } else if (pressed & btn::LEFT) != 0 {
            self.klondike.move_cursor(-1, 0);
        } else if (pressed & btn::RIGHT) != 0 {
            self.klondike.move_cursor(1, 0);
        } else if (pressed & btn::UP) != 0 {
            self.klondike.move_cursor(0, -1);
        } else if (pressed & btn::DOWN) != 0 {
            self.klondike.move_cursor(0, 1);
        }

        if mutated {
            self.sync_high_score();
            StepOutcome::StateMutated
        } else {
            StepOutcome::Continue
        }
    }

    fn step_tripeaks_input(&mut self, pressed: u32, _salt: u64) -> StepOutcome {
        if (pressed & btn::B) != 0 {
            self.modal = self.default_menu_state();
            return StepOutcome::StateMutated;
        }

        if self.tripeaks.round_cleared {
            if (pressed & btn::A) != 0 {
                self.open_popup_for_kind(SolitairePopupKind::TriPeaksCleared);
                return StepOutcome::Continue;
            }
            return StepOutcome::Continue;
        }

        if self.tripeaks.no_more_moves {
            if (pressed & (btn::Y | btn::L)) != 0 && self.tripeaks.undo() {
                self.sync_high_score();
                return StepOutcome::StateMutated;
            }
            if (pressed & btn::A) != 0 {
                self.open_popup_for_kind(SolitairePopupKind::TriPeaksDeadEnd);
                return StepOutcome::Continue;
            }
            return StepOutcome::Continue;
        }

        let mut mutated = false;
        if (pressed & (btn::Y | btn::L)) != 0 {
            mutated = self.tripeaks.undo();
        } else if (pressed & btn::X) != 0 {
            mutated = self.tripeaks.draw_from_stock();
        } else if (pressed & btn::A) != 0 {
            mutated = self.tripeaks.press_primary();
        } else if (pressed & btn::LEFT) != 0 {
            self.tripeaks.move_cursor(-1, 0);
        } else if (pressed & btn::RIGHT) != 0 {
            self.tripeaks.move_cursor(1, 0);
        } else if (pressed & btn::UP) != 0 {
            self.tripeaks.move_cursor(0, -1);
        } else if (pressed & btn::DOWN) != 0 {
            self.tripeaks.move_cursor(0, 1);
        }

        if mutated {
            self.sync_high_score();
            StepOutcome::StateMutated
        } else {
            StepOutcome::Continue
        }
    }

    fn step_modal(&mut self, pressed: u32, menu_requested: bool, salt: u64) -> StepOutcome {
        let count = match self.modal {
            SolitaireModal::None => return StepOutcome::Continue,
            SolitaireModal::Pause { .. } => 5,
            SolitaireModal::NewGame { .. } => 3,
        };

        if menu_requested || (pressed & (btn::B | btn::START | btn::MENU)) != 0 {
            self.modal = match self.modal {
                SolitaireModal::NewGame { .. } => SolitaireModal::Pause { sel: 1 },
                _ => SolitaireModal::None,
            };
            return StepOutcome::Continue;
        }

        if (pressed & (btn::UP | btn::DOWN)) != 0 {
            let delta = if (pressed & btn::UP) != 0 {
                count - 1
            } else {
                1
            };
            match &mut self.modal {
                SolitaireModal::Pause { sel } | SolitaireModal::NewGame { sel } => {
                    *sel = (*sel + delta) % count;
                }
                SolitaireModal::None => {}
            }
            return StepOutcome::Continue;
        }

        if (pressed & btn::A) == 0 {
            return StepOutcome::Continue;
        }

        match self.modal {
            SolitaireModal::Pause { sel } => match sel {
                0 => {
                    self.modal = SolitaireModal::None;
                    StepOutcome::Continue
                }
                1 => {
                    self.modal = SolitaireModal::NewGame {
                        sel: self.mode as usize,
                    };
                    StepOutcome::Continue
                }
                2 => {
                    let ok = match self.mode {
                        SolitaireMode::KlondikeDraw1 | SolitaireMode::KlondikeDraw3 => {
                            self.klondike.undo()
                        }
                        SolitaireMode::TriPeaks => self.tripeaks.undo(),
                    };
                    self.modal = SolitaireModal::None;
                    self.sync_end_popup();
                    if ok {
                        StepOutcome::StateMutated
                    } else {
                        StepOutcome::Continue
                    }
                }
                3 => {
                    self.modal = SolitaireModal::None;
                    self.help_modal.open();
                    StepOutcome::Continue
                }
                _ => StepOutcome::Exit,
            },
            SolitaireModal::NewGame { sel } => {
                let target =
                    SolitaireMode::from_u8(sel as u8).unwrap_or(SolitaireMode::KlondikeDraw1);
                self.start_mode(target, salt);
                StepOutcome::StateMutated
            }
            SolitaireModal::None => StepOutcome::Continue,
        }
    }

    #[inline]
    pub fn is_menu_open(&self) -> bool {
        self.modal != SolitaireModal::None && !self.help_modal.open
    }

    pub fn set_menu_sel(&mut self, sel: usize) {
        match &mut self.modal {
            SolitaireModal::Pause { sel: s } => *s = sel.min(4),
            SolitaireModal::NewGame { sel: s } => *s = sel.min(2),
            SolitaireModal::None => {}
        }
    }

    pub fn native_menu(&self, uk: bool) -> Option<NativeMenuDesc> {
        if self.help_modal.open {
            return None;
        }
        match self.modal {
            SolitaireModal::None => None,
            SolitaireModal::Pause { sel } => Some(NativeMenuDesc {
                title: (if uk { "Пасьянс" } else { "Solitaire" }).to_string(),
                rows: vec![
                    NativeMenuRow::action(label_continue(uk)),
                    NativeMenuRow::submenu(label_new_game(uk)),
                    NativeMenuRow::action(if uk { "Скасувати" } else { "Undo" }),
                    NativeMenuRow::submenu(label_help(uk)),
                    NativeMenuRow::action(label_exit(uk)),
                ],
                sel: sel.min(4),
            }),
            SolitaireModal::NewGame { sel } => Some(NativeMenuDesc {
                title: (if uk {
                    "Нова гра — Режим"
                } else {
                    "New Game — Mode"
                })
                .to_string(),
                rows: vec![
                    NativeMenuRow::option(
                        SolitaireMode::KlondikeDraw1.title(uk),
                        self.high_scores[0].to_string(),
                    ),
                    NativeMenuRow::option(
                        SolitaireMode::KlondikeDraw3.title(uk),
                        self.high_scores[1].to_string(),
                    ),
                    NativeMenuRow::option(
                        SolitaireMode::TriPeaks.title(uk),
                        self.high_scores[2].to_string(),
                    ),
                ],
                sel: sel.min(2),
            }),
        }
    }

    pub fn render(
        &self,
        canvas: &mut dyn PluginCanvas,
        theme: PluginTheme,
        audio: &HudAudioState,
        cache: &mut SolitaireRenderCache,
        now_ms: u64,
        uk: bool,
    ) {
        render_solitaire_suite(canvas, theme, self, audio, cache, now_ms, uk);
    }

    pub fn serialize(&self) -> Vec<u8> {
        let mut w = BinWriter::with_capacity(512);
        w.buf.extend_from_slice(SAVE_MAGIC);
        w.u8(self.mode as u8);
        for &hs in &self.high_scores {
            w.u32(hs);
        }
        w.u32(self.elapsed_sec);
        w.u64(self.seed_counter);
        self.klondike.write_bin(&mut w);
        self.tripeaks.write_bin(&mut w);
        w.buf.extend_from_slice(b"USL2");
        w.u32(self.sec_accum_ms);
        self.klondike.write_undo_bin(&mut w);
        self.tripeaks.write_undo_bin(&mut w);
        w.buf
    }

    pub fn deserialize(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < 8 || &bytes[..4] != SAVE_MAGIC {
            return None;
        }
        let mut r = BinReader::new(&bytes[4..]);
        let mode = SolitaireMode::from_u8(r.u8()?)?;
        let hs0 = r.u32()?;
        let hs1 = r.u32()?;
        let hs2 = r.u32()?;
        let elapsed_sec = r.u32()?;
        let seed_counter = r.u64()?;
        let mut klondike = KlondikeGame::read_bin(&mut r)?;
        let mut tripeaks = TriPeaksGame::read_bin(&mut r)?;
        let mut sec_accum_ms = 0u32;
        if r.take_magic(b"USL2") {
            if let Some(ms) = r.u32() {
                sec_accum_ms = ms.min(999);
                let _ = klondike.read_undo_bin(&mut r);
                let _ = tripeaks.read_undo_bin(&mut r);
            }
        }

        Some(Self {
            mode,
            klondike,
            tripeaks,
            high_scores: [hs0, hs1, hs2],
            elapsed_sec,
            modal: SolitaireModal::None,
            help_modal: PluginHelpModal::new(),
            result_popup: NativeConfirmPopup::new(),
            uk_locale: false,
            popup_kind: SolitairePopupKind::None,
            popup_dismissed: false,
            seed_counter: seed_counter | 1,
            sec_accum_ms,
            autocomp_accum_ms: 0,
        })
    }
}

pub fn run_solitaire(ctx: &mut HostContext<'_>, _file: Option<&Path>) -> i32 {
    let boot_ms = ctx.ticks_ms();
    let mut suite = ctx
        .load_plugin_data(PLUGIN_ID, SAVE_KEY)
        .and_then(|b| SolitaireSuite::deserialize(&b))
        .unwrap_or_else(|| SolitaireSuite::new(boot_ms ^ 0xA5A5_5A5A_F00D_CAFE));
    suite.set_uk(ctx.is_ukrainian());

    let mut cache = SolitaireRenderCache::default();
    let mut audio = HudAudioState::default();
    let mut repeater = KeyRepeat::default();
    let mut prev_ms = boot_ms;

    loop {
        suite.set_uk(ctx.is_ukrainian());
        while let Some(menu) = suite.native_menu(ctx.is_ukrainian()) {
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
                    if matches!(suite.modal, SolitaireModal::Pause { .. }) && index == 3 && dir >= 0 {
                        suite.set_menu_sel(3);
                        if run_help_modal(ctx, &SOLITAIRE_HELP) {
                            let _ = ctx.save_plugin_data(PLUGIN_ID, SAVE_KEY, &suite.serialize());
                            return 0;
                        }
                        prev_ms = ctx.ticks_ms();
                        repeater.reset();
                        continue;
                    }
                    suite.set_menu_sel(index);
                    let mask = if dir < 0 {
                        btn::LEFT
                    } else if dir > 0 {
                        btn::RIGHT
                    } else {
                        btn::A
                    };
                    match suite.step(16, mask, false, ctx.ticks_ms()) {
                        StepOutcome::Continue => {}
                        StepOutcome::StateMutated => {
                            let _ = ctx.save_plugin_data(PLUGIN_ID, SAVE_KEY, &suite.serialize());
                        }
                        StepOutcome::Exit => {
                            let _ = ctx.save_plugin_data(PLUGIN_ID, SAVE_KEY, &suite.serialize());
                            return 0;
                        }
                    }
                }
                MenuDirOutcome::Cancelled => {
                    if suite.step(16, btn::B, false, ctx.ticks_ms()) == StepOutcome::Exit {
                        let _ = ctx.save_plugin_data(PLUGIN_ID, SAVE_KEY, &suite.serialize());
                        return 0;
                    }
                }
                MenuDirOutcome::ForceExit => {
                    let _ = ctx.save_plugin_data(PLUGIN_ID, SAVE_KEY, &suite.serialize());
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
        suite.set_uk(uk);
        let hdr_title = if suite.help_modal.open {
            SOLITAIRE_HELP.header_title(uk)
        } else {
            ctx.tr("Solitaire", "Пасьянс").to_string()
        };
        let t = begin_screen(ctx, &hdr_title);
        suite.render(ctx, t, &audio, &mut cache, now_ms, uk);
        ctx.present();

        let inp = ctx.poll_input(16);
        if inp.should_exit {
            let _ = ctx.save_plugin_data(PLUGIN_ID, SAVE_KEY, &suite.serialize());
            return 0;
        }

        let eff_pressed = repeater.filter(inp.pressed, inp.held, ctx.ticks_ms(), false);
        match suite.step(dt_ms, eff_pressed, inp.menu_requested, now_ms) {
            StepOutcome::Continue => {}
            StepOutcome::StateMutated => {
                let _ = ctx.save_plugin_data(PLUGIN_ID, SAVE_KEY, &suite.serialize());
            }
            StepOutcome::Exit => {
                let _ = ctx.save_plugin_data(PLUGIN_ID, SAVE_KEY, &suite.serialize());
                return 0;
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
uipod_plugin_sdk::uipod_declare_plugin! {
    id: "solitaire",
    name: "Solitaire",
    name_uk: "Пасьянс",
    author: "UIPod",
    version: "0.1.0",
    category: uipod_plugin_sdk::PluginCategory::Game,
    kind: uipod_plugin_sdk::PluginKind::MenuDriven,
    extensions: "",
    entry: run_solitaire,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cards::{ranks_adjacent_wrap, shuffled_deck, Card, Suit};
    use crate::klondike::{KlondikeCursor, TableauCard};
    use crate::tripeaks::PYRAMID_SLOTS;
    use std::collections::HashSet;

    #[test]
    fn klondike_shuffle_moves_draw1_draw3_undo_and_roundtrip() {
        // 1. 52-card shuffle uniqueness
        let deck = shuffled_deck(123456789);
        let uniq: HashSet<u8> = deck.iter().map(|c| c.0).collect();
        assert_eq!(uniq.len(), 52);

        // 2. Draw 1 vs Draw 3 stock cycling
        let mut g1 = KlondikeGame::new(1, 42);
        assert_eq!(g1.stock.len(), 24);
        assert!(g1.draw_or_recycle_stock());
        assert_eq!(g1.stock.len(), 23);
        assert_eq!(g1.waste.len(), 1);
        assert!(g1.undo());
        assert_eq!(g1.stock.len(), 24);
        assert_eq!(g1.waste.len(), 0);

        let mut g3 = KlondikeGame::new(3, 42);
        assert!(g3.draw_or_recycle_stock());
        assert_eq!(g3.stock.len(), 21);
        assert_eq!(g3.waste.len(), 3);
        for _ in 0..7 {
            assert!(g3.draw_or_recycle_stock());
        }
        assert_eq!(g3.stock.len(), 0);
        assert_eq!(g3.waste.len(), 24);
        let first_drawn = g3.waste[0];
        // Recycle back to stock and verify order is preserved
        assert!(g3.draw_or_recycle_stock());
        assert_eq!(g3.stock.len(), 24);
        assert_eq!(g3.waste.len(), 0);
        assert_eq!(g3.stock.last().copied(), Some(first_drawn));

        // 3. Alternating-color descending moves + multi-card stack move + Undo
        let mut gm = KlondikeGame::new(1, 99);
        for c in &mut gm.tableau {
            c.clear();
        }
        gm.stock.clear();
        gm.waste.clear();
        gm.foundations = Default::default();
        // Build a valid 52-card test configuration: put 49 cards into foundations/stock and 3 in tableau
        let used = [
            Card::new(Suit::Spades, 8),
            Card::new(Suit::Hearts, 7),
            Card::new(Suit::Clubs, 6),
            Card::new(Suit::Diamonds, 9),
        ];
        for raw in 0..52u8 {
            let c = Card(raw);
            if !used.contains(&c) {
                gm.stock.push(c);
            }
        }
        gm.tableau[0] = vec![
            TableauCard {
                card: Card::new(Suit::Spades, 8),
                face_up: true,
            },
            TableauCard {
                card: Card::new(Suit::Hearts, 7),
                face_up: true,
            },
            TableauCard {
                card: Card::new(Suit::Clubs, 6),
                face_up: true,
            },
        ];
        gm.tableau[1] = vec![TableauCard {
            card: Card::new(Suit::Diamonds, 9),
            face_up: true,
        }];
        // Reject same-color placement (Diamonds 9 cannot take Hearts 7, nor red 8)
        assert!(!gm.can_place_on_tableau(1, Card::new(Suit::Hearts, 8)));
        assert!(gm.can_place_on_tableau(1, Card::new(Suit::Spades, 8)));

        // Grab 3-card stack starting at index 0 of col 0 -> drop onto col 1 (Diamonds 9)
        gm.cursor = KlondikeCursor::Tableau {
            col: 0,
            card_idx: 0,
        };
        let _ = gm.press_primary();
        assert!(gm.grabbed.is_some());
        gm.cursor = KlondikeCursor::Tableau {
            col: 1,
            card_idx: 0,
        };
        assert!(gm.press_primary());
        assert_eq!(gm.tableau[0].len(), 0);
        assert_eq!(gm.tableau[1].len(), 4);

        // Undo restores exact 3-card stack back to col 0
        assert!(gm.undo());
        assert_eq!(gm.tableau[0].len(), 3);
        assert_eq!(gm.tableau[1].len(), 1);

        // 4. Suite save/load roundtrip
        let mut suite = SolitaireSuite::new(777);
        suite.mode = SolitaireMode::KlondikeDraw3;
        suite.klondike = g3;
        suite.high_scores = [450, 820, 3100];
        let bytes = suite.serialize();
        let restored = SolitaireSuite::deserialize(&bytes).expect("roundtrip");
        assert_eq!(restored.mode, SolitaireMode::KlondikeDraw3);
        assert_eq!(restored.high_scores, [450, 820, 3100]);
        assert_eq!(restored.klondike.stock.len(), 24);
    }

    #[test]
    fn tripeaks_deal_wraparound_uncover_streak_undo_deadend_and_roundtrip() {
        let mut tp = TriPeaksGame::new(2026);

        // 1. 28 pyramid + 24 stock/waste deal (52 unique cards, 10 base cards exposed initially)
        assert_eq!(tp.nodes.len(), 28);
        assert_eq!(tp.waste.len(), 1);
        assert_eq!(tp.stock.len(), 23);
        let mut all = HashSet::new();
        for n in &tp.nodes {
            all.insert(n.card.0);
        }
        for c in &tp.stock {
            all.insert(c.0);
        }
        for c in &tp.waste {
            all.insert(c.0);
        }
        assert_eq!(all.len(), 52);
        assert_eq!(tp.exposed_indices().len(), 10);
        for i in 0..18 {
            assert!(!tp.nodes[i].face_up);
            assert!(!tp.is_exposed(i));
        }
        for i in 18..28 {
            assert!(tp.nodes[i].face_up);
            assert!(tp.is_exposed(i));
        }

        // 2. ±1 legality including K <-> A wrap-around in both directions
        assert!(ranks_adjacent_wrap(1, 13)); // Ace on King
        assert!(ranks_adjacent_wrap(13, 1)); // King on Ace
        assert!(ranks_adjacent_wrap(1, 2));
        assert!(!ranks_adjacent_wrap(1, 3));
        assert!(!ranks_adjacent_wrap(13, 13));

        // Force Waste = Ace of Spades, node 18 = King of Hearts, node 19 = Ace of Clubs
        // (maintain valid cards for roundtrip later using swaps)
        tp.waste[0] = Card::new(Suit::Spades, 1);
        tp.nodes[18].card = Card::new(Suit::Hearts, 13); // K on A -> legal!
        tp.nodes[19].card = Card::new(Suit::Clubs, 1);   // A on K -> legal after 18!
        assert_eq!(PYRAMID_SLOTS[9].children, Some((18, 19)));

        // 3. Parent card 9 uncovers ONLY when BOTH children (18 and 19) are removed
        assert!(tp.play_pyramid_card(18));
        assert_eq!(tp.streak, 1);
        assert_eq!(tp.score, 100);
        assert!(!tp.is_exposed(9));
        assert!(!tp.nodes[9].face_up);

        assert!(tp.play_pyramid_card(19));
        assert_eq!(tp.streak, 2);
        assert_eq!(tp.score, 300); // 100*1 + 100*2
        assert!(tp.is_exposed(9));
        assert!(tp.nodes[9].face_up);

        // 4. Undo restores re-covered parent card 9 back to face-down & covered!
        assert!(tp.undo());
        assert!(!tp.nodes[19].removed);
        assert!(!tp.is_exposed(9));
        assert!(!tp.nodes[9].face_up);
        assert_eq!(tp.streak, 1);
        assert_eq!(tp.score, 100);

        // Re-play 19, then draw from Stock -> Streak resets to 0
        assert!(tp.play_pyramid_card(19));
        assert_eq!(tp.streak, 2);
        assert!(tp.draw_from_stock());
        assert_eq!(tp.streak, 0);

        // 5. Dead-end detection when Stock is empty and no exposed card is ±1
        let mut dead = TriPeaksGame::new(555);
        dead.waste.extend(dead.stock.drain(..));
        let top_r = 7u8;
        *dead.waste.last_mut().unwrap() = Card::new(Suit::Spades, top_r);
        for i in 18..28 {
            dead.nodes[i].card = Card::new(Suit::Hearts, 2); // distance from 7 is 5 != ±1
        }
        dead.refresh_end_state();
        assert!(dead.no_more_moves);

        // 6. Save/load roundtrip on fresh legal TriPeaks deal
        let mut suite = SolitaireSuite::new(3333);
        suite.start_mode(SolitaireMode::TriPeaks, 99);
        let _ = suite.tripeaks.draw_from_stock();
        let saved = suite.serialize();
        let loaded = SolitaireSuite::deserialize(&saved).expect("tripeaks roundtrip");
        assert_eq!(loaded.mode, SolitaireMode::TriPeaks);
        assert_eq!(loaded.tripeaks.stock.len(), 22);
        assert_eq!(loaded.tripeaks.waste.len(), 2);
    }

    #[test]
    fn centered_playfield_system_header_and_help_menu_contract() {
        use crate::render::{SolitaireRenderCache, LAYOUT};
        // Klondike 7-column layout centering
        let kl_left = LAYOUT.kl_left_x;
        let kl_right = LAYOUT.kl_left_x + 7.0 * LAYOUT.kl_card_w + 6.0 * LAYOUT.kl_col_gap;
        assert!(
            (kl_left - (1024.0 - kl_right)).abs() <= 4.0,
            "Klondike playfield not centered: left={kl_left}, right_margin={}",
            1024.0 - kl_right
        );
        // TriPeaks 3-peak pyramid centering
        let tp_left = LAYOUT.tp_left_x;
        let tp_right = LAYOUT.tp_left_x + 18.0 * LAYOUT.tp_half_step_x + LAYOUT.tp_card_w;
        assert!(
            (tp_left - (1024.0 - tp_right)).abs() <= 4.0,
            "TriPeaks playfield not centered: left={tp_left}, right_margin={}",
            1024.0 - tp_right
        );

        let mut suite = SolitaireSuite::new(2026);
        suite.step(16, btn::START, true, 1);
        let desc = suite.native_menu(false).expect("pause menu open");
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

        let live = SolitaireSuite::new(2026);
        let mut canvas = CheckCanvas {
            header_title: None,
            min_fsz: 999.0,
        };
        let mut cache = SolitaireRenderCache::default();
        live.render(
            &mut canvas,
            PluginTheme { bg: 0xD8E2CE, fg: 0x162014, fg1: 0xA6B59B, fg2: 0x4E6147 },
            &HudAudioState::default(),
            &mut cache,
            0,
            false,
        );
        assert_eq!(canvas.header_title.as_deref(), Some("Solitaire"));
        assert!(canvas.min_fsz >= 22.0, "unexpected micro-font {}", canvas.min_fsz);
    }

    #[test]
    fn power_suspend_atomic_autosave_restores_board_undo_stack_timer_and_idempotent_menu() {
        let tmp = std::env::temp_dir().join(format!(
            "uipod_solitaire_suspend_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let state_path = tmp.join(SAVE_KEY);

        let mut suite = SolitaireSuite::new(2026_11_30);
        let init_stock = suite.klondike.stock.clone();
        suite.klondike.cursor = crate::klondike::KlondikeCursor::Top(0);
        assert_eq!(suite.step(0, btn::A, false, 1), StepOutcome::StateMutated);
        let after_one_waste = suite.klondike.waste.clone();
        assert_eq!(
            suite.step(2_750, btn::A, false, 2),
            StepOutcome::StateMutated
        );
        assert_eq!(suite.undo_depth(), 2);
        assert_eq!(suite.elapsed_total_ms(), 2_750);
        assert!(!suite.is_menu_open());

        let out = suite.step(16, btn::SUSPEND_MENU, false, 3);
        assert_eq!(out, StepOutcome::StateMutated);
        assert!(uipod_plugin_sdk::write_atomic_synced(
            &state_path,
            &suite.serialize()
        ));
        assert!(state_path.is_file(), "solitaire_state.bin must exist immediately");
        assert!(!tmp.join("solitaire_state.bin.tmp").exists());
        assert!(suite.is_menu_open());
        assert_eq!(suite.elapsed_total_ms(), 2_750);

        // Idempotent second suspend while menu is already open
        assert_eq!(
            suite.step(16, btn::SUSPEND_MENU, false, 4),
            StepOutcome::StateMutated
        );
        assert!(suite.is_menu_open());

        let raw = std::fs::read(&state_path).unwrap();
        let mut restored =
            SolitaireSuite::deserialize(&raw).expect("deserialize solitaire_state.bin");
        assert_eq!(restored.klondike.waste, suite.klondike.waste);
        assert_eq!(restored.undo_depth(), 2);
        assert_eq!(restored.elapsed_total_ms(), 2_750);
        assert!(restored.klondike.undo());
        assert_eq!(restored.klondike.waste, after_one_waste);
        assert!(restored.klondike.undo());
        assert_eq!(restored.klondike.stock, init_stock);
        assert!(restored.klondike.waste.is_empty());

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
