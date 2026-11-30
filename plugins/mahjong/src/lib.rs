//! Native & Web `Mahjong` (`Маджонг`) Shanghai Solitaire plugin for UIPod:
//! 144-tile `Turtle`, `Fortress`, `Bridge`, and `Pyramid` layouts with a **Reverse-Peel
//! Guaranteed-Solvable Generator**, high-contrast 4-shade 3D layered tile art + micro-badges,
//! smart spatial 2D D-pad free-tile navigation, Cycle Pair Hint (`X`), 72-step Undo (`Y`/`L1`),
//! Solvable Shuffle (`R1`), persistent auto-save/resume, and shared `uipod-plugin-sdk` menu UI.

pub mod layouts;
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

use crate::layouts::{build_layout_coords, LayoutKind, TileCoord, TILE_COUNT};
use crate::render::{render_mahjong_app, MahjongRenderCache};
use crate::solver::{
    compute_free_mask, generate_solvable_deal, is_tile_free, open_matching_pairs,
    shuffle_remaining_solvable, step_free_cursor, TileKind,
};

pub const PLUGIN_ID: &str = "mahjong";
pub const SAVE_KEY: &str = "mahjong_state.bin";
const SAVE_MAGIC: &[u8; 4] = b"UMJ1";
const MAX_UNDO: usize = 72;

pub const MAHJONG_HELP: PluginHelpContent = PluginHelpContent {
    title_en: "Mahjong",
    title_uk: "Маджонг",
    controls: &[
        HelpControl::new("D-Pad", "Хрестовина", "Move across free tiles", "Перехід між вільними плитками"),
        HelpControl::same_key("A", "Select tile / Match pair", "Обрати плитку / Зняти пару"),
        HelpControl::same_key("B", "Deselect tile / Menu", "Скинути вибір / Меню"),
        HelpControl::same_key("X", "Cycle open pair hint", "Підказати доступну пару"),
        HelpControl::new("Y / L1", "Y / L1", "Undo last pair", "Скасувати останню пару"),
        HelpControl::same_key("R1", "Solvable shuffle", "Перемішати залишок плиток"),
    ],
    rules_en: &[
        "Match identical free tiles with no tile above and an open left or right edge.",
        "Any two Flower tiles or any two Season tiles match each other.",
    ],
    rules_uk: &[
        "Знімайте однакові вільні плитки без перекриття зверху та з вільним боком.",
        "Будь-які дві Квітки або будь-які два Сезони утворюють пару між собою.",
    ],
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuAction {
    Continue,
    Layout,
    NewGame,
    Hint,
    Shuffle,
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

#[derive(Clone, Copy, Debug)]
struct UndoPair {
    slot_a: u8,
    slot_b: u8,
    kind_a: TileKind,
    kind_b: TileKind,
}

#[derive(Clone, Copy, Debug)]
pub struct PopAnim {
    pub coord_a: TileCoord,
    pub coord_b: TileCoord,
    pub rem_ms: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MahjongPopupKind {
    None,
    Victory,
    DeadEnd,
}

pub struct MahjongApp {
    pub layout: LayoutKind,
    pub coords: [TileCoord; TILE_COUNT],
    pub tiles: [TileKind; TILE_COUNT],
    pub present: [bool; TILE_COUNT],
    pub open_pairs: Vec<(usize, usize)>,
    pub cursor_slot: usize,
    pub selected_slot: Option<usize>,
    pub hint_cycle_idx: Option<usize>,
    pub active_game: bool,
    pub solved: bool,
    pub elapsed_sec: u32,
    pub menu_open: bool,
    pub menu_sel: usize,
    pub menu_layout: LayoutKind,
    pub pop_anim: Option<PopAnim>,
    pub help_modal: PluginHelpModal,
    pub result_popup: NativeConfirmPopup,
    pub uk_locale: bool,
    popup_kind: MahjongPopupKind,
    undo_stack: Vec<UndoPair>,
    sec_accum_ms: u32,
    seed_counter: u64,
}

impl MahjongApp {
    pub fn new(seed: u64) -> Self {
        let s = seed | 1;
        let layout = LayoutKind::Turtle;
        let coords = build_layout_coords(layout);
        let (tiles, _) = generate_solvable_deal(&coords, s);
        let present = [true; TILE_COUNT];
        let open_pairs = open_matching_pairs(&coords, &tiles, &present);
        let free = compute_free_mask(&coords, &present);
        let cursor_slot = (0..TILE_COUNT).rev().find(|&i| free[i]).unwrap_or(0);
        Self {
            layout,
            coords,
            tiles,
            present,
            open_pairs,
            cursor_slot,
            selected_slot: None,
            hint_cycle_idx: None,
            active_game: true,
            solved: false,
            elapsed_sec: 0,
            menu_open: false,
            menu_sel: 0,
            menu_layout: layout,
            pop_anim: None,
            help_modal: PluginHelpModal::new(),
            result_popup: NativeConfirmPopup::new(),
            uk_locale: false,
            popup_kind: MahjongPopupKind::None,
            undo_stack: Vec::with_capacity(MAX_UNDO),
            sec_accum_ms: 0,
            seed_counter: s,
        }
    }

    pub fn set_uk(&mut self, uk: bool) {
        if self.uk_locale != uk {
            self.uk_locale = uk;
            if self.result_popup.open {
                let sel = self.result_popup.selected;
                match self.popup_kind {
                    MahjongPopupKind::Victory => self.open_victory_popup(),
                    MahjongPopupKind::DeadEnd => self.open_dead_end_popup(),
                    MahjongPopupKind::None => {}
                }
                self.result_popup.selected = sel;
            }
        }
    }

    fn open_victory_popup(&mut self) {
        let uk = self.uk_locale;
        let clock = fmt_clock_sec(self.elapsed_sec);
        let stats = if uk {
            format!("{}  •  Час: {clock}", self.layout.title(true))
        } else {
            format!("{}  •  Time: {clock}", self.layout.title(false))
        };
        let buttons = vec![
            (if uk { "Нова гра" } else { "New Game" }).to_string(),
            (if uk { "Меню" } else { "Menu" }).to_string(),
            label_exit(uk).to_string(),
        ];
        self.popup_kind = MahjongPopupKind::Victory;
        self.result_popup.open_result(
            if uk { "Перемога!" } else { "Victory!" },
            stats,
            buttons,
        );
    }

    fn open_dead_end_popup(&mut self) {
        let uk = self.uk_locale;
        let rem = self.remaining_count();
        let stats = if uk {
            format!("Залишилось плиток: {rem}")
        } else {
            format!("Tiles Left: {rem}")
        };
        let buttons = vec![
            (if uk { "Скасувати" } else { "Undo" }).to_string(),
            (if uk { "Перемішати" } else { "Shuffle" }).to_string(),
            (if uk { "Нова гра" } else { "New Game" }).to_string(),
        ];
        self.popup_kind = MahjongPopupKind::DeadEnd;
        self.result_popup.open_result(
            if uk {
                "Немає доступних пар"
            } else {
                "No Moves Left"
            },
            stats,
            buttons,
        );
    }

    fn close_popup(&mut self) {
        self.result_popup.close();
        self.popup_kind = MahjongPopupKind::None;
    }

    /// Cold-boot state showing the shared `uipod-plugin-sdk` menu (`Continue` hidden until started).
    pub fn new_title_screen(seed: u64) -> Self {
        let mut app = Self::new(seed);
        app.active_game = false;
        app.menu_open = true;
        app.menu_sel = 1; // Highlight `New Game`
        app
    }

    #[inline]
    pub fn has_unfinished_game(&self) -> bool {
        self.active_game && !self.solved && self.remaining_count() > 0
    }

    #[inline]
    pub fn remaining_count(&self) -> usize {
        self.present.iter().filter(|&&p| p).count()
    }

    pub fn current_hint_pair(&self) -> Option<(usize, usize)> {
        let idx = self.hint_cycle_idx?;
        if self.open_pairs.is_empty() {
            None
        } else {
            Some(self.open_pairs[idx % self.open_pairs.len()])
        }
    }

    pub fn menu_items(&self) -> Vec<MenuAction> {
        let mut out = Vec::with_capacity(7);
        let active = self.has_unfinished_game();
        if active {
            out.push(MenuAction::Continue);
        }
        out.push(MenuAction::Layout);
        out.push(MenuAction::NewGame);
        if active {
            out.push(MenuAction::Hint);
            out.push(MenuAction::Shuffle);
            out.push(MenuAction::Undo);
        }
        out.push(MenuAction::Help);
        out.push(MenuAction::Exit);
        out
    }

    pub fn open_menu(&mut self) {
        self.menu_layout = self.layout;
        self.menu_open = true;
        self.menu_sel = if self.has_unfinished_game() {
            0 // `Continue`
        } else {
            1 // `New Game`
        };
    }

    fn refresh_open_and_cursor(&mut self) {
        self.open_pairs = open_matching_pairs(&self.coords, &self.tiles, &self.present);
        let rem = self.remaining_count();
        if rem == 0 {
            self.solved = true;
            self.selected_slot = None;
            self.hint_cycle_idx = None;
            self.open_victory_popup();
            return;
        }
        if self.open_pairs.is_empty() && self.active_game {
            self.open_dead_end_popup();
        } else if self.popup_kind == MahjongPopupKind::DeadEnd {
            self.close_popup();
        }
        if !is_tile_free(&self.coords, &self.present, self.cursor_slot) {
            // Snap cursor smoothly to the spatially closest free tile
            let c0 = self.coords[self.cursor_slot];
            let free = compute_free_mask(&self.coords, &self.present);
            if let Some(best) = (0..TILE_COUNT).filter(|&i| free[i]).min_by_key(|&i| {
                let tc = self.coords[i];
                let dx = tc.x.abs_diff(c0.x) as u32;
                let dy = tc.y.abs_diff(c0.y) as u32;
                dx * dx + dy * dy
            }) {
                self.cursor_slot = best;
            }
        }
    }

    pub fn start_new_game(&mut self, layout: LayoutKind, salt: u64) {
        self.seed_counter = self
            .seed_counter
            .wrapping_add(0x9E37_79B9_7F4A_7C15 ^ salt)
            .rotate_left(23);
        self.layout = layout;
        self.menu_layout = layout;
        self.coords = build_layout_coords(layout);
        let (tiles, _) = generate_solvable_deal(&self.coords, self.seed_counter);
        self.tiles = tiles;
        self.present = [true; TILE_COUNT];
        self.selected_slot = None;
        self.hint_cycle_idx = None;
        self.active_game = true;
        self.solved = false;
        self.elapsed_sec = 0;
        self.sec_accum_ms = 0;
        self.menu_open = false;
        self.pop_anim = None;
        self.help_modal.close();
        self.close_popup();
        self.undo_stack.clear();
        self.open_pairs = open_matching_pairs(&self.coords, &self.tiles, &self.present);
        let free = compute_free_mask(&self.coords, &self.present);
        self.cursor_slot = (0..TILE_COUNT).rev().find(|&i| free[i]).unwrap_or(0);
    }

    /// Selects or matches `slot` if free (`1-click` switches selection on non-matching free tile).
    pub fn activate_slot(&mut self, slot: usize) -> bool {
        if self.solved || !is_tile_free(&self.coords, &self.present, slot) {
            return false;
        }
        self.cursor_slot = slot;

        if let Some(prev) = self.selected_slot {
            if prev == slot {
                self.selected_slot = None;
                return false;
            }
            if is_tile_free(&self.coords, &self.present, prev)
                && self.tiles[prev].matches(self.tiles[slot])
            {
                if self.undo_stack.len() >= MAX_UNDO {
                    self.undo_stack.remove(0);
                }
                self.undo_stack.push(UndoPair {
                    slot_a: prev as u8,
                    slot_b: slot as u8,
                    kind_a: self.tiles[prev],
                    kind_b: self.tiles[slot],
                });
                self.pop_anim = Some(PopAnim {
                    coord_a: self.coords[prev],
                    coord_b: self.coords[slot],
                    rem_ms: 190,
                });
                self.present[prev] = false;
                self.present[slot] = false;
                self.selected_slot = None;
                self.hint_cycle_idx = None;
                self.refresh_open_and_cursor();
                return true;
            }
            // Different non-matching free tile: switch selection directly in 1 click!
            self.selected_slot = Some(slot);
            return false;
        }

        self.selected_slot = Some(slot);
        false
    }

    pub fn cycle_hint(&mut self) -> bool {
        if self.open_pairs.is_empty() || self.solved {
            self.hint_cycle_idx = None;
            return false;
        }
        let next = match self.hint_cycle_idx {
            Some(i) => (i + 1) % self.open_pairs.len(),
            None => 0,
        };
        self.hint_cycle_idx = Some(next);
        let (a, _) = self.open_pairs[next];
        self.cursor_slot = a;
        true
    }

    pub fn undo(&mut self) -> bool {
        let Some(entry) = self.undo_stack.pop() else {
            return false;
        };
        let a = entry.slot_a as usize;
        let b = entry.slot_b as usize;
        self.tiles[a] = entry.kind_a;
        self.tiles[b] = entry.kind_b;
        self.present[a] = true;
        self.present[b] = true;
        self.solved = false;
        self.close_popup();
        self.selected_slot = None;
        self.hint_cycle_idx = None;
        self.cursor_slot = a;
        self.refresh_open_and_cursor();
        true
    }

    pub fn shuffle(&mut self, salt: u64) -> bool {
        if !self.has_unfinished_game() {
            return false;
        }
        self.seed_counter = self
            .seed_counter
            .wrapping_add(0x517C_C1B7_2722_0A95 ^ salt)
            .rotate_left(13);
        let ok = shuffle_remaining_solvable(
            &self.coords,
            &mut self.tiles,
            &mut self.present,
            self.seed_counter,
        );
        if ok {
            self.selected_slot = None;
            self.hint_cycle_idx = None;
            // Clear undo stack if coordinates shifted, or keep? Re-dealing faces invalidates prior face undo:
            self.undo_stack.clear();
            self.refresh_open_and_cursor();
        }
        ok
    }

    pub fn suspend_to_menu(&mut self) -> StepOutcome {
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
        menu_requested: bool,
        salt: u64,
    ) -> StepOutcome {
        if (pressed & btn::SUSPEND_MENU) != 0 {
            return self.suspend_to_menu();
        }

        if let Some(mut pop) = self.pop_anim {
            if dt_ms >= pop.rem_ms {
                self.pop_anim = None;
            } else {
                pop.rem_ms -= dt_ms;
                self.pop_anim = Some(pop);
            }
        }

        if self.help_modal.open {
            if menu_requested {
                self.help_modal.close();
            } else {
                self.help_modal
                    .handle_input(pressed, &MAHJONG_HELP, self.uk_locale);
            }
            return StepOutcome::Continue;
        }

        if self.menu_open {
            return self.step_menu(pressed, menu_requested, salt);
        }

        if self.result_popup.open {
            if menu_requested || (pressed & (btn::START | btn::MENU)) != 0 {
                self.close_popup();
                self.open_menu();
                return StepOutcome::StateMutated;
            }
            match (self.popup_kind, self.result_popup.handle_input(pressed)) {
                (MahjongPopupKind::Victory, PopupAction::Selected(0)) => {
                    self.start_new_game(self.layout, salt);
                    return StepOutcome::StateMutated;
                }
                (MahjongPopupKind::Victory, PopupAction::Selected(1)) => {
                    self.close_popup();
                    self.open_menu();
                    return StepOutcome::StateMutated;
                }
                (MahjongPopupKind::Victory, PopupAction::Selected(_)) => return StepOutcome::Exit,
                (MahjongPopupKind::DeadEnd, PopupAction::Selected(0)) => {
                    self.close_popup();
                    if self.undo() {
                        return StepOutcome::StateMutated;
                    }
                    return StepOutcome::Continue;
                }
                (MahjongPopupKind::DeadEnd, PopupAction::Selected(1)) => {
                    self.close_popup();
                    if self.shuffle(salt) {
                        return StepOutcome::StateMutated;
                    }
                    return StepOutcome::Continue;
                }
                (MahjongPopupKind::DeadEnd, PopupAction::Selected(_)) => {
                    self.start_new_game(self.layout, salt);
                    return StepOutcome::StateMutated;
                }
                (_, PopupAction::Cancelled) => {
                    self.close_popup();
                    return StepOutcome::Continue;
                }
                _ => return StepOutcome::Continue,
            }
        }

        if self.has_unfinished_game() {
            self.sec_accum_ms += dt_ms;
            while self.sec_accum_ms >= 1000 {
                self.sec_accum_ms -= 1000;
                self.elapsed_sec = self.elapsed_sec.saturating_add(1);
            }
        }

        if menu_requested || (pressed & (btn::START | btn::MENU)) != 0 {
            self.open_menu();
            return StepOutcome::StateMutated;
        }

        if self.solved {
            if (pressed & btn::A) != 0 {
                self.open_victory_popup();
                return StepOutcome::Continue;
            }
            if (pressed & btn::B) != 0 {
                self.open_menu();
                return StepOutcome::StateMutated;
            }
            return StepOutcome::Continue;
        }

        if (pressed & btn::B) != 0 {
            if self.selected_slot.is_some() {
                self.selected_slot = None;
                return StepOutcome::Continue;
            }
            self.open_menu();
            return StepOutcome::StateMutated;
        }

        if (pressed & btn::A) != 0 {
            if self.activate_slot(self.cursor_slot) {
                return StepOutcome::StateMutated;
            }
            return StepOutcome::Continue;
        }

        if (pressed & btn::X) != 0 {
            self.cycle_hint();
            return StepOutcome::Continue;
        }

        if (pressed & (btn::Y | btn::L)) != 0 {
            if self.undo() {
                return StepOutcome::StateMutated;
            }
            return StepOutcome::Continue;
        }

        if (pressed & btn::R) != 0 {
            if self.shuffle(salt) {
                return StepOutcome::StateMutated;
            }
            return StepOutcome::Continue;
        }

        let (dx, dy) = if (pressed & btn::LEFT) != 0 {
            (-1, 0)
        } else if (pressed & btn::RIGHT) != 0 {
            (1, 0)
        } else if (pressed & btn::UP) != 0 {
            (0, -1)
        } else if (pressed & btn::DOWN) != 0 {
            (0, 1)
        } else {
            (0, 0)
        };

        if (dx != 0 || dy != 0) && !self.open_pairs.is_empty() || dx != 0 || dy != 0 {
            if let Some(next_slot) =
                step_free_cursor(&self.coords, &self.present, self.cursor_slot, dx, dy)
            {
                self.cursor_slot = next_slot;
            }
        }

        StepOutcome::Continue
    }

    fn step_menu(&mut self, pressed: u32, menu_requested: bool, salt: u64) -> StepOutcome {
        let items = self.menu_items();
        let count = items.len();
        if count == 0 {
            return StepOutcome::Continue;
        }
        self.menu_sel = self.menu_sel.min(count - 1);

        if menu_requested || (pressed & (btn::B | btn::START | btn::MENU)) != 0 {
            if self.active_game {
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
            if current == MenuAction::Layout {
                self.menu_layout = self.menu_layout.cycle(dir);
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
            MenuAction::Layout => {
                self.menu_layout = self.menu_layout.cycle(1);
                StepOutcome::Continue
            }
            MenuAction::NewGame => {
                self.start_new_game(self.menu_layout, salt);
                StepOutcome::StateMutated
            }
            MenuAction::Hint => {
                self.menu_open = false;
                self.cycle_hint();
                StepOutcome::Continue
            }
            MenuAction::Shuffle => {
                let ok = self.shuffle(salt);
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
        let layout_val = self.menu_layout.title(uk).to_string();
        let mut rows = Vec::with_capacity(items.len());
        for item in &items {
            rows.push(match item {
                MenuAction::Continue => {
                    NativeMenuRow::action(if uk { "Продовжити" } else { "Continue" })
                }
                MenuAction::Layout => NativeMenuRow::option(
                    if uk { "Розкладка" } else { "Layout" },
                    layout_val.clone(),
                ),
                MenuAction::NewGame => {
                    NativeMenuRow::action(if uk { "Нова гра" } else { "New Game" })
                }
                MenuAction::Hint => {
                    NativeMenuRow::action(if uk { "Підказка" } else { "Hint" })
                }
                MenuAction::Shuffle => {
                    NativeMenuRow::action(if uk { "Перемішати" } else { "Shuffle" })
                }
                MenuAction::Undo => {
                    NativeMenuRow::action(if uk { "Скасувати" } else { "Undo" })
                }
                MenuAction::Help => NativeMenuRow::submenu(label_help(uk)),
                MenuAction::Exit => NativeMenuRow::action(label_exit(uk)),
            });
        }
        Some(NativeMenuDesc {
            title: (if uk { "Маджонг" } else { "Mahjong" }).to_string(),
            rows,
            sel: self.menu_sel.min(items.len().saturating_sub(1)),
        })
    }

    pub fn render(
        &self,
        canvas: &mut dyn PluginCanvas,
        theme: PluginTheme,
        audio: &HudAudioState,
        cache: &mut MahjongRenderCache,
        now_ms: u64,
        uk: bool,
    ) {
        render_mahjong_app(canvas, theme, self, audio, cache, now_ms, uk);
    }

    pub fn serialize(&self) -> Vec<u8> {
        let mut b = Vec::with_capacity(4 + 12 + TILE_COUNT * 2 + self.undo_stack.len() * 4);
        b.extend_from_slice(SAVE_MAGIC);
        b.push(self.layout as u8);
        b.push(u8::from(self.active_game));
        b.push(u8::from(self.solved));
        b.push(self.cursor_slot as u8);
        b.push(self.selected_slot.map_or(255, |s| s as u8));
        b.push(self.undo_stack.len().min(MAX_UNDO) as u8);
        b.extend_from_slice(&self.elapsed_sec.to_le_bytes());
        for &tk in &self.tiles {
            b.push(tk.0);
        }
        for &p in &self.present {
            b.push(u8::from(p));
        }
        for u in self.undo_stack.iter().take(MAX_UNDO) {
            b.push(u.slot_a);
            b.push(u.slot_b);
            b.push(u.kind_a.0);
            b.push(u.kind_b.0);
        }
        b.extend_from_slice(b"UMJ2");
        b.extend_from_slice(&self.sec_accum_ms.to_le_bytes());
        b
    }

    pub fn deserialize(bytes: &[u8]) -> Option<Self> {
        const MIN_LEN: usize = 4 + 6 + 4 + TILE_COUNT * 2;
        if bytes.len() < MIN_LEN || &bytes[..4] != SAVE_MAGIC {
            return None;
        }
        let layout = LayoutKind::from_u8(bytes[4])?;
        let _active_game = bytes[5] != 0;
        let solved = bytes[6] != 0;
        let cursor_slot = (bytes[7] as usize).min(TILE_COUNT - 1);
        let selected_slot = (bytes[8] < TILE_COUNT as u8).then_some(bytes[8] as usize);
        let undo_len = (bytes[9] as usize).min(MAX_UNDO);
        let elapsed_sec = u32::from_le_bytes([bytes[10], bytes[11], bytes[12], bytes[13]]);

        if bytes.len() < MIN_LEN + undo_len * 4 {
            return None;
        }

        let mut off = 14usize;
        let mut tiles = [TileKind(0); TILE_COUNT];
        for slot in &mut tiles {
            *slot = TileKind::from_u8(bytes[off])?;
            off += 1;
        }
        let mut present = [false; TILE_COUNT];
        for slot in &mut present {
            if bytes[off] > 1 {
                return None;
            }
            *slot = bytes[off] != 0;
            off += 1;
        }

        let mut undo_stack = Vec::with_capacity(MAX_UNDO);
        for _ in 0..undo_len {
            let slot_a = bytes[off];
            let slot_b = bytes[off + 1];
            let kind_a = TileKind::from_u8(bytes[off + 2])?;
            let kind_b = TileKind::from_u8(bytes[off + 3])?;
            if slot_a as usize >= TILE_COUNT || slot_b as usize >= TILE_COUNT || slot_a == slot_b {
                return None;
            }
            undo_stack.push(UndoPair {
                slot_a,
                slot_b,
                kind_a,
                kind_b,
            });
            off += 4;
        }

        let mut sec_accum_ms = 0u32;
        if bytes.len() >= off + 8 && &bytes[off..off + 4] == b"UMJ2" {
            sec_accum_ms = u32::from_le_bytes([
                bytes[off + 4],
                bytes[off + 5],
                bytes[off + 6],
                bytes[off + 7],
            ])
            .min(999);
        }

        let coords = build_layout_coords(layout);
        let open_pairs = open_matching_pairs(&coords, &tiles, &present);
        let rem = present.iter().filter(|&&p| p).count();
        let has_unfinished = !solved && rem > 0;

        let mut app = Self {
            layout,
            coords,
            tiles,
            present,
            open_pairs,
            cursor_slot,
            selected_slot,
            hint_cycle_idx: None,
            active_game: true,
            solved,
            elapsed_sec,
            menu_open: false,
            menu_sel: if has_unfinished { 0 } else { 1 },
            menu_layout: layout,
            pop_anim: None,
            help_modal: PluginHelpModal::new(),
            result_popup: NativeConfirmPopup::new(),
            uk_locale: false,
            popup_kind: MahjongPopupKind::None,
            undo_stack,
            sec_accum_ms,
            seed_counter: (elapsed_sec as u64).wrapping_mul(0x9E37_79B9) | 1,
        };
        if has_unfinished {
            app.refresh_open_and_cursor();
        }
        Some(app)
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

pub fn run_mahjong(ctx: &mut HostContext<'_>, _file: Option<&Path>) -> i32 {
    let boot_ms = ctx.ticks_ms();
    let mut app = ctx
        .load_plugin_data(PLUGIN_ID, SAVE_KEY)
        .and_then(|b| MahjongApp::deserialize(&b))
        .unwrap_or_else(|| MahjongApp::new(boot_ms ^ 0x4D41_484A_2026_1129));
    app.set_uk(ctx.is_ukrainian());

    let mut cache = MahjongRenderCache::default();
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
                        if run_help_modal(ctx, &MAHJONG_HELP) {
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
            MAHJONG_HELP.header_title(uk)
        } else {
            ctx.tr("Mahjong", "Маджонг").to_string()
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
    id: "mahjong",
    name: "Mahjong",
    name_uk: "Маджонг",
    author: "UIPod",
    version: "0.1.0",
    category: uipod_plugin_sdk::PluginCategory::Game,
    kind: uipod_plugin_sdk::PluginKind::MenuDriven,
    extensions: "",
    entry: run_mahjong,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_4_layouts_have_exact_144_non_overlapping_coordinates() {
        for kind in LayoutKind::ALL {
            let coords = build_layout_coords(kind);
            assert_eq!(coords.len(), TILE_COUNT);
            for i in 0..TILE_COUNT {
                assert!(coords[i].z <= 4, "invalid z={} in {kind:?}", coords[i].z);
                for j in (i + 1)..TILE_COUNT {
                    if coords[i].z == coords[j].z {
                        let non_overlap = coords[i].x.abs_diff(coords[j].x) >= 2
                            || coords[i].y.abs_diff(coords[j].y) >= 2;
                        assert!(
                            non_overlap,
                            "same-layer overlap in {kind:?}: {:?} vs {:?}",
                            coords[i], coords[j]
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn is_tile_free_enforces_upper_layer_overlap_and_left_right_adjacency() {
        let coords = build_layout_coords(LayoutKind::Turtle);
        let mut present = [true; TILE_COUNT];

        // On full Turtle board, the `z = 4` peak `(13, 7, 4)` (last index 143) is free,
        // while all 4 tiles directly beneath it at `z = 3` (`12..=14`, `6..=8`) are blocked from above!
        let cap_idx = TILE_COUNT - 1;
        assert_eq!(coords[cap_idx], TileCoord { x: 13, y: 7, z: 4 });
        assert!(is_tile_free(&coords, &present, cap_idx));

        let z3_indices: Vec<usize> = (0..TILE_COUNT).filter(|&i| coords[i].z == 3).collect();
        assert_eq!(z3_indices.len(), 4);
        for &idx in &z3_indices {
            assert!(
                !is_tile_free(&coords, &present, idx),
                "z=3 tile must be blocked while z=4 cap is present"
            );
        }

        // Removing the `z = 4` cap frees all 4 `z = 3` tiles (each has an open left or right edge!)
        present[cap_idx] = false;
        for &idx in &z3_indices {
            assert!(
                is_tile_free(&coords, &present, idx),
                "z=3 tile {:?} must become free once z=4 cap is removed",
                coords[idx]
            );
        }

        // Interior tile `(12, 0, 0)` on row `y = 0` is sandwiched between `(10, 0, 0)` and `(14, 0, 0)`
        let mid_row0 = (0..TILE_COUNT)
            .find(|&i| coords[i] == TileCoord { x: 12, y: 0, z: 0 })
            .unwrap();
        assert!(!is_tile_free(&coords, &present, mid_row0));
    }

    #[test]
    fn flower_and_season_wildcards_match_within_family_only() {
        // Flowers `34..38` match any Flower, never Season
        for a in 34..38u8 {
            for b in 34..38u8 {
                assert!(TileKind(a).matches(TileKind(b)));
            }
            for s in 38..42u8 {
                assert!(!TileKind(a).matches(TileKind(s)));
            }
        }
        // Seasons `38..42` match any Season
        for a in 38..42u8 {
            for b in 38..42u8 {
                assert!(TileKind(a).matches(TileKind(b)));
            }
        }
    }

    #[test]
    fn reverse_peel_generator_produces_complete_72_step_solution_for_all_4_layouts() {
        for (k_idx, kind) in LayoutKind::ALL.into_iter().enumerate() {
            let coords = build_layout_coords(kind);
            let (board, peel_seq) =
                generate_solvable_deal(&coords, 2026_1129 + (k_idx as u64) * 7919);
            assert_eq!(peel_seq.len(), 72);

            let mut present = [true; TILE_COUNT];
            for (step, &(u, v)) in peel_seq.iter().enumerate() {
                assert_ne!(u, v);
                assert!(
                    is_tile_free(&coords, &present, u),
                    "{kind:?} step {step}: slot {u} not free"
                );
                assert!(
                    is_tile_free(&coords, &present, v),
                    "{kind:?} step {step}: slot {v} not free"
                );
                assert!(
                    board[u].matches(board[v]),
                    "{kind:?} step {step}: {:?} does not match {:?}",
                    board[u],
                    board[v]
                );
                present[u] = false;
                present[v] = false;
            }
            assert!(present.iter().all(|&p| !p));
        }
    }

    #[test]
    fn solvable_shuffle_preserves_exact_multiset_and_undo_save_roundtrip() {
        let mut app = MahjongApp::new(12345);
        app.start_new_game(LayoutKind::Fortress, 77);

        // Remove 5 legal pairs (`144 -> 134` tiles)
        for _ in 0..5 {
            let (a, b) = app.open_pairs[0];
            assert!(!app.activate_slot(a));
            assert!(app.activate_slot(b));
        }
        assert_eq!(app.remaining_count(), 134);

        let mut before_multiset: Vec<TileKind> = (0..TILE_COUNT)
            .filter(|&i| app.present[i])
            .map(|i| app.tiles[i])
            .collect();
        before_multiset.sort();

        assert!(app.shuffle(999));
        assert_eq!(app.remaining_count(), 134);
        assert!(!app.open_pairs.is_empty());

        let mut after_multiset: Vec<TileKind> = (0..TILE_COUNT)
            .filter(|&i| app.present[i])
            .map(|i| app.tiles[i])
            .collect();
        after_multiset.sort();
        assert_eq!(before_multiset, after_multiset);

        // Remove one more pair, test Undo & Save/Load roundtrip
        let (p0, p1) = app.open_pairs[0];
        app.activate_slot(p0);
        assert!(app.activate_slot(p1));
        assert_eq!(app.remaining_count(), 132);

        app.elapsed_sec = 215;
        let raw = app.serialize();
        let mut restored = MahjongApp::deserialize(&raw).expect("mahjong roundtrip");
        assert_eq!(restored.layout, LayoutKind::Fortress);
        assert_eq!(restored.remaining_count(), 132);
        assert_eq!(restored.elapsed_sec, 215);
        assert!(restored.undo());
        assert_eq!(restored.remaining_count(), 134);
    }

    #[test]
    fn centered_playfield_system_header_and_help_menu_contract() {
        use crate::render::{MahjongRenderCache, LAYOUT};
        for kind in LayoutKind::ALL {
            let coords = build_layout_coords(kind);
            let origin = LAYOUT.board_origin(&coords);
            let mut min_x = f32::INFINITY;
            let mut max_x = f32::NEG_INFINITY;
            for &tc in &coords {
                let (x, _) = LAYOUT.tile_screen_xy(origin, tc);
                min_x = min_x.min(x);
                max_x = max_x.max(x + LAYOUT.tile_w + LAYOUT.bevel_dx);
            }
            assert!(
                (min_x - (1024.0 - max_x)).abs() <= 4.0,
                "Mahjong {kind:?} playfield not centered: left={min_x}, right_margin={}",
                1024.0 - max_x
            );
        }

        let mut app = MahjongApp::new(2026);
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

        let live = MahjongApp::new(2026);
        let mut canvas = CheckCanvas {
            header_title: None,
            min_fsz: 999.0,
        };
        let mut cache = MahjongRenderCache::default();
        live.render(
            &mut canvas,
            PluginTheme { bg: 0xD8E2CE, fg: 0x162014, fg1: 0xA6B59B, fg2: 0x4E6147 },
            &HudAudioState::default(),
            &mut cache,
            0,
            false,
        );
        assert_eq!(canvas.header_title.as_deref(), Some("Mahjong"));
        assert!(canvas.min_fsz >= 16.0, "unexpected micro-font {}", canvas.min_fsz);
    }

    #[test]
    fn power_suspend_atomic_autosave_restores_board_undo_stack_timer_and_idempotent_menu() {
        let tmp = std::env::temp_dir().join(format!(
            "uipod_mahjong_suspend_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let state_path = tmp.join(SAVE_KEY);

        let mut app = MahjongApp::new(2026_11_30);
        let initial_present = app.present;
        let (sa, sb) = app.open_pairs[0];
        app.cursor_slot = sa;
        assert_eq!(app.step(16, btn::A, false, 1), StepOutcome::Continue);
        app.cursor_slot = sb;
        assert_eq!(
            app.step(6_410, btn::A, false, 2),
            StepOutcome::StateMutated
        );
        assert_eq!(app.undo_depth(), 1);
        assert_eq!(app.elapsed_total_ms(), 6_426);
        assert!(!app.is_menu_open());

        let out = app.step(16, btn::SUSPEND_MENU, false, 3);
        assert_eq!(out, StepOutcome::StateMutated);
        assert!(uipod_plugin_sdk::write_atomic_synced(
            &state_path,
            &app.serialize()
        ));
        assert!(state_path.is_file(), "mahjong_state.bin must exist immediately");
        assert!(!tmp.join("mahjong_state.bin.tmp").exists());
        assert!(app.is_menu_open());
        assert_eq!(app.elapsed_total_ms(), 6_426);

        // Idempotent second suspend while menu is already open
        assert_eq!(
            app.step(16, btn::SUSPEND_MENU, false, 4),
            StepOutcome::StateMutated
        );
        assert!(app.is_menu_open());

        let raw = std::fs::read(&state_path).unwrap();
        let mut restored =
            MahjongApp::deserialize(&raw).expect("deserialize mahjong_state.bin");
        assert_eq!(restored.present, app.present);
        assert_eq!(restored.undo_depth(), 1);
        assert_eq!(restored.elapsed_total_ms(), 6_426);
        assert!(restored.undo());
        assert_eq!(restored.present, initial_present);

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
