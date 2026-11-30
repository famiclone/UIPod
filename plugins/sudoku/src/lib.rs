//! Native & Web `Sudoku` (`Судоку`) plugin for UIPod:
//! Procedural guaranteed-unique-solution `9x9` generator (`Easy`, `Medium`, `Hard`, `Expert`),
//! `L1/R1` brush + `Hold A` `3x3` Quick-Dial (`Center=5, UL=1..DR=9`), Pencil Marks (`X`)
//! with automatic peer mark clearing, conflict highlighting, Undo (`Y`), Smart Hint (`SELECT`),
//! and instant auto-save/resume.

pub mod render;
pub mod solver;

use std::path::Path;

use uipod_plugin_sdk::puzzle_kit::{
    fmt_clock_sec, HudAudioState, KeyRepeat, NativeMenuDesc, NativeMenuRow, PluginCanvas,
};
use uipod_plugin_sdk::ui::{
    begin_screen, label_continue, label_exit, label_help, label_new_game, run_help_modal,
    HelpControl, NativeConfirmPopup, PluginHelpContent, PluginHelpModal, PopupAction,
};
use uipod_plugin_sdk::{btn, HostContext, MenuDirOutcome, MenuItem, PluginTheme};

use crate::render::{render_sudoku_app, SudokuRenderCache};
use crate::solver::{compute_conflicts, generate_unique_puzzle, peer_indices, Difficulty};

pub const PLUGIN_ID: &str = "sudoku";
pub const SAVE_KEY: &str = "sudoku_state.bin";
const SAVE_MAGIC: &[u8; 4] = b"USD1";
const MAX_UNDO: usize = 128;
const QUICK_DIAL_HOLD_MS: u32 = 155;

pub const SUDOKU_HELP: PluginHelpContent = PluginHelpContent {
    title_en: "Sudoku",
    title_uk: "Судоку",
    controls: &[
        HelpControl::new("D-Pad", "Хрестовина", "Move cell cursor", "Перемістити курсор"),
        HelpControl::new("L1 / R1", "L1 / R1", "Select brush digit 1–9", "Вибрати цифру 1–9"),
        HelpControl::new("A / Hold A", "A / Тримати A", "Stamp digit or 3x3 Quick-Dial", "Ввід цифри або 3x3 набір"),
        HelpControl::same_key("X", "Toggle Ink / Pencil Notes", "Режим Ввід / Нотатки"),
        HelpControl::same_key("Y", "Clear cell or Undo move", "Очистити клітинку / Скасувати"),
        HelpControl::same_key("SELECT", "Smart Hint", "Розумна підказка"),
    ],
    rules_en: &[
        "Fill every row, column, and 3x3 box with digits 1–9 without repeats.",
        "Every generated puzzle has an exact unique solution.",
    ],
    rules_uk: &[
        "Заповніть кожен рядок, стовпчик і блок 3x3 цифрами 1–9 без повторів.",
        "Кожна згенерована головоломка має єдиний правильний розв'язок.",
    ],
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SudokuModal {
    None,
    Pause { sel: usize },
    NewGame { sel: usize },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepOutcome {
    Continue,
    StateMutated,
    Exit,
}

#[derive(Clone, Debug)]
struct UndoEntry {
    cell_idx: usize,
    prev_val: u8,
    prev_notes: [u16; 81],
}

#[derive(Clone, Copy, Debug)]
struct HoldDialState {
    held_ms: u32,
    dir: (i32, i32),
    cancelled: bool,
}

/// Maps `(dx, dy)` in `(-1..=1, -1..=1)` to `3x3` Quick-Dial digit `1..=9` (`Center = 5`).
#[inline]
pub const fn dial_digit_from_dir(dx: i32, dy: i32) -> u8 {
    let col = if dx < 0 {
        0u8
    } else if dx > 0 {
        2u8
    } else {
        1u8
    };
    let row = if dy < 0 {
        0u8
    } else if dy > 0 {
        2u8
    } else {
        1u8
    };
    row * 3 + col + 1
}

pub struct SudokuApp {
    pub difficulty: Difficulty,
    pub given: [u8; 81],
    pub grid: [u8; 81],
    pub solution: [u8; 81],
    pub notes: [u16; 81],
    pub conflicts: [bool; 81],
    pub cursor_row: usize,
    pub cursor_col: usize,
    pub brush_digit: u8,
    pub notes_mode: bool,
    pub hints_used: u32,
    pub elapsed_sec: u32,
    pub solved: bool,
    pub best_times_sec: [u32; 4],
    pub modal: SudokuModal,
    pub help_modal: PluginHelpModal,
    pub result_popup: NativeConfirmPopup,
    pub uk_locale: bool,
    undo_stack: Vec<UndoEntry>,
    dial: Option<HoldDialState>,
    sec_accum_ms: u32,
    seed_counter: u64,
}

impl SudokuApp {
    pub fn new(seed: u64) -> Self {
        let s = seed | 1;
        let (given, solution) = generate_unique_puzzle(Difficulty::Easy, s);
        let mut app = Self {
            difficulty: Difficulty::Easy,
            given,
            grid: given,
            solution,
            notes: [0; 81],
            conflicts: [false; 81],
            cursor_row: 4,
            cursor_col: 4,
            brush_digit: 1,
            notes_mode: false,
            hints_used: 0,
            elapsed_sec: 0,
            solved: false,
            best_times_sec: [0; 4],
            modal: SudokuModal::None,
            help_modal: PluginHelpModal::new(),
            result_popup: NativeConfirmPopup::new(),
            uk_locale: false,
            undo_stack: Vec::with_capacity(MAX_UNDO),
            dial: None,
            sec_accum_ms: 0,
            seed_counter: s,
        };
        app.snap_cursor_to_open_cell();
        app
    }

    pub fn set_uk(&mut self, uk: bool) {
        if self.uk_locale != uk {
            self.uk_locale = uk;
            if self.result_popup.open {
                let sel = self.result_popup.selected;
                self.open_solved_popup();
                self.result_popup.selected = sel;
            }
        }
    }

    fn open_solved_popup(&mut self) {
        let uk = self.uk_locale;
        let clock = fmt_clock_sec(self.elapsed_sec);
        let best_sec = self.best_times_sec[self.difficulty as usize];
        let best = if best_sec > 0 {
            fmt_clock_sec(best_sec)
        } else {
            "—".to_string()
        };
        let stats = if uk {
            format!(
                "{}  •  Час: {clock}  •  Рекорд: {best}",
                self.difficulty.title(true)
            )
        } else {
            format!(
                "{}  •  Time: {clock}  •  Best: {best}",
                self.difficulty.title(false)
            )
        };
        let buttons = vec![
            label_new_game(uk).to_string(),
            (if uk { "Складність" } else { "Difficulty" }).to_string(),
            label_exit(uk).to_string(),
        ];
        self.result_popup.open_result(
            if uk {
                "Судоку розв'язано!"
            } else {
                "Puzzle Solved!"
            },
            stats,
            buttons,
        );
    }

    pub fn start_new_puzzle(&mut self, difficulty: Difficulty, salt: u64) {
        self.seed_counter = self
            .seed_counter
            .wrapping_add(0x9E37_79B9_7F4A_7C15 ^ salt)
            .rotate_left(19);
        let (given, solution) = generate_unique_puzzle(difficulty, self.seed_counter);
        self.difficulty = difficulty;
        self.given = given;
        self.grid = given;
        self.solution = solution;
        self.notes = [0; 81];
        self.conflicts = [false; 81];
        self.notes_mode = false;
        self.hints_used = 0;
        self.elapsed_sec = 0;
        self.solved = false;
        self.modal = SudokuModal::None;
        self.help_modal.close();
        self.result_popup.close();
        self.undo_stack.clear();
        self.dial = None;
        self.sec_accum_ms = 0;
        self.snap_cursor_to_open_cell();
    }

    fn snap_cursor_to_open_cell(&mut self) {
        if self.given[40] == 0 {
            self.cursor_row = 4;
            self.cursor_col = 4;
            return;
        }
        if let Some(idx) = self.given.iter().position(|&v| v == 0) {
            self.cursor_row = idx / 9;
            self.cursor_col = idx % 9;
        }
    }

    #[inline]
    pub fn is_dial_suppressing_dpad(&self) -> bool {
        self.dial.is_some()
    }

    #[inline]
    pub fn active_quick_dial(&self) -> Option<(i32, i32)> {
        let d = self.dial?;
        if !d.cancelled && (d.held_ms >= QUICK_DIAL_HOLD_MS || d.dir != (0, 0)) {
            Some(d.dir)
        } else {
            None
        }
    }

    pub fn captures_b_immediately(&self) -> bool {
        true
    }

    pub fn digit_remaining_counts(&self) -> [u8; 9] {
        let mut placed = [0u8; 9];
        for (i, &v) in self.grid.iter().enumerate() {
            if (1..=9).contains(&v) && !self.conflicts[i] {
                placed[(v - 1) as usize] = placed[(v - 1) as usize].saturating_add(1);
            }
        }
        let mut rem = [0u8; 9];
        for i in 0..9 {
            rem[i] = 9u8.saturating_sub(placed[i]);
        }
        rem
    }

    fn push_undo(&mut self, cell_idx: usize) {
        if self.undo_stack.len() >= MAX_UNDO {
            self.undo_stack.remove(0);
        }
        self.undo_stack.push(UndoEntry {
            cell_idx,
            prev_val: self.grid[cell_idx],
            prev_notes: self.notes,
        });
    }

    pub fn refresh_conflicts_and_win(&mut self) {
        self.conflicts = compute_conflicts(&self.grid);
        let full = self.grid.iter().all(|&v| (1..=9).contains(&v));
        let clean = self.conflicts.iter().all(|&c| !c);
        if full && clean && !self.solved {
            self.solved = true;
            let slot = &mut self.best_times_sec[self.difficulty as usize];
            if *slot == 0 || self.elapsed_sec < *slot {
                *slot = self.elapsed_sec.max(1);
            }
            self.open_solved_popup();
        }
    }

    /// Applies `digit` (`1..=9`) at `(row, col)` respecting `notes_mode` and auto-clearing peer marks.
    pub fn apply_digit_at(&mut self, row: usize, col: usize, digit: u8) -> bool {
        if self.solved || !(1..=9).contains(&digit) {
            return false;
        }
        let idx = row * 9 + col;
        if self.given[idx] != 0 {
            return false;
        }

        self.push_undo(idx);

        if self.notes_mode {
            if self.grid[idx] != 0 {
                self.grid[idx] = 0;
            }
            self.notes[idx] ^= 1u16 << digit;
        } else {
            if self.grid[idx] == digit {
                self.grid[idx] = 0;
            } else {
                self.grid[idx] = digit;
                self.notes[idx] = 0;
                // Auto-clear peer pencil marks in same row, col, and 3x3 box!
                let clear_bit = !(1u16 << digit);
                for peer in peer_indices(idx) {
                    self.notes[peer] &= clear_bit;
                }
            }
        }
        self.refresh_conflicts_and_win();
        true
    }

    pub fn undo(&mut self) -> bool {
        let Some(entry) = self.undo_stack.pop() else {
            return false;
        };
        self.grid[entry.cell_idx] = entry.prev_val;
        self.notes = entry.prev_notes;
        self.cursor_row = entry.cell_idx / 9;
        self.cursor_col = entry.cell_idx % 9;
        self.solved = false;
        self.result_popup.close();
        self.conflicts = compute_conflicts(&self.grid);
        true
    }

    /// `Y`: Undoes if the last action was on the current cell or the current cell is empty/given;
    /// otherwise clears the current player cell (recording an Undo entry).
    pub fn clear_or_undo(&mut self) -> bool {
        let idx = self.cursor_row * 9 + self.cursor_col;
        let last_matches_here = self
            .undo_stack
            .last()
            .map(|u| u.cell_idx == idx)
            .unwrap_or(false);

        if last_matches_here
            || self.given[idx] != 0
            || (self.grid[idx] == 0 && self.notes[idx] == 0)
        {
            return self.undo();
        }

        self.push_undo(idx);
        self.grid[idx] = 0;
        self.notes[idx] = 0;
        self.conflicts = compute_conflicts(&self.grid);
        true
    }

    /// `SELECT`: Smart Hint — fills the most constrained empty (or mistaken) cell with its true digit.
    pub fn apply_smart_hint(&mut self) -> bool {
        if self.solved {
            return false;
        }
        let cur = self.cursor_row * 9 + self.cursor_col;
        // 1. Prefer current cell if empty or wrong; otherwise find most constrained empty cell
        let target_idx = if self.given[cur] == 0 && self.grid[cur] != self.solution[cur] {
            Some(cur)
        } else {
            (0..81)
                .filter(|&i| self.given[i] == 0 && self.grid[i] == 0)
                .max_by_key(|&i| {
                    peer_indices(i)
                        .iter()
                        .filter(|&&p| self.grid[p] != 0)
                        .count()
                })
                .or_else(|| {
                    (0..81).find(|&i| self.given[i] == 0 && self.grid[i] != self.solution[i])
                })
        };

        let Some(idx) = target_idx else {
            return false;
        };
        let true_d = self.solution[idx];
        if !(1..=9).contains(&true_d) {
            return false;
        }

        self.cursor_row = idx / 9;
        self.cursor_col = idx % 9;
        self.push_undo(idx);
        self.grid[idx] = true_d;
        self.notes[idx] = 0;
        let clear_bit = !(1u16 << true_d);
        for peer in peer_indices(idx) {
            self.notes[peer] &= clear_bit;
        }
        self.brush_digit = true_d;
        self.hints_used = self.hints_used.saturating_add(1);
        self.refresh_conflicts_and_win();
        true
    }

    pub fn suspend_to_menu(&mut self) -> StepOutcome {
        self.dial = None;
        if !self.help_modal.open && !self.result_popup.open && self.modal == SudokuModal::None {
            self.modal = SudokuModal::Pause { sel: 0 };
        }
        StepOutcome::StateMutated
    }

    #[inline]
    pub fn elapsed_total_ms(&self) -> u64 {
        (self.elapsed_sec as u64) * 1_000 + (self.sec_accum_ms as u64)
    }

    #[inline]
    pub fn undo_depth(&self) -> usize {
        self.undo_stack.len()
    }

    pub fn step(
        &mut self,
        dt_ms: u32,
        pressed: u32,
        held: u32,
        menu_requested: bool,
        salt: u64,
    ) -> StepOutcome {
        if (pressed & btn::SUSPEND_MENU) != 0 {
            return self.suspend_to_menu();
        }

        if self.help_modal.open {
            self.dial = None;
            if menu_requested {
                self.help_modal.close();
            } else {
                self.help_modal
                    .handle_input(pressed, &SUDOKU_HELP, self.uk_locale);
            }
            return StepOutcome::Continue;
        }

        if self.modal != SudokuModal::None {
            self.dial = None;
            return self.step_modal(pressed, menu_requested, salt);
        }

        if self.result_popup.open {
            self.dial = None;
            if menu_requested || (pressed & (btn::START | btn::MENU)) != 0 {
                self.result_popup.close();
                self.modal = SudokuModal::Pause { sel: 0 };
                return StepOutcome::StateMutated;
            }
            match self.result_popup.handle_input(pressed) {
                PopupAction::Selected(0) => {
                    self.start_new_puzzle(self.difficulty, salt);
                    return StepOutcome::StateMutated;
                }
                PopupAction::Selected(1) => {
                    self.result_popup.close();
                    self.modal = SudokuModal::NewGame {
                        sel: self.difficulty as usize,
                    };
                    return StepOutcome::StateMutated;
                }
                PopupAction::Selected(_) => return StepOutcome::Exit,
                PopupAction::Cancelled => {
                    self.result_popup.close();
                    return StepOutcome::Continue;
                }
                PopupAction::Moved | PopupAction::None => return StepOutcome::Continue,
            }
        }

        if !self.solved {
            self.sec_accum_ms += dt_ms;
            while self.sec_accum_ms >= 1000 {
                self.sec_accum_ms -= 1000;
                self.elapsed_sec = self.elapsed_sec.saturating_add(1);
            }
        }

        if menu_requested || (pressed & (btn::START | btn::MENU)) != 0 {
            self.dial = None;
            self.modal = SudokuModal::Pause { sel: 0 };
            return StepOutcome::StateMutated;
        }

        // ---- Dual `Tap A` + `Hold A + D-Pad` 3x3 Quick-Dial State Machine ----
        if let Some(mut dstate) = self.dial {
            if (pressed & btn::B) != 0 {
                dstate.cancelled = true;
            }
            if (held & btn::A) != 0 {
                dstate.held_ms = dstate.held_ms.saturating_add(dt_ms);
                let dx = i32::from((held & btn::RIGHT) != 0) - i32::from((held & btn::LEFT) != 0);
                let dy = i32::from((held & btn::DOWN) != 0) - i32::from((held & btn::UP) != 0);
                if dx != 0 || dy != 0 {
                    dstate.dir = (dx, dy);
                } else if (pressed & (btn::LEFT | btn::RIGHT | btn::UP | btn::DOWN)) != 0 {
                    let pdx = i32::from((pressed & btn::RIGHT) != 0)
                        - i32::from((pressed & btn::LEFT) != 0);
                    let pdy = i32::from((pressed & btn::DOWN) != 0)
                        - i32::from((pressed & btn::UP) != 0);
                    dstate.dir = (pdx, pdy);
                }
                self.dial = Some(dstate);
                return StepOutcome::Continue;
            } else {
                // `A` released!
                self.dial = None;
                if !dstate.cancelled {
                    let digit = if dstate.held_ms >= QUICK_DIAL_HOLD_MS || dstate.dir != (0, 0) {
                        let dd = dial_digit_from_dir(dstate.dir.0, dstate.dir.1);
                        self.brush_digit = dd;
                        dd
                    } else {
                        self.brush_digit
                    };
                    if self.apply_digit_at(self.cursor_row, self.cursor_col, digit) {
                        return StepOutcome::StateMutated;
                    }
                }
                return StepOutcome::Continue;
            }
        }

        if (pressed & btn::A) != 0 {
            if self.solved {
                self.open_solved_popup();
                return StepOutcome::Continue;
            }
            let cur = self.cursor_row * 9 + self.cursor_col;
            if self.given[cur] == 0 {
                // If host delivered an atomic tap (A pressed but no longer held on same poll), stamp immediately!
                if (held & btn::A) == 0 {
                    if self.apply_digit_at(self.cursor_row, self.cursor_col, self.brush_digit) {
                        return StepOutcome::StateMutated;
                    }
                } else {
                    let dx =
                        i32::from((held & btn::RIGHT) != 0) - i32::from((held & btn::LEFT) != 0);
                    let dy =
                        i32::from((held & btn::DOWN) != 0) - i32::from((held & btn::UP) != 0);
                    self.dial = Some(HoldDialState {
                        held_ms: 0,
                        dir: (dx, dy),
                        cancelled: false,
                    });
                }
            } else {
                // Tapping A on a Given cell picks up its digit onto the brush!
                self.brush_digit = self.given[cur];
            }
            return StepOutcome::Continue;
        }

        if (pressed & btn::B) != 0 {
            self.modal = SudokuModal::Pause { sel: 0 };
            return StepOutcome::StateMutated;
        }

        if (pressed & btn::L) != 0 {
            self.brush_digit = if self.brush_digit <= 1 {
                9
            } else {
                self.brush_digit - 1
            };
            return StepOutcome::Continue;
        }
        if (pressed & btn::R) != 0 {
            self.brush_digit = if self.brush_digit >= 9 {
                1
            } else {
                self.brush_digit + 1
            };
            return StepOutcome::Continue;
        }
        if (pressed & btn::X) != 0 {
            self.notes_mode = !self.notes_mode;
            return StepOutcome::Continue;
        }
        if (pressed & btn::Y) != 0 {
            if self.clear_or_undo() {
                return StepOutcome::StateMutated;
            }
            return StepOutcome::Continue;
        }
        if (pressed & btn::SELECT) != 0 {
            if self.apply_smart_hint() {
                return StepOutcome::StateMutated;
            }
            return StepOutcome::Continue;
        }

        // D-Pad grid movement with edge wrap
        if (pressed & btn::LEFT) != 0 {
            self.cursor_col = (self.cursor_col + 8) % 9;
        } else if (pressed & btn::RIGHT) != 0 {
            self.cursor_col = (self.cursor_col + 1) % 9;
        } else if (pressed & btn::UP) != 0 {
            self.cursor_row = (self.cursor_row + 8) % 9;
        } else if (pressed & btn::DOWN) != 0 {
            self.cursor_row = (self.cursor_row + 1) % 9;
        }

        StepOutcome::Continue
    }

    fn step_modal(&mut self, pressed: u32, menu_requested: bool, salt: u64) -> StepOutcome {
        let count = match self.modal {
            SudokuModal::None => return StepOutcome::Continue,
            SudokuModal::Pause { .. } => 5,
            SudokuModal::NewGame { .. } => 4,
        };

        if menu_requested || (pressed & (btn::B | btn::START | btn::MENU)) != 0 {
            self.modal = match self.modal {
                SudokuModal::NewGame { .. } => SudokuModal::Pause { sel: 1 },
                _ => SudokuModal::None,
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
                SudokuModal::Pause { sel } | SudokuModal::NewGame { sel } => {
                    *sel = (*sel + delta) % count;
                }
                SudokuModal::None => {}
            }
            return StepOutcome::Continue;
        }

        if (pressed & btn::A) == 0 {
            return StepOutcome::Continue;
        }

        match self.modal {
            SudokuModal::Pause { sel } => match sel {
                0 => {
                    self.modal = SudokuModal::None;
                    StepOutcome::Continue
                }
                1 => {
                    self.modal = SudokuModal::NewGame {
                        sel: self.difficulty as usize,
                    };
                    StepOutcome::Continue
                }
                2 => {
                    let ok = self.undo();
                    self.modal = SudokuModal::None;
                    if ok {
                        StepOutcome::StateMutated
                    } else {
                        StepOutcome::Continue
                    }
                }
                3 => {
                    self.modal = SudokuModal::None;
                    self.help_modal.open();
                    StepOutcome::Continue
                }
                _ => StepOutcome::Exit,
            },
            SudokuModal::NewGame { sel } => {
                let diff = Difficulty::from_u8(sel as u8).unwrap_or(Difficulty::Easy);
                self.start_new_puzzle(diff, salt);
                StepOutcome::StateMutated
            }
            SudokuModal::None => StepOutcome::Continue,
        }
    }

    #[inline]
    pub fn is_menu_open(&self) -> bool {
        self.modal != SudokuModal::None && !self.help_modal.open
    }

    pub fn set_menu_sel(&mut self, sel: usize) {
        match &mut self.modal {
            SudokuModal::Pause { sel: s } => *s = sel.min(4),
            SudokuModal::NewGame { sel: s } => *s = sel.min(3),
            SudokuModal::None => {}
        }
    }

    pub fn native_menu(&self, uk: bool) -> Option<NativeMenuDesc> {
        if self.help_modal.open {
            return None;
        }
        let fmt_best = |sec: u32| -> String {
            if sec > 0 {
                fmt_clock_sec(sec)
            } else {
                "—".to_string()
            }
        };
        match self.modal {
            SudokuModal::None => None,
            SudokuModal::Pause { sel } => Some(NativeMenuDesc {
                title: (if uk { "Судоку" } else { "Sudoku" }).to_string(),
                rows: vec![
                    NativeMenuRow::action(label_continue(uk)),
                    NativeMenuRow::submenu(label_new_game(uk)),
                    NativeMenuRow::action(if uk { "Скасувати" } else { "Undo" }),
                    NativeMenuRow::submenu(label_help(uk)),
                    NativeMenuRow::action(label_exit(uk)),
                ],
                sel: sel.min(4),
            }),
            SudokuModal::NewGame { sel } => Some(NativeMenuDesc {
                title: (if uk {
                    "Нова гра — Складність"
                } else {
                    "New Game — Difficulty"
                })
                .to_string(),
                rows: vec![
                    NativeMenuRow::option(Difficulty::Easy.title(uk), fmt_best(self.best_times_sec[0])),
                    NativeMenuRow::option(Difficulty::Medium.title(uk), fmt_best(self.best_times_sec[1])),
                    NativeMenuRow::option(Difficulty::Hard.title(uk), fmt_best(self.best_times_sec[2])),
                    NativeMenuRow::option(Difficulty::Expert.title(uk), fmt_best(self.best_times_sec[3])),
                ],
                sel: sel.min(3),
            }),
        }
    }

    pub fn render(
        &self,
        canvas: &mut dyn PluginCanvas,
        theme: PluginTheme,
        audio: &HudAudioState,
        cache: &mut SudokuRenderCache,
        now_ms: u64,
        uk: bool,
    ) {
        render_sudoku_app(canvas, theme, self, audio, cache, now_ms, uk);
    }

    pub fn serialize(&self) -> Vec<u8> {
        let mut b = Vec::with_capacity(460);
        b.extend_from_slice(SAVE_MAGIC);
        b.push(self.difficulty as u8);
        b.push(self.cursor_row as u8);
        b.push(self.cursor_col as u8);
        b.push(self.brush_digit);
        b.push(u8::from(self.notes_mode));
        b.push(u8::from(self.solved));
        b.extend_from_slice(&self.hints_used.to_le_bytes());
        b.extend_from_slice(&self.elapsed_sec.to_le_bytes());
        for &bt in &self.best_times_sec {
            b.extend_from_slice(&bt.to_le_bytes());
        }
        b.extend_from_slice(&self.given);
        b.extend_from_slice(&self.grid);
        b.extend_from_slice(&self.solution);
        for &n in &self.notes {
            b.extend_from_slice(&n.to_le_bytes());
        }
        // Extended v2 trailer (`USU2`): sub-second timer + full undo stack (`MAX_UNDO`)
        b.extend_from_slice(b"USU2");
        b.extend_from_slice(&self.sec_accum_ms.to_le_bytes());
        let undo_cnt = self.undo_stack.len().min(MAX_UNDO) as u16;
        b.extend_from_slice(&undo_cnt.to_le_bytes());
        let skip = self.undo_stack.len().saturating_sub(undo_cnt as usize);
        for u in &self.undo_stack[skip..] {
            b.push(u.cell_idx as u8);
            b.push(u.prev_val);
            let nz_cnt = u.prev_notes.iter().filter(|&&m| (m & 0x03FE) != 0).count() as u8;
            b.push(nz_cnt);
            for (idx, &mask) in u.prev_notes.iter().enumerate() {
                let clean = mask & 0x03FE;
                if clean != 0 {
                    b.push(idx as u8);
                    b.extend_from_slice(&clean.to_le_bytes());
                }
            }
        }
        b
    }

    pub fn deserialize(bytes: &[u8]) -> Option<Self> {
        const EXPECTED_LEN: usize = 4 + 6 + 4 + 4 + 16 + 81 * 3 + 81 * 2; // 439 bytes
        if bytes.len() < EXPECTED_LEN || &bytes[..4] != SAVE_MAGIC {
            return None;
        }
        let difficulty = Difficulty::from_u8(bytes[4])?;
        let cursor_row = (bytes[5] as usize).min(8);
        let cursor_col = (bytes[6] as usize).min(8);
        let brush_digit = bytes[7].clamp(1, 9);
        let notes_mode = bytes[8] != 0;
        let solved = bytes[9] != 0;
        let hints_used = u32::from_le_bytes([bytes[10], bytes[11], bytes[12], bytes[13]]);
        let elapsed_sec = u32::from_le_bytes([bytes[14], bytes[15], bytes[16], bytes[17]]);

        let mut best_times_sec = [0u32; 4];
        let mut off = 18usize;
        for slot in &mut best_times_sec {
            *slot = u32::from_le_bytes([
                bytes[off],
                bytes[off + 1],
                bytes[off + 2],
                bytes[off + 3],
            ]);
            off += 4;
        }

        let mut given = [0u8; 81];
        given.copy_from_slice(&bytes[off..off + 81]);
        off += 81;
        let mut grid = [0u8; 81];
        grid.copy_from_slice(&bytes[off..off + 81]);
        off += 81;
        let mut solution = [0u8; 81];
        solution.copy_from_slice(&bytes[off..off + 81]);
        off += 81;

        if given.iter().any(|&v| v > 9)
            || grid.iter().any(|&v| v > 9)
            || solution.iter().any(|&v| !(1..=9).contains(&v))
        {
            return None;
        }

        let mut notes = [0u16; 81];
        for slot in &mut notes {
            *slot = u16::from_le_bytes([bytes[off], bytes[off + 1]]) & 0x03FE;
            off += 2;
        }

        let mut sec_accum_ms = 0u32;
        let mut undo_stack = Vec::new();
        if bytes.len() >= off + 10 && &bytes[off..off + 4] == b"USU2" {
            let mut p = off + 4;
            sec_accum_ms =
                u32::from_le_bytes([bytes[p], bytes[p + 1], bytes[p + 2], bytes[p + 3]]).min(999);
            p += 4;
            let cnt = (u16::from_le_bytes([bytes[p], bytes[p + 1]]) as usize).min(MAX_UNDO);
            p += 2;
            let mut parsed = Vec::with_capacity(cnt);
            let mut ok = true;
            for _ in 0..cnt {
                let Some(&hdr) = bytes.get(p..p + 3).map(|s| [s[0], s[1], s[2]]).as_ref() else {
                    ok = false;
                    break;
                };
                p += 3;
                let cell_idx = hdr[0] as usize;
                let prev_val = hdr[1];
                let nz_cnt = hdr[2] as usize;
                if cell_idx >= 81 || prev_val > 9 || nz_cnt > 81 || p + nz_cnt * 3 > bytes.len() {
                    ok = false;
                    break;
                }
                let mut prev_notes = [0u16; 81];
                for _ in 0..nz_cnt {
                    let ni = bytes[p] as usize;
                    let nm = u16::from_le_bytes([bytes[p + 1], bytes[p + 2]]) & 0x03FE;
                    p += 3;
                    if ni >= 81 {
                        ok = false;
                        break;
                    }
                    prev_notes[ni] = nm;
                }
                if !ok {
                    break;
                }
                parsed.push(UndoEntry {
                    cell_idx,
                    prev_val,
                    prev_notes,
                });
            }
            if ok {
                undo_stack = parsed;
            }
        }

        let conflicts = compute_conflicts(&grid);
        Some(Self {
            difficulty,
            given,
            grid,
            solution,
            notes,
            conflicts,
            cursor_row,
            cursor_col,
            brush_digit,
            notes_mode,
            hints_used,
            elapsed_sec,
            solved,
            best_times_sec,
            modal: SudokuModal::None,
            help_modal: PluginHelpModal::new(),
            result_popup: NativeConfirmPopup::new(),
            uk_locale: false,
            undo_stack,
            dial: None,
            sec_accum_ms,
            seed_counter: (elapsed_sec as u64) | 1,
        })
    }
}

pub fn run_sudoku(ctx: &mut HostContext<'_>, _file: Option<&Path>) -> i32 {
    let boot_ms = ctx.ticks_ms();
    let mut app = ctx
        .load_plugin_data(PLUGIN_ID, SAVE_KEY)
        .and_then(|b| SudokuApp::deserialize(&b))
        .unwrap_or_else(|| SudokuApp::new(boot_ms ^ 0x5D0C_7788_1234_9ABC));
    app.set_uk(ctx.is_ukrainian());

    let mut cache = SudokuRenderCache::default();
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
                    if matches!(app.modal, SudokuModal::Pause { .. }) && index == 3 && dir >= 0 {
                        app.set_menu_sel(3);
                        if run_help_modal(ctx, &SUDOKU_HELP) {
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
                    match app.step(16, mask, 0, false, ctx.ticks_ms()) {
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
                    if app.step(16, btn::B, 0, false, ctx.ticks_ms()) == StepOutcome::Exit {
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
            SUDOKU_HELP.header_title(uk)
        } else {
            ctx.tr("Sudoku", "Судоку").to_string()
        };
        let t = begin_screen(ctx, &hdr_title);
        app.render(ctx, t, &audio, &mut cache, now_ms, uk);
        ctx.present();

        let inp = ctx.poll_input(16);
        if inp.should_exit {
            let _ = ctx.save_plugin_data(PLUGIN_ID, SAVE_KEY, &app.serialize());
            return 0;
        }

        let suppress_rep = app.is_dial_suppressing_dpad() || inp.held(btn::A);
        let eff_pressed = repeater.filter(inp.pressed, inp.held, ctx.ticks_ms(), suppress_rep);
        match app.step(dt_ms, eff_pressed, inp.held, inp.menu_requested, now_ms) {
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
    id: "sudoku",
    name: "Sudoku",
    name_uk: "Судоку",
    author: "UIPod",
    version: "0.1.0",
    category: uipod_plugin_sdk::PluginCategory::Game,
    kind: uipod_plugin_sdk::PluginKind::MenuDriven,
    extensions: "",
    entry: run_sudoku,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::solver::{count_solutions_capped, generate_unique_puzzle, peer_indices, Difficulty};

    #[test]
    fn generator_guarantees_exact_unique_solution_across_all_4_difficulties() {
        for (i, diff) in Difficulty::ALL.into_iter().enumerate() {
            let (puzzle, solution) = generate_unique_puzzle(diff, 2026_11_29 + i as u64 * 97);
            let clues = puzzle.iter().filter(|&&v| v != 0).count();
            assert!(clues < 81 && clues >= 17, "clues={clues} for {diff:?}");
            assert_eq!(
                count_solutions_capped(&puzzle, 2),
                1,
                "puzzle for {diff:?} must have exact 1 unique solution"
            );
            assert_eq!(count_solutions_capped(&solution, 2), 1);
            assert!(compute_conflicts(&solution).iter().all(|&c| !c));
        }
    }

    #[test]
    fn conflicts_peer_mark_autoclear_quick_dial_undo_and_save_roundtrip() {
        // Verify 3x3 Quick-Dial mapping (`Center=5, UL=1, U=2, UR=3, L=4, R=6, DL=7, D=8, DR=9`)
        assert_eq!(dial_digit_from_dir(-1, -1), 1);
        assert_eq!(dial_digit_from_dir(0, -1), 2);
        assert_eq!(dial_digit_from_dir(1, -1), 3);
        assert_eq!(dial_digit_from_dir(-1, 0), 4);
        assert_eq!(dial_digit_from_dir(0, 0), 5);
        assert_eq!(dial_digit_from_dir(1, 0), 6);
        assert_eq!(dial_digit_from_dir(-1, 1), 7);
        assert_eq!(dial_digit_from_dir(0, 1), 8);
        assert_eq!(dial_digit_from_dir(1, 1), 9);

        let mut app = SudokuApp::new(777);
        let open_idx = app.given.iter().position(|&v| v == 0).unwrap();
        let r = open_idx / 9;
        let c = open_idx % 9;
        let true_d = app.solution[open_idx];

        // Find a peer cell that is also not given (or just stamp notes on a peer index directly)
        let peer_idx = peer_indices(open_idx)
            .into_iter()
            .find(|&p| app.given[p] == 0)
            .unwrap();
        let pr = peer_idx / 9;
        let pc = peer_idx % 9;

        // 1. Add pencil mark `true_d` on peer cell
        app.notes_mode = true;
        assert!(app.apply_digit_at(pr, pc, true_d));
        assert_ne!(app.notes[peer_idx] & (1u16 << true_d), 0);

        // 2. Place final Ink digit `true_d` on `(r, c)` -> peer's pencil mark `true_d` auto-clears!
        app.notes_mode = false;
        assert!(app.apply_digit_at(r, c, true_d));
        assert_eq!(app.grid[open_idx], true_d);
        assert_eq!(app.notes[peer_idx] & (1u16 << true_d), 0);

        // 3. Undo restores both `(r, c)` AND the cleared peer pencil mark!
        assert!(app.undo());
        assert_eq!(app.grid[open_idx], 0);
        assert_ne!(app.notes[peer_idx] & (1u16 << true_d), 0);

        // 4. Conflict detection: place a digit already present in a peer cell
        let given_peer = peer_indices(open_idx)
            .into_iter()
            .find(|&p| app.given[p] != 0)
            .unwrap();
        let dup_digit = app.given[given_peer];
        assert!(app.apply_digit_at(r, c, dup_digit));
        assert!(app.conflicts[open_idx]);
        assert!(app.conflicts[given_peer]);

        // 5. Save/load roundtrip preserves grid, notes, conflicts, and best times
        app.best_times_sec = [120, 245, 0, 610];
        let raw = app.serialize();
        let restored = SudokuApp::deserialize(&raw).expect("sudoku roundtrip");
        assert_eq!(restored.grid, app.grid);
        assert_eq!(restored.notes, app.notes);
        assert_eq!(restored.best_times_sec, [120, 245, 0, 610]);
        assert!(restored.conflicts[open_idx]);
    }

    #[test]
    fn centered_playfield_system_header_and_help_menu_contract() {
        use crate::render::{SudokuRenderCache, LAYOUT};
        let board_left = LAYOUT.grid_x;
        let board_right = LAYOUT.grid_x + LAYOUT.grid_px;
        assert!(
            (board_left - (1024.0 - board_right)).abs() <= 4.0,
            "Sudoku playfield not centered: left={board_left}, right_margin={}",
            1024.0 - board_right
        );

        let mut app = SudokuApp::new(2026);
        app.step(16, btn::START, 0, true, 1);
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

        let app_live = SudokuApp::new(2026);
        let mut canvas = CheckCanvas {
            header_title: None,
            min_fsz: 999.0,
        };
        let mut cache = SudokuRenderCache::default();
        app_live.render(
            &mut canvas,
            PluginTheme { bg: 0xD8E2CE, fg: 0x162014, fg1: 0xA6B59B, fg2: 0x4E6147 },
            &HudAudioState::default(),
            &mut cache,
            0,
            false,
        );
        assert_eq!(canvas.header_title.as_deref(), Some("Sudoku"));
        assert!(canvas.min_fsz >= 18.0, "unexpected micro-font {}", canvas.min_fsz);
    }

    #[test]
    fn power_suspend_atomic_autosave_restores_board_undo_stack_timer_and_idempotent_menu() {
        let tmp = std::env::temp_dir().join(format!(
            "uipod_sudoku_suspend_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let state_path = tmp.join(SAVE_KEY);

        let mut app = SudokuApp::new(2026_11_30);
        let initial_grid = app.grid;
        let open_cells: Vec<usize> = app
            .given
            .iter()
            .enumerate()
            .filter_map(|(i, &g)| (g == 0).then_some(i))
            .collect();
        let c0 = open_cells[0];
        let c1 = open_cells[1];

        assert!(app.apply_digit_at(c0 / 9, c0 % 9, app.solution[c0]));
        app.notes_mode = true;
        assert!(app.apply_digit_at(c1 / 9, c1 % 9, 5));
        app.notes_mode = false;
        assert_eq!(app.step(3_450, 0, 0, false, 1), StepOutcome::Continue);
        assert_eq!(app.elapsed_total_ms(), 3_450);
        assert_eq!(app.undo_depth(), 2);
        assert!(!app.is_menu_open());

        // Dispatch POWER pre-sleep (`btn::SUSPEND_MENU`) without exiting the plugin:
        let out = app.step(16, btn::SUSPEND_MENU, 0, false, 2);
        assert_eq!(out, StepOutcome::StateMutated);
        assert!(uipod_plugin_sdk::write_atomic_synced(
            &state_path,
            &app.serialize()
        ));
        assert!(state_path.is_file(), "sudoku_state.bin must exist immediately");
        assert!(!tmp.join("sudoku_state.bin.tmp").exists());
        assert!(app.is_menu_open(), "context menu must open on POWER suspend");
        assert_eq!(
            app.elapsed_total_ms(),
            3_450,
            "suspend tick must not advance gameplay timer"
        );

        // Second POWER suspend while menu is already open keeps menu open idempotently!
        assert_eq!(
            app.step(16, btn::SUSPEND_MENU, 0, false, 3),
            StepOutcome::StateMutated
        );
        assert!(app.is_menu_open(), "second suspend must keep menu open");

        // Deserialize into fresh instance and verify exact board, move stack, and elapsed timer
        let raw = std::fs::read(&state_path).unwrap();
        let mut restored = SudokuApp::deserialize(&raw).expect("deserialize sudoku_state.bin");
        assert_eq!(restored.grid, app.grid);
        assert_eq!(restored.notes, app.notes);
        assert_eq!(restored.undo_depth(), 2);
        assert_eq!(restored.elapsed_total_ms(), 3_450);
        assert!(restored.undo());
        assert!(restored.undo());
        assert_eq!(restored.grid, initial_grid);
        assert_eq!(restored.notes, [0u16; 81]);

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
