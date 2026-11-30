//! Native & Web `Nonograms` (`Нонограми`) Picross plugin for UIPod:
//! `10x10`, `15x15`, `20x20` boards with 24 curated retro audio/handheld pixel-art puzzles +
//! procedural 100% line-solvable generator, Drag-Lock `A`/`X` painting, live `[N]` span counter,
//! 50% Bayer-dithered `R1` tentative pencil shade, 128-step Undo, Smart Row/Col Hint (`SELECT`),
//! persistent auto-save/resume, and shared `uipod-plugin-sdk` menu chrome.

pub mod pack;
pub mod render;
pub mod solver;

use std::path::Path;

use uipod_plugin_sdk::puzzle_kit::{
    fmt_clock_sec, HudAudioState, KeyRepeat, NativeMenuDesc, NativeMenuRow, PluginCanvas,
};
use uipod_plugin_sdk::ui::{
    begin_screen, label_exit, label_help, run_help_modal, HelpControl, NativeConfirmPopup,
    PluginHelpContent, PluginHelpModal, PopupAction,
};
use uipod_plugin_sdk::{btn, HostContext, MenuDirOutcome, MenuItem, PluginTheme};

use crate::pack::{pack_for_size, PACK_PER_SIZE};
use crate::render::{render_nonogram_app, NonogramRenderCache};
use crate::solver::{
    extract_puzzle_clues, find_smart_hint_line, generate_solvable_puzzle, CellMark, GridSize,
    HintLine, PuzzleClues, MAX_CELLS,
};

pub const PLUGIN_ID: &str = "nonogram";
pub const SAVE_KEY: &str = "nonogram_state.bin";
const SAVE_MAGIC: &[u8; 4] = b"UNG1";
const MAX_UNDO: usize = 128;

pub const NONOGRAM_HELP: PluginHelpContent = PluginHelpContent {
    title_en: "Nonograms",
    title_uk: "Нонограми",
    controls: &[
        HelpControl::new("D-Pad", "Хрестовина", "Move cell cursor", "Перемістити курсор"),
        HelpControl::new("A + D-Pad", "A + Хрестовина", "Drag-paint or erase filled cells", "Зафарбувати / Стерти серію"),
        HelpControl::new("X + D-Pad", "X + Хрестовина", "Drag-mark empty cells with X", "Позначити порожні клітинки X"),
        HelpControl::same_key("R1", "Tentative pencil shade", "Чернеткова позначка"),
        HelpControl::new("Y / L1", "Y / L1", "Undo last stroke", "Скасувати останній штрих"),
        HelpControl::same_key("SELECT", "Highlight next solvable line", "Підказати наступну лінію"),
    ],
    rules_en: &[
        "Numbers show lengths of consecutive filled blocks in each row and column.",
        "Leave at least one empty cell between separate blocks in the same line.",
    ],
    rules_uk: &[
        "Числа вказують довжину суцільних зафарбованих груп у рядку чи стовпці.",
        "Між окремими групами клітинок має бути щонайменше одна порожня.",
    ],
};

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PuzzleSource {
    PixelArt = 0,
    Random = 1,
}

impl PuzzleSource {
    #[inline]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::PixelArt),
            1 => Some(Self::Random),
            _ => None,
        }
    }

    #[inline]
    pub const fn toggle(self) -> Self {
        match self {
            Self::PixelArt => Self::Random,
            Self::Random => Self::PixelArt,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuAction {
    Continue,
    GridSize,
    PuzzleSource,
    NewPuzzle,
    Hint,
    ClearTentative,
    Undo,
    Help,
    Exit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepOutcome {
    Continue,
    StateMutated,
    Exit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DragBrush {
    PaintFill,
    EraseFill,
    PaintCross,
    EraseCross,
    PaintTentative,
    EraseTentative,
    ProtectedNoop,
}

#[derive(Clone, Copy, Debug)]
struct DragState {
    button_mask: u32,
    brush: DragBrush,
    anchor_row: usize,
    anchor_col: usize,
    undo_recorded: bool,
}

#[derive(Clone, Debug)]
struct UndoEntry {
    cells: [CellMark; MAX_CELLS],
    cursor_row: u8,
    cursor_col: u8,
}

pub struct NonogramApp {
    pub size: GridSize,
    pub source: PuzzleSource,
    pub pack_index: u8,
    pub completed_pack_mask: u32,
    pub active_puzzle: bool,
    pub solved: bool,
    pub solution: [bool; MAX_CELLS],
    pub clues: PuzzleClues,
    pub cells: [CellMark; MAX_CELLS],
    pub cursor_row: usize,
    pub cursor_col: usize,
    pub elapsed_sec: u32,
    pub hint_line: Option<HintLine>,
    pub menu_open: bool,
    pub menu_sel: usize,
    pub menu_size: GridSize,
    pub menu_source: PuzzleSource,
    pub help_modal: PluginHelpModal,
    pub result_popup: NativeConfirmPopup,
    pub uk_locale: bool,
    undo_stack: Vec<UndoEntry>,
    drag: Option<DragState>,
    sec_accum_ms: u32,
    seed_counter: u64,
}

impl NonogramApp {
    pub fn new(seed: u64) -> Self {
        let s = seed | 1;
        let p = &pack_for_size(GridSize::Size10)[0];
        let solution = p.decode_solution();
        let clues = extract_puzzle_clues(&solution, 10);
        Self {
            size: GridSize::Size10,
            source: PuzzleSource::PixelArt,
            pack_index: 0,
            completed_pack_mask: 0,
            active_puzzle: true,
            solved: false,
            solution,
            clues,
            cells: [CellMark::Empty; MAX_CELLS],
            cursor_row: 0,
            cursor_col: 0,
            elapsed_sec: 0,
            hint_line: None,
            menu_open: false,
            menu_sel: 0,
            menu_size: GridSize::Size10,
            menu_source: PuzzleSource::PixelArt,
            help_modal: PluginHelpModal::new(),
            result_popup: NativeConfirmPopup::new(),
            uk_locale: false,
            undo_stack: Vec::with_capacity(MAX_UNDO),
            drag: None,
            sec_accum_ms: 0,
            seed_counter: s,
        }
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
        let p_title = self.current_puzzle_title(uk);
        let clock = fmt_clock_sec(self.elapsed_sec);
        let stats = if uk {
            format!("«{p_title}»  •  Час: {clock}")
        } else {
            format!("\"{p_title}\"  •  Time: {clock}")
        };
        let buttons = vec![
            (if uk { "Нова гра" } else { "Next Puzzle" }).to_string(),
            (if uk { "Меню" } else { "Menu" }).to_string(),
            label_exit(uk).to_string(),
        ];
        self.result_popup.open_result(
            if uk {
                "Пазл розв'язано!"
            } else {
                "Puzzle Solved!"
            },
            stats,
            buttons,
        );
    }

    /// Creates a cold-boot instance showing the standard Title Menu (`Continue` hidden until started).
    pub fn new_title_screen(seed: u64) -> Self {
        let mut app = Self::new(seed);
        app.active_puzzle = false;
        app.menu_open = true;
        app.menu_sel = 2; // Highlight `New Puzzle`
        app
    }

    #[inline]
    pub fn has_unfinished_puzzle(&self) -> bool {
        self.active_puzzle && !self.solved
    }

    #[inline]
    pub fn has_tentative_marks(&self) -> bool {
        let n = self.size.dim() * self.size.dim();
        self.cells[..n].contains(&CellMark::Tentative)
    }

    #[inline]
    pub fn completed_count_for_size(&self, size: GridSize) -> usize {
        let base = (size as usize) * PACK_PER_SIZE;
        let mask = (self.completed_pack_mask >> base) & ((1u32 << PACK_PER_SIZE) - 1);
        mask.count_ones() as usize
    }

    pub fn current_puzzle_title(&self, uk: bool) -> String {
        match self.source {
            PuzzleSource::PixelArt => {
                let pack = pack_for_size(self.size);
                let idx = (self.pack_index as usize).min(PACK_PER_SIZE - 1);
                pack[idx].title(uk).to_string()
            }
            PuzzleSource::Random => {
                if uk {
                    format!("Логічна {}", self.size.label())
                } else {
                    format!("Logic {}", self.size.label())
                }
            }
        }
    }

    pub fn fill_progress(&self) -> (usize, usize) {
        let n = self.size.dim() * self.size.dim();
        let done = self.cells[..n]
            .iter()
            .filter(|&&m| m == CellMark::Filled)
            .count();
        let target = self.solution[..n].iter().filter(|&&b| b).count();
        (done, target)
    }

    pub fn active_drag_span(&self) -> Option<usize> {
        let d = self.drag?;
        if d.brush == DragBrush::ProtectedNoop {
            return None;
        }
        let dr = self.cursor_row.abs_diff(d.anchor_row);
        let dc = self.cursor_col.abs_diff(d.anchor_col);
        Some(dr.max(dc) + 1)
    }

    pub fn menu_items(&self) -> Vec<MenuAction> {
        let mut out = Vec::with_capacity(8);
        let active = self.has_unfinished_puzzle();
        if active {
            out.push(MenuAction::Continue);
        }
        out.push(MenuAction::GridSize);
        out.push(MenuAction::PuzzleSource);
        out.push(MenuAction::NewPuzzle);
        if active {
            out.push(MenuAction::Hint);
            if self.has_tentative_marks() {
                out.push(MenuAction::ClearTentative);
            }
            out.push(MenuAction::Undo);
        }
        out.push(MenuAction::Help);
        out.push(MenuAction::Exit);
        out
    }

    pub fn open_menu(&mut self) {
        self.drag = None;
        self.menu_size = self.size;
        self.menu_source = self.source;
        self.menu_open = true;
        self.menu_sel = if self.has_unfinished_puzzle() {
            0 // `Continue`
        } else {
            2 // `New Puzzle`
        };
    }

    pub fn start_new_puzzle(&mut self, size: GridSize, source: PuzzleSource, salt: u64) {
        self.seed_counter = self
            .seed_counter
            .wrapping_add(0x9E37_79B9_7F4A_7C15 ^ salt)
            .rotate_left(17);
        self.size = size;
        self.source = source;
        self.menu_size = size;
        self.menu_source = source;

        let dim = size.dim();
        match source {
            PuzzleSource::PixelArt => {
                let base = (size as usize) * PACK_PER_SIZE;
                let next_idx = (0..PACK_PER_SIZE)
                    .find(|&i| (self.completed_pack_mask & (1u32 << (base + i))) == 0)
                    .unwrap_or_else(|| {
                        if self.active_puzzle && self.size == size {
                            ((self.pack_index as usize) + 1) % PACK_PER_SIZE
                        } else {
                            0
                        }
                    });
                self.pack_index = next_idx as u8;
                let sol = pack_for_size(size)[next_idx].decode_solution();
                self.clues = extract_puzzle_clues(&sol, dim);
                self.solution = sol;
            }
            PuzzleSource::Random => {
                let (sol, clues) = generate_solvable_puzzle(size, self.seed_counter);
                self.solution = sol;
                self.clues = clues;
            }
        }

        self.cells = [CellMark::Empty; MAX_CELLS];
        self.cursor_row = 0;
        self.cursor_col = 0;
        self.elapsed_sec = 0;
        self.sec_accum_ms = 0;
        self.active_puzzle = true;
        self.solved = false;
        self.hint_line = None;
        self.menu_open = false;
        self.help_modal.close();
        self.result_popup.close();
        self.undo_stack.clear();
        self.drag = None;
    }

    fn push_undo_snapshot(&mut self) {
        if self.undo_stack.len() >= MAX_UNDO {
            self.undo_stack.remove(0);
        }
        self.undo_stack.push(UndoEntry {
            cells: self.cells,
            cursor_row: self.cursor_row as u8,
            cursor_col: self.cursor_col as u8,
        });
    }

    pub fn undo(&mut self) -> bool {
        let Some(entry) = self.undo_stack.pop() else {
            return false;
        };
        self.cells = entry.cells;
        let dim = self.size.dim();
        self.cursor_row = (entry.cursor_row as usize).min(dim - 1);
        self.cursor_col = (entry.cursor_col as usize).min(dim - 1);
        self.solved = false;
        self.result_popup.close();
        self.hint_line = None;
        true
    }

    pub fn clear_tentative(&mut self) -> bool {
        if !self.has_tentative_marks() {
            return false;
        }
        self.push_undo_snapshot();
        let n = self.size.dim() * self.size.dim();
        for cell in &mut self.cells[..n] {
            if *cell == CellMark::Tentative {
                *cell = CellMark::Empty;
            }
        }
        true
    }

    pub fn trigger_smart_hint(&mut self) -> bool {
        if !self.has_unfinished_puzzle() {
            return false;
        }
        let Some(hl) =
            find_smart_hint_line(&self.cells, &self.solution, &self.clues, self.hint_line)
        else {
            return false;
        };
        self.hint_line = Some(hl);
        match hl {
            HintLine::Row(r) => self.cursor_row = r,
            HintLine::Col(c) => self.cursor_col = c,
        }
        true
    }

    fn check_solved(&mut self) {
        let n = self.size.dim() * self.size.dim();
        let exact = (0..n).all(|i| (self.cells[i] == CellMark::Filled) == self.solution[i]);
        if exact && !self.solved {
            self.solved = true;
            self.drag = None;
            self.hint_line = None;
            if self.source == PuzzleSource::PixelArt {
                let bit = (self.size as usize) * PACK_PER_SIZE + (self.pack_index as usize);
                if bit < 24 {
                    self.completed_pack_mask |= 1u32 << bit;
                }
            }
            self.open_solved_popup();
        }
    }

    fn apply_drag_brush_at_cursor(&mut self) -> bool {
        let Some(mut d) = self.drag else {
            return false;
        };
        let dim = self.size.dim();
        let idx = self.cursor_row * dim + self.cursor_col;
        let cur = self.cells[idx];

        // Strict Drag-Lock rules:
        // - Fill / EraseFill NEVER overwrites `Crossed` (`X`)!
        // - Cross / EraseCross NEVER overwrites `Filled`!
        let next = match d.brush {
            DragBrush::PaintFill => match cur {
                CellMark::Empty | CellMark::Tentative => Some(CellMark::Filled),
                CellMark::Filled | CellMark::Crossed => None,
            },
            DragBrush::EraseFill => match cur {
                CellMark::Filled => Some(CellMark::Empty),
                _ => None,
            },
            DragBrush::PaintCross => match cur {
                CellMark::Empty | CellMark::Tentative => Some(CellMark::Crossed),
                CellMark::Crossed | CellMark::Filled => None,
            },
            DragBrush::EraseCross => match cur {
                CellMark::Crossed => Some(CellMark::Empty),
                _ => None,
            },
            DragBrush::PaintTentative => match cur {
                CellMark::Empty => Some(CellMark::Tentative),
                _ => None,
            },
            DragBrush::EraseTentative => match cur {
                CellMark::Tentative => Some(CellMark::Empty),
                _ => None,
            },
            DragBrush::ProtectedNoop => None,
        };

        let Some(target_mark) = next else {
            return false;
        };
        if !d.undo_recorded {
            self.push_undo_snapshot();
            d.undo_recorded = true;
            self.drag = Some(d);
        }
        self.cells[idx] = target_mark;
        self.hint_line = None;
        self.check_solved();
        true
    }

    fn begin_stroke(&mut self, btn_mask: u32, held: u32) -> bool {
        if self.solved || !self.active_puzzle {
            return false;
        }
        let dim = self.size.dim();
        let cur = self.cells[self.cursor_row * dim + self.cursor_col];
        let brush = if btn_mask == btn::A {
            match cur {
                CellMark::Empty | CellMark::Tentative => DragBrush::PaintFill,
                CellMark::Filled => DragBrush::EraseFill,
                CellMark::Crossed => DragBrush::ProtectedNoop,
            }
        } else if btn_mask == btn::X {
            match cur {
                CellMark::Empty | CellMark::Tentative => DragBrush::PaintCross,
                CellMark::Crossed => DragBrush::EraseCross,
                CellMark::Filled => DragBrush::ProtectedNoop,
            }
        } else {
            match cur {
                CellMark::Empty => DragBrush::PaintTentative,
                CellMark::Tentative => DragBrush::EraseTentative,
                CellMark::Filled | CellMark::Crossed => DragBrush::ProtectedNoop,
            }
        };

        self.drag = Some(DragState {
            button_mask: btn_mask,
            brush,
            anchor_row: self.cursor_row,
            anchor_col: self.cursor_col,
            undo_recorded: false,
        });
        let mutated = self.apply_drag_brush_at_cursor();
        if (held & btn_mask) == 0 {
            self.drag = None;
        }
        mutated
    }

    pub fn suspend_to_menu(&mut self) -> StepOutcome {
        self.drag = None;
        if !self.help_modal.open && !self.result_popup.open && !self.menu_open {
            self.open_menu();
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
            self.drag = None;
            if menu_requested {
                self.help_modal.close();
            } else {
                self.help_modal
                    .handle_input(pressed, &NONOGRAM_HELP, self.uk_locale);
            }
            return StepOutcome::Continue;
        }

        if self.menu_open {
            self.drag = None;
            return self.step_menu(pressed, menu_requested, salt);
        }

        if self.result_popup.open {
            self.drag = None;
            if menu_requested || (pressed & (btn::START | btn::MENU)) != 0 {
                self.result_popup.close();
                self.open_menu();
                return StepOutcome::StateMutated;
            }
            match self.result_popup.handle_input(pressed) {
                PopupAction::Selected(0) => {
                    self.start_new_puzzle(self.size, self.source, salt);
                    return StepOutcome::StateMutated;
                }
                PopupAction::Selected(1) => {
                    self.result_popup.close();
                    self.open_menu();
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

        if self.has_unfinished_puzzle() {
            self.sec_accum_ms += dt_ms;
            while self.sec_accum_ms >= 1000 {
                self.sec_accum_ms -= 1000;
                self.elapsed_sec = self.elapsed_sec.saturating_add(1);
            }
        }

        if menu_requested || (pressed & (btn::START | btn::MENU | btn::B)) != 0 {
            self.open_menu();
            return StepOutcome::StateMutated;
        }

        if self.solved {
            if (pressed & btn::A) != 0 {
                self.open_solved_popup();
                return StepOutcome::Continue;
            }
            return StepOutcome::Continue;
        }

        // Release active drag latch if held button was let go
        if let Some(d) = self.drag {
            if (held & d.button_mask) == 0 {
                self.drag = None;
            }
        }

        let mut mutated = false;

        // Rising edge of `A`, `X`, or `R1` (`btn::R`) starts a new Drag-Lock stroke
        if (pressed & btn::A) != 0 {
            mutated |= self.begin_stroke(btn::A, held);
        } else if (pressed & btn::X) != 0 {
            mutated |= self.begin_stroke(btn::X, held);
        } else if (pressed & btn::R) != 0 {
            mutated |= self.begin_stroke(btn::R, held);
        } else if (pressed & (btn::Y | btn::L)) != 0 {
            self.drag = None;
            if self.undo() {
                return StepOutcome::StateMutated;
            }
            return StepOutcome::Continue;
        } else if (pressed & btn::SELECT) != 0 {
            self.trigger_smart_hint();
            return StepOutcome::Continue;
        }

        // D-Pad movement: wraps when free-roaming; clamps cleanly at edges while drag-painting!
        let dim = self.size.dim();
        let is_dragging = self.drag.is_some() || (held & (btn::A | btn::X | btn::R)) != 0;
        let mut moved = false;

        if (pressed & btn::LEFT) != 0 {
            if is_dragging {
                if self.cursor_col > 0 {
                    self.cursor_col -= 1;
                    moved = true;
                }
            } else {
                self.cursor_col = (self.cursor_col + dim - 1) % dim;
                moved = true;
            }
        } else if (pressed & btn::RIGHT) != 0 {
            if is_dragging {
                if self.cursor_col + 1 < dim {
                    self.cursor_col += 1;
                    moved = true;
                }
            } else {
                self.cursor_col = (self.cursor_col + 1) % dim;
                moved = true;
            }
        } else if (pressed & btn::UP) != 0 {
            if is_dragging {
                if self.cursor_row > 0 {
                    self.cursor_row -= 1;
                    moved = true;
                }
            } else {
                self.cursor_row = (self.cursor_row + dim - 1) % dim;
                moved = true;
            }
        } else if (pressed & btn::DOWN) != 0 {
            if is_dragging {
                if self.cursor_row + 1 < dim {
                    self.cursor_row += 1;
                    moved = true;
                }
            } else {
                self.cursor_row = (self.cursor_row + 1) % dim;
                moved = true;
            }
        }

        if moved && self.drag.is_some() {
            mutated |= self.apply_drag_brush_at_cursor();
        }

        if mutated {
            StepOutcome::StateMutated
        } else {
            StepOutcome::Continue
        }
    }

    fn step_menu(&mut self, pressed: u32, menu_requested: bool, salt: u64) -> StepOutcome {
        let items = self.menu_items();
        let count = items.len();
        if count == 0 {
            return StepOutcome::Continue;
        }
        self.menu_sel = self.menu_sel.min(count - 1);

        if menu_requested || (pressed & (btn::B | btn::START | btn::MENU)) != 0 {
            if self.active_puzzle {
                self.menu_open = false;
                return StepOutcome::Continue;
            } else if (pressed & btn::B) != 0 {
                return StepOutcome::Exit;
            }
            return StepOutcome::Continue;
        }

        if (pressed & btn::UP) != 0 {
            self.menu_sel = (self.menu_sel + count - 1) % count;
            return StepOutcome::Continue;
        }
        if (pressed & btn::DOWN) != 0 {
            self.menu_sel = (self.menu_sel + 1) % count;
            return StepOutcome::Continue;
        }

        let current = items[self.menu_sel];
        if (pressed & (btn::LEFT | btn::RIGHT)) != 0 {
            let dir = if (pressed & btn::LEFT) != 0 { -1 } else { 1 };
            match current {
                MenuAction::GridSize => {
                    self.menu_size = self.menu_size.cycle(dir);
                }
                MenuAction::PuzzleSource => {
                    self.menu_source = self.menu_source.toggle();
                }
                _ => {}
            }
            return StepOutcome::Continue;
        }

        if (pressed & btn::A) == 0 {
            return StepOutcome::Continue;
        }

        match current {
            MenuAction::Continue => {
                self.menu_open = false;
                StepOutcome::Continue
            }
            MenuAction::GridSize => {
                self.menu_size = self.menu_size.cycle(1);
                StepOutcome::Continue
            }
            MenuAction::PuzzleSource => {
                self.menu_source = self.menu_source.toggle();
                StepOutcome::Continue
            }
            MenuAction::NewPuzzle => {
                self.start_new_puzzle(self.menu_size, self.menu_source, salt);
                StepOutcome::StateMutated
            }
            MenuAction::Hint => {
                self.menu_open = false;
                self.trigger_smart_hint();
                StepOutcome::Continue
            }
            MenuAction::ClearTentative => {
                let ok = self.clear_tentative();
                self.menu_open = false;
                if ok {
                    StepOutcome::StateMutated
                } else {
                    StepOutcome::Continue
                }
            }
            MenuAction::Undo => {
                let ok = self.undo();
                self.menu_open = false;
                if ok {
                    StepOutcome::StateMutated
                } else {
                    StepOutcome::Continue
                }
            }
            MenuAction::Help => {
                self.menu_open = false;
                self.help_modal.open();
                StepOutcome::Continue
            }
            MenuAction::Exit => StepOutcome::Exit,
        }
    }

    #[inline]
    pub fn is_menu_open(&self) -> bool {
        self.menu_open && !self.help_modal.open
    }

    pub fn set_menu_sel(&mut self, sel: usize) {
        let len = self.menu_items().len();
        if len > 0 {
            self.menu_sel = sel.min(len - 1);
        }
    }

    pub fn native_menu(&self, uk: bool) -> Option<NativeMenuDesc> {
        if !self.menu_open || self.help_modal.open {
            return None;
        }
        let items = self.menu_items();
        let size_val = self.menu_size.label().to_string();
        let src_val = match self.menu_source {
            PuzzleSource::PixelArt => {
                let done = self.completed_count_for_size(self.menu_size);
                if uk {
                    format!("Піксель-арт ({done}/{PACK_PER_SIZE})")
                } else {
                    format!("Pixel Art ({done}/{PACK_PER_SIZE})")
                }
            }
            PuzzleSource::Random => {
                if uk {
                    "Випадкові".to_string()
                } else {
                    "Random".to_string()
                }
            }
        };

        let mut rows = Vec::with_capacity(items.len());
        for item in &items {
            rows.push(match item {
                MenuAction::Continue => {
                    NativeMenuRow::action(if uk { "Продовжити" } else { "Continue" })
                }
                MenuAction::GridSize => NativeMenuRow::option(
                    if uk { "Розмір поля" } else { "Grid Size" },
                    size_val.clone(),
                ),
                MenuAction::PuzzleSource => NativeMenuRow::option(
                    if uk { "Джерело пазлів" } else { "Puzzle Source" },
                    src_val.clone(),
                ),
                MenuAction::NewPuzzle => {
                    NativeMenuRow::action(if uk { "Нова гра" } else { "New Puzzle" })
                }
                MenuAction::Hint => {
                    NativeMenuRow::action(if uk { "Підказка" } else { "Hint" })
                }
                MenuAction::ClearTentative => NativeMenuRow::action(if uk {
                    "Очистити чернетку"
                } else {
                    "Clear Tentative"
                }),
                MenuAction::Undo => {
                    NativeMenuRow::action(if uk { "Скасувати" } else { "Undo" })
                }
                MenuAction::Help => NativeMenuRow::submenu(label_help(uk)),
                MenuAction::Exit => NativeMenuRow::action(label_exit(uk)),
            });
        }

        Some(NativeMenuDesc {
            title: (if uk { "Нонограми" } else { "Nonograms" }).to_string(),
            rows,
            sel: self.menu_sel.min(items.len().saturating_sub(1)),
        })
    }

    pub fn render(
        &self,
        canvas: &mut dyn PluginCanvas,
        theme: PluginTheme,
        audio: &HudAudioState,
        cache: &mut NonogramRenderCache,
        now_ms: u64,
        uk: bool,
    ) {
        render_nonogram_app(canvas, theme, self, audio, cache, now_ms, uk);
    }

    pub fn serialize(&self) -> Vec<u8> {
        let mut b = Vec::with_capacity(4 + 12 + 8 + MAX_CELLS * 2);
        b.extend_from_slice(SAVE_MAGIC);
        b.push(self.size as u8);
        b.push(self.source as u8);
        b.push(self.pack_index);
        b.push(u8::from(self.active_puzzle));
        b.push(u8::from(self.solved));
        b.push(self.cursor_row as u8);
        b.push(self.cursor_col as u8);
        b.push(0); // reserved
        b.extend_from_slice(&self.completed_pack_mask.to_le_bytes());
        b.extend_from_slice(&self.elapsed_sec.to_le_bytes());
        for &s in &self.solution {
            b.push(u8::from(s));
        }
        for &c in &self.cells {
            b.push(c as u8);
        }
        // Extended v2 trailer (`UNG2`): sub-second timer + packed 2-bit-per-cell undo stack
        b.extend_from_slice(b"UNG2");
        b.extend_from_slice(&self.sec_accum_ms.to_le_bytes());
        let cnt = self.undo_stack.len().min(MAX_UNDO) as u16;
        b.extend_from_slice(&cnt.to_le_bytes());
        let skip = self.undo_stack.len().saturating_sub(cnt as usize);
        for u in &self.undo_stack[skip..] {
            b.push(u.cursor_row);
            b.push(u.cursor_col);
            for chunk in u.cells.chunks_exact(4) {
                let packed = (chunk[0] as u8 & 0x03)
                    | ((chunk[1] as u8 & 0x03) << 2)
                    | ((chunk[2] as u8 & 0x03) << 4)
                    | ((chunk[3] as u8 & 0x03) << 6);
                b.push(packed);
            }
        }
        b
    }

    pub fn deserialize(bytes: &[u8]) -> Option<Self> {
        const EXPECTED: usize = 4 + 8 + 4 + 4 + MAX_CELLS * 2;
        if bytes.len() < EXPECTED || &bytes[..4] != SAVE_MAGIC {
            return None;
        }
        let size = GridSize::from_u8(bytes[4])?;
        let source = PuzzleSource::from_u8(bytes[5])?;
        let pack_index = bytes[6].min((PACK_PER_SIZE - 1) as u8);
        let active_puzzle = bytes[7] != 0;
        let solved = bytes[8] != 0;
        let dim = size.dim();
        let cursor_row = (bytes[9] as usize).min(dim - 1);
        let cursor_col = (bytes[10] as usize).min(dim - 1);
        let completed_pack_mask =
            u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]) & 0x00FF_FFFF;
        let elapsed_sec = u32::from_le_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);

        let mut off = 20usize;
        let mut solution = [false; MAX_CELLS];
        for slot in &mut solution {
            if bytes[off] > 1 {
                return None;
            }
            *slot = bytes[off] != 0;
            off += 1;
        }
        let mut cells = [CellMark::Empty; MAX_CELLS];
        for slot in &mut cells {
            *slot = CellMark::from_u8(bytes[off])?;
            off += 1;
        }

        let mut sec_accum_ms = 0u32;
        let mut undo_stack = Vec::with_capacity(MAX_UNDO);
        if bytes.len() >= off + 10 && &bytes[off..off + 4] == b"UNG2" {
            let mut p = off + 4;
            sec_accum_ms =
                u32::from_le_bytes([bytes[p], bytes[p + 1], bytes[p + 2], bytes[p + 3]]).min(999);
            p += 4;
            let cnt = (u16::from_le_bytes([bytes[p], bytes[p + 1]]) as usize).min(MAX_UNDO);
            p += 2;
            const PACKED_ENTRY_BYTES: usize = 2 + (MAX_CELLS / 4);
            if p + cnt * PACKED_ENTRY_BYTES <= bytes.len() {
                for _ in 0..cnt {
                    let crow = bytes[p].min((dim - 1) as u8);
                    let ccol = bytes[p + 1].min((dim - 1) as u8);
                    p += 2;
                    let mut u_cells = [CellMark::Empty; MAX_CELLS];
                    for (ci, &pk) in bytes[p..p + (MAX_CELLS / 4)].iter().enumerate() {
                        let base = ci * 4;
                        u_cells[base] = CellMark::from_u8(pk & 0x03).unwrap_or(CellMark::Empty);
                        u_cells[base + 1] =
                            CellMark::from_u8((pk >> 2) & 0x03).unwrap_or(CellMark::Empty);
                        u_cells[base + 2] =
                            CellMark::from_u8((pk >> 4) & 0x03).unwrap_or(CellMark::Empty);
                        u_cells[base + 3] =
                            CellMark::from_u8((pk >> 6) & 0x03).unwrap_or(CellMark::Empty);
                    }
                    p += MAX_CELLS / 4;
                    undo_stack.push(UndoEntry {
                        cells: u_cells,
                        cursor_row: crow,
                        cursor_col: ccol,
                    });
                }
            }
        }

        let clues = extract_puzzle_clues(&solution, dim);
        let has_unfinished = active_puzzle && !solved;
        Some(Self {
            size,
            source,
            pack_index,
            completed_pack_mask,
            active_puzzle: true,
            solved,
            solution,
            clues,
            cells,
            cursor_row,
            cursor_col,
            elapsed_sec,
            hint_line: None,
            menu_open: false,
            menu_sel: if has_unfinished { 0 } else { 2 },
            menu_size: size,
            menu_source: source,
            help_modal: PluginHelpModal::new(),
            result_popup: NativeConfirmPopup::new(),
            uk_locale: false,
            undo_stack,
            drag: None,
            sec_accum_ms,
            seed_counter: (elapsed_sec as u64).wrapping_mul(0x9E37_79B9) | 1,
        })
    }
}

/// Filters directional D-pad auto-repeat without spuriously repeating shoulder buttons `L1`/`R1`.
#[inline]
pub fn filter_dpad_repeat(
    repeater: &mut KeyRepeat,
    pressed: u32,
    held: u32,
    now_ms: u64,
) -> u32 {
    let dpad_mask = btn::UP | btn::DOWN | btn::LEFT | btn::RIGHT;
    let rep_dpad = repeater.filter(pressed & dpad_mask, held & dpad_mask, now_ms, false);
    (pressed & !dpad_mask) | rep_dpad
}

pub fn run_nonogram(ctx: &mut HostContext<'_>, _file: Option<&Path>) -> i32 {
    let boot_ms = ctx.ticks_ms();
    let mut app = ctx
        .load_plugin_data(PLUGIN_ID, SAVE_KEY)
        .and_then(|b| NonogramApp::deserialize(&b))
        .unwrap_or_else(|| NonogramApp::new(boot_ms ^ 0x4E4F_4E4F_2026_1129));
    app.set_uk(ctx.is_ukrainian());

    let mut cache = NonogramRenderCache::default();
    let mut audio = HudAudioState::default();
    let mut repeater = KeyRepeat::default();
    let mut prev_ms = boot_ms;

    loop {
        app.set_uk(ctx.is_ukrainian());
        while let Some(menu) = app.native_menu(ctx.is_ukrainian()) {
            let items_snapshot = app.menu_items();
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
                    if items_snapshot.get(index) == Some(&MenuAction::Help) && dir >= 0 {
                        app.set_menu_sel(index);
                        if run_help_modal(ctx, &NONOGRAM_HELP) {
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
            NONOGRAM_HELP.header_title(uk)
        } else {
            ctx.tr("Nonograms", "Нонограми").to_string()
        };
        let t = begin_screen(ctx, &hdr_title);
        app.render(ctx, t, &audio, &mut cache, now_ms, uk);
        ctx.present();

        let inp = ctx.poll_input(16);
        if inp.should_exit {
            let _ = ctx.save_plugin_data(PLUGIN_ID, SAVE_KEY, &app.serialize());
            return 0;
        }

        let eff_pressed = filter_dpad_repeat(&mut repeater, inp.pressed, inp.held, ctx.ticks_ms());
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
    id: "nonogram",
    name: "Nonograms",
    name_uk: "Нонограми",
    author: "UIPod",
    version: "0.1.0",
    category: uipod_plugin_sdk::PluginCategory::Game,
    kind: uipod_plugin_sdk::PluginKind::MenuDriven,
    extensions: "",
    entry: run_nonogram,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::solver::{extract_line_clues, is_line_solvable, solve_puzzle_logical};

    #[test]
    fn clue_run_extraction_handles_empty_full_and_multi_span_lines() {
        assert_eq!(extract_line_clues(&[false; 10]).as_slice(), &[0]);
        assert_eq!(extract_line_clues(&[true; 15]).as_slice(), &[15]);
        let pat = [
            true, true, false, true, false, false, true, true, true, false,
        ];
        assert_eq!(extract_line_clues(&pat).as_slice(), &[2, 1, 3]);
    }

    #[test]
    fn all_24_curated_pixel_art_puzzles_are_100_percent_line_solvable() {
        for size in GridSize::ALL {
            let pack = pack_for_size(size);
            assert_eq!(pack.len(), PACK_PER_SIZE);
            for (idx, p) in pack.iter().enumerate() {
                assert_eq!(p.rows.len(), size.dim(), "row count mismatch on {size:?} #{idx}");
                for r in p.rows {
                    assert_eq!(r.len(), size.dim(), "col width mismatch on {size:?} #{idx}");
                }
                let sol = p.decode_solution();
                assert!(
                    is_line_solvable(&sol, size.dim()),
                    "curated puzzle {:?} #{} ({}) is NOT 100% line-solvable without guessing!",
                    size,
                    idx,
                    p.title_en
                );
            }
        }
    }

    #[test]
    fn procedural_generator_produces_100_percent_line_solvable_puzzles_for_10_15_20() {
        for size in GridSize::ALL {
            for trial in 0..8u64 {
                let (sol, clues) = generate_solvable_puzzle(size, 2026_1129 + trial * 1337);
                let res = solve_puzzle_logical(&clues);
                assert!(
                    res.solved_complete && !res.contradiction,
                    "procedural {size:?} trial {trial} failed line solver"
                );
                for i in 0..(size.dim() * size.dim()) {
                    assert_eq!(res.filled[i], sol[i]);
                }
            }
        }
    }

    #[test]
    fn drag_lock_fill_never_overwrites_x_and_vice_versa_plus_undo_and_save_roundtrip() {
        let mut app = NonogramApp::new(42);
        app.start_new_puzzle(GridSize::Size10, PuzzleSource::Random, 99);

        // 1. Place an `X` mark at `(0, 2)`
        app.cursor_row = 0;
        app.cursor_col = 2;
        app.step(16, btn::X, 0, false, 100);
        assert_eq!(app.cells[2], CellMark::Crossed);

        // 2. Start Drag-Lock `Fill` (`Hold A`) at `(0, 0)` and drag across `(0, 1)`, `(0, 2)`, `(0, 3)`
        app.cursor_row = 0;
        app.cursor_col = 0;
        app.step(16, btn::A, btn::A, false, 116);
        assert_eq!(app.cells[0], CellMark::Filled);
        assert_eq!(app.active_drag_span(), Some(1));

        app.step(16, btn::RIGHT, btn::A | btn::RIGHT, false, 132);
        app.step(16, btn::RIGHT, btn::A | btn::RIGHT, false, 148);
        app.step(16, btn::RIGHT, btn::A | btn::RIGHT, false, 164);
        assert_eq!(app.active_drag_span(), Some(4));
        // Release `A`
        app.step(16, 0, 0, false, 180);

        assert_eq!(app.cells[0], CellMark::Filled);
        assert_eq!(app.cells[1], CellMark::Filled);
        assert_eq!(app.cells[2], CellMark::Crossed, "Drag Fill MUST NOT overwrite X!");
        assert_eq!(app.cells[3], CellMark::Filled);

        // 3. Drag-Lock `Cross` (`Hold X`) starting at `(0, 4)` dragging left across `(0, 3)` (`Filled`)
        app.cursor_col = 4;
        app.step(16, btn::X, btn::X, false, 200);
        app.step(16, btn::LEFT, btn::X | btn::LEFT, false, 216);
        app.step(16, 0, 0, false, 232);
        assert_eq!(app.cells[4], CellMark::Crossed);
        assert_eq!(app.cells[3], CellMark::Filled, "Drag X MUST NOT overwrite Filled!");

        // 4. Undo reverts the `X` stroke, then the `Fill` stroke, preserving `(0, 2) == Crossed`
        assert!(app.undo());
        assert_eq!(app.cells[4], CellMark::Empty);
        assert_eq!(app.cells[3], CellMark::Filled);
        assert!(app.undo());
        assert_eq!(app.cells[0], CellMark::Empty);
        assert_eq!(app.cells[1], CellMark::Empty);
        assert_eq!(app.cells[2], CellMark::Crossed);
        assert_eq!(app.cells[3], CellMark::Empty);

        // 5. Tentative mark + save/load roundtrip
        app.cursor_row = 3;
        app.cursor_col = 5;
        app.step(16, btn::R, 0, false, 260);
        assert_eq!(app.cells[3 * 10 + 5], CellMark::Tentative);
        app.elapsed_sec = 95;
        app.completed_pack_mask = 0b1011;

        let raw = app.serialize();
        let restored = NonogramApp::deserialize(&raw).expect("nonogram roundtrip");
        assert_eq!(restored.size, app.size);
        assert_eq!(restored.source, app.source);
        assert_eq!(restored.elapsed_sec, 95);
        assert_eq!(restored.completed_pack_mask, 0b1011);
        assert_eq!(restored.cells, app.cells);
        assert_eq!(restored.solution, app.solution);
    }

    #[test]
    fn centered_playfield_system_header_and_help_menu_contract() {
        use crate::render::{NonogramRenderCache, LAYOUT};
        for size in GridSize::ALL {
            let (area_x, _area_y, total_w, _total_h) = LAYOUT.board_bounds(size);
            let board_right = area_x + total_w;
            assert!(
                (area_x - (1024.0 - board_right)).abs() <= 4.0,
                "Nonograms {size:?} playfield not centered: left={area_x}, right_margin={}",
                1024.0 - board_right
            );
        }

        let mut app = NonogramApp::new(2026);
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

        let live = NonogramApp::new(2026);
        let mut canvas = CheckCanvas {
            header_title: None,
            min_fsz: 999.0,
        };
        let mut cache = NonogramRenderCache::default();
        live.render(
            &mut canvas,
            PluginTheme { bg: 0xD8E2CE, fg: 0x162014, fg1: 0xA6B59B, fg2: 0x4E6147 },
            &HudAudioState::default(),
            &mut cache,
            0,
            false,
        );
        assert_eq!(canvas.header_title.as_deref(), Some("Nonograms"));
        assert!(canvas.min_fsz >= 16.0, "unexpected micro-font {}", canvas.min_fsz);
    }

    #[test]
    fn power_suspend_atomic_autosave_restores_board_undo_stack_timer_and_idempotent_menu() {
        let tmp = std::env::temp_dir().join(format!(
            "uipod_nonogram_suspend_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let state_path = tmp.join(SAVE_KEY);

        let mut app = NonogramApp::new(2026_11_30);
        let blank_cells = app.cells;
        assert_eq!(app.step(16, btn::A, 0, false, 1), StepOutcome::StateMutated);
        let after_one_cells = app.cells;
        assert_eq!(app.step(16, btn::RIGHT, 0, false, 2), StepOutcome::Continue);
        assert_eq!(
            app.step(5_180, btn::X, 0, false, 3),
            StepOutcome::StateMutated
        );
        assert_eq!(app.undo_depth(), 2);
        assert_eq!(app.elapsed_total_ms(), 5_212);
        assert!(!app.is_menu_open());

        let out = app.step(16, btn::SUSPEND_MENU, 0, false, 4);
        assert_eq!(out, StepOutcome::StateMutated);
        assert!(uipod_plugin_sdk::write_atomic_synced(
            &state_path,
            &app.serialize()
        ));
        assert!(state_path.is_file(), "nonogram_state.bin must exist immediately");
        assert!(!tmp.join("nonogram_state.bin.tmp").exists());
        assert!(app.is_menu_open());
        assert_eq!(app.elapsed_total_ms(), 5_212);

        // Idempotent second suspend while menu is already open
        assert_eq!(
            app.step(16, btn::SUSPEND_MENU, 0, false, 5),
            StepOutcome::StateMutated
        );
        assert!(app.is_menu_open());

        let raw = std::fs::read(&state_path).unwrap();
        let mut restored =
            NonogramApp::deserialize(&raw).expect("deserialize nonogram_state.bin");
        assert_eq!(restored.cells, app.cells);
        assert_eq!(restored.undo_depth(), 2);
        assert_eq!(restored.elapsed_total_ms(), 5_212);
        assert!(restored.undo());
        assert_eq!(restored.cells, after_one_cells);
        assert!(restored.undo());
        assert_eq!(restored.cells, blank_cells);

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
