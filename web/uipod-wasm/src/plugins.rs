use std::collections::VecDeque;
use uipod_plugin_sdk::ui::{
    draw_popup_card_frame, draw_status_strip, draw_toast_popup, HelpControl, NativeConfirmPopup,
    PluginHelpContent, PopupAction, ToastPosition,
};
use uipod_ui::layout::LIST_VISIBLE_ROWS;
use uipod_ui::{
    FileIconKind, HeaderState, ListRow, ListScreenState, RightAccessory, ThemeColors, UiEngine,
};

const CONTENT_TOP_Y: f32 = 136.0;

pub const ABOUT_MANUAL_TEXT: &str = include_str!("../../../pak/uipod/about.txt");

#[allow(dead_code)]
pub mod btn {
    pub const A: u32 = 0x0001;
    pub const B: u32 = 0x0002;
    pub const X: u32 = 0x0004;
    pub const Y: u32 = 0x0008;
    pub const UP: u32 = 0x0010;
    pub const DOWN: u32 = 0x0020;
    pub const LEFT: u32 = 0x0040;
    pub const RIGHT: u32 = 0x0080;
    pub const START: u32 = 0x0100;
    pub const SELECT: u32 = 0x0200;
    pub const L1: u32 = 0x0400;
    pub const R1: u32 = 0x0800;
    pub const L2: u32 = 0x1000;
    pub const R2: u32 = 0x2000;
    pub const MENU: u32 = 0x4000;
    pub const SUSPEND_MENU: u32 = uipod_plugin_sdk::UIPOD_INPUT_SUSPEND_MENU;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginAction {
    Continue,
    Exit,
    Click,
    OpenHelp {
        title: String,
        body: String,
    },
    PlayTrackAt(usize, u32),
    SeekMs(u32),
    EnsurePlaying,
    TogglePlayPause,
    SetPlaying(bool),
    NextTrack,
    PrevTrack,
    ManualDjAcquire,
    ManualDjLoadDeck(u8, usize),
    ManualDjWake,
    ManualDjExit {
        track_idx: usize,
        pos_ms: u32,
        playing: bool,
    },
}

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginId {
    BeatStack,
    MusicQuiz,
    SoundRacer,
    Tetris,
    Snake,
    Game2048,
    BrickBreaker,
    Solitaire,
    Chess,
    Sudoku,
    Nonogram,
    Mahjong,
    Stopwatch,
    DjMixer,
    TextViewer,
}

#[derive(Debug, Clone)]
pub struct PluginMenuRow {
    pub label: String,
    pub right: Option<String>,
    pub has_chevron: bool,
}

impl PluginMenuRow {
    fn action(label: &str) -> Self {
        Self {
            label: label.to_string(),
            right: None,
            has_chevron: false,
        }
    }

    fn option(label: &str, val: &str) -> Self {
        Self {
            label: label.to_string(),
            right: Some(val.to_string()),
            has_chevron: false,
        }
    }

    fn submenu(label: &str) -> Self {
        Self {
            label: label.to_string(),
            right: None,
            has_chevron: true,
        }
    }
}

fn render_native_plugin_menu(
    ui: &mut UiEngine,
    theme: ThemeColors,
    header_base: &HeaderState<'_>,
    title: &str,
    items: &[PluginMenuRow],
    sel: usize,
) {
    let total = items.len();
    let vis = LIST_VISIBLE_ROWS;
    let sel = sel.min(total.saturating_sub(1));
    let start = if total <= vis {
        0
    } else if sel >= vis {
        (sel + 1 - vis).min(total - vis)
    } else {
        0
    };
    let end = (start + vis).min(total);
    let rows: Vec<ListRow<'_>> = items[start..end]
        .iter()
        .enumerate()
        .map(|(i, it)| ListRow {
            label: it.label.as_str(),
            selected: start + i == sel,
            file_icon: FileIconKind::None,
            right: if it.has_chevron {
                RightAccessory::Chevron
            } else if let Some(ref v) = it.right {
                RightAccessory::CycleValue(v.as_str())
            } else {
                RightAccessory::None
            },
        })
        .collect();

    let mut hdr = *header_base;
    hdr.title = title;
    let state = ListScreenState {
        theme,
        header: hdr,
        rows,
        total_items: total,
        start_item: start,
        visible_items: vis,
    };
    ui.render_list_to_fbo(&state);
}

fn flush_plugin_splash_to_hud(ui: &mut UiEngine, splash: &mut Option<(String, f32)>) {
    if let Some((msg, _)) = splash.take() {
        let now_ms = ui.hud_clock_ms();
        ui.hud_toast("plugin_toast", &msg, 1400, now_ms);
    }
}

#[allow(dead_code)]
#[derive(Clone, Copy)]
pub struct AudioSnapshot<'a> {
    pub playing: bool,
    pub track_title: &'a str,
    pub pos_ms: u32,
    pub dur_ms: u32,
    pub sample_rate: u32,
}

pub enum ActivePlugin {
    BeatStack(BeatStackPlugin),
    MusicQuiz(MusicQuizGame),
    SoundRacer(SoundRacerGame),
    Tetris(TetrisPlugin),
    Snake(SnakePlugin),
    Game2048(Plugin2048),
    BrickBreaker(BrickBreakerPlugin),
    Solitaire(WasmSolitairePlugin),
    Chess(WasmChessPlugin),
    Sudoku(WasmSudokuPlugin),
    Nonogram(WasmNonogramPlugin),
    Mahjong(WasmMahjongPlugin),
    Stopwatch(StopwatchApp),
    DjMixer(DjMixerWasmPlugin),
    TextViewer(TextViewerApp),
}

impl ActivePlugin {
    pub fn launch_music_quiz(
        queue_tracks: &[WasmQuizTrack],
        library_tracks: &[WasmQuizTrack],
    ) -> Self {
        Self::MusicQuiz(MusicQuizGame::new_with_sources(queue_tracks, library_tracks))
    }

    pub fn launch_puzzle(id: PluginId, saved_bytes: Option<&[u8]>, seed: u64) -> Option<Self> {
        match id {
            PluginId::Solitaire => Some(Self::Solitaire(WasmSolitairePlugin::new(saved_bytes, seed))),
            PluginId::Chess => Some(Self::Chess(WasmChessPlugin::new(saved_bytes, seed))),
            PluginId::Sudoku => Some(Self::Sudoku(WasmSudokuPlugin::new(saved_bytes, seed))),
            PluginId::Nonogram => Some(Self::Nonogram(WasmNonogramPlugin::new(saved_bytes, seed))),
            PluginId::Mahjong => Some(Self::Mahjong(WasmMahjongPlugin::new(saved_bytes, seed))),
            _ => None,
        }
    }

    pub fn launch(id: PluginId, track_labels: &[(String, u32)], pos_ms: u32) -> Self {
        match id {
            PluginId::BeatStack => Self::BeatStack(BeatStackPlugin::new(pos_ms as u64)),
            PluginId::MusicQuiz => {
                let lib: Vec<WasmQuizTrack> = track_labels
                    .iter()
                    .enumerate()
                    .map(|(idx, (lbl, dur))| WasmQuizTrack {
                        label: lbl.clone(),
                        duration_ms: *dur,
                        host_track_idx: idx,
                    })
                    .collect();
                Self::MusicQuiz(MusicQuizGame::new_with_sources(&[], &lib))
            }
            PluginId::SoundRacer => Self::SoundRacer(SoundRacerGame::new(pos_ms)),
            PluginId::Tetris => Self::Tetris(TetrisPlugin::new()),
            PluginId::Snake => Self::Snake(SnakePlugin::new()),
            PluginId::Game2048 => Self::Game2048(Plugin2048::new()),
            PluginId::BrickBreaker => Self::BrickBreaker(BrickBreakerPlugin::new()),
            PluginId::Solitaire => Self::Solitaire(WasmSolitairePlugin::new(None, pos_ms as u64 ^ 0xA55A)),
            PluginId::Chess => Self::Chess(WasmChessPlugin::new(None, pos_ms as u64 ^ 0xC4E5)),
            PluginId::Sudoku => Self::Sudoku(WasmSudokuPlugin::new(None, pos_ms as u64 ^ 0x5D0C)),
            PluginId::Nonogram => Self::Nonogram(WasmNonogramPlugin::new(None, pos_ms as u64 ^ 0x4E4F)),
            PluginId::Mahjong => Self::Mahjong(WasmMahjongPlugin::new(None, pos_ms as u64 ^ 0x4D4A)),
            PluginId::Stopwatch => Self::Stopwatch(StopwatchApp::new()),
            PluginId::DjMixer => Self::DjMixer(DjMixerWasmPlugin::new(track_labels)),
            PluginId::TextViewer => Self::TextViewer(TextViewerApp::new_about(
                uipod_ebook::ReaderPrefs::default(),
                0,
                false,
            )),
        }
    }

    pub fn title(&self, uk: bool) -> String {
        match self {
            Self::BeatStack(_) => (if uk { "Біт Стек" } else { "Beat Stack" }).to_string(),
            Self::MusicQuiz(_) => (if uk { "Вгадай мелодію" } else { "Music Quiz" }).to_string(),
            Self::SoundRacer(_) => "Sound Racer".to_string(),
            Self::Tetris(_) => (if uk { "Тетріс" } else { "Tetris" }).to_string(),
            Self::Snake(_) => (if uk { "Змійка" } else { "Snake" }).to_string(),
            Self::Game2048(_) => "2048".to_string(),
            Self::BrickBreaker(_) => (if uk { "Цеглинки" } else { "Brick Breaker" }).to_string(),
            Self::Solitaire(_) => (if uk { "Пасьянс" } else { "Solitaire" }).to_string(),
            Self::Chess(_) => (if uk { "Шахи" } else { "Chess" }).to_string(),
            Self::Sudoku(_) => (if uk { "Судоку" } else { "Sudoku" }).to_string(),
            Self::Nonogram(_) => (if uk { "Нонограми" } else { "Nonograms" }).to_string(),
            Self::Mahjong(_) => (if uk { "Маджонг" } else { "Mahjong" }).to_string(),
            Self::Stopwatch(s) => s.title(uk).to_string(),
            Self::DjMixer(_) => (if uk { "DJ Мікшер" } else { "DJ Mixer" }).to_string(),
            Self::TextViewer(v) => v.title(uk),
        }
    }

    /// Returns `true` when the active plugin uses `B` directly as an immediate gameplay button
    /// (suppressing `650 ms` Hold-`B` Home exit and `B`-on-release deferral outside Pause Menu).
    pub fn captures_b_button(&self) -> bool {
        matches!(self, Self::BeatStack(g) if !g.menu_open)
            || matches!(self, Self::DjMixer(d) if !d.menu_open && !d.loader_open)
            || matches!(self, Self::Tetris(g) if g.over_popup.open)
            || matches!(self, Self::Snake(g) if g.over_popup.open)
            || matches!(self, Self::Game2048(g) if matches!(g.menu, SubMenuMode::None))
            || matches!(self, Self::BrickBreaker(g) if g.over_popup.open)
            || matches!(self, Self::MusicQuiz(g) if g.summary_popup.open)
            || matches!(self, Self::Stopwatch(s) if s.done_popup.open || s.menu_sel.is_some())
            || matches!(self, Self::Solitaire(g) if !g.inner.is_menu_open())
            || matches!(self, Self::Chess(g) if !g.inner.is_menu_open())
            || matches!(self, Self::Sudoku(g) if !g.inner.is_menu_open())
            || matches!(self, Self::Nonogram(g) if !g.inner.is_menu_open())
            || matches!(self, Self::Mahjong(g) if !g.inner.is_menu_open())
    }

    pub fn update(
        &mut self,
        dt: f32,
        pressed: u32,
        held: u32,
        pcm: &[i16],
        audio: AudioSnapshot<'_>,
        uk: bool,
    ) -> PluginAction {
        match self {
            Self::BeatStack(g) => g.update(dt, pressed, held, pcm, audio, uk),
            Self::MusicQuiz(g) => g.update(dt, pressed, pcm, audio, uk),
            Self::SoundRacer(g) => g.update(dt, pressed, pcm, audio, uk),
            Self::Tetris(g) => g.update(dt, pressed, held, uk),
            Self::Snake(g) => g.update(dt, pressed, held, uk),
            Self::Game2048(g) => g.update(dt, pressed, uk),
            Self::BrickBreaker(g) => g.update(dt, pressed, held, uk),
            Self::Solitaire(g) => g.update(dt, pressed, held, pcm, audio, uk),
            Self::Chess(g) => g.update(dt, pressed, held, pcm, audio, uk),
            Self::Sudoku(g) => g.update(dt, pressed, held, pcm, audio, uk),
            Self::Nonogram(g) => g.update(dt, pressed, held, pcm, audio, uk),
            Self::Mahjong(g) => g.update(dt, pressed, held, pcm, audio, uk),
            Self::Stopwatch(a) => a.update(dt, pressed, uk),
            Self::DjMixer(d) => d.update(dt, pressed, held, uk),
            Self::TextViewer(v) => v.update(dt, pressed, held, uk),
        }
    }

    pub fn render(
        &mut self,
        ui: &mut UiEngine,
        theme: ThemeColors,
        header: &HeaderState<'_>,
        uk: bool,
        win_w: u32,
        win_h: u32,
    ) {
        match self {
            Self::BeatStack(g) => {
                flush_plugin_splash_to_hud(ui, &mut g.splash);
                g.render(ui, theme, header, uk, win_w, win_h);
            }
            Self::MusicQuiz(g) => {
                flush_plugin_splash_to_hud(ui, &mut g.splash);
                g.render(ui, theme, header, uk);
            }
            Self::SoundRacer(g) => {
                flush_plugin_splash_to_hud(ui, &mut g.splash);
                g.render(ui, theme, header, uk);
            }
            Self::Tetris(g) => {
                flush_plugin_splash_to_hud(ui, &mut g.splash);
                g.render(ui, theme, header, uk);
            }
            Self::Snake(g) => {
                flush_plugin_splash_to_hud(ui, &mut g.splash);
                g.render(ui, theme, header, uk);
            }
            Self::Game2048(g) => {
                flush_plugin_splash_to_hud(ui, &mut g.splash);
                g.render(ui, theme, header, uk);
            }
            Self::BrickBreaker(g) => {
                flush_plugin_splash_to_hud(ui, &mut g.splash);
                g.render(ui, theme, header, uk);
            }
            Self::Solitaire(g) => {
                g.render(ui, theme, header, uk);
            }
            Self::Chess(g) => {
                g.render(ui, theme, header, uk);
            }
            Self::Sudoku(g) => {
                g.render(ui, theme, header, uk);
            }
            Self::Nonogram(g) => {
                g.render(ui, theme, header, uk);
            }
            Self::Mahjong(g) => {
                g.render(ui, theme, header, uk);
            }
            Self::Stopwatch(a) => {
                a.render(ui, theme, header, uk);
            }
            Self::DjMixer(d) => {
                flush_plugin_splash_to_hud(ui, &mut d.splash);
                d.render(ui, theme, header, uk, win_w, win_h);
            }
            Self::TextViewer(v) => {
                v.render_with_splash(ui, theme, header, uk, win_w, win_h);
            }
        }
    }
}

struct Rng64(u64);
impl Rng64 {
    fn new(seed: u64) -> Self {
        Self(seed | 1)
    }
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn next_u32(&mut self) -> u32 {
        (self.next_u64() >> 16) as u32
    }
    fn range(&mut self, max: usize) -> usize {
        if max <= 1 {
            0
        } else {
            (self.next_u64() as usize) % max
        }
    }
}

#[inline]
fn tr<'a>(uk: bool, en: &'a str, ua: &'a str) -> &'a str {
    if uk {
        ua
    } else {
        en
    }
}

fn nav_menu_input(pressed: u32, sel: &mut usize, count: usize) -> (bool, bool, i32) {
    if count == 0 {
        return (false, false, 0);
    }
    if (pressed & (btn::B | btn::MENU)) != 0 {
        return (true, false, 0);
    }
    if (pressed & btn::UP) != 0 {
        *sel = (*sel + count - 1) % count;
        return (false, false, 0);
    }
    if (pressed & btn::DOWN) != 0 {
        *sel = (*sel + 1) % count;
        return (false, false, 0);
    }
    if (pressed & btn::A) != 0 {
        return (false, true, 1);
    }
    if (pressed & btn::LEFT) != 0 {
        return (false, true, -1);
    }
    if (pressed & btn::RIGHT) != 0 {
        return (false, true, 1);
    }
    (false, false, 0)
}

const WASM_TETRIS_HELP: PluginHelpContent = PluginHelpContent {
    title_en: "Tetris — Help",
    title_uk: "Тетріс — Довідка",
    controls: &[
        HelpControl {
            key_en: "{LEFT} / {RIGHT}",
            key_uk: "{LEFT} / {RIGHT}",
            action_en: "Move piece horizontally",
            action_uk: "Рух фігури по горизонталі",
        },
        HelpControl {
            key_en: "{A}  •  {B} / {X}",
            key_uk: "{A}  •  {B} / {X}",
            action_en: "Rotate CW ↻  •  CCW ↺",
            action_uk: "Поворот ↻  •  Поворот ↺",
        },
        HelpControl {
            key_en: "{UP} / {Y} / {R1}",
            key_uk: "{UP} / {Y} / {R1}",
            action_en: "Hard Drop",
            action_uk: "Миттєве скидання вниз",
        },
        HelpControl {
            key_en: "{DOWN}",
            key_uk: "{DOWN}",
            action_en: "Soft Drop",
            action_uk: "Прискорене падіння",
        },
        HelpControl {
            key_en: "{L1} / {SELECT}",
            key_uk: "{L1} / {SELECT}",
            action_en: "Hold piece",
            action_uk: "Фігура в запас",
        },
        HelpControl {
            key_en: "{START} / {MENU}",
            key_uk: "{START} / {MENU}",
            action_en: "Pause & Options",
            action_uk: "Пауза та опції",
        },
    ],
    rules_en: &[
        "Stack falling 7-bag tetrominoes to clear horizontal lines.",
        "Every 10 lines increases speed and score multiplier.",
    ],
    rules_uk: &[
        "Складайте фігури в суцільні горизонтальні лінії.",
        "Кожні 10 ліній підвищують рівень швидкості й множник очок.",
    ],
};

const WASM_SNAKE_HELP: PluginHelpContent = PluginHelpContent {
    title_en: "Snake — Help",
    title_uk: "Змійка — Довідка",
    controls: &[
        HelpControl {
            key_en: "{DPAD}",
            key_uk: "{DPAD}",
            action_en: "Steer snake",
            action_uk: "Напрямок руху змійки",
        },
        HelpControl {
            key_en: "Hold {A}",
            key_uk: "Утрим. {A}",
            action_en: "Speed boost",
            action_uk: "Прискорення руху",
        },
        HelpControl {
            key_en: "{X}",
            key_uk: "{X}",
            action_en: "Toggle Walls / Wrap",
            action_uk: "Режим Стіни / Без стін",
        },
        HelpControl {
            key_en: "{START} / {MENU}",
            key_uk: "{START} / {MENU}",
            action_en: "Pause & Options",
            action_uk: "Пауза та опції",
        },
    ],
    rules_en: &[
        "Eat apples and timed bonus orbs to grow longer and raise your score.",
        "Avoid hitting your tail (and arena walls in Walls mode).",
    ],
    rules_uk: &[
        "Збирайте яблука й бонуси, щоб рости та набирати очки.",
        "Уникайте зіткнення з власним хвостом та стінами арени.",
    ],
};

const WASM_2048_HELP: PluginHelpContent = PluginHelpContent {
    title_en: "2048 — Help",
    title_uk: "2048 — Довідка",
    controls: &[
        HelpControl {
            key_en: "{DPAD}",
            key_uk: "{DPAD}",
            action_en: "Slide all tiles",
            action_uk: "Зсунути всі плитки",
        },
        HelpControl {
            key_en: "{B}",
            key_uk: "{B}",
            action_en: "Undo last move",
            action_uk: "Скасувати останній хід",
        },
        HelpControl {
            key_en: "{START} / {MENU}",
            key_uk: "{START} / {MENU}",
            action_en: "Game menu & Options",
            action_uk: "Меню гри та опції",
        },
    ],
    rules_en: &[
        "Slide numbered tiles across the 4×4 grid to merge matching powers of two.",
        "Reach 2048 and keep merging for a higher score until no moves remain.",
    ],
    rules_uk: &[
        "Зсувайте плитки на полі 4×4, об'єднуючи однакові числа.",
        "Досягніть плитки 2048 і продовжуйте гру на рекорд очок.",
    ],
};

const WASM_BRICK_HELP: PluginHelpContent = PluginHelpContent {
    title_en: "Brick Breaker — Help",
    title_uk: "Цеглинки — Довідка",
    controls: &[
        HelpControl {
            key_en: "{LEFT} / {RIGHT}",
            key_uk: "{LEFT} / {RIGHT}",
            action_en: "Move paddle",
            action_uk: "Рух платформи",
        },
        HelpControl {
            key_en: "{A}",
            key_uk: "{A}",
            action_en: "Launch ball",
            action_uk: "Запустити м'яч",
        },
        HelpControl {
            key_en: "Hold {B}",
            key_uk: "Утрим. {B}",
            action_en: "Paddle speed boost",
            action_uk: "Прискорення платформи",
        },
        HelpControl {
            key_en: "{START} / {MENU}",
            key_uk: "{START} / {MENU}",
            action_en: "Game menu & Options",
            action_uk: "Меню гри та опції",
        },
    ],
    rules_en: &[
        "Deflect the ball to shatter every brick across multi-hit patterns.",
        "Angle shots using the outer edges of the paddle; 3 balls per run.",
    ],
    rules_uk: &[
        "Відбивайте м'яч платформою, щоб розбити всі цеглинки рівня.",
        "Краї платформи змінюють кут польоту м'яча; у запасі 3 життя.",
    ],
};

/* ============================================================================
 * 1. TETRIS — 1:1 with `plugins/tetris/src/lib.rs`
 * ========================================================================== */
const TET_COLS: usize = 10;
const TET_VIS_ROWS: usize = 20;
const TET_HIDDEN_ROWS: usize = 4;
const TET_TOTAL_ROWS: usize = TET_VIS_ROWS + TET_HIDDEN_ROWS;
const TET_CELL: f32 = 29.0;
const TET_PAD: f32 = 6.0;
const TET_WELL_W: f32 = (TET_COLS as f32) * TET_CELL + TET_PAD * 2.0; // 302
const TET_WELL_H: f32 = (TET_VIS_ROWS as f32) * TET_CELL + TET_PAD * 2.0; // 592
const TET_WELL_X: f32 = (1024.0 - TET_WELL_W) * 0.5; // 361
const TET_WELL_Y: f32 = CONTENT_TOP_Y + 8.0; // 144

const PIECE_SHAPES: [[[(i32, i32); 4]; 4]; 7] = [
    [
        [(0, 1), (1, 1), (2, 1), (3, 1)],
        [(2, 0), (2, 1), (2, 2), (2, 3)],
        [(0, 2), (1, 2), (2, 2), (3, 2)],
        [(1, 0), (1, 1), (1, 2), (1, 3)],
    ],
    [
        [(1, 0), (2, 0), (1, 1), (2, 1)],
        [(1, 0), (2, 0), (1, 1), (2, 1)],
        [(1, 0), (2, 0), (1, 1), (2, 1)],
        [(1, 0), (2, 0), (1, 1), (2, 1)],
    ],
    [
        [(1, 0), (0, 1), (1, 1), (2, 1)],
        [(1, 0), (1, 1), (2, 1), (1, 2)],
        [(0, 1), (1, 1), (2, 1), (1, 2)],
        [(1, 0), (0, 1), (1, 1), (1, 2)],
    ],
    [
        [(1, 0), (2, 0), (0, 1), (1, 1)],
        [(1, 0), (1, 1), (2, 1), (2, 2)],
        [(1, 1), (2, 1), (0, 2), (1, 2)],
        [(0, 0), (0, 1), (1, 1), (1, 2)],
    ],
    [
        [(0, 0), (1, 0), (1, 1), (2, 1)],
        [(2, 0), (1, 1), (2, 1), (1, 2)],
        [(0, 1), (1, 1), (1, 2), (2, 2)],
        [(1, 0), (0, 1), (1, 1), (0, 2)],
    ],
    [
        [(0, 0), (0, 1), (1, 1), (2, 1)],
        [(1, 0), (2, 0), (1, 1), (1, 2)],
        [(0, 1), (1, 1), (2, 1), (2, 2)],
        [(1, 0), (1, 1), (0, 2), (1, 2)],
    ],
    [
        [(2, 0), (0, 1), (1, 1), (2, 1)],
        [(1, 0), (1, 1), (1, 2), (2, 2)],
        [(0, 1), (1, 1), (2, 1), (0, 2)],
        [(0, 0), (1, 0), (1, 1), (1, 2)],
    ],
];

fn jlstz_kicks(from: u8, to: u8) -> [(i32, i32); 5] {
    match (from, to) {
        (0, 1) => [(0, 0), (-1, 0), (-1, -1), (0, 2), (-1, 2)],
        (1, 0) => [(0, 0), (1, 0), (1, 1), (0, -2), (1, -2)],
        (1, 2) => [(0, 0), (1, 0), (1, 1), (0, -2), (1, -2)],
        (2, 1) => [(0, 0), (-1, 0), (-1, -1), (0, 2), (-1, 2)],
        (2, 3) => [(0, 0), (1, 0), (1, -1), (0, 2), (1, 2)],
        (3, 2) => [(0, 0), (-1, 0), (-1, 1), (0, -2), (-1, -2)],
        (3, 0) => [(0, 0), (-1, 0), (-1, 1), (0, -2), (-1, -2)],
        (0, 3) => [(0, 0), (1, 0), (1, -1), (0, 2), (1, 2)],
        _ => [(0, 0); 5],
    }
}

fn i_kicks(from: u8, to: u8) -> [(i32, i32); 5] {
    match (from, to) {
        (0, 1) => [(0, 0), (-2, 0), (1, 0), (-2, 1), (1, -2)],
        (1, 0) => [(0, 0), (2, 0), (-1, 0), (2, -1), (-1, 2)],
        (1, 2) => [(0, 0), (-1, 0), (2, 0), (-1, -2), (2, 1)],
        (2, 1) => [(0, 0), (1, 0), (-2, 0), (1, 2), (-2, -1)],
        (2, 3) => [(0, 0), (2, 0), (-1, 0), (2, -1), (-1, 2)],
        (3, 2) => [(0, 0), (-2, 0), (1, 0), (-2, 1), (1, -2)],
        (3, 0) => [(0, 0), (1, 0), (-2, 0), (1, 2), (-2, -1)],
        (0, 3) => [(0, 0), (-1, 0), (2, 0), (-1, -2), (2, 1)],
        _ => [(0, 0); 5],
    }
}

#[derive(Clone, Copy)]
struct ActivePiece {
    kind: u8,
    rot: u8,
    x: i32,
    y: i32,
}

impl ActivePiece {
    fn cells(self) -> [(i32, i32); 4] {
        let s = PIECE_SHAPES[(self.kind - 1) as usize][self.rot as usize];
        [
            (self.x + s[0].0, self.y + s[0].1),
            (self.x + s[1].0, self.y + s[1].1),
            (self.x + s[2].0, self.y + s[2].1),
            (self.x + s[3].0, self.y + s[3].1),
        ]
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SubMenuMode {
    None,
    Main { sel: usize },
    Options { sel: usize },
}

pub struct TetrisPlugin {
    board: [[u8; TET_COLS]; TET_TOTAL_ROWS],
    cur: ActivePiece,
    hold: Option<u8>,
    hold_used: bool,
    queue: Vec<u8>,
    score: u32,
    best: u32,
    lines: u32,
    level: u32,
    show_ghost: bool,
    start_level: u32,
    game_over: bool,
    rng: Rng64,
    now_ms: u64,
    last_grav_ms: u64,
    lock_since_ms: Option<u64>,
    lock_resets: u8,
    clearing: Option<([bool; TET_TOTAL_ROWS], u64)>,
    das_dir: i32,
    das_next_ms: u64,
    last_soft_ms: u64,
    menu: SubMenuMode,
    over_popup: NativeConfirmPopup,
    splash: Option<(String, f32)>,
}

impl TetrisPlugin {
    fn new() -> Self {
        let mut g = Self {
            board: [[0; TET_COLS]; TET_TOTAL_ROWS],
            cur: ActivePiece {
                kind: 1,
                rot: 0,
                x: 3,
                y: 2,
            },
            hold: None,
            hold_used: false,
            queue: Vec::with_capacity(14),
            score: 0,
            best: 0,
            lines: 0,
            level: 1,
            show_ghost: true,
            start_level: 1,
            game_over: false,
            rng: Rng64::new(0x7E74_1501_9E37_79B9),
            now_ms: 0,
            last_grav_ms: 0,
            lock_since_ms: None,
            lock_resets: 0,
            clearing: None,
            das_dir: 0,
            das_next_ms: 0,
            last_soft_ms: 0,
            menu: SubMenuMode::None,
            over_popup: NativeConfirmPopup::default(),
            splash: None,
        };
        g.new_game();
        g
    }

    fn refill_bag(&mut self) {
        let mut bag = [1u8, 2, 3, 4, 5, 6, 7];
        for i in (1..7).rev() {
            let j = self.rng.range(i + 1);
            bag.swap(i, j);
        }
        self.queue.extend_from_slice(&bag);
    }

    fn new_game(&mut self) {
        self.board = [[0; TET_COLS]; TET_TOTAL_ROWS];
        self.hold = None;
        self.hold_used = false;
        self.queue.clear();
        self.score = 0;
        self.lines = 0;
        self.level = self.start_level.max(1);
        self.game_over = false;
        self.over_popup.close();
        self.last_grav_ms = self.now_ms;
        self.lock_since_ms = None;
        self.lock_resets = 0;
        self.clearing = None;
        self.das_dir = 0;
        self.refill_bag();
        self.refill_bag();
        self.spawn_next();
    }

    fn gravity_ms(&self) -> u64 {
        match self.level {
            1 => 800,
            2 => 680,
            3 => 570,
            4 => 470,
            5 => 380,
            6 => 300,
            7 => 235,
            8 => 180,
            9 => 135,
            10 => 100,
            11..=12 => 78,
            13..=15 => 60,
            16..=18 => 46,
            _ => 34,
        }
    }

    fn fits(&self, p: ActivePiece) -> bool {
        for (cx, cy) in p.cells() {
            if cx < 0 || cx >= TET_COLS as i32 || cy < 0 || cy >= TET_TOTAL_ROWS as i32 {
                return false;
            }
            if self.board[cy as usize][cx as usize] != 0 {
                return false;
            }
        }
        true
    }

    fn is_grounded(&self) -> bool {
        let mut d = self.cur;
        d.y += 1;
        !self.fits(d)
    }

    fn ghost_piece(&self) -> ActivePiece {
        let mut g = self.cur;
        while {
            let mut n = g;
            n.y += 1;
            self.fits(n)
        } {
            g.y += 1;
        }
        g
    }

    fn spawn_kind(&mut self, kind: u8) {
        self.cur = ActivePiece {
            kind,
            rot: 0,
            x: 3,
            y: 2,
        };
        self.last_grav_ms = self.now_ms;
        self.lock_since_ms = None;
        self.lock_resets = 0;
        if !self.fits(self.cur) {
            self.cur.y = 1;
            if !self.fits(self.cur) {
                self.game_over = true;
            }
        }
    }

    fn spawn_next(&mut self) {
        if self.queue.len() < 7 {
            self.refill_bag();
        }
        let kind = self.queue.remove(0);
        self.hold_used = false;
        self.spawn_kind(kind);
    }

    fn add_score(&mut self, pts: u32) {
        self.score = self.score.saturating_add(pts);
        if self.score > self.best {
            self.best = self.score;
        }
    }

    fn refresh_lock(&mut self) {
        if self.is_grounded() {
            if self.lock_since_ms.is_some() && self.lock_resets < 12 {
                self.lock_since_ms = Some(self.now_ms);
                self.lock_resets += 1;
            } else if self.lock_since_ms.is_none() {
                self.lock_since_ms = Some(self.now_ms);
            }
        } else {
            self.lock_since_ms = None;
        }
    }

    fn try_move(&mut self, dx: i32, dy: i32) -> bool {
        let mut cand = self.cur;
        cand.x += dx;
        cand.y += dy;
        if self.fits(cand) {
            self.cur = cand;
            if dy > 0 {
                self.last_grav_ms = self.now_ms;
            }
            self.refresh_lock();
            true
        } else {
            false
        }
    }

    fn try_rotate(&mut self, cw: bool) -> bool {
        if self.cur.kind == 2 {
            return true;
        }
        let from = self.cur.rot;
        let to = if cw { (from + 1) & 3 } else { (from + 3) & 3 };
        let kicks = if self.cur.kind == 1 {
            i_kicks(from, to)
        } else {
            jlstz_kicks(from, to)
        };
        for (kx, ky) in kicks {
            let cand = ActivePiece {
                kind: self.cur.kind,
                rot: to,
                x: self.cur.x + kx,
                y: self.cur.y + ky,
            };
            if self.fits(cand) {
                self.cur = cand;
                self.refresh_lock();
                return true;
            }
        }
        false
    }

    fn lock_piece(&mut self) {
        let mut above = true;
        for (cx, cy) in self.cur.cells() {
            if (0..TET_COLS as i32).contains(&cx) && (0..TET_TOTAL_ROWS as i32).contains(&cy) {
                self.board[cy as usize][cx as usize] = self.cur.kind;
                if cy >= TET_HIDDEN_ROWS as i32 {
                    above = false;
                }
            }
        }
        if above {
            self.game_over = true;
            return;
        }
        let mut mask = [false; TET_TOTAL_ROWS];
        let mut any = false;
        for r in 0..TET_TOTAL_ROWS {
            if self.board[r].iter().all(|&v| v != 0) {
                mask[r] = true;
                any = true;
            }
        }
        if any {
            self.clearing = Some((mask, self.now_ms + 150));
        } else {
            self.spawn_next();
        }
    }

    fn hard_drop(&mut self) {
        let g = self.ghost_piece();
        let dist = (g.y - self.cur.y).max(0) as u32;
        self.cur = g;
        self.add_score(dist * 2);
        self.lock_piece();
    }

    fn trigger_hold(&mut self) {
        if self.hold_used || self.game_over {
            return;
        }
        let k = self.cur.kind;
        if let Some(prev) = self.hold.replace(k) {
            self.hold_used = true;
            self.spawn_kind(prev);
        } else {
            self.spawn_next();
            self.hold_used = true;
        }
    }

    fn step_das(&mut self, left: bool, right: bool) -> i32 {
        let want = match (left, right) {
            (true, false) => -1,
            (false, true) => 1,
            _ => 0,
        };
        if want == 0 {
            self.das_dir = 0;
            return 0;
        }
        if want != self.das_dir {
            self.das_dir = want;
            self.das_next_ms = self.now_ms + 145;
            return want;
        }
        if self.now_ms >= self.das_next_ms {
            self.das_next_ms = self.now_ms + 36;
            return want;
        }
        0
    }

    fn draw_mino(ui: &mut UiEngine, t: ThemeColors, x: f32, y: f32, size: f32, kind: u8) {
        let p = 1.5f32;
        let bx = x + p;
        let by = y + p;
        let bw = size - p * 2.0;
        match kind {
            1 => {
                ui.plugin_fill_rect(bx, by, bw, bw, 4.0, t.fg_rgb);
                ui.plugin_stroke_rect(bx + 4.0, by + 4.0, bw - 8.0, bw - 8.0, 2.0, 2.0, t.bg_rgb);
            }
            2 => {
                ui.plugin_fill_rect(bx, by, bw, bw, 4.0, t.fg_rgb);
                ui.plugin_fill_rect(bx + 4.0, by + 4.0, bw - 8.0, bw - 8.0, 2.0, t.bg_rgb);
                ui.plugin_fill_rect(bx + 8.0, by + 8.0, bw - 16.0, bw - 16.0, 1.5, t.fg_rgb);
            }
            3 => {
                ui.plugin_fill_rect(bx, by, bw, bw, 4.0, t.fg2_rgb);
                ui.plugin_stroke_rect(bx + 1.0, by + 1.0, bw - 2.0, bw - 2.0, 3.5, 2.2, t.fg_rgb);
                ui.plugin_fill_circle(bx + bw * 0.5, by + bw * 0.5, 3.0, t.bg_rgb);
            }
            4 | 6 => {
                ui.plugin_fill_rect(bx, by, bw, bw, 4.0, t.fg1_rgb);
                ui.plugin_stroke_rect(bx + 1.0, by + 1.0, bw - 2.0, bw - 2.0, 3.5, 2.5, t.fg_rgb);
                if kind == 6 {
                    ui.plugin_fill_rect(bx + 7.0, by + 7.0, bw - 14.0, bw - 14.0, 2.0, t.fg2_rgb);
                }
            }
            _ => {
                ui.plugin_fill_rect(bx, by, bw, bw, 4.0, t.fg2_rgb);
                ui.plugin_stroke_rect(bx + 1.0, by + 1.0, bw - 2.0, bw - 2.0, 3.5, 2.2, t.fg_rgb);
                if kind == 7 {
                    ui.plugin_fill_rect(bx + 6.0, by + 6.0, 5.0, 5.0, 1.5, t.bg_rgb);
                }
            }
        }
    }

    fn draw_mini_piece(ui: &mut UiEngine, t: ThemeColors, cx: f32, cy: f32, cell: f32, kind: u8) {
        let shape = PIECE_SHAPES[(kind - 1) as usize][0];
        let min_x = shape.iter().map(|p| p.0).min().unwrap_or(0) as f32;
        let max_x = shape.iter().map(|p| p.0).max().unwrap_or(0) as f32;
        let min_y = shape.iter().map(|p| p.1).min().unwrap_or(0) as f32;
        let max_y = shape.iter().map(|p| p.1).max().unwrap_or(0) as f32;
        let w = (max_x - min_x + 1.0) * cell;
        let h = (max_y - min_y + 1.0) * cell;
        let ox = cx - w * 0.5 - min_x * cell;
        let oy = cy - h * 0.5 - min_y * cell;
        for (sx, sy) in shape {
            Self::draw_mino(ui, t, ox + sx as f32 * cell, oy + sy as f32 * cell, cell, kind);
        }
    }

    fn update(&mut self, dt: f32, pressed: u32, held: u32, uk: bool) -> PluginAction {
        if let Some((_, ref mut rem)) = self.splash {
            *rem -= dt;
            if *rem <= 0.0 {
                self.splash = None;
            }
        }

        match self.menu {
            SubMenuMode::Main { mut sel } => {
                let (back, act, _) = nav_menu_input(pressed, &mut sel, 6);
                self.menu = SubMenuMode::Main { sel };
                if back || (pressed & btn::START) != 0 {
                    self.menu = SubMenuMode::None;
                    self.last_grav_ms = self.now_ms;
                    self.lock_since_ms = None;
                    self.das_dir = 0;
                    return PluginAction::Click;
                }
                if act && (pressed & btn::A) != 0 {
                    match sel {
                        0 => {
                            self.menu = SubMenuMode::None;
                            self.last_grav_ms = self.now_ms;
                        }
                        1 => {
                            self.new_game();
                            self.menu = SubMenuMode::None;
                        }
                        2 => {
                            self.splash = Some((tr(uk, "Game saved", "Гру збережено").into(), 0.75));
                            self.menu = SubMenuMode::None;
                        }
                        3 => self.menu = SubMenuMode::Options { sel: 0 },
                        4 => {
                            return PluginAction::OpenHelp {
                                title: WASM_TETRIS_HELP.header_title(uk),
                                body: WASM_TETRIS_HELP.format_markdown(uk),
                            };
                        }
                        _ => return PluginAction::Exit,
                    }
                    return PluginAction::Click;
                }
                return PluginAction::Continue;
            }
            SubMenuMode::Options { mut sel } => {
                let (back, act, _) = nav_menu_input(pressed, &mut sel, 3);
                self.menu = SubMenuMode::Options { sel };
                if back {
                    self.menu = SubMenuMode::Main { sel: 3 };
                    return PluginAction::Click;
                }
                if act {
                    match sel {
                        0 => self.show_ghost = !self.show_ghost,
                        1 => {
                            self.start_level = match self.start_level {
                                1 => 5,
                                5 => 10,
                                _ => 1,
                            };
                            if self.lines == 0 && self.score == 0 {
                                self.level = self.start_level;
                            }
                        }
                        _ => {
                            self.best = self.score;
                            self.splash =
                                Some((tr(uk, "Best score reset", "Рекорд скинуто").into(), 0.75));
                        }
                    }
                    return PluginAction::Click;
                }
                return PluginAction::Continue;
            }
            SubMenuMode::None => {}
        }

        self.now_ms = self.now_ms.saturating_add((dt * 1000.0).round() as u64);

        if (pressed & (btn::START | btn::MENU)) != 0 {
            self.menu = SubMenuMode::Main { sel: 0 };
            return PluginAction::Click;
        }

        if self.game_over {
            if !self.over_popup.open {
                let stats = format!(
                    "{}: {}  •  {}: {}",
                    tr(uk, "Score", "Рахунок"),
                    self.score,
                    tr(uk, "Best", "Рекорд"),
                    self.best
                );
                self.over_popup.open_result(
                    tr(uk, "Game Over", "Гру закінчено"),
                    &stats,
                    &[tr(uk, "New Game", "Нова гра"), tr(uk, "Exit", "Вихід")],
                );
            }
            match self.over_popup.handle_input(map_wasm_mask(pressed)) {
                PopupAction::Selected(0) => {
                    self.new_game();
                    return PluginAction::Click;
                }
                PopupAction::Selected(_) => return PluginAction::Exit,
                PopupAction::Moved => return PluginAction::Click,
                PopupAction::None | PopupAction::Cancelled => return PluginAction::Continue,
            }
        }

        if let Some((mask, until)) = self.clearing {
            if self.now_ms >= until {
                self.clearing = None;
                let mut cleared = 0u32;
                let mut write = TET_TOTAL_ROWS;
                let mut next_board = [[0u8; TET_COLS]; TET_TOTAL_ROWS];
                for r in (0..TET_TOTAL_ROWS).rev() {
                    if mask[r] {
                        cleared += 1;
                    } else {
                        write -= 1;
                        next_board[write] = self.board[r];
                    }
                }
                self.board = next_board;
                self.lines += cleared;
                let new_lv = (self.start_level + self.lines / 10).max(1);
                if new_lv > self.level {
                    self.level = new_lv;
                }
                let base = match cleared {
                    1 => 100,
                    2 => 300,
                    3 => 500,
                    _ => 800,
                };
                self.add_score(base * self.level);
                self.spawn_next();
            }
            return PluginAction::Continue;
        }

        let dx = self.step_das((held & btn::LEFT) != 0, (held & btn::RIGHT) != 0);
        if dx != 0 {
            self.try_move(dx, 0);
        }
        if (pressed & btn::A) != 0 {
            self.try_rotate(true);
        } else if (pressed & (btn::B | btn::X)) != 0 {
            self.try_rotate(false);
        }
        if (pressed & (btn::L1 | btn::SELECT)) != 0 {
            self.trigger_hold();
        }
        if (pressed & (btn::UP | btn::Y | btn::R1)) != 0 {
            self.hard_drop();
            return PluginAction::Continue;
        } else if (held & btn::DOWN) != 0 && self.now_ms.saturating_sub(self.last_soft_ms) >= 42 {
            self.last_soft_ms = self.now_ms;
            if self.try_move(0, 1) {
                self.add_score(1);
            }
        }

        let grav = self.gravity_ms();
        while self.now_ms.saturating_sub(self.last_grav_ms) >= grav {
            self.last_grav_ms += grav;
            let mut down = self.cur;
            down.y += 1;
            if self.fits(down) {
                self.cur = down;
                if self.is_grounded() && self.lock_since_ms.is_none() {
                    self.lock_since_ms = Some(self.now_ms);
                }
            } else {
                if self.lock_since_ms.is_none() {
                    self.lock_since_ms = Some(self.now_ms);
                }
                break;
            }
        }
        if self.is_grounded() {
            let since = *self.lock_since_ms.get_or_insert(self.now_ms);
            if self.now_ms.saturating_sub(since) >= 480 {
                self.lock_piece();
            }
        } else {
            self.lock_since_ms = None;
        }

        PluginAction::Continue
    }

    fn render(&self, ui: &mut UiEngine, t: ThemeColors, header: &HeaderState<'_>, uk: bool) {
        match self.menu {
            SubMenuMode::Main { sel } => {
                let rows = [
                    PluginMenuRow::action(tr(uk, "Continue", "Продовжити")),
                    PluginMenuRow::action(tr(uk, "New Game", "Нова гра")),
                    PluginMenuRow::action(tr(uk, "Save Game", "Зберегти гру")),
                    PluginMenuRow::submenu(tr(uk, "Options", "Налаштування")),
                    PluginMenuRow::submenu(tr(uk, "Help", "Довідка")),
                    PluginMenuRow::action(tr(uk, "Exit", "Вихід")),
                ];
                render_native_plugin_menu(ui, t, header, tr(uk, "Tetris", "Тетріс"), &rows, sel);
                return;
            }
            SubMenuMode::Options { sel } => {
                let ghost = if self.show_ghost {
                    tr(uk, "On", "Увімк")
                } else {
                    tr(uk, "Off", "Вимк")
                };
                let rows = [
                    PluginMenuRow::option(tr(uk, "Ghost Piece", "Тінь фігури"), ghost),
                    PluginMenuRow::option(
                        tr(uk, "Start Level", "Початковий рівень"),
                        &self.start_level.to_string(),
                    ),
                    PluginMenuRow::option(
                        tr(uk, "Reset Best Score", "Скинути рекорд"),
                        &self.best.to_string(),
                    ),
                ];
                render_native_plugin_menu(
                    ui,
                    t,
                    header,
                    tr(uk, "Options", "Налаштування"),
                    &rows,
                    sel,
                );
                let _ = &self.splash;
                return;
            }
            SubMenuMode::None => {}
        }

        ui.plugin_begin(t, t.bg_rgb, Some(header));
        ui.plugin_stroke_rect(TET_WELL_X, TET_WELL_Y, TET_WELL_W, TET_WELL_H, 8.0, 4.5, t.fg_rgb);
        let mx0 = TET_WELL_X + TET_PAD;
        let my0 = TET_WELL_Y + TET_PAD;

        for vr in 1..TET_VIS_ROWS {
            for c in 1..TET_COLS {
                ui.plugin_fill_rect(
                    mx0 + (c as f32) * TET_CELL - 1.0,
                    my0 + (vr as f32) * TET_CELL - 1.0,
                    2.0,
                    2.0,
                    0.0,
                    t.fg1_rgb,
                );
            }
        }

        for vr in 0..TET_VIS_ROWS {
            let br = vr + TET_HIDDEN_ROWS;
            let flashing = self.clearing.as_ref().map(|(m, _)| m[br]).unwrap_or(false);
            if flashing {
                ui.plugin_fill_rect(
                    mx0 + 2.0,
                    my0 + (vr as f32) * TET_CELL + 3.0,
                    (TET_COLS as f32) * TET_CELL - 4.0,
                    TET_CELL - 6.0,
                    4.0,
                    t.fg_rgb,
                );
                continue;
            }
            for c in 0..TET_COLS {
                let kind = self.board[br][c];
                if kind != 0 {
                    Self::draw_mino(
                        ui,
                        t,
                        mx0 + (c as f32) * TET_CELL,
                        my0 + (vr as f32) * TET_CELL,
                        TET_CELL,
                        kind,
                    );
                }
            }
        }

        if self.clearing.is_none() && !self.game_over {
            if self.show_ghost {
                let g = self.ghost_piece();
                if g.y > self.cur.y {
                    for (gx, gy) in g.cells() {
                        if gy >= TET_HIDDEN_ROWS as i32 {
                            let vx = mx0 + (gx as f32) * TET_CELL + 3.0;
                            let vy = my0 + ((gy - TET_HIDDEN_ROWS as i32) as f32) * TET_CELL + 3.0;
                            ui.plugin_stroke_rect(
                                vx,
                                vy,
                                TET_CELL - 6.0,
                                TET_CELL - 6.0,
                                4.0,
                                2.5,
                                t.fg1_rgb,
                            );
                        }
                    }
                }
            }
            for (px, py) in self.cur.cells() {
                if py >= TET_HIDDEN_ROWS as i32 {
                    Self::draw_mino(
                        ui,
                        t,
                        mx0 + (px as f32) * TET_CELL,
                        my0 + ((py - TET_HIDDEN_ROWS as i32) as f32) * TET_CELL,
                        TET_CELL,
                        self.cur.kind,
                    );
                }
            }
        }

        // Left column: HOLD, SCORE, BEST (1:1 main-app font scale, zero control hints)
        let lx = 32.0f32;
        let lw = TET_WELL_X - 24.0 - lx;
        let hold_h = 188.0f32;
        ui.plugin_stroke_rect(lx, TET_WELL_Y, lw, hold_h, 10.0, 3.5, t.fg1_rgb);
        ui.plugin_draw_text(
            lx + lw * 0.5,
            TET_WELL_Y + 30.0,
            tr(uk, "HOLD", "ЗАПАС"),
            26.0,
            2,
            1,
            t.fg2_rgb,
        );
        if let Some(hk) = self.hold {
            Self::draw_mini_piece(ui, t, lx + lw * 0.5, TET_WELL_Y + 114.0, 26.0, hk);
        } else {
            ui.plugin_draw_text(lx + lw * 0.5, TET_WELL_Y + 114.0, "—", 36.0, 1, 1, t.fg1_rgb);
        }

        let sc_y = TET_WELL_Y + hold_h + 20.0;
        let card_h = 182.0f32;
        ui.plugin_stroke_rect(lx, sc_y, lw, card_h, 10.0, 3.5, t.fg1_rgb);
        ui.plugin_draw_text(
            lx + lw * 0.5,
            sc_y + 34.0,
            tr(uk, "SCORE", "РАХУНОК"),
            26.0,
            2,
            1,
            t.fg2_rgb,
        );
        ui.plugin_draw_text(
            lx + lw * 0.5,
            sc_y + 106.0,
            &self.score.to_string(),
            44.0,
            3,
            1,
            t.fg_rgb,
        );

        let best_y = sc_y + card_h + 20.0;
        let best_h = TET_WELL_Y + TET_WELL_H - best_y;
        ui.plugin_stroke_rect(lx, best_y, lw, best_h, 10.0, 3.5, t.fg1_rgb);
        ui.plugin_draw_text(
            lx + lw * 0.5,
            best_y + 34.0,
            tr(uk, "BEST", "РЕКОРД"),
            26.0,
            2,
            1,
            t.fg2_rgb,
        );
        ui.plugin_draw_text(
            lx + lw * 0.5,
            best_y + 106.0,
            &self.best.to_string(),
            44.0,
            3,
            1,
            t.fg_rgb,
        );

        // Right column: 3-piece NEXT + LEVEL / LINES card (zero control hints!)
        let rx = TET_WELL_X + TET_WELL_W + 24.0;
        let rw = 1024.0 - 32.0 - rx;
        let next_h = 432.0f32;
        ui.plugin_stroke_rect(rx, TET_WELL_Y, rw, next_h, 10.0, 3.5, t.fg1_rgb);
        ui.plugin_draw_text(
            rx + rw * 0.5,
            TET_WELL_Y + 30.0,
            tr(uk, "NEXT", "ДАЛІ"),
            26.0,
            2,
            1,
            t.fg2_rgb,
        );
        for (i, &nk) in self.queue.iter().take(3).enumerate() {
            let py = TET_WELL_Y + 114.0 + (i as f32) * 116.0;
            Self::draw_mini_piece(ui, t, rx + rw * 0.5, py, 25.0, nk);
        }

        let lv_y = TET_WELL_Y + next_h + 20.0;
        let lv_h = TET_WELL_Y + TET_WELL_H - lv_y;
        ui.plugin_stroke_rect(rx, lv_y, rw, lv_h, 10.0, 3.5, t.fg1_rgb);
        let lv_lbl = format!("{}: {}", tr(uk, "LEVEL", "РІВЕНЬ"), self.level);
        let ln_lbl = format!("{}: {}", tr(uk, "LINES", "ЛІНІЇ"), self.lines);
        ui.plugin_draw_text(rx + rw * 0.5, lv_y + 44.0, &lv_lbl, 28.0, 3, 1, t.fg_rgb);
        ui.plugin_draw_text(rx + rw * 0.5, lv_y + 96.0, &ln_lbl, 26.0, 2, 1, t.fg2_rgb);

        if self.over_popup.open {
            let mut c = WasmUiCanvas(ui, t);
            self.over_popup.draw(&mut c, to_sdk_theme(t));
        }

        let _ = &self.splash;
    }
}

/* ============================================================================
 * 2. SNAKE — 1:1 with `plugins/snake/src/lib.rs`
 * ========================================================================== */
const SNK_W: i32 = 20;
const SNK_H: i32 = 18;
const SNK_CELL: f32 = 31.0;
const SNK_PAD: f32 = 10.0;
const SNK_OUTER_W: f32 = (SNK_W as f32) * SNK_CELL + SNK_PAD * 2.0; // 640
const SNK_OUTER_H: f32 = (SNK_H as f32) * SNK_CELL + SNK_PAD * 2.0; // 578
const SNK_BX: f32 = (1024.0 - SNK_OUTER_W) * 0.5; // 192 (centered!)
const SNK_BY: f32 = 176.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum SnkDir {
    Up,
    Down,
    Left,
    Right,
}

impl SnkDir {
    fn delta(self) -> (i32, i32) {
        match self {
            Self::Up => (0, -1),
            Self::Down => (0, 1),
            Self::Left => (-1, 0),
            Self::Right => (1, 0),
        }
    }
    fn is_opposite(self, o: Self) -> bool {
        matches!(
            (self, o),
            (Self::Up, Self::Down)
                | (Self::Down, Self::Up)
                | (Self::Left, Self::Right)
                | (Self::Right, Self::Left)
        )
    }
}

pub struct SnakePlugin {
    body: VecDeque<(i32, i32)>,
    dir: SnkDir,
    turn_q: [Option<SnkDir>; 2],
    food: (i32, i32),
    bonus: Option<((i32, i32), u64)>,
    score: u32,
    best_walls: u32,
    best_wrap: u32,
    apples: u32,
    wrap_mode: bool,
    speed_preset: u8, // 0=Chill, 1=Normal, 2=Fast
    started: bool,
    game_over: bool,
    now_ms: u64,
    last_step_ms: u64,
    rng: Rng64,
    menu: SubMenuMode,
    over_popup: NativeConfirmPopup,
    splash: Option<(String, f32)>,
}

impl SnakePlugin {
    fn new() -> Self {
        let mut s = Self {
            body: VecDeque::new(),
            dir: SnkDir::Right,
            turn_q: [None, None],
            food: (14, 8),
            bonus: None,
            score: 0,
            best_walls: 0,
            best_wrap: 0,
            apples: 0,
            wrap_mode: false,
            speed_preset: 1,
            started: false,
            game_over: false,
            now_ms: 0,
            last_step_ms: 0,
            rng: Rng64::new(0x5A17_93F1_CAFE_BEEF),
            menu: SubMenuMode::None,
            over_popup: NativeConfirmPopup::default(),
            splash: None,
        };
        s.reset_round();
        s
    }

    fn reset_round(&mut self) {
        self.body.clear();
        self.body.push_back((10, 8));
        self.body.push_back((9, 8));
        self.body.push_back((8, 8));
        self.body.push_back((7, 8));
        self.dir = SnkDir::Right;
        self.turn_q = [None, None];
        self.bonus = None;
        self.score = 0;
        self.apples = 0;
        self.started = false;
        self.game_over = false;
        self.over_popup.close();
        self.last_step_ms = self.now_ms;
        if let Some(f) = self.spawn_free(None) {
            self.food = f;
        }
    }

    fn best(&self) -> u32 {
        if self.wrap_mode {
            self.best_wrap
        } else {
            self.best_walls
        }
    }

    fn record_score(&mut self) {
        if self.wrap_mode {
            self.best_wrap = self.best_wrap.max(self.score);
        } else {
            self.best_walls = self.best_walls.max(self.score);
        }
    }

    fn spawn_free(&mut self, avoid: Option<(i32, i32)>) -> Option<(i32, i32)> {
        let mut free = Vec::new();
        for y in 0..SNK_H {
            for x in 0..SNK_W {
                let p = (x, y);
                if avoid == Some(p) || self.body.contains(&p) {
                    continue;
                }
                if self.bonus.map(|(bp, _)| bp == p).unwrap_or(false) {
                    continue;
                }
                free.push(p);
            }
        }
        if free.is_empty() {
            None
        } else {
            Some(free[self.rng.range(free.len())])
        }
    }

    fn queue_turn(&mut self, d: SnkDir) {
        let eff = self.turn_q[1].or(self.turn_q[0]).unwrap_or(self.dir);
        if d == eff || d.is_opposite(eff) {
            return;
        }
        if self.turn_q[0].is_none() {
            self.turn_q[0] = Some(d);
        } else if self.turn_q[1].is_none() {
            self.turn_q[1] = Some(d);
        }
    }

    fn pop_turn(&mut self) -> SnkDir {
        if let Some(d) = self.turn_q[0].take() {
            self.turn_q[0] = self.turn_q[1].take();
            d
        } else {
            self.dir
        }
    }

    fn speed_level(&self) -> u32 {
        (self.apples / 4) + 1 + (self.speed_preset as u32) * 2
    }

    fn step_interval_ms(&self, boost: bool) -> u64 {
        let base_start = match self.speed_preset {
            0 => 132u64,
            1 => 104u64,
            _ => 80u64,
        };
        let ramp = ((self.apples / 4) as u64) * 7;
        let base = base_start.saturating_sub(ramp).max(56);
        if boost {
            base.min(50)
        } else {
            base
        }
    }

    fn tick_board(&mut self) {
        if !self.started || self.game_over {
            return;
        }
        if let Some((_, exp)) = self.bonus {
            if self.now_ms >= exp {
                self.bonus = None;
            }
        }
        let nd = self.pop_turn();
        if !nd.is_opposite(self.dir) {
            self.dir = nd;
        }
        let (hx, hy) = *self.body.front().unwrap_or(&(0, 0));
        let (dx, dy) = self.dir.delta();
        let mut nx = hx + dx;
        let mut ny = hy + dy;
        if self.wrap_mode {
            nx = nx.rem_euclid(SNK_W);
            ny = ny.rem_euclid(SNK_H);
        } else if !(0..SNK_W).contains(&nx) || !(0..SNK_H).contains(&ny) {
            self.game_over = true;
            return;
        }
        let nh = (nx, ny);
        let eat_f = nh == self.food;
        let eat_b = self.bonus.map(|(bp, _)| bp == nh).unwrap_or(false);
        let grow = eat_f || eat_b;
        let hit = self
            .body
            .iter()
            .take(if grow {
                self.body.len()
            } else {
                self.body.len().saturating_sub(1)
            })
            .any(|&s| s == nh);
        if hit {
            self.game_over = true;
            return;
        }
        self.body.push_front(nh);
        if !grow {
            self.body.pop_back();
        }
        if eat_f {
            self.apples += 1;
            self.score += 10 + (self.speed_level() - 1) * 2;
            self.record_score();
            if let Some(c) = self.spawn_free(None) {
                self.food = c;
            } else {
                self.game_over = true;
                return;
            }
            if self.apples % 5 == 0 && self.bonus.is_none() {
                if let Some(bc) = self.spawn_free(Some(self.food)) {
                    self.bonus = Some((bc, self.now_ms + 7_000));
                }
            }
        } else if eat_b {
            self.bonus = None;
            self.score += 50;
            self.record_score();
        }
    }

    fn update(&mut self, dt: f32, pressed: u32, held: u32, uk: bool) -> PluginAction {
        if let Some((_, ref mut rem)) = self.splash {
            *rem -= dt;
            if *rem <= 0.0 {
                self.splash = None;
            }
        }

        match self.menu {
            SubMenuMode::Main { mut sel } => {
                let (back, act, _) = nav_menu_input(pressed, &mut sel, 6);
                self.menu = SubMenuMode::Main { sel };
                if back || (pressed & btn::START) != 0 {
                    self.menu = SubMenuMode::None;
                    self.last_step_ms = self.now_ms;
                    return PluginAction::Click;
                }
                if act && (pressed & btn::A) != 0 {
                    match sel {
                        0 => {
                            self.menu = SubMenuMode::None;
                            self.last_step_ms = self.now_ms;
                        }
                        1 => {
                            self.reset_round();
                            self.menu = SubMenuMode::None;
                        }
                        2 => {
                            self.splash = Some((tr(uk, "Game saved", "Гру збережено").into(), 0.75));
                            self.menu = SubMenuMode::None;
                        }
                        3 => self.menu = SubMenuMode::Options { sel: 0 },
                        4 => {
                            return PluginAction::OpenHelp {
                                title: WASM_SNAKE_HELP.header_title(uk),
                                body: WASM_SNAKE_HELP.format_markdown(uk),
                            };
                        }
                        _ => return PluginAction::Exit,
                    }
                    return PluginAction::Click;
                }
                return PluginAction::Continue;
            }
            SubMenuMode::Options { mut sel } => {
                let (back, act, _) = nav_menu_input(pressed, &mut sel, 3);
                self.menu = SubMenuMode::Options { sel };
                if back {
                    self.menu = SubMenuMode::Main { sel: 3 };
                    return PluginAction::Click;
                }
                if act {
                    match sel {
                        0 => {
                            self.wrap_mode = !self.wrap_mode;
                            self.reset_round();
                        }
                        1 => self.speed_preset = (self.speed_preset + 1) % 3,
                        _ => {
                            self.best_walls = 0;
                            self.best_wrap = 0;
                            self.record_score();
                            self.splash = Some((
                                tr(uk, "Best scores reset", "Рекорди скинуто").into(),
                                0.75,
                            ));
                        }
                    }
                    return PluginAction::Click;
                }
                return PluginAction::Continue;
            }
            SubMenuMode::None => {}
        }

        self.now_ms = self.now_ms.saturating_add((dt * 1000.0).round() as u64);

        if (pressed & (btn::START | btn::MENU)) != 0 {
            self.menu = SubMenuMode::Main { sel: 0 };
            return PluginAction::Click;
        }
        if (pressed & btn::X) != 0 && !self.game_over {
            self.wrap_mode = !self.wrap_mode;
            self.reset_round();
            return PluginAction::Click;
        }

        if self.game_over {
            if !self.over_popup.open {
                let stats = format!(
                    "{}: {}  •  {}: {}",
                    tr(uk, "Score", "Рахунок"),
                    self.score,
                    tr(uk, "Best", "Рекорд"),
                    self.best()
                );
                self.over_popup.open_result(
                    tr(uk, "Game Over", "Гру закінчено"),
                    &stats,
                    &[tr(uk, "New Game", "Нова гра"), tr(uk, "Exit", "Вихід")],
                );
            }
            match self.over_popup.handle_input(map_wasm_mask(pressed)) {
                PopupAction::Selected(0) => {
                    self.reset_round();
                    self.started = true;
                    return PluginAction::Click;
                }
                PopupAction::Selected(_) => return PluginAction::Exit,
                PopupAction::Moved => return PluginAction::Click,
                PopupAction::None | PopupAction::Cancelled => return PluginAction::Continue,
            }
        }

        let mut dir_pressed = false;
        if (pressed & btn::UP) != 0 {
            self.queue_turn(SnkDir::Up);
            dir_pressed = true;
        } else if (pressed & btn::DOWN) != 0 {
            self.queue_turn(SnkDir::Down);
            dir_pressed = true;
        } else if (pressed & btn::LEFT) != 0 {
            self.queue_turn(SnkDir::Left);
            dir_pressed = true;
        } else if (pressed & btn::RIGHT) != 0 {
            self.queue_turn(SnkDir::Right);
            dir_pressed = true;
        }
        if !self.started && (dir_pressed || (pressed & btn::A) != 0) {
            self.started = true;
            self.last_step_ms = self.now_ms;
        }

        let step_ms = self.step_interval_ms((held & btn::A) != 0);
        while self.started && self.now_ms.saturating_sub(self.last_step_ms) >= step_ms {
            self.last_step_ms += step_ms;
            self.tick_board();
            if self.game_over {
                break;
            }
        }

        PluginAction::Continue
    }

    fn render(&self, ui: &mut UiEngine, t: ThemeColors, header: &HeaderState<'_>, uk: bool) {
        match self.menu {
            SubMenuMode::Main { sel } => {
                let rows = [
                    PluginMenuRow::action(tr(uk, "Continue", "Продовжити")),
                    PluginMenuRow::action(tr(uk, "New Game", "Нова гра")),
                    PluginMenuRow::action(tr(uk, "Save Game", "Зберегти гру")),
                    PluginMenuRow::submenu(tr(uk, "Options", "Налаштування")),
                    PluginMenuRow::submenu(tr(uk, "Help", "Довідка")),
                    PluginMenuRow::action(tr(uk, "Exit", "Вихід")),
                ];
                render_native_plugin_menu(ui, t, header, tr(uk, "Snake", "Змійка"), &rows, sel);
                return;
            }
            SubMenuMode::Options { sel } => {
                let wall_lbl = if self.wrap_mode {
                    tr(uk, "Wrap", "Без стін")
                } else {
                    tr(uk, "Walls", "Стіни")
                };
                let spd_lbl = match self.speed_preset {
                    0 => tr(uk, "Chill", "Повільно"),
                    1 => tr(uk, "Normal", "Нормально"),
                    _ => tr(uk, "Fast", "Швидко"),
                };
                let rows = [
                    PluginMenuRow::option(tr(uk, "Wall Mode", "Режим стін"), wall_lbl),
                    PluginMenuRow::option(tr(uk, "Speed", "Швидкість"), spd_lbl),
                    PluginMenuRow::option(
                        tr(uk, "Reset Best Score", "Скинути рекорд"),
                        &self.best().to_string(),
                    ),
                ];
                render_native_plugin_menu(
                    ui,
                    t,
                    header,
                    tr(uk, "Options", "Налаштування"),
                    &rows,
                    sel,
                );
                let _ = &self.splash;
                return;
            }
            SubMenuMode::None => {}
        }

        ui.plugin_begin(t, t.bg_rgb, Some(header));
        let st = to_sdk_theme(t);

        let left_stat = format!(
            "{}: {}  •  {}: {}",
            tr(uk, "Score", "Рахунок"),
            self.score,
            tr(uk, "Best", "Рекорд"),
            self.best()
        );
        let mode_lbl = if self.wrap_mode {
            tr(uk, "Wrap", "Без стін")
        } else {
            tr(uk, "Walls", "Стіни")
        };
        let right_stat = format!("{mode_lbl}  •  {} {}", tr(uk, "Spd", "Шв"), self.speed_level());
        {
            let mut c = WasmUiCanvas(ui, t);
            draw_status_strip(&mut c, st, &left_stat, &right_stat);
        }

        ui.plugin_stroke_rect(
            SNK_BX,
            SNK_BY,
            SNK_OUTER_W,
            SNK_OUTER_H,
            10.0,
            if self.wrap_mode { 2.5 } else { 5.0 },
            if self.wrap_mode { t.fg1_rgb } else { t.fg_rgb },
        );
        if !self.wrap_mode {
            ui.plugin_stroke_rect(
                SNK_BX + 6.0,
                SNK_BY + 6.0,
                SNK_OUTER_W - 12.0,
                SNK_OUTER_H - 12.0,
                6.0,
                2.0,
                t.fg1_rgb,
            );
        }

        let gx0 = SNK_BX + SNK_PAD;
        let gy0 = SNK_BY + SNK_PAD;

        for gy in (1..SNK_H).step_by(2) {
            for gx in (1..SNK_W).step_by(2) {
                let px = gx0 + gx as f32 * SNK_CELL;
                let py = gy0 + gy as f32 * SNK_CELL;
                ui.plugin_fill_rect(px - 1.5, py - 1.5, 3.0, 3.0, 0.0, t.fg1_rgb);
            }
        }

        // Apple with stem & highlight
        let fx = gx0 + (self.food.0 as f32 + 0.5) * SNK_CELL;
        let fy = gy0 + (self.food.1 as f32 + 0.5) * SNK_CELL;
        ui.plugin_fill_circle(fx, fy + 1.0, 11.0, t.fg_rgb);
        ui.plugin_fill_circle(fx - 3.5, fy - 2.5, 3.0, t.bg_rgb);
        ui.plugin_fill_rect(fx - 1.5, fy - 14.0, 4.0, 5.0, 1.5, t.fg2_rgb);

        if let Some(((bx, by), exp)) = self.bonus {
            let cx = gx0 + (bx as f32 + 0.5) * SNK_CELL;
            let cy = gy0 + (by as f32 + 0.5) * SNK_CELL;
            let blink = exp.saturating_sub(self.now_ms) > 1_800 || ((self.now_ms / 120) % 2 == 0);
            if blink {
                ui.plugin_stroke_rect(cx - 12.0, cy - 12.0, 24.0, 24.0, 7.0, 3.5, t.fg_rgb);
                ui.plugin_fill_circle(cx, cy, 6.5, t.fg2_rgb);
            }
        }

        let len = self.body.len();
        for (idx, &(sx, sy)) in self.body.iter().enumerate().rev() {
            let x = gx0 + sx as f32 * SNK_CELL;
            let y = gy0 + sy as f32 * SNK_CELL;
            if idx == 0 {
                ui.plugin_fill_rect(x + 2.0, y + 2.0, SNK_CELL - 4.0, SNK_CELL - 4.0, 8.0, t.fg_rgb);
                let (e1, e2) = match self.dir {
                    SnkDir::Right => ((x + 20.0, y + 10.0), (x + 20.0, y + 21.0)),
                    SnkDir::Left => ((x + 11.0, y + 10.0), (x + 11.0, y + 21.0)),
                    SnkDir::Up => ((x + 10.0, y + 11.0), (x + 21.0, y + 11.0)),
                    SnkDir::Down => ((x + 10.0, y + 20.0), (x + 21.0, y + 20.0)),
                };
                ui.plugin_fill_circle(e1.0, e1.1, 2.8, t.bg_rgb);
                ui.plugin_fill_circle(e2.0, e2.1, 2.8, t.bg_rgb);
            } else {
                let pad = if idx + 1 == len { 5.5 } else { 3.5 };
                let shade = if idx % 2 == 0 { t.fg_rgb } else { t.fg2_rgb };
                ui.plugin_fill_rect(
                    x + pad,
                    y + pad,
                    SNK_CELL - pad * 2.0,
                    SNK_CELL - pad * 2.0,
                    6.0,
                    shade,
                );
            }
        }

        if self.over_popup.open {
            let mut c = WasmUiCanvas(ui, t);
            self.over_popup.draw(&mut c, st);
        } else if !self.started {
            let mut c = WasmUiCanvas(ui, t);
            draw_toast_popup(
                &mut c,
                st,
                tr(uk, "Press A to Start", "Натисніть A для старту"),
                "",
                ToastPosition::CenterPlayfield,
            );
        }

        let _ = &self.splash;
    }
}

/* ============================================================================
 * 3. 2048 — 1:1 with `plugins/uipod-2048/src/lib.rs` (`B` = Undo!)
 * ========================================================================== */
pub struct Plugin2048 {
    grid: [[u32; 4]; 4],
    prev_grid: Option<([[u32; 4]; 4], u32)>,
    score: u32,
    best: u32,
    allow_undo: bool,
    game_over: bool,
    rng: Rng64,
    menu: SubMenuMode,
    over_popup: NativeConfirmPopup,
    splash: Option<(String, f32)>,
}

impl Plugin2048 {
    fn new() -> Self {
        let mut g = Self {
            grid: [[0; 4]; 4],
            prev_grid: None,
            score: 0,
            best: 0,
            allow_undo: true,
            game_over: false,
            rng: Rng64::new(0x2048_CAFE_D1B5_4A32),
            menu: SubMenuMode::None,
            over_popup: NativeConfirmPopup::default(),
            splash: None,
        };
        g.reset();
        g
    }

    fn reset(&mut self) {
        self.grid = [[0; 4]; 4];
        self.prev_grid = None;
        self.score = 0;
        self.game_over = false;
        self.over_popup.close();
        self.spawn();
        self.spawn();
    }

    fn spawn(&mut self) {
        let mut empty = Vec::new();
        for r in 0..4 {
            for c in 0..4 {
                if self.grid[r][c] == 0 {
                    empty.push((r, c));
                }
            }
        }
        if !empty.is_empty() {
            let (r, c) = empty[self.rng.range(empty.len())];
            self.grid[r][c] = if self.rng.range(10) == 0 { 4 } else { 2 };
        }
    }

    fn can_move(&self) -> bool {
        for r in 0..4 {
            for c in 0..4 {
                let v = self.grid[r][c];
                if v == 0 {
                    return true;
                }
                if c + 1 < 4 && self.grid[r][c + 1] == v {
                    return true;
                }
                if r + 1 < 4 && self.grid[r + 1][c] == v {
                    return true;
                }
            }
        }
        false
    }

    fn slide_line(line: [u32; 4]) -> ([u32; 4], u32, bool) {
        let vals: Vec<u32> = line.into_iter().filter(|&v| v != 0).collect();
        let mut out = [0u32; 4];
        let mut gained = 0u32;
        let mut dst = 0;
        let mut i = 0;
        while i < vals.len() {
            if i + 1 < vals.len() && vals[i] == vals[i + 1] {
                let m = vals[i] * 2;
                out[dst] = m;
                gained += m;
                i += 2;
            } else {
                out[dst] = vals[i];
                i += 1;
            }
            dst += 1;
        }
        (out, gained, out != line)
    }

    fn apply_move(&mut self, dir: u8) -> bool {
        let snapshot = (self.grid, self.score);
        let mut moved = false;
        for i in 0..4 {
            let line = match dir {
                0 => self.grid[i],
                1 => [
                    self.grid[i][3],
                    self.grid[i][2],
                    self.grid[i][1],
                    self.grid[i][0],
                ],
                2 => [
                    self.grid[0][i],
                    self.grid[1][i],
                    self.grid[2][i],
                    self.grid[3][i],
                ],
                _ => [
                    self.grid[3][i],
                    self.grid[2][i],
                    self.grid[1][i],
                    self.grid[0][i],
                ],
            };
            let (out, gained, ch) = Self::slide_line(line);
            if ch {
                moved = true;
                self.score += gained;
                self.best = self.best.max(self.score);
                match dir {
                    0 => self.grid[i] = out,
                    1 => {
                        for c in 0..4 {
                            self.grid[i][3 - c] = out[c];
                        }
                    }
                    2 => {
                        for r in 0..4 {
                            self.grid[r][i] = out[r];
                        }
                    }
                    _ => {
                        for r in 0..4 {
                            self.grid[3 - r][i] = out[r];
                        }
                    }
                }
            }
        }
        if moved {
            if self.allow_undo {
                self.prev_grid = Some(snapshot);
            }
            self.spawn();
            self.game_over = !self.can_move();
        }
        moved
    }

    fn undo(&mut self) -> bool {
        if !self.allow_undo {
            return false;
        }
        if let Some((pg, ps)) = self.prev_grid.take() {
            self.grid = pg;
            self.score = ps;
            self.game_over = !self.can_move();
            true
        } else {
            false
        }
    }

    fn update(&mut self, dt: f32, pressed: u32, uk: bool) -> PluginAction {
        if let Some((_, ref mut rem)) = self.splash {
            *rem -= dt;
            if *rem <= 0.0 {
                self.splash = None;
            }
        }

        match self.menu {
            SubMenuMode::Main { mut sel } => {
                let (back, act, _) = nav_menu_input(pressed, &mut sel, 6);
                self.menu = SubMenuMode::Main { sel };
                if back || (pressed & btn::START) != 0 {
                    self.menu = SubMenuMode::None;
                    return PluginAction::Click;
                }
                if act && (pressed & btn::A) != 0 {
                    match sel {
                        0 => self.menu = SubMenuMode::None,
                        1 => {
                            self.reset();
                            self.menu = SubMenuMode::None;
                        }
                        2 => {
                            self.splash = Some((tr(uk, "Game saved", "Гру збережено").into(), 0.75));
                            self.menu = SubMenuMode::None;
                        }
                        3 => self.menu = SubMenuMode::Options { sel: 0 },
                        4 => {
                            return PluginAction::OpenHelp {
                                title: WASM_2048_HELP.header_title(uk),
                                body: WASM_2048_HELP.format_markdown(uk),
                            };
                        }
                        _ => return PluginAction::Exit,
                    }
                    return PluginAction::Click;
                }
                return PluginAction::Continue;
            }
            SubMenuMode::Options { mut sel } => {
                let (back, act, _) = nav_menu_input(pressed, &mut sel, 2);
                self.menu = SubMenuMode::Options { sel };
                if back {
                    self.menu = SubMenuMode::Main { sel: 3 };
                    return PluginAction::Click;
                }
                if act {
                    match sel {
                        0 => {
                            self.allow_undo = !self.allow_undo;
                            if !self.allow_undo {
                                self.prev_grid = None;
                            }
                        }
                        _ => {
                            self.best = self.score;
                            self.splash =
                                Some((tr(uk, "Best score reset", "Рекорд скинуто").into(), 0.75));
                        }
                    }
                    return PluginAction::Click;
                }
                return PluginAction::Continue;
            }
            SubMenuMode::None => {}
        }

        if (pressed & (btn::START | btn::MENU)) != 0 {
            self.menu = SubMenuMode::Main { sel: 0 };
            return PluginAction::Click;
        }

        if self.game_over {
            if !self.over_popup.open {
                let stats = format!(
                    "{}: {}  •  {}: {}",
                    tr(uk, "Score", "Рахунок"),
                    self.score,
                    tr(uk, "Best", "Рекорд"),
                    self.best
                );
                if self.allow_undo && self.prev_grid.is_some() {
                    self.over_popup.open_result(
                        tr(uk, "Game Over", "Гру закінчено"),
                        &stats,
                        &[
                            tr(uk, "New Game", "Нова гра"),
                            tr(uk, "Undo", "Скасувати"),
                            tr(uk, "Exit", "Вихід"),
                        ],
                    );
                } else {
                    self.over_popup.open_result(
                        tr(uk, "Game Over", "Гру закінчено"),
                        &stats,
                        &[tr(uk, "New Game", "Нова гра"), tr(uk, "Exit", "Вихід")],
                    );
                }
            }
            let has_undo_btn = self.over_popup.buttons.len() == 3;
            match self.over_popup.handle_input(map_wasm_mask(pressed)) {
                PopupAction::Selected(0) => {
                    self.reset();
                    return PluginAction::Click;
                }
                PopupAction::Selected(1) if has_undo_btn => {
                    self.over_popup.close();
                    let _ = self.undo();
                    return PluginAction::Click;
                }
                PopupAction::Selected(_) => return PluginAction::Exit,
                PopupAction::Moved => return PluginAction::Click,
                PopupAction::Cancelled => {
                    if self.undo() {
                        self.over_popup.close();
                        return PluginAction::Click;
                    }
                    return PluginAction::Continue;
                }
                PopupAction::None => return PluginAction::Continue,
            }
        }

        if (pressed & btn::B) != 0 {
            if self.undo() {
                return PluginAction::Click;
            }
            return PluginAction::Continue;
        }
        if (pressed & btn::LEFT) != 0 {
            self.apply_move(0);
        } else if (pressed & btn::RIGHT) != 0 {
            self.apply_move(1);
        } else if (pressed & btn::UP) != 0 {
            self.apply_move(2);
        } else if (pressed & btn::DOWN) != 0 {
            self.apply_move(3);
        }
        PluginAction::Continue
    }

    fn render(&self, ui: &mut UiEngine, t: ThemeColors, header: &HeaderState<'_>, uk: bool) {
        match self.menu {
            SubMenuMode::Main { sel } => {
                let rows = [
                    PluginMenuRow::action(tr(uk, "Continue", "Продовжити")),
                    PluginMenuRow::action(tr(uk, "New Game", "Нова гра")),
                    PluginMenuRow::action(tr(uk, "Save Game", "Зберегти гру")),
                    PluginMenuRow::submenu(tr(uk, "Options", "Налаштування")),
                    PluginMenuRow::submenu(tr(uk, "Help", "Довідка")),
                    PluginMenuRow::action(tr(uk, "Exit", "Вихід")),
                ];
                render_native_plugin_menu(ui, t, header, "2048", &rows, sel);
                return;
            }
            SubMenuMode::Options { sel } => {
                let undo_lbl = if self.allow_undo {
                    tr(uk, "On", "Увімк")
                } else {
                    tr(uk, "Off", "Вимк")
                };
                let rows = [
                    PluginMenuRow::option(
                        tr(uk, "Undo Move", "Скасування ходу"),
                        undo_lbl,
                    ),
                    PluginMenuRow::option(
                        tr(uk, "Reset Best Score", "Скинути рекорд"),
                        &self.best.to_string(),
                    ),
                ];
                render_native_plugin_menu(
                    ui,
                    t,
                    header,
                    tr(uk, "Options", "Налаштування"),
                    &rows,
                    sel,
                );
                let _ = &self.splash;
                return;
            }
            SubMenuMode::None => {}
        }

        ui.plugin_begin(t, t.bg_rgb, Some(header));
        let st = to_sdk_theme(t);
        let left_stat = format!("{}: {}", tr(uk, "Score", "Рахунок"), self.score);
        let right_stat = format!("{}: {}", tr(uk, "Best", "Рекорд"), self.best);
        {
            let mut c = WasmUiCanvas(ui, t);
            draw_status_strip(&mut c, st, &left_stat, &right_stat);
        }

        let board_size = 560.0f32;
        let board_x = (1024.0 - board_size) * 0.5; // 232.0 (centered!)
        let board_y = 184.0f32;
        ui.plugin_stroke_rect(board_x, board_y, board_size, board_size, 12.0, 4.0, t.fg1_rgb);

        let gap = 14.0f32;
        let cell = (board_size - gap * 5.0) / 4.0;
        for r in 0..4 {
            for c in 0..4 {
                let x = board_x + gap + (c as f32) * (cell + gap);
                let y = board_y + gap + (r as f32) * (cell + gap);
                let val = self.grid[r][c];
                if val == 0 {
                    ui.plugin_stroke_rect(x, y, cell, cell, 8.0, 3.0, t.fg1_rgb);
                } else {
                    let (fill_c, txt_c) = match val {
                        2 | 4 => (t.fg1_rgb, t.fg_rgb),
                        8 | 16 | 32 => (t.fg2_rgb, t.bg_rgb),
                        _ => (t.fg_rgb, t.bg_rgb),
                    };
                    ui.plugin_fill_rect(x, y, cell, cell, 8.0, fill_c);
                    if val >= 512 {
                        ui.plugin_stroke_rect(
                            x + 6.0,
                            y + 6.0,
                            cell - 12.0,
                            cell - 12.0,
                            5.0,
                            3.0,
                            t.fg1_rgb,
                        );
                    }
                    let fsz = if val >= 1024 {
                        36.0
                    } else if val >= 128 {
                        42.0
                    } else {
                        48.0
                    };
                    ui.plugin_draw_text(
                        x + cell * 0.5,
                        y + cell * 0.5,
                        &val.to_string(),
                        fsz,
                        3,
                        1,
                        txt_c,
                    );
                }
            }
        }

        if self.over_popup.open {
            let mut c = WasmUiCanvas(ui, t);
            self.over_popup.draw(&mut c, st);
        }

        let _ = &self.splash;
    }
}

/* ============================================================================
 * 4. BRICK BREAKER — 1:1 with `plugins/brick-breaker/src/lib.rs`
 * ========================================================================== */
const BRK_COLS: usize = 11;
const BRK_ROWS: usize = 7;
const BRK_AX: f32 = 32.0;
const BRK_AY: f32 = 178.0;
const BRK_AW: f32 = 1024.0 - 64.0;
const BRK_AH: f32 = 768.0 - BRK_AY - 24.0;

pub struct BrickBreakerPlugin {
    bricks: [[u8; BRK_COLS]; BRK_ROWS],
    paddle_x: f32,
    paddle_w: f32,
    ball_x: f32,
    ball_y: f32,
    ball_vx: f32,
    ball_vy: f32,
    ball_stuck: bool,
    lives: u8,
    level: u32,
    score: u32,
    high_score: u32,
    game_over: bool,
    fast_ball: bool,
    wide_paddle: bool,
    step_accum: f32,
    menu: SubMenuMode,
    over_popup: NativeConfirmPopup,
    splash: Option<(String, f32)>,
}

impl BrickBreakerPlugin {
    fn new() -> Self {
        let mut g = Self {
            bricks: [[0; BRK_COLS]; BRK_ROWS],
            paddle_x: 0.0,
            paddle_w: 152.0,
            ball_x: 0.0,
            ball_y: 0.0,
            ball_vx: 5.5,
            ball_vy: -7.8,
            ball_stuck: true,
            lives: 3,
            level: 1,
            score: 0,
            high_score: 0,
            game_over: false,
            fast_ball: false,
            wide_paddle: false,
            step_accum: 0.0,
            menu: SubMenuMode::None,
            over_popup: NativeConfirmPopup::default(),
            splash: None,
        };
        g.new_game();
        g
    }

    fn base_paddle_w(&self) -> f32 {
        let base = if self.wide_paddle { 196.0f32 } else { 152.0f32 };
        (base - ((self.level.saturating_sub(1)) as f32) * 8.0).max(96.0)
    }

    fn ball_mult(&self) -> f32 {
        if self.fast_ball { 1.28 } else { 1.0 }
    }

    fn new_game(&mut self) {
        self.lives = 3;
        self.level = 1;
        self.score = 0;
        self.game_over = false;
        self.over_popup.close();
        self.populate_level();
        self.reset_ball();
    }

    fn populate_level(&mut self) {
        let pat = (self.level - 1) % 3;
        for r in 0..BRK_ROWS {
            for c in 0..BRK_COLS {
                let hp = match pat {
                    0 => match r {
                        0 => 3,
                        1 | 2 => 2,
                        _ => 1,
                    },
                    1 => {
                        if (r + c) % 2 == 0 {
                            if r < 2 { 3 } else { 2 }
                        } else if r < 4 {
                            1
                        } else {
                            0
                        }
                    }
                    _ => {
                        let d = (c as i32 - 5).unsigned_abs() as usize;
                        if r + d <= 6 {
                            if r < 2 { 3 } else { 2 }
                        } else {
                            1
                        }
                    }
                };
                self.bricks[r][c] = hp;
            }
        }
    }

    fn reset_ball(&mut self) {
        self.paddle_w = self.base_paddle_w();
        self.paddle_x = BRK_AX + (BRK_AW - self.paddle_w) * 0.5;
        self.ball_stuck = true;
        self.ball_x = self.paddle_x + self.paddle_w * 0.5;
        self.ball_y = BRK_AY + BRK_AH - 38.0;
        let spd = (8.6 + (self.level as f32) * 0.65).min(13.5) * self.ball_mult();
        self.ball_vx = spd * 0.58;
        self.ball_vy = -spd * 0.81;
    }

    fn apply_opts(&mut self) {
        self.paddle_w = self.base_paddle_w();
        self.paddle_x = self
            .paddle_x
            .clamp(BRK_AX + 8.0, BRK_AX + BRK_AW - self.paddle_w - 8.0);
        if self.ball_stuck {
            self.ball_x = self.paddle_x + self.paddle_w * 0.5;
        }
    }

    fn step_60hz(&mut self, held: u32) {
        if self.game_over {
            return;
        }
        let move_spd = if (held & btn::B) != 0 { 16.5f32 } else { 12.5f32 };
        if (held & (btn::LEFT | btn::L1)) != 0 {
            self.paddle_x -= move_spd;
        }
        if (held & (btn::RIGHT | btn::R1)) != 0 {
            self.paddle_x += move_spd;
        }
        self.paddle_x = self
            .paddle_x
            .clamp(BRK_AX + 8.0, BRK_AX + BRK_AW - self.paddle_w - 8.0);

        let ball_r = 9.0f32;
        let paddle_y = BRK_AY + BRK_AH - 26.0;
        if self.ball_stuck {
            self.ball_x = self.paddle_x + self.paddle_w * 0.5;
            self.ball_y = paddle_y - ball_r - 2.0;
            return;
        }

        self.ball_x += self.ball_vx;
        self.ball_y += self.ball_vy;

        if self.ball_x - ball_r < BRK_AX + 4.0 {
            self.ball_x = BRK_AX + 4.0 + ball_r;
            self.ball_vx = self.ball_vx.abs();
        } else if self.ball_x + ball_r > BRK_AX + BRK_AW - 4.0 {
            self.ball_x = BRK_AX + BRK_AW - 4.0 - ball_r;
            self.ball_vx = -self.ball_vx.abs();
        }
        if self.ball_y - ball_r < BRK_AY + 4.0 {
            self.ball_y = BRK_AY + 4.0 + ball_r;
            self.ball_vy = self.ball_vy.abs();
        }

        if self.ball_vy > 0.0
            && self.ball_y + ball_r >= paddle_y
            && self.ball_y - ball_r <= paddle_y + 16.0
            && self.ball_x >= self.paddle_x - ball_r * 0.6
            && self.ball_x <= self.paddle_x + self.paddle_w + ball_r * 0.6
        {
            let rel = ((self.ball_x - (self.paddle_x + self.paddle_w * 0.5))
                / (self.paddle_w * 0.5))
                .clamp(-1.0, 1.0);
            let min_spd = 8.6 * self.ball_mult();
            let spd = (self.ball_vx * self.ball_vx + self.ball_vy * self.ball_vy)
                .sqrt()
                .clamp(min_spd, 15.8);
            self.ball_vx = rel * spd * 0.78;
            let vy_sq = (spd * spd - self.ball_vx * self.ball_vx).max(16.0);
            self.ball_vy = -vy_sq.sqrt();
            self.ball_y = paddle_y - ball_r - 1.0;
        }

        let pad_x = 18.0f32;
        let pad_top = 22.0f32;
        let gap = 8.0f32;
        let bw = (BRK_AW - pad_x * 2.0 - gap * ((BRK_COLS - 1) as f32)) / (BRK_COLS as f32);
        let bh = 28.0f32;
        'outer: for r in 0..BRK_ROWS {
            for c in 0..BRK_COLS {
                let hp = self.bricks[r][c];
                if hp == 0 {
                    continue;
                }
                let bx = BRK_AX + pad_x + (c as f32) * (bw + gap);
                let by = BRK_AY + pad_top + (r as f32) * (bh + gap);
                if self.ball_x + ball_r >= bx
                    && self.ball_x - ball_r <= bx + bw
                    && self.ball_y + ball_r >= by
                    && self.ball_y - ball_r <= by + bh
                {
                    self.bricks[r][c] = hp - 1;
                    self.score += if self.bricks[r][c] == 0 { 25 } else { 10 };
                    self.high_score = self.high_score.max(self.score);
                    let ol = (self.ball_x + ball_r) - bx;
                    let or_ = (bx + bw) - (self.ball_x - ball_r);
                    let ot = (self.ball_y + ball_r) - by;
                    let ob = (by + bh) - (self.ball_y - ball_r);
                    if ol.min(or_) < ot.min(ob) {
                        self.ball_vx = -self.ball_vx;
                    } else {
                        self.ball_vy = -self.ball_vy;
                    }
                    break 'outer;
                }
            }
        }

        let rem: usize = self
            .bricks
            .iter()
            .flat_map(|r| r.iter())
            .filter(|&&v| v > 0)
            .count();
        if rem == 0 {
            self.level += 1;
            self.populate_level();
            self.reset_ball();
        } else if self.ball_y - ball_r > BRK_AY + BRK_AH {
            if self.lives > 1 {
                self.lives -= 1;
                self.reset_ball();
            } else {
                self.lives = 0;
                self.game_over = true;
            }
        }
    }

    fn update(&mut self, dt: f32, pressed: u32, held: u32, uk: bool) -> PluginAction {
        if let Some((_, ref mut rem)) = self.splash {
            *rem -= dt;
            if *rem <= 0.0 {
                self.splash = None;
            }
        }

        match self.menu {
            SubMenuMode::Main { mut sel } => {
                let (back, act, _) = nav_menu_input(pressed, &mut sel, 6);
                self.menu = SubMenuMode::Main { sel };
                if back || (pressed & btn::START) != 0 {
                    self.menu = SubMenuMode::None;
                    return PluginAction::Click;
                }
                if act && (pressed & btn::A) != 0 {
                    match sel {
                        0 => self.menu = SubMenuMode::None,
                        1 => {
                            self.new_game();
                            self.menu = SubMenuMode::None;
                        }
                        2 => {
                            self.splash = Some((tr(uk, "Game saved", "Гру збережено").into(), 0.75));
                            self.menu = SubMenuMode::None;
                        }
                        3 => self.menu = SubMenuMode::Options { sel: 0 },
                        4 => {
                            return PluginAction::OpenHelp {
                                title: WASM_BRICK_HELP.header_title(uk),
                                body: WASM_BRICK_HELP.format_markdown(uk),
                            };
                        }
                        _ => return PluginAction::Exit,
                    }
                    return PluginAction::Click;
                }
                return PluginAction::Continue;
            }
            SubMenuMode::Options { mut sel } => {
                let (back, act, _) = nav_menu_input(pressed, &mut sel, 3);
                self.menu = SubMenuMode::Options { sel };
                if back {
                    self.menu = SubMenuMode::Main { sel: 3 };
                    return PluginAction::Click;
                }
                if act {
                    match sel {
                        0 => {
                            self.fast_ball = !self.fast_ball;
                            self.apply_opts();
                        }
                        1 => {
                            self.wide_paddle = !self.wide_paddle;
                            self.apply_opts();
                        }
                        _ => {
                            self.high_score = self.score;
                            self.splash =
                                Some((tr(uk, "Best score reset", "Рекорд скинуто").into(), 0.75));
                        }
                    }
                    return PluginAction::Click;
                }
                return PluginAction::Continue;
            }
            SubMenuMode::None => {}
        }

        if (pressed & (btn::START | btn::MENU)) != 0 {
            self.menu = SubMenuMode::Main { sel: 0 };
            return PluginAction::Click;
        }

        if self.game_over {
            if !self.over_popup.open {
                let stats = format!(
                    "{}: {}  •  {}: {}  •  {} {}",
                    tr(uk, "Score", "Рахунок"),
                    self.score,
                    tr(uk, "Best", "Рекорд"),
                    self.high_score,
                    tr(uk, "Lv", "Рів"),
                    self.level
                );
                self.over_popup.open_result(
                    tr(uk, "Game Over", "Гру закінчено"),
                    &stats,
                    &[tr(uk, "New Game", "Нова гра"), tr(uk, "Exit", "Вихід")],
                );
            }
            match self.over_popup.handle_input(map_wasm_mask(pressed)) {
                PopupAction::Selected(0) => {
                    self.new_game();
                    return PluginAction::Click;
                }
                PopupAction::Selected(_) => return PluginAction::Exit,
                PopupAction::Moved => return PluginAction::Click,
                PopupAction::None | PopupAction::Cancelled => return PluginAction::Continue,
            }
        }

        if (pressed & btn::A) != 0 && self.ball_stuck {
            self.ball_stuck = false;
        }

        self.step_accum += dt;
        while self.step_accum >= 1.0 / 60.0 {
            self.step_accum -= 1.0 / 60.0;
            self.step_60hz(held);
        }
        PluginAction::Continue
    }

    fn render(&self, ui: &mut UiEngine, t: ThemeColors, header: &HeaderState<'_>, uk: bool) {
        match self.menu {
            SubMenuMode::Main { sel } => {
                let rows = [
                    PluginMenuRow::action(tr(uk, "Continue", "Продовжити")),
                    PluginMenuRow::action(tr(uk, "New Game", "Нова гра")),
                    PluginMenuRow::action(tr(uk, "Save Game", "Зберегти гру")),
                    PluginMenuRow::submenu(tr(uk, "Options", "Налаштування")),
                    PluginMenuRow::submenu(tr(uk, "Help", "Довідка")),
                    PluginMenuRow::action(tr(uk, "Exit", "Вихід")),
                ];
                render_native_plugin_menu(
                    ui,
                    t,
                    header,
                    tr(uk, "Brick Breaker", "Цеглинки"),
                    &rows,
                    sel,
                );
                return;
            }
            SubMenuMode::Options { sel } => {
                let spd_val = if self.fast_ball {
                    tr(uk, "Fast", "Швидка")
                } else {
                    tr(uk, "Normal", "Звичайна")
                };
                let pad_val = if self.wide_paddle {
                    tr(uk, "Wide", "Широка")
                } else {
                    tr(uk, "Normal", "Звичайна")
                };
                let rows = [
                    PluginMenuRow::option(tr(uk, "Ball Speed", "Швидкість м'яча"), spd_val),
                    PluginMenuRow::option(tr(uk, "Paddle Size", "Розмір платформи"), pad_val),
                    PluginMenuRow::option(
                        tr(uk, "Reset Best Score", "Скинути рекорд"),
                        &self.high_score.to_string(),
                    ),
                ];
                render_native_plugin_menu(
                    ui,
                    t,
                    header,
                    tr(uk, "Options", "Налаштування"),
                    &rows,
                    sel,
                );
                let _ = &self.splash;
                return;
            }
            SubMenuMode::None => {}
        }

        ui.plugin_begin(t, t.bg_rgb, Some(header));
        let st = to_sdk_theme(t);

        let score_lbl = format!(
            "{}: {}   {}: {}   {}: {}",
            tr(uk, "Score", "Рахунок"),
            self.score,
            tr(uk, "Best", "Рекорд"),
            self.high_score,
            tr(uk, "Lv", "Рів"),
            self.level
        );
        {
            let mut c = WasmUiCanvas(ui, t);
            draw_status_strip(&mut c, st, &score_lbl, "");
        }

        let hud_y = 148.0;
        for i in 0..3u8 {
            let cx = BRK_AX + BRK_AW - 12.0 - (i as f32) * 28.0;
            if i < self.lives {
                ui.plugin_fill_circle(cx, hud_y, 9.0, t.fg_rgb);
            } else {
                ui.plugin_stroke_rect(cx - 9.0, hud_y - 9.0, 18.0, 18.0, 9.0, 3.0, t.fg1_rgb);
            }
        }

        ui.plugin_stroke_rect(BRK_AX, BRK_AY, BRK_AW, BRK_AH, 8.0, 4.0, t.fg1_rgb);

        let pad_x = 18.0f32;
        let pad_top = 22.0f32;
        let gap = 8.0f32;
        let bw = (BRK_AW - pad_x * 2.0 - gap * ((BRK_COLS - 1) as f32)) / (BRK_COLS as f32);
        let bh = 28.0f32;
        for r in 0..BRK_ROWS {
            for c in 0..BRK_COLS {
                let hp = self.bricks[r][c];
                if hp == 0 {
                    continue;
                }
                let bx = BRK_AX + pad_x + (c as f32) * (bw + gap);
                let by = BRK_AY + pad_top + (r as f32) * (bh + gap);
                let col = match hp {
                    3 => t.fg_rgb,
                    2 => t.fg2_rgb,
                    _ => t.fg1_rgb,
                };
                ui.plugin_fill_rect(bx, by, bw, bh, 5.0, col);
            }
        }

        let paddle_y = BRK_AY + BRK_AH - 26.0;
        ui.plugin_fill_rect(self.paddle_x, paddle_y, self.paddle_w, 16.0, 8.0, t.fg_rgb);
        ui.plugin_fill_circle(self.ball_x, self.ball_y, 9.0, t.fg2_rgb);

        if self.over_popup.open {
            let mut c = WasmUiCanvas(ui, t);
            self.over_popup.draw(&mut c, st);
        } else if self.ball_stuck {
            let mut c = WasmUiCanvas(ui, t);
            draw_toast_popup(
                &mut c,
                st,
                tr(uk, "Press A to Launch", "Натисніть A для запуску"),
                "",
                ToastPosition::CenterPlayfield,
            );
        }

        let _ = &self.splash;
    }
}

/* ============================================================================
 * 5. STOPWATCH & TIMER — 1:1 with `plugins/stopwatch/src/lib.rs`
 * ========================================================================== */
fn format_clock_ms(ms: u64, show_centis: bool) -> String {
    let total_sec = ms / 1000;
    let mins = total_sec / 60;
    let secs = total_sec % 60;
    let centis = (ms % 1000) / 10;
    if mins >= 60 {
        let hrs = mins / 60;
        let rem_m = mins % 60;
        if show_centis {
            format!("{hrs:02}:{rem_m:02}:{secs:02}.{centis:02}")
        } else {
            format!("{hrs:02}:{rem_m:02}:{secs:02}")
        }
    } else if show_centis {
        format!("{mins:02}:{secs:02}.{centis:02}")
    } else {
        format!("{mins:02}:{secs:02}")
    }
}

const WASM_STOPWATCH_HELP: PluginHelpContent = PluginHelpContent {
    title_en: "Stopwatch — Help",
    title_uk: "Секундомір — Довідка",
    controls: &[
        HelpControl {
            key_en: "{A}",
            key_uk: "{A}",
            action_en: "Start / Pause clock",
            action_uk: "Старт / Пауза відліку",
        },
        HelpControl {
            key_en: "{X} / {Y}",
            key_uk: "{X} / {Y}",
            action_en: "Record Lap or Reset",
            action_uk: "Записати коло або скинути",
        },
        HelpControl {
            key_en: "{L1} / {R1} / {SELECT}",
            key_uk: "{L1} / {R1} / {SELECT}",
            action_en: "Switch Stopwatch / Timer",
            action_uk: "Секундомір / Таймер",
        },
        HelpControl {
            key_en: "{UP} / {DOWN}",
            key_uk: "{UP} / {DOWN}",
            action_en: "Scroll laps / ±1 min Timer",
            action_uk: "Прокрутка кіл / ±1 хв",
        },
        HelpControl {
            key_en: "{START} / {MENU}",
            key_uk: "{START} / {MENU}",
            action_en: "Open menu & Help",
            action_uk: "Відкрити меню та довідку",
        },
        HelpControl {
            key_en: "{B}",
            key_uk: "{B}",
            action_en: "Exit",
            action_uk: "Вихід",
        },
    ],
    rules_en: &[
        "Stopwatch records split and cumulative lap times at 1/100s precision.",
        "Timer counts down from 1 to 180 minutes and alerts when time is up.",
    ],
    rules_uk: &[
        "Секундомір фіксує проміжні та загальні кола з точністю до 0.01 с.",
        "Таймер веде зворотний відлік від 1 до 180 хвилин із сповіщенням.",
    ],
};

pub struct StopwatchApp {
    timer_mode: bool,
    sw_running: bool,
    sw_ms: u64,
    laps: Vec<(u64, u64)>, // (split_ms, total_ms)
    lap_scroll: usize,
    tm_running: bool,
    tm_preset_sec: u64,
    tm_rem_ms: u64,
    tm_finished: bool,
    menu_sel: Option<usize>,
    done_popup: NativeConfirmPopup,
}

impl StopwatchApp {
    fn new() -> Self {
        Self {
            timer_mode: false,
            sw_running: false,
            sw_ms: 0,
            laps: Vec::new(),
            lap_scroll: 0,
            tm_running: false,
            tm_preset_sec: 5 * 60,
            tm_rem_ms: 5 * 60 * 1000,
            tm_finished: false,
            menu_sel: None,
            done_popup: NativeConfirmPopup::default(),
        }
    }

    fn title(&self, uk: bool) -> &'static str {
        if self.timer_mode {
            tr(uk, "Timer", "Таймер")
        } else {
            tr(uk, "Stopwatch", "Секундомір")
        }
    }

    fn update(&mut self, dt: f32, pressed: u32, uk: bool) -> PluginAction {
        if let Some(mut sel) = self.menu_sel {
            let (back, act, _) = nav_menu_input(pressed, &mut sel, 5);
            self.menu_sel = Some(sel);
            if back || (pressed & btn::START) != 0 {
                self.menu_sel = None;
                return PluginAction::Click;
            }
            if act {
                match sel {
                    0 if (pressed & btn::A) != 0 => self.menu_sel = None,
                    1 => self.timer_mode = !self.timer_mode,
                    2 if (pressed & btn::A) != 0 => {
                        if self.timer_mode {
                            self.tm_running = false;
                            self.tm_finished = false;
                            self.tm_rem_ms = self.tm_preset_sec * 1000;
                            self.done_popup.close();
                        } else {
                            self.sw_running = false;
                            self.sw_ms = 0;
                            self.laps.clear();
                            self.lap_scroll = 0;
                        }
                        self.menu_sel = None;
                    }
                    3 if (pressed & btn::A) != 0 => {
                        return PluginAction::OpenHelp {
                            title: WASM_STOPWATCH_HELP.header_title(uk),
                            body: WASM_STOPWATCH_HELP.format_markdown(uk),
                        };
                    }
                    4 if (pressed & btn::A) != 0 => return PluginAction::Exit,
                    _ => {}
                }
                return PluginAction::Click;
            }
            return PluginAction::Continue;
        }

        let dt_ms = (dt * 1000.0).round() as u64;
        if self.sw_running {
            self.sw_ms = self.sw_ms.saturating_add(dt_ms);
        }
        if self.tm_running {
            if dt_ms >= self.tm_rem_ms {
                self.tm_rem_ms = 0;
                self.tm_running = false;
                self.tm_finished = true;
                let preset_s = format_clock_ms(self.tm_preset_sec * 1000, false);
                self.done_popup.open_result(
                    tr(uk, "Time's Up!", "Час вийшов!"),
                    &preset_s,
                    [tr(uk, "Restart", "Ще раз"), tr(uk, "Reset", "Скинути")],
                );
            } else {
                self.tm_rem_ms -= dt_ms;
            }
        }

        if (pressed & (btn::START | btn::MENU)) != 0 {
            self.menu_sel = Some(0);
            return PluginAction::Click;
        }

        if self.done_popup.open {
            match self.done_popup.handle_input(map_wasm_mask(pressed)) {
                PopupAction::Selected(0) => {
                    self.done_popup.close();
                    self.tm_finished = false;
                    self.tm_rem_ms = self.tm_preset_sec * 1000;
                    self.tm_running = true;
                    return PluginAction::Click;
                }
                PopupAction::Selected(_) | PopupAction::Cancelled => {
                    self.done_popup.close();
                    self.tm_finished = false;
                    self.tm_rem_ms = self.tm_preset_sec * 1000;
                    return PluginAction::Click;
                }
                PopupAction::Moved => return PluginAction::Click,
                PopupAction::None => return PluginAction::Continue,
            }
        }

        if (pressed & btn::B) != 0 {
            return PluginAction::Exit;
        }

        if (pressed & (btn::L1 | btn::R1 | btn::SELECT)) != 0 {
            self.timer_mode = !self.timer_mode;
            return PluginAction::Click;
        }

        if !self.timer_mode {
            if (pressed & btn::A) != 0 {
                self.sw_running = !self.sw_running;
                return PluginAction::Click;
            } else if (pressed & (btn::X | btn::Y)) != 0 {
                if self.sw_running {
                    let prev = self.laps.first().map(|&(_, tot)| tot).unwrap_or(0);
                    let split = self.sw_ms.saturating_sub(prev);
                    self.laps.insert(0, (split, self.sw_ms));
                    self.lap_scroll = 0;
                } else {
                    self.sw_ms = 0;
                    self.laps.clear();
                    self.lap_scroll = 0;
                }
                return PluginAction::Click;
            } else if (pressed & btn::UP) != 0 && self.lap_scroll > 0 {
                self.lap_scroll -= 1;
            } else if (pressed & btn::DOWN) != 0 && self.lap_scroll + 5 < self.laps.len() {
                self.lap_scroll += 1;
            }
        } else if (pressed & btn::A) != 0 {
            if self.tm_finished {
                self.tm_finished = false;
                self.tm_rem_ms = self.tm_preset_sec * 1000;
            } else if self.tm_running {
                self.tm_running = false;
            } else if self.tm_rem_ms > 0 {
                self.tm_running = true;
            }
            return PluginAction::Click;
        } else if (pressed & (btn::X | btn::Y)) != 0 {
            self.tm_running = false;
            self.tm_finished = false;
            self.tm_rem_ms = self.tm_preset_sec * 1000;
            return PluginAction::Click;
        } else if !self.tm_running {
            if (pressed & (btn::UP | btn::RIGHT)) != 0 {
                self.tm_preset_sec = (self.tm_preset_sec + 60).min(180 * 60);
                self.tm_rem_ms = self.tm_preset_sec * 1000;
                self.tm_finished = false;
            } else if (pressed & (btn::DOWN | btn::LEFT)) != 0 {
                self.tm_preset_sec = self.tm_preset_sec.saturating_sub(60).max(60);
                self.tm_rem_ms = self.tm_preset_sec * 1000;
                self.tm_finished = false;
            }
        }

        PluginAction::Continue
    }

    fn render(&self, ui: &mut UiEngine, t: ThemeColors, header: &HeaderState<'_>, uk: bool) {
        if let Some(sel) = self.menu_sel {
            let mode_lbl = if self.timer_mode {
                tr(uk, "Timer", "Таймер")
            } else {
                tr(uk, "Stopwatch", "Секундомір")
            };
            let rows = [
                PluginMenuRow::action(tr(uk, "Continue", "Продовжити")),
                PluginMenuRow::option(tr(uk, "Mode", "Режим"), mode_lbl),
                PluginMenuRow::action(tr(uk, "Reset", "Скинути")),
                PluginMenuRow::submenu(tr(uk, "Help", "Довідка")),
                PluginMenuRow::action(tr(uk, "Exit", "Вихід")),
            ];
            render_native_plugin_menu(ui, t, header, self.title(uk), &rows, sel);
            return;
        }

        ui.plugin_begin(t, t.bg_rgb, Some(header));
        let w = 1024.0f32;
        let tab_y = CONTENT_TOP_Y + 6.0;
        let tab_w = 224.0f32;
        let tab_h = 48.0f32;
        let tab0_x = w * 0.5 - tab_w - 8.0;
        let tab1_x = w * 0.5 + 8.0;

        if !self.timer_mode {
            ui.plugin_fill_rect(tab0_x, tab_y, tab_w, tab_h, 8.0, t.fg_rgb);
            ui.plugin_stroke_rect(tab1_x, tab_y, tab_w, tab_h, 8.0, 3.0, t.fg1_rgb);
        } else {
            ui.plugin_stroke_rect(tab0_x, tab_y, tab_w, tab_h, 8.0, 3.0, t.fg1_rgb);
            ui.plugin_fill_rect(tab1_x, tab_y, tab_w, tab_h, 8.0, t.fg_rgb);
        }
        ui.plugin_draw_text(
            tab0_x + tab_w * 0.5,
            tab_y + tab_h * 0.5,
            tr(uk, "Stopwatch", "Секундомір"),
            26.0,
            2,
            1,
            if !self.timer_mode { t.bg_rgb } else { t.fg2_rgb },
        );
        ui.plugin_draw_text(
            tab1_x + tab_w * 0.5,
            tab_y + tab_h * 0.5,
            tr(uk, "Timer", "Таймер"),
            26.0,
            2,
            1,
            if self.timer_mode { t.bg_rgb } else { t.fg2_rgb },
        );

        if !self.timer_mode {
            let main_str = format_clock_ms(self.sw_ms, true);
            let card_y = tab_y + 68.0;
            ui.plugin_stroke_rect(32.0, card_y, w - 64.0, 164.0, 12.0, 4.0, t.fg1_rgb);
            ui.plugin_draw_text(w * 0.5, card_y + 82.0, &main_str, 92.0, 3, 1, t.fg_rgb);

            let list_top = tab_y + 252.0;
            let row_h = 58.0f32;
            let vis = 5usize;
            if self.laps.is_empty() {
                ui.plugin_draw_text(
                    w * 0.5,
                    list_top + 110.0,
                    tr(uk, "No laps recorded", "Кіл ще немає"),
                    30.0,
                    0,
                    1,
                    t.fg1_rgb,
                );
            } else {
                let list_w = if self.laps.len() > vis {
                    w - 64.0 - 28.0
                } else {
                    w - 64.0
                };
                for i in 0..vis {
                    let idx = self.lap_scroll + i;
                    if idx >= self.laps.len() {
                        break;
                    }
                    let lap_num = self.laps.len() - idx;
                    let (split_ms, tot_ms) = self.laps[idx];
                    let ry = list_top + (i as f32) * (row_h + 8.0);
                    ui.plugin_stroke_rect(32.0, ry, list_w, row_h, 8.0, 3.0, t.fg1_rgb);
                    let left_txt = format!("{} #{lap_num}", tr(uk, "Lap", "Коло"));
                    let right_txt = format!(
                        "+{}   ({})",
                        format_clock_ms(split_ms, true),
                        format_clock_ms(tot_ms, true)
                    );
                    ui.plugin_draw_text(52.0, ry + row_h * 0.5, &left_txt, 30.0, 2, 0, t.fg_rgb);
                    ui.plugin_draw_text(
                        32.0 + list_w - 20.0,
                        ry + row_h * 0.5,
                        &right_txt,
                        28.0,
                        1,
                        2,
                        t.fg2_rgb,
                    );
                }
                if self.laps.len() > vis {
                    ui.plugin_draw_scrollbar(
                        t,
                        w - 46.0,
                        list_top,
                        14.0,
                        (vis as f32) * (row_h + 8.0) - 8.0,
                        self.laps.len(),
                        self.lap_scroll,
                        vis,
                    );
                }
            }
        } else {
            let main_str = format_clock_ms(self.tm_rem_ms, false);
            let card_y = tab_y + 88.0;
            ui.plugin_stroke_rect(32.0, card_y, w - 64.0, 220.0, 12.0, 4.0, t.fg1_rgb);
            ui.plugin_draw_text(w * 0.5, card_y + 110.0, &main_str, 96.0, 3, 1, t.fg_rgb);

            let frac = if self.tm_preset_sec > 0 {
                (self.tm_rem_ms as f32) / ((self.tm_preset_sec * 1000) as f32)
            } else {
                0.0
            };
            ui.plugin_draw_progress_bar(t, 32.0, tab_y + 336.0, w - 64.0, 26.0, frac);
        }

        if self.done_popup.open {
            let mut c = WasmUiCanvas(ui, t);
            self.done_popup.draw(&mut c, to_sdk_theme(t));
        }
    }
}

/* ============================================================================
 * 6. TEXT VIEWER / E-BOOK READER — 1:1 with `plugins/text-viewer/src/lib.rs`
 * ========================================================================== */
const WASM_READER_HELP: PluginHelpContent = PluginHelpContent {
    title_en: "Reader — Help",
    title_uk: "Читалка — Довідка",
    controls: &[
        HelpControl {
            key_en: "{LEFT} / {RIGHT}",
            key_uk: "{LEFT} / {RIGHT}",
            action_en: "Previous / Next page",
            action_uk: "Попередня / Наступна стор.",
        },
        HelpControl {
            key_en: "{UP} / {DOWN}",
            key_uk: "{UP} / {DOWN}",
            action_en: "Scroll text or footnote",
            action_uk: "Прокрутка тексту або виноски",
        },
        HelpControl {
            key_en: "{SELECT}",
            key_uk: "{SELECT}",
            action_en: "Toggle Pages / Scroll mode",
            action_uk: "Режим Сторінки / Прокрутка",
        },
        HelpControl {
            key_en: "{A} / {X}",
            key_uk: "{A} / {X}",
            action_en: "Open Footnote · Font Size",
            action_uk: "Відкрити виноску · Розмір",
        },
        HelpControl {
            key_en: "{MENU} / Hold {A}",
            key_uk: "{MENU} / Утрим. {A}",
            action_en: "Reader Options & Chapters",
            action_uk: "Опції читалки та Розділи",
        },
        HelpControl {
            key_en: "{B}",
            key_uk: "{B}",
            action_en: "Save bookmark & Exit",
            action_uk: "Зберегти закладку і вийти",
        },
    ],
    rules_en: &[
        "Reads .epub, .fb2, .fb2.zip, DRM-free .mobi, .md, .txt, and .lrc documents.",
        "Bookmarks and chapter progress save automatically whenever you exit.",
    ],
    rules_uk: &[
        "Підтримує книги .epub, .fb2, .fb2.zip, .mobi (без DRM), .md, .txt та .lrc.",
        "Закладка й місце читання зберігаються автоматично під час виходу.",
    ],
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReaderMenuState {
    Closed,
    Options { sel: usize },
    Chapters { sel: usize },
}

pub struct TextViewerApp {
    session: uipod_ebook::BookSession,
    book_key: Option<String>,
    is_about_manual: bool,
    custom_title: Option<String>,
    pub prefs: uipod_ebook::ReaderPrefs,
    img_cache: uipod_ebook::DitheredImageCache,
    scroll_vel: f32,
    clock_ms: u64,
    last_sw: f32,
    last_sh: f32,
    menu: ReaderMenuState,
    splash: Option<(String, f32)>,
}

impl TextViewerApp {
    pub fn new_about(prefs: uipod_ebook::ReaderPrefs, saved_offset: usize, uk: bool) -> Self {
        let sess = uipod_ebook::BookSession::open_bytes(
            "about.txt",
            ABOUT_MANUAL_TEXT.as_bytes().to_vec(),
            None,
            uipod_ebook::BookmarkHint::LegacyGlobal(saved_offset),
        )
        .unwrap_or_else(|e| {
            uipod_ebook::BookSession::from_single_doc(
                uipod_ebook::error_document("about.txt", &e, uk),
                saved_offset,
            )
        });
        Self::from_session(
            sess,
            Some(uipod_ebook::fnv1a_book_key("/tmp/uipod/about.txt")),
            true,
            prefs,
        )
    }

    pub fn new_help_markdown(
        title: String,
        markdown: String,
        mut prefs: uipod_ebook::ReaderPrefs,
        uk: bool,
    ) -> Self {
        prefs.hide_ui = false;
        let sess = uipod_ebook::BookSession::open_bytes(
            "help.md",
            markdown.into_bytes(),
            None,
            uipod_ebook::BookmarkHint::None,
        )
        .unwrap_or_else(|e| {
            uipod_ebook::BookSession::from_single_doc(
                uipod_ebook::error_document("help.md", &e, uk),
                0,
            )
        });
        let mut tv = Self::from_session(sess, None, false, prefs);
        tv.custom_title = Some(title);
        tv
    }

    #[cfg(test)]
    pub fn from_doc(
        doc: uipod_ebook::EbookDoc,
        book_key: Option<String>,
        is_about_manual: bool,
        prefs: uipod_ebook::ReaderPrefs,
        saved_offset: usize,
    ) -> Self {
        let sess = uipod_ebook::BookSession::from_single_doc(doc, saved_offset);
        Self::from_session(sess, book_key, is_about_manual, prefs)
    }

    pub fn from_session(
        mut session: uipod_ebook::BookSession,
        book_key: Option<String>,
        is_about_manual: bool,
        prefs: uipod_ebook::ReaderPrefs,
    ) -> Self {
        session.view.ui_hidden = prefs.hide_ui;
        session.ensure_layout(&prefs, 1024.0, 768.0);
        Self {
            session,
            book_key,
            is_about_manual,
            custom_title: None,
            prefs,
            img_cache: uipod_ebook::DitheredImageCache::new(16),
            scroll_vel: 0.0,
            clock_ms: 1_000,
            last_sw: 1024.0,
            last_sh: 768.0,
            menu: ReaderMenuState::Closed,
            splash: None,
        }
    }

    pub fn sync_external_prefs(&mut self, next_prefs: uipod_ebook::ReaderPrefs) {
        if self.prefs != next_prefs {
            self.session.view.refresh_anchor_from_mode(self.prefs.mode);
            let spot = self.session.view.anchor_offset;
            self.prefs = next_prefs;
            self.session.view.ui_hidden = self.prefs.hide_ui;
            self.session.view.sync_to_anchor(spot);
            self.session.view.invalidate_layout();
        }
    }

    pub fn title(&self, uk: bool) -> String {
        if let Some(ref custom) = self.custom_title {
            custom.clone()
        } else if self.is_about_manual {
            tr(uk, "About UIPod", "Про UIPod").to_string()
        } else {
            self.session.title().to_string()
        }
    }

    pub fn persistence_snapshot(&mut self) -> (uipod_ebook::ReaderPrefs, Option<String>, usize) {
        self.session.view.refresh_anchor_from_mode(self.prefs.mode);
        (
            self.prefs,
            self.book_key.clone(),
            self.session.global_anchor_offset(),
        )
    }

    pub fn export_bidx_bytes(&mut self) -> Option<Vec<u8>> {
        self.session.export_bidx_bytes(&self.prefs)
    }

    pub fn is_reading_body(&self) -> bool {
        matches!(self.menu, ReaderMenuState::Closed)
            && self.session.view.open_footnote_idx.is_none()
    }

    pub fn open_options_menu(&mut self) -> bool {
        if !self.is_reading_body() {
            return false;
        }
        self.scroll_vel = 0.0;
        self.session.view.refresh_anchor_from_mode(self.prefs.mode);
        self.menu = ReaderMenuState::Options { sel: 0 };
        true
    }

    pub fn update_help_overlay(
        &mut self,
        dt: f32,
        pressed: u32,
        held: u32,
        uk: bool,
    ) -> PluginAction {
        self.update(dt, pressed, held, uk)
    }

    pub fn render_with_splash(
        &mut self,
        ui: &mut UiEngine,
        t: ThemeColors,
        header: &HeaderState<'_>,
        uk: bool,
        win_w: u32,
        win_h: u32,
    ) {
        flush_plugin_splash_to_hud(ui, &mut self.splash);
        self.render(ui, t, header, uk, win_w, win_h);
    }

    fn update(&mut self, dt: f32, pressed: u32, held: u32, uk: bool) -> PluginAction {
        let step_ms = ((dt.clamp(0.0, 0.2) * 1000.0).round() as u64).max(1);
        self.clock_ms = self.clock_ms.saturating_add(step_ms);
        self.session.view.tick_auto_hide(&self.prefs, self.clock_ms);

        if let Some((_, ref mut rem)) = self.splash {
            *rem -= dt;
            if *rem <= 0.0 {
                self.splash = None;
            }
        }

        // Background music controls work globally inside Reader & Reader Options
        if (pressed & btn::START) != 0 {
            return PluginAction::TogglePlayPause;
        }
        if (pressed & btn::L2) != 0 {
            return PluginAction::PrevTrack;
        }
        if (pressed & btn::R2) != 0 {
            return PluginAction::NextTrack;
        }

        match self.menu {
            ReaderMenuState::Chapters { mut sel } => {
                let count = self.session.toc().len();
                if count == 0 || (pressed & (btn::B | btn::MENU)) != 0 {
                    self.menu = ReaderMenuState::Options { sel: 0 };
                    return PluginAction::Click;
                }
                if (pressed & btn::UP) != 0 {
                    sel = (sel + count - 1) % count;
                    self.menu = ReaderMenuState::Chapters { sel };
                    return PluginAction::Click;
                }
                if (pressed & btn::DOWN) != 0 {
                    sel = (sel + 1) % count;
                    self.menu = ReaderMenuState::Chapters { sel };
                    return PluginAction::Click;
                }
                if (pressed & (btn::LEFT | btn::L1)) != 0 {
                    sel = sel.saturating_sub(LIST_VISIBLE_ROWS);
                    self.menu = ReaderMenuState::Chapters { sel };
                    return PluginAction::Click;
                }
                if (pressed & (btn::RIGHT | btn::R1)) != 0 {
                    sel = (sel + LIST_VISIBLE_ROWS).min(count - 1);
                    self.menu = ReaderMenuState::Chapters { sel };
                    return PluginAction::Click;
                }
                if (pressed & btn::A) != 0 {
                    let _ = self.session.jump_to_toc(
                        sel,
                        &self.prefs,
                        self.clock_ms,
                        self.last_sw,
                        self.last_sh,
                    );
                    self.menu = ReaderMenuState::Closed;
                    return PluginAction::Click;
                }
                return PluginAction::Continue;
            }
            ReaderMenuState::Options { mut sel } => {
                let (back, act, _) = nav_menu_input(pressed, &mut sel, 11);
                self.menu = ReaderMenuState::Options { sel };
                if back {
                    self.menu = ReaderMenuState::Closed;
                    return PluginAction::Click;
                }
                if act {
                    match sel {
                        0 if (pressed & btn::A) != 0 => {
                            if self.session.toc().is_empty() {
                                self.splash = Some((
                                    tr(uk, "No chapters", "Немає розділів").into(),
                                    1.1,
                                ));
                            } else {
                                let active = self.session.active_toc_index();
                                self.menu = ReaderMenuState::Chapters { sel: active };
                            }
                        }
                        1 => {
                            self.session.view.refresh_anchor_from_mode(self.prefs.mode);
                            let spot = self.session.view.anchor_offset;
                            self.prefs.mode = self.prefs.mode.toggle();
                            self.session.view.sync_to_anchor(spot);
                        }
                        2 => {
                            self.session.view.refresh_anchor_from_mode(self.prefs.mode);
                            self.prefs.font = self.prefs.font.toggle();
                            self.session.view.invalidate_layout();
                        }
                        3 => {
                            self.session.view.refresh_anchor_from_mode(self.prefs.mode);
                            self.prefs.size_idx =
                                (self.prefs.size_idx + 1) % uipod_ebook::READER_FONT_SIZES.len();
                            self.session.view.invalidate_layout();
                        }
                        4 => {
                            self.session.view.refresh_anchor_from_mode(self.prefs.mode);
                            self.prefs.spacing_idx = (self.prefs.spacing_idx + 1)
                                % uipod_ebook::READER_LINE_SPACINGS.len();
                            self.session.view.invalidate_layout();
                        }
                        5 => {
                            self.session.view.refresh_anchor_from_mode(self.prefs.mode);
                            self.prefs.hide_ui = !self.prefs.hide_ui;
                            self.session.view.ui_hidden = self.prefs.hide_ui;
                            self.session.view.ui_reveal_until_ms = 0;
                            self.session.view.invalidate_layout();
                        }
                        6 => {
                            self.prefs.progress_display = self.prefs.progress_display.toggle();
                        }
                        7 if (pressed & btn::A) != 0 => {
                            self.session
                                .jump_to_beginning(&self.prefs, self.last_sw, self.last_sh);
                            self.menu = ReaderMenuState::Closed;
                        }
                        8 if (pressed & btn::A) != 0 => {
                            self.session
                                .jump_to_end(&self.prefs, self.last_sw, self.last_sh);
                            self.menu = ReaderMenuState::Closed;
                        }
                        9 if (pressed & btn::A) != 0 => {
                            if self.custom_title.is_some() {
                                self.session
                                    .jump_to_beginning(&self.prefs, self.last_sw, self.last_sh);
                                self.menu = ReaderMenuState::Closed;
                            } else {
                                return PluginAction::OpenHelp {
                                    title: WASM_READER_HELP.header_title(uk),
                                    body: WASM_READER_HELP.format_markdown(uk),
                                };
                            }
                        }
                        10 if (pressed & btn::A) != 0 => {
                            return PluginAction::Exit;
                        }
                        _ => {}
                    }
                    return PluginAction::Click;
                }
                return PluginAction::Continue;
            }
            ReaderMenuState::Closed => {}
        }

        let vis_fns = self.session.view.visible_footnotes(self.prefs.mode);

        // Footnote popup card interaction (`B` closes card first without exiting Reader!)
        if self.session.view.open_footnote_idx.is_some() {
            if (pressed & btn::B) != 0 {
                self.session.view.open_footnote_idx = None;
                self.session.view.footnote_scroll_line = 0;
                return PluginAction::Click;
            }
            if (pressed & btn::UP) != 0 {
                self.session.view.footnote_scroll_line =
                    self.session.view.footnote_scroll_line.saturating_sub(1);
                return PluginAction::Continue;
            }
            if (pressed & btn::DOWN) != 0 {
                self.session.view.footnote_scroll_line =
                    self.session.view.footnote_scroll_line.saturating_add(1);
                return PluginAction::Continue;
            }
            if (pressed & btn::A) != 0 {
                if vis_fns.len() > 1 {
                    self.session.view.focused_fn_slot =
                        (self.session.view.focused_fn_slot + 1) % vis_fns.len();
                    self.session.view.open_footnote_idx =
                        vis_fns.get(self.session.view.focused_fn_slot).copied();
                    self.session.view.footnote_scroll_line = 0;
                } else {
                    self.session.view.open_footnote_idx = None;
                    self.session.view.footnote_scroll_line = 0;
                }
                return PluginAction::Click;
            }
            return PluginAction::Continue;
        }

        if (pressed & btn::B) != 0 {
            return PluginAction::Exit;
        }
        if (pressed & btn::MENU) != 0 {
            self.scroll_vel = 0.0;
            self.session.view.refresh_anchor_from_mode(self.prefs.mode);
            self.menu = ReaderMenuState::Options { sel: 0 };
            return PluginAction::Click;
        }
        if (pressed & btn::SELECT) != 0 {
            self.session.view.refresh_anchor_from_mode(self.prefs.mode);
            let spot = self.session.view.anchor_offset;
            self.prefs.mode = self.prefs.mode.toggle();
            self.session.view.sync_to_anchor(spot);
            self.scroll_vel = 0.0;
            let toast = match self.prefs.mode {
                uipod_ebook::ReadingMode::Paginated => {
                    tr(uk, "Reading Mode: Pages (↔)", "Режим: Сторінки (↔)")
                }
                uipod_ebook::ReadingMode::Scroll => {
                    tr(uk, "Reading Mode: Scroll (↕)", "Режим: Прокрутка (↕)")
                }
            };
            self.splash = Some((toast.into(), 1.2));
            return PluginAction::Click;
        }
        if (pressed & btn::A) != 0 && !vis_fns.is_empty() {
            let fn_idx = vis_fns[self.session.view.focused_fn_slot.min(vis_fns.len() - 1)];
            self.session.view.open_footnote_idx = Some(fn_idx);
            self.session.view.footnote_scroll_line = 0;
            return PluginAction::Click;
        }
        if (pressed & btn::X) != 0 {
            self.session.view.refresh_anchor_from_mode(self.prefs.mode);
            self.prefs.size_idx =
                (self.prefs.size_idx + 1) % uipod_ebook::READER_FONT_SIZES.len();
            self.session.view.invalidate_layout();
            return PluginAction::Click;
        }

        let sw = self.last_sw;
        let sh = self.last_sh;
        match self.prefs.mode {
            uipod_ebook::ReadingMode::Paginated => {
                if (pressed & (btn::LEFT | btn::L1)) != 0 {
                    if self.session.step_page(-1, &self.prefs, self.clock_ms, sw, sh) {
                        return PluginAction::Click;
                    }
                } else if (pressed & (btn::RIGHT | btn::R1)) != 0 {
                    if self.session.step_page(1, &self.prefs, self.clock_ms, sw, sh) {
                        return PluginAction::Click;
                    }
                } else if (pressed & btn::UP) != 0 {
                    if vis_fns.len() > 1 && self.session.view.focused_fn_slot > 0 {
                        self.session.view.focused_fn_slot -= 1;
                    } else {
                        let _ = self.session.step_page(-1, &self.prefs, self.clock_ms, sw, sh);
                    }
                } else if (pressed & btn::DOWN) != 0 {
                    if vis_fns.len() > 1 && self.session.view.focused_fn_slot + 1 < vis_fns.len() {
                        self.session.view.focused_fn_slot += 1;
                    } else {
                        let _ = self.session.step_page(1, &self.prefs, self.clock_ms, sw, sh);
                    }
                }
            }
            uipod_ebook::ReadingMode::Scroll => {
                let line_step = (uipod_ebook::READER_FONT_SIZES[self.prefs.size_idx]
                    * uipod_ebook::READER_LINE_SPACINGS[self.prefs.spacing_idx])
                    .round();
                if (pressed & (btn::LEFT | btn::L1)) != 0 {
                    self.scroll_vel = 0.0;
                    let step = -(self.session.view.viewport_h - line_step).max(line_step);
                    let _ = self
                        .session
                        .scroll_by_px(step, &self.prefs, self.clock_ms, sw, sh, true);
                } else if (pressed & (btn::RIGHT | btn::R1)) != 0 {
                    self.scroll_vel = 0.0;
                    let step = (self.session.view.viewport_h - line_step).max(line_step);
                    let _ = self
                        .session
                        .scroll_by_px(step, &self.prefs, self.clock_ms, sw, sh, true);
                } else if (held & btn::UP) != 0 {
                    let target_v = -560.0;
                    self.scroll_vel =
                        (self.scroll_vel + (target_v - self.scroll_vel) * (dt * 9.0).min(1.0))
                            .min(-220.0);
                    let delta = if (pressed & btn::UP) != 0 && self.scroll_vel.abs() < 260.0 {
                        -line_step
                    } else {
                        self.scroll_vel * dt
                    };
                    let _ = self.session.scroll_by_px(
                        delta,
                        &self.prefs,
                        self.clock_ms,
                        sw,
                        sh,
                        (pressed & btn::UP) != 0,
                    );
                } else if (held & btn::DOWN) != 0 {
                    let target_v = 560.0;
                    self.scroll_vel =
                        (self.scroll_vel + (target_v - self.scroll_vel) * (dt * 9.0).min(1.0))
                            .max(220.0);
                    let delta = if (pressed & btn::DOWN) != 0 && self.scroll_vel.abs() < 260.0 {
                        line_step
                    } else {
                        self.scroll_vel * dt
                    };
                    let _ = self.session.scroll_by_px(
                        delta,
                        &self.prefs,
                        self.clock_ms,
                        sw,
                        sh,
                        (pressed & btn::DOWN) != 0,
                    );
                } else if (pressed & btn::UP) != 0 {
                    let _ = self.session.scroll_by_px(
                        -line_step,
                        &self.prefs,
                        self.clock_ms,
                        sw,
                        sh,
                        true,
                    );
                } else if (pressed & btn::DOWN) != 0 {
                    let _ = self.session.scroll_by_px(
                        line_step,
                        &self.prefs,
                        self.clock_ms,
                        sw,
                        sh,
                        true,
                    );
                } else if self.scroll_vel.abs() > 1.0 {
                    self.scroll_vel *= (1.0 - dt * 14.0).max(0.0);
                    if self.scroll_vel.abs() < 12.0 {
                        self.scroll_vel = 0.0;
                    } else {
                        let _ = self.session.scroll_by_px(
                            self.scroll_vel * dt,
                            &self.prefs,
                            self.clock_ms,
                            sw,
                            sh,
                            false,
                        );
                    }
                }
            }
        }

        PluginAction::Continue
    }

    fn render(
        &mut self,
        ui: &mut UiEngine,
        t: ThemeColors,
        header: &HeaderState<'_>,
        uk: bool,
        win_w: u32,
        win_h: u32,
    ) {
        match self.menu {
            ReaderMenuState::Options { sel } => {
                let toc_empty = self.session.toc().is_empty();
                let chap_val = if toc_empty {
                    tr(uk, "No chapters", "Немає розділів").to_string()
                } else {
                    self.session.toc().len().to_string()
                };
                let mode_lbl = match self.prefs.mode {
                    uipod_ebook::ReadingMode::Paginated => tr(uk, "Pages (↔)", "Сторінки (↔)"),
                    uipod_ebook::ReadingMode::Scroll => tr(uk, "Scroll (↕)", "Прокрутка (↕)"),
                };
                let font_lbl = match self.prefs.font {
                    uipod_ebook::ReaderFont::Sans => {
                        tr(uk, "Geologica (Sans)", "Geologica (Без засічок)")
                    }
                    uipod_ebook::ReaderFont::Serif => {
                        tr(uk, "Noto Serif", "Noto Serif (Із засічками)")
                    }
                };
                let sz_lbl = match self.prefs.size_idx {
                    0 => tr(uk, "Small", "Малий"),
                    1 => tr(uk, "Medium", "Середній"),
                    2 => tr(uk, "Large", "Великий"),
                    _ => tr(uk, "Extra Large", "Дуже великий"),
                };
                let sp_lbl = match self.prefs.spacing_idx {
                    0 => tr(uk, "Compact", "Щільний"),
                    1 => tr(uk, "Normal", "Звичайний"),
                    _ => tr(uk, "Relaxed", "Широкий"),
                };
                let hide_lbl = if self.prefs.hide_ui {
                    tr(uk, "On", "Увімк")
                } else {
                    tr(uk, "Off", "Вимк")
                };
                let prog_lbl = match self.prefs.progress_display {
                    uipod_ebook::ProgressDisplay::Percent => tr(uk, "Percent", "Відсотки"),
                    uipod_ebook::ProgressDisplay::Pages => tr(uk, "Pages", "Сторінки"),
                };
                let chap_row = PluginMenuRow {
                    label: tr(uk, "Chapters", "Розділи").to_string(),
                    right: Some(chap_val),
                    has_chevron: !toc_empty,
                };
                let rows = [
                    chap_row,
                    PluginMenuRow::option(tr(uk, "Reading Mode", "Режим читання"), mode_lbl),
                    PluginMenuRow::option(tr(uk, "Font", "Шрифт"), font_lbl),
                    PluginMenuRow::option(tr(uk, "Font Size", "Розмір шрифту"), sz_lbl),
                    PluginMenuRow::option(
                        tr(uk, "Line Spacing", "Міжрядковий інтервал"),
                        sp_lbl,
                    ),
                    PluginMenuRow::option(tr(uk, "Hide UI", "Ховати UI"), hide_lbl),
                    PluginMenuRow::option(
                        tr(uk, "Progress Label", "Індикатор прогресу"),
                        prog_lbl,
                    ),
                    PluginMenuRow::action(tr(uk, "Go to Beginning", "На початок")),
                    PluginMenuRow::action(tr(uk, "Go to End", "У кінець")),
                    PluginMenuRow::submenu(tr(uk, "Help", "Довідка")),
                    PluginMenuRow::action(tr(uk, "Exit", "Вихід")),
                ];
                render_native_plugin_menu(
                    ui,
                    t,
                    header,
                    tr(uk, "Reader Options", "Опції читалки"),
                    &rows,
                    sel,
                );
                return;
            }
            ReaderMenuState::Chapters { sel } => {
                let active_idx = self.session.active_toc_index();
                let total = self.session.toc().len();
                let vis = LIST_VISIBLE_ROWS;
                let sel_clamped = sel.min(total.saturating_sub(1));
                let start = if total <= vis {
                    0
                } else {
                    sel_clamped
                        .saturating_sub(vis / 2)
                        .min(total.saturating_sub(vis))
                };
                let end = (start + vis).min(total);
                let mut labels = Vec::with_capacity(end - start);
                let mut vals = Vec::with_capacity(end - start);
                for abs_i in start..end {
                    let ch = &self.session.toc()[abs_i];
                    let indent = match ch.level {
                        0 => "",
                        1 => "· ",
                        2 => "  · ",
                        _ => "    · ",
                    };
                    let act_mark = if abs_i == active_idx { "▸ " } else { "" };
                    labels.push(format!("{act_mark}{indent}{}", ch.title));
                    let pct = self.session.toc_entry_percent(abs_i);
                    vals.push(format!("{pct}%"));
                }
                let list_rows: Vec<ListRow<'_>> = labels
                    .iter()
                    .zip(vals.iter())
                    .enumerate()
                    .map(|(i, (l, v))| ListRow {
                        label: l.as_str(),
                        selected: start + i == sel_clamped,
                        file_icon: FileIconKind::None,
                        right: RightAccessory::Value(v.as_str()),
                    })
                    .collect();
                let mut hdr = *header;
                hdr.title = tr(uk, "Chapters", "Розділи");
                let state = ListScreenState {
                    theme: t,
                    header: hdr,
                    rows: list_rows,
                    total_items: total,
                    start_item: start,
                    visible_items: vis,
                };
                ui.render_list_to_fbo(&state);
                return;
            }
            ReaderMenuState::Closed => {}
        }

        let chrome_vis = self
            .session
            .view
            .is_chrome_visible(&self.prefs, self.clock_ms);
        let mut hdr = *header;
        hdr.legend = "";
        let (sw, sh) = ui.plugin_begin_ex(
            t,
            t.bg_rgb,
            if chrome_vis { Some(&hdr) } else { None },
            win_w,
            win_h,
            true,
        );
        self.last_sw = sw;
        self.last_sh = sh;

        // Lock-free O(1) FontMetricsTable layout of ONLY the active chapter (< 1 ms)!
        self.session.ensure_layout(&self.prefs, sw, sh);

        let vis_fns = self.session.view.visible_footnotes(self.prefs.mode);
        if !vis_fns.is_empty() && self.session.view.focused_fn_slot >= vis_fns.len() {
            self.session.view.focused_fn_slot = 0;
        }
        let focused_fn = vis_fns.get(self.session.view.focused_fn_slot).copied();
        let spec = &uipod_ebook::READER_SPEC;
        let col_x = self.session.view.col_x;
        let col_w = self.session.view.col_w;

        match self.prefs.mode {
            uipod_ebook::ReadingMode::Paginated => {
                let page_top_y = self.session.view.viewport_top_y;
                if let Some(pg) = self
                    .session
                    .view
                    .pages
                    .get(self.session.view.current_page)
                    .copied()
                {
                    let draw_items: Vec<(f32, uipod_ebook::VisualItemKind)> = self
                        .session
                        .view
                        .items[pg.start_item..pg.end_item]
                        .iter()
                        .map(|it| (it.height, it.kind.clone()))
                        .collect();
                    let mut y = page_top_y;
                    for (ih, kind) in &draw_items {
                        draw_wasm_reader_item(
                            ui,
                            &mut self.session,
                            &mut self.img_cache,
                            t,
                            col_x,
                            col_w,
                            y,
                            *ih,
                            kind,
                            focused_fn,
                        );
                        y += *ih;
                    }
                }
            }
            uipod_ebook::ReadingMode::Scroll => {
                let clip_top = self.session.view.viewport_top_y - 4.0;
                let clip_bot = sh - spec.bottom_strip_h;
                let base_y = self.session.view.viewport_top_y;
                let scroll_px = self.session.view.scroll_px;
                let start_idx = match self.session.view.items.binary_search_by(|it| {
                    (base_y + it.y_scroll + it.height - scroll_px)
                        .partial_cmp(&clip_top)
                        .unwrap_or(core::cmp::Ordering::Equal)
                }) {
                    Ok(i) | Err(i) => i.saturating_sub(1),
                };
                let mut vis_draw = Vec::with_capacity(24);
                for it in &self.session.view.items[start_idx..] {
                    let sy = base_y + it.y_scroll - scroll_px;
                    if sy > clip_bot {
                        break;
                    }
                    if sy + it.height < clip_top {
                        continue;
                    }
                    if chrome_vis && sy < spec.header_content_top_y - 8.0 {
                        continue;
                    }
                    vis_draw.push((sy, it.height, it.kind.clone()));
                }
                for (sy, ih, kind) in &vis_draw {
                    draw_wasm_reader_item(
                        ui,
                        &mut self.session,
                        &mut self.img_cache,
                        t,
                        col_x,
                        col_w,
                        *sy,
                        *ih,
                        kind,
                        focused_fn,
                    );
                }
            }
        }

        // Bottom full-width progress bar stays permanently visible at all times
        {
            let (prog, readout) = self.session.progress_metrics(&self.prefs);
            let strip_y = sh - spec.bottom_strip_h;
            ui.plugin_fill_rect(0.0, strip_y, sw, spec.bottom_strip_h, 0.0, t.bg_rgb);
            let cy = strip_y + spec.bottom_strip_h * 0.5 + 1.0;
            let mx = spec.screen_margin_x;
            let lbl_w = self
                .session
                .metrics
                .measure_text(&readout, spec.progress_label_font, 2);
            ui.plugin_draw_text(
                mx,
                cy,
                &readout,
                spec.progress_label_font,
                2,
                0,
                t.fg2_rgb,
            );
            let bar_x = (mx + lbl_w + spec.progress_label_gap).round();
            let bar_w = (sw - mx - bar_x).max(64.0);
            let bar_h = spec.progress_bar_h;
            let bar_y = (cy - bar_h * 0.5).round();
            ui.plugin_stroke_rect(
                bar_x,
                bar_y,
                bar_w,
                bar_h,
                spec.progress_bar_radius,
                spec.progress_bar_stroke,
                t.fg1_rgb,
            );
            let inset = spec.progress_bar_inset;
            let fill_w = ((bar_w - inset * 2.0).max(0.0) * prog.clamp(0.0, 1.0)).round();
            let inner_h = (bar_h - inset * 2.0).max(4.0);
            if fill_w >= 2.0 {
                ui.plugin_fill_rect(
                    bar_x + inset,
                    bar_y + inset,
                    fill_w,
                    inner_h,
                    inner_h * 0.5,
                    t.fg_rgb,
                );
            }
        }

        if let Some(open_fn) = self.session.view.open_footnote_idx {
            draw_wasm_footnote_card(
                ui,
                &mut self.session,
                t,
                sw,
                sh,
                uk,
                self.prefs.font,
                open_fn,
                vis_fns.len(),
            );
        }
    }
}

struct WasmKeyBadgeSurface<'a>(&'a mut UiEngine);

impl uipod_ebook::KeyBadgeSurface for WasmKeyBadgeSurface<'_> {
    #[inline]
    fn badge_fill_rect(&mut self, x: f32, y: f32, w: f32, h: f32, radius: f32, rgb: u32) {
        self.0.plugin_fill_rect(x, y, w, h, radius, rgb);
    }

    #[inline]
    fn badge_stroke_rect(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        stroke_w: f32,
        rgb: u32,
    ) {
        self.0.plugin_stroke_rect(x, y, w, h, radius, stroke_w, rgb);
    }

    #[inline]
    fn badge_draw_line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, thickness: f32, rgb: u32) {
        self.0.plugin_draw_line(x0, y0, x1, y1, thickness, rgb);
    }

    #[inline]
    fn badge_draw_centered_bold_label(
        &mut self,
        cx: f32,
        cy: f32,
        label: &str,
        font_size: f32,
        rgb: u32,
    ) {
        self.0.plugin_draw_text(cx, cy, label, font_size, 3, 1, rgb);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_wasm_reader_item(
    ui: &mut UiEngine,
    session: &mut uipod_ebook::BookSession,
    img_cache: &mut uipod_ebook::DitheredImageCache,
    t: ThemeColors,
    col_x: f32,
    col_w: f32,
    top_y: f32,
    item_h: f32,
    kind: &uipod_ebook::VisualItemKind,
    focused_fn: Option<usize>,
) {
    let spec = &uipod_ebook::READER_SPEC;
    match kind {
        uipod_ebook::VisualItemKind::Spacer | uipod_ebook::VisualItemKind::PageBreak => {}
        uipod_ebook::VisualItemKind::TextLine {
            segments,
            is_quote,
            is_code,
            ..
        } => {
            if *is_code {
                ui.plugin_fill_rect(
                    col_x - spec.code_pad_x,
                    top_y + 1.0,
                    col_w + spec.code_pad_x * 2.0,
                    (item_h - 2.0).max(4.0),
                    4.0,
                    t.fg1_rgb,
                );
            }
            if *is_quote {
                ui.plugin_fill_rect(col_x + 4.0, top_y, spec.quote_bar_w, item_h, 2.0, t.fg2_rgb);
            }
            let cy = top_y + item_h * 0.5;
            for seg in segments {
                let sx = col_x + seg.x_rel;
                if let Some(fn_idx) = seg.footnote_idx {
                    let is_focused = focused_fn == Some(fn_idx);
                    let pill_h = (seg.font_size + 8.0).min(item_h - 2.0);
                    let pill_y = cy - pill_h * 0.5;
                    let pill_w = (seg.width - 2.0).max(16.0);
                    if is_focused {
                        ui.plugin_fill_rect(
                            sx + 1.0,
                            pill_y,
                            pill_w,
                            pill_h,
                            spec.footnote_pill_radius,
                            t.fg_rgb,
                        );
                        ui.plugin_draw_text(
                            sx + 1.0 + pill_w * 0.5,
                            cy,
                            &seg.text,
                            seg.font_size,
                            3,
                            1,
                            t.bg_rgb,
                        );
                    } else {
                        ui.plugin_fill_rect(
                            sx + 1.0,
                            pill_y,
                            pill_w,
                            pill_h,
                            spec.footnote_pill_radius,
                            t.fg1_rgb,
                        );
                        ui.plugin_stroke_rect(
                            sx + 1.0,
                            pill_y,
                            pill_w,
                            pill_h,
                            spec.footnote_pill_radius,
                            2.0,
                            t.fg2_rgb,
                        );
                        ui.plugin_draw_text(
                            sx + 1.0 + pill_w * 0.5,
                            cy,
                            &seg.text,
                            seg.font_size,
                            3,
                            1,
                            t.fg_rgb,
                        );
                    }
                } else if let Some(badge) = seg.key_badge {
                    let mut surf = WasmKeyBadgeSurface(ui);
                    uipod_ebook::draw_inline_key_badge(
                        &mut surf,
                        badge,
                        sx,
                        cy,
                        seg.font_size,
                        item_h,
                        t.fg1_rgb,
                        t.fg_rgb,
                    );
                } else {
                    if seg.style == uipod_ebook::InlineStyle::Code && !*is_code {
                        let bh = (seg.font_size + 6.0).min(item_h - 2.0);
                        ui.plugin_fill_rect(
                            sx - 2.0,
                            cy - bh * 0.5,
                            seg.width + 4.0,
                            bh,
                            4.0,
                            t.fg1_rgb,
                        );
                    }
                    let color = match seg.style {
                        uipod_ebook::InlineStyle::Italic if !*is_code => t.fg2_rgb,
                        _ if *is_quote => t.fg2_rgb,
                        _ => t.fg_rgb,
                    };
                    ui.plugin_draw_text(sx, cy, &seg.text, seg.font_size, seg.weight, 0, color);
                }
            }
        }
        uipod_ebook::VisualItemKind::Illustration {
            image_idx,
            disp_w,
            disp_h,
            caption,
        } => {
            let iw = *disp_w as f32;
            let ih = *disp_h as f32;
            let ix = (col_x + (col_w - iw) * 0.5).round();
            let iy = (top_y + spec.image_v_pad).round();
            if let Some(entry) = session.rasterize_illustration(
                img_cache,
                *image_idx,
                *disp_w,
                *disp_h,
                t.bg_rgb,
                t.fg_rgb,
                t.fg1_rgb,
                t.fg2_rgb,
            ) {
                ui.plugin_draw_rgba_image(
                    entry.tex_key,
                    entry.width,
                    entry.height,
                    &entry.rgba,
                    ix,
                    iy,
                    iw,
                    ih,
                    spec.image_corner_radius,
                );
                ui.plugin_stroke_rect(
                    ix,
                    iy,
                    iw,
                    ih,
                    spec.image_corner_radius,
                    spec.image_border_stroke,
                    t.fg1_rgb,
                );
            }
            if !caption.is_empty() {
                ui.plugin_draw_text(
                    col_x + col_w * 0.5,
                    iy + ih + 16.0,
                    caption,
                    20.0,
                    1,
                    1,
                    t.fg2_rgb,
                );
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_wasm_footnote_card(
    ui: &mut UiEngine,
    session: &mut uipod_ebook::BookSession,
    t: ThemeColors,
    sw: f32,
    sh: f32,
    uk: bool,
    font: uipod_ebook::ReaderFont,
    fn_idx: usize,
    total_vis_fns: usize,
) {
    let Some(note) = session.footnote(fn_idx).cloned() else {
        return;
    };
    let spec = &uipod_ebook::READER_SPEC;
    let card_w = (sw - spec.fn_card_margin_x * 2.0).min(spec.fn_card_max_w);
    let scrollbar_reserve = 28.0;
    let inner_w = (card_w - spec.fn_card_pad_x * 2.0 - scrollbar_reserve).max(160.0);
    let body_fsz = spec.fn_body_font.max(26.0);
    let line_h = (body_fsz * 1.36).round();
    let body_style = font.style_flag();

    let wrapped =
        uipod_ebook::wrap_footnote_lines(&note.paragraphs, body_fsz, inner_w, |txt, sz, w| {
            session.metrics.measure_text(txt, sz, w | body_style)
        });

    let max_card_h = (sh * spec.fn_card_max_h_ratio).clamp(220.0, 520.0);
    let header_band_h = 56.0;
    let bottom_pad_h = 22.0;
    let max_body_lines =
        (((max_card_h - header_band_h - bottom_pad_h) / line_h).floor() as usize).max(2);
    let vis_lines = wrapped.len().min(max_body_lines);
    let max_scroll = wrapped.len().saturating_sub(vis_lines);
    if session.view.footnote_scroll_line > max_scroll {
        session.view.footnote_scroll_line = max_scroll;
    }

    let body_h = (vis_lines as f32) * line_h;
    let card_h = header_band_h + body_h + bottom_pad_h;
    let card_x = ((sw - card_w) * 0.5).round();
    let card_y = ((sh - card_h) * 0.5).round();

    {
        let mut c = WasmUiCanvas(ui, t);
        draw_popup_card_frame(&mut c, to_sdk_theme(t), card_x, card_y, card_w, card_h);
    }

    let title_str = format!("{} {}", tr(uk, "Footnote", "Виноска"), note.title);
    ui.plugin_draw_text(
        card_x + spec.fn_card_pad_x,
        card_y + 28.0,
        &title_str,
        spec.fn_title_font.max(28.0),
        3,
        0,
        t.fg_rgb,
    );
    if total_vis_fns > 1 {
        let idx_lbl = format!(
            "{}/{}",
            session.view.focused_fn_slot.min(total_vis_fns - 1) + 1,
            total_vis_fns
        );
        ui.plugin_draw_text(
            card_x + card_w - spec.fn_card_pad_x,
            card_y + 28.0,
            &idx_lbl,
            24.0,
            2,
            2,
            t.fg2_rgb,
        );
    }
    ui.plugin_draw_line(
        card_x + spec.fn_card_pad_x,
        card_y + header_band_h - 4.0,
        card_x + card_w - spec.fn_card_pad_x,
        card_y + header_band_h - 4.0,
        2.0,
        t.fg1_rgb,
    );

    let body_top = card_y + header_band_h + 2.0;
    for (i, line) in wrapped
        .iter()
        .skip(session.view.footnote_scroll_line)
        .take(vis_lines)
        .enumerate()
    {
        if line.is_empty() {
            continue;
        }
        ui.plugin_draw_text(
            card_x + spec.fn_card_pad_x,
            body_top + (i as f32 + 0.5) * line_h,
            line,
            body_fsz,
            body_style,
            0,
            t.fg_rgb,
        );
    }

    if max_scroll > 0 {
        ui.plugin_draw_scrollbar(
            t,
            card_x + card_w - spec.fn_card_pad_x - 12.0,
            body_top,
            12.0,
            body_h,
            wrapped.len(),
            session.view.footnote_scroll_line,
            vis_lines,
        );
    }
}

/* ============================================================================
 * 7. MUSIC QUIZ — 1:1 with `plugins/music-quiz/src/lib.rs`
 * ========================================================================== */
#[derive(Clone, Copy, PartialEq, Eq)]
enum QuizTimer {
    Sec15,
    Sec10,
    Off,
}

impl QuizTimer {
    fn sec(self) -> Option<f32> {
        match self {
            Self::Sec15 => Some(15.0),
            Self::Sec10 => Some(10.0),
            Self::Off => None,
        }
    }
    fn next(self) -> Self {
        match self {
            Self::Sec15 => Self::Sec10,
            Self::Sec10 => Self::Off,
            Self::Off => Self::Sec15,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum QuizLength {
    Endless,
    Rounds10,
    Rounds20,
}

impl QuizLength {
    fn limit(self) -> Option<u32> {
        match self {
            Self::Endless => None,
            Self::Rounds10 => Some(10),
            Self::Rounds20 => Some(20),
        }
    }
    fn next(self) -> Self {
        match self {
            Self::Endless => Self::Rounds10,
            Self::Rounds10 => Self::Rounds20,
            Self::Rounds20 => Self::Endless,
        }
    }
}

#[derive(Clone, Debug)]
pub struct WasmQuizTrack {
    pub label: String,
    pub duration_ms: u32,
    pub host_track_idx: usize,
}

const WASM_QUIZ_HELP: PluginHelpContent = PluginHelpContent {
    title_en: "Music Quiz — Help",
    title_uk: "Вгадай мелодію — Довідка",
    controls: &[
        HelpControl {
            key_en: "{UP} / {DOWN}",
            key_uk: "{UP} / {DOWN}",
            action_en: "Select answer card",
            action_uk: "Обрати варіант відповіді",
        },
        HelpControl {
            key_en: "{A}",
            key_uk: "{A}",
            action_en: "Confirm answer / Next round",
            action_uk: "Підтвердити / Далі",
        },
        HelpControl {
            key_en: "{X}",
            key_uk: "{X}",
            action_en: "Play another snippet",
            action_uk: "Інший уривок треку",
        },
        HelpControl {
            key_en: "{START} / {MENU}",
            key_uk: "{START} / {MENU}",
            action_en: "Quiz options & timer",
            action_uk: "Меню вікторини і таймер",
        },
    ],
    rules_en: &[
        "Listen to a random mid-song snippet from your queue or music library.",
        "Pick the matching Artist — Title card before the round timer expires.",
    ],
    rules_uk: &[
        "Прослухайте випадковий уривок треку з черги або медіатеки.",
        "Оберіть правильного Виконавця й Назву до завершення таймера раунду.",
    ],
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum QuizPhase {
    SelectSource { sel: usize },
    Guessing,
    Reveal { picked: Option<usize>, won: bool },
    Summary,
}

pub struct MusicQuizGame {
    queue_pool: Vec<WasmQuizTrack>,
    library_pool: Vec<WasmQuizTrack>,
    active_pool: Vec<WasmQuizTrack>,
    deck: Vec<usize>,
    deck_pos: usize,
    target_pool_idx: usize,
    choice_labels: [String; 4],
    correct_slot: usize,
    cursor: usize,
    score: u32,
    best: u32,
    round: u32,
    timer_cfg: QuizTimer,
    len_cfg: QuizLength,
    elapsed_sec: f32,
    reveal_rem: f32,
    phase: QuizPhase,
    eq_bars: [f32; 12],
    needs_snippet: bool,
    menu_sel: Option<usize>,
    summary_popup: NativeConfirmPopup,
    was_playing_before_menu: bool,
    pub splash: Option<(String, f32)>,
    rng: Rng64,
}

impl MusicQuizGame {
    pub fn new_with_sources(
        queue_tracks: &[WasmQuizTrack],
        library_tracks: &[WasmQuizTrack],
    ) -> Self {
        let mut queue_pool: Vec<WasmQuizTrack> = Vec::new();
        for qt in queue_tracks {
            if !queue_pool
                .iter()
                .any(|x| x.label.eq_ignore_ascii_case(&qt.label))
            {
                queue_pool.push(qt.clone());
            }
        }
        let mut library_pool: Vec<WasmQuizTrack> = Vec::new();
        for lt in library_tracks {
            if !library_pool
                .iter()
                .any(|x| x.label.eq_ignore_ascii_case(&lt.label))
            {
                library_pool.push(lt.clone());
            }
        }

        let init_sel = if queue_pool.len() >= 4 { 0 } else { 1 };
        Self {
            queue_pool,
            library_pool,
            active_pool: Vec::new(),
            deck: Vec::new(),
            deck_pos: 0,
            target_pool_idx: 0,
            choice_labels: std::array::from_fn(|_| String::new()),
            correct_slot: 0,
            cursor: 0,
            score: 0,
            best: 0,
            round: 1,
            timer_cfg: QuizTimer::Sec15,
            len_cfg: QuizLength::Endless,
            elapsed_sec: 0.0,
            reveal_rem: 0.0,
            phase: QuizPhase::SelectSource { sel: init_sel },
            eq_bars: [0.12; 12],
            needs_snippet: false,
            menu_sel: None,
            summary_popup: NativeConfirmPopup::default(),
            was_playing_before_menu: false,
            splash: None,
            rng: Rng64::new(0x01C0_5123_9E37_79B9),
        }
    }

    fn begin_source(&mut self, use_queue: bool, uk: bool) -> bool {
        if use_queue {
            if self.queue_pool.is_empty() {
                self.splash = Some((tr(uk, "Queue is empty", "Черга порожня").into(), 1.5));
                return false;
            }
            self.active_pool = self.queue_pool.clone();
        } else {
            let mut pool = self.library_pool.clone();
            let fallbacks = [
                ("Cyberia 99 - AquaBIOS 2000", 23_220u32, 0usize),
                ("NetRunner 2000 - Chrome Breakbeat (Y2K Mix)", 23_325, 1),
                ("Vector 99 - No Other Possibility (2000)", 52_723, 2),
                ("subplaid - distortedspaceship", 65_907, 3),
            ];
            for (lbl, dur, h_idx) in fallbacks {
                if pool.len() >= 4 {
                    break;
                }
                if !pool.iter().any(|p| p.label.eq_ignore_ascii_case(lbl)) {
                    pool.push(WasmQuizTrack {
                        label: lbl.to_string(),
                        duration_ms: dur,
                        host_track_idx: h_idx,
                    });
                }
            }
            self.active_pool = pool;
        }

        self.deck = (0..self.active_pool.len()).collect();
        for i in (1..self.deck.len()).rev() {
            let j = self.rng.range(i + 1);
            self.deck.swap(i, j);
        }
        self.deck_pos = 0;
        self.score = 0;
        self.round = 1;
        self.setup_round(uk);
        true
    }

    fn setup_round(&mut self, uk: bool) {
        if self.active_pool.is_empty() {
            return;
        }
        if self.deck_pos >= self.deck.len() {
            for i in (1..self.deck.len()).rev() {
                let j = self.rng.range(i + 1);
                self.deck.swap(i, j);
            }
            self.deck_pos = 0;
        }
        let target = self.deck[self.deck_pos];
        self.deck_pos += 1;
        self.target_pool_idx = target;

        let mut labels = vec![self.active_pool[target].label.clone()];
        let push_from = |src: &[WasmQuizTrack], labels: &mut Vec<String>, rng: &mut Rng64| {
            if src.is_empty() || labels.len() >= 4 {
                return;
            }
            for _ in 0..128 {
                if labels.len() >= 4 {
                    break;
                }
                let cand = &src[rng.range(src.len())].label;
                if !labels.iter().any(|x| x.eq_ignore_ascii_case(cand)) {
                    labels.push(cand.clone());
                }
            }
            for item in src {
                if labels.len() >= 4 {
                    break;
                }
                if !labels.iter().any(|x| x.eq_ignore_ascii_case(&item.label)) {
                    labels.push(item.label.clone());
                }
            }
        };

        push_from(&self.active_pool, &mut labels, &mut self.rng);
        if labels.len() < 4 {
            push_from(&self.library_pool, &mut labels, &mut self.rng);
        }
        let mut pad_n = 1usize;
        while labels.len() < 4 {
            let fb = if uk {
                format!("Невідомий виконавець - Таємний трек {pad_n}")
            } else {
                format!("Unknown Artist - Mystery Track {pad_n}")
            };
            pad_n += 1;
            if !labels.iter().any(|x| x.eq_ignore_ascii_case(&fb)) {
                labels.push(fb);
            }
        }

        let mut order = [0usize, 1, 2, 3];
        for i in (1..4).rev() {
            let j = self.rng.range(i + 1);
            order.swap(i, j);
        }
        self.correct_slot = order.iter().position(|&x| x == 0).unwrap_or(0);
        self.choice_labels = [
            labels[order[0]].clone(),
            labels[order[1]].clone(),
            labels[order[2]].clone(),
            labels[order[3]].clone(),
        ];
        self.cursor = 0;
        self.elapsed_sec = 0.0;
        self.reveal_rem = 0.0;
        self.phase = QuizPhase::Guessing;
        self.needs_snippet = true;
    }

    fn snippet_offset_ms(&mut self, pool_idx: usize) -> u32 {
        let dur = self
            .active_pool
            .get(pool_idx)
            .map(|t| t.duration_ms)
            .unwrap_or(23_000);
        let lo = (dur as f32 * 0.20) as u32;
        let span = ((dur as f32 * 0.45) as u32).max(1_000);
        lo + (self.rng.next_u32() % span)
    }

    fn update(
        &mut self,
        dt: f32,
        pressed: u32,
        pcm: &[i16],
        audio: AudioSnapshot<'_>,
        uk: bool,
    ) -> PluginAction {
        if let Some((_, ref mut rem)) = self.splash {
            *rem -= dt;
            if *rem <= 0.0 {
                self.splash = None;
            }
        }

        if let Some(mut sel) = self.menu_sel {
            let is_source_screen = matches!(self.phase, QuizPhase::SelectSource { .. });
            let row_count = if is_source_screen { 3 } else { 6 };
            let (back, act, _) = nav_menu_input(pressed, &mut sel, row_count);
            self.menu_sel = Some(sel);
            if back || (pressed & btn::START) != 0 {
                self.menu_sel = None;
                if self.was_playing_before_menu {
                    return PluginAction::SetPlaying(true);
                }
                return PluginAction::Click;
            }
            if act && (pressed & btn::A) != 0 {
                if is_source_screen {
                    match sel {
                        0 => self.menu_sel = None,
                        1 => {
                            return PluginAction::OpenHelp {
                                title: WASM_QUIZ_HELP.header_title(uk),
                                body: WASM_QUIZ_HELP.format_markdown(uk),
                            };
                        }
                        _ => return PluginAction::Exit,
                    }
                } else {
                    match sel {
                        0 => {
                            self.menu_sel = None;
                            if self.was_playing_before_menu {
                                return PluginAction::SetPlaying(true);
                            }
                        }
                        1 => {
                            self.menu_sel = None;
                            self.summary_popup.close();
                            let def_sel = if self.queue_pool.len() >= 4 { 0 } else { 1 };
                            self.phase = QuizPhase::SelectSource { sel: def_sel };
                        }
                        2 => self.timer_cfg = self.timer_cfg.next(),
                        3 => self.len_cfg = self.len_cfg.next(),
                        4 => {
                            return PluginAction::OpenHelp {
                                title: WASM_QUIZ_HELP.header_title(uk),
                                body: WASM_QUIZ_HELP.format_markdown(uk),
                            };
                        }
                        _ => return PluginAction::Exit,
                    }
                }
                return PluginAction::Click;
            }
            return PluginAction::Continue;
        }

        if let QuizPhase::SelectSource { mut sel } = self.phase {
            if (pressed & btn::B) != 0 {
                return PluginAction::Exit;
            }
            if (pressed & btn::MENU) != 0 {
                self.was_playing_before_menu = false;
                self.menu_sel = Some(0);
                return PluginAction::Click;
            }
            if (pressed & (btn::UP | btn::DOWN)) != 0 {
                sel = 1 - sel;
                self.phase = QuizPhase::SelectSource { sel };
                return PluginAction::Click;
            }
            if (pressed & (btn::A | btn::START)) != 0 {
                let _ = self.begin_source(sel == 0, uk);
                return PluginAction::Click;
            }
            return PluginAction::Continue;
        }

        if (pressed & (btn::START | btn::MENU)) != 0 {
            self.was_playing_before_menu = audio.playing;
            self.menu_sel = Some(0);
            if audio.playing {
                return PluginAction::SetPlaying(false);
            }
            return PluginAction::Click;
        }

        // Animate 12-bar live audio mystery equalizer
        let frames = pcm.len() / 2;
        if frames >= 24 {
            let chunk = frames / 12;
            for (b, slot) in self.eq_bars.iter_mut().enumerate() {
                let s0 = b * chunk;
                let s1 = ((b + 1) * chunk).min(frames);
                let mut peak = 0.0f32;
                for f in s0..s1 {
                    let l = (pcm[2 * f] as f32).abs() / 32768.0;
                    let r = (pcm[2 * f + 1] as f32).abs() / 32768.0;
                    peak = peak.max(0.5 * (l + r));
                }
                let tgt = (peak * 2.6).clamp(0.10, 1.0);
                *slot += (tgt - *slot) * 0.38;
            }
        } else {
            for slot in &mut self.eq_bars {
                *slot = (*slot * 0.88).max(0.08);
            }
        }

        if matches!(self.phase, QuizPhase::Summary) {
            if !self.summary_popup.open {
                let max_r = self.len_cfg.limit().unwrap_or(self.round);
                let stats = format!(
                    "{}: {}/{}  •  {}: {}",
                    tr(uk, "Score", "Рахунок"),
                    self.score,
                    max_r,
                    tr(uk, "Best", "Рекорд"),
                    self.best
                );
                self.summary_popup.open_result(
                    tr(uk, "Quiz Complete!", "Гру завершено!"),
                    &stats,
                    &[tr(uk, "Play Again", "Ще раз"), tr(uk, "Exit", "Вихід")],
                );
            }
            match self.summary_popup.handle_input(map_wasm_mask(pressed)) {
                PopupAction::Selected(0) => {
                    self.summary_popup.close();
                    self.score = 0;
                    self.round = 1;
                    self.setup_round(uk);
                    return PluginAction::Click;
                }
                PopupAction::Selected(_) => return PluginAction::Exit,
                PopupAction::Moved => return PluginAction::Click,
                PopupAction::None | PopupAction::Cancelled => return PluginAction::Continue,
            }
        }

        if self.needs_snippet {
            self.needs_snippet = false;
            let host_idx = self
                .active_pool
                .get(self.target_pool_idx)
                .map(|t| t.host_track_idx)
                .unwrap_or(0);
            let pos = self.snippet_offset_ms(self.target_pool_idx);
            return PluginAction::PlayTrackAt(host_idx, pos);
        }

        if matches!(self.phase, QuizPhase::Reveal { .. }) {
            self.reveal_rem -= dt;
            if self.reveal_rem <= 0.0 || (pressed & btn::A) != 0 {
                if let Some(lim) = self.len_cfg.limit() {
                    if self.round >= lim {
                        self.phase = QuizPhase::Summary;
                        return PluginAction::Continue;
                    }
                }
                self.round += 1;
                self.setup_round(uk);
            }
            return PluginAction::Continue;
        }

        if (pressed & btn::UP) != 0 {
            self.cursor = (self.cursor + 3) % 4;
        } else if (pressed & btn::DOWN) != 0 {
            self.cursor = (self.cursor + 1) % 4;
        } else if (pressed & btn::X) != 0 {
            let host_idx = self
                .active_pool
                .get(self.target_pool_idx)
                .map(|t| t.host_track_idx)
                .unwrap_or(0);
            let pos = self.snippet_offset_ms(self.target_pool_idx);
            return PluginAction::PlayTrackAt(host_idx, pos);
        } else if (pressed & btn::A) != 0 {
            let won = self.cursor == self.correct_slot;
            if won {
                self.score += 1;
                self.best = self.best.max(self.score);
            }
            self.phase = QuizPhase::Reveal {
                picked: Some(self.cursor),
                won,
            };
            self.reveal_rem = 1.5;
            return PluginAction::Click;
        }

        self.elapsed_sec += dt;
        if let Some(lim_s) = self.timer_cfg.sec() {
            if self.elapsed_sec >= lim_s {
                self.phase = QuizPhase::Reveal {
                    picked: None,
                    won: false,
                };
                self.reveal_rem = 1.5;
            }
        }
        PluginAction::Continue
    }

    fn render(&self, ui: &mut UiEngine, t: ThemeColors, header: &HeaderState<'_>, uk: bool) {
        if let Some(sel) = self.menu_sel {
            if matches!(self.phase, QuizPhase::SelectSource { .. }) {
                let rows = [
                    PluginMenuRow::action(tr(uk, "Continue", "Продовжити")),
                    PluginMenuRow::submenu(tr(uk, "Help", "Довідка")),
                    PluginMenuRow::action(tr(uk, "Exit", "Вихід")),
                ];
                render_native_plugin_menu(
                    ui,
                    t,
                    header,
                    tr(uk, "Music Quiz", "Вгадай мелодію"),
                    &rows,
                    sel,
                );
                return;
            }
            let timer_lbl = match self.timer_cfg {
                QuizTimer::Sec15 => tr(uk, "15s", "15с"),
                QuizTimer::Sec10 => tr(uk, "10s", "10с"),
                QuizTimer::Off => tr(uk, "Off", "Вимк."),
            };
            let len_lbl = match self.len_cfg {
                QuizLength::Endless => tr(uk, "Endless", "Нескінченно"),
                QuizLength::Rounds10 => "10",
                QuizLength::Rounds20 => "20",
            };
            let rows = [
                PluginMenuRow::action(tr(uk, "Continue", "Продовжити")),
                PluginMenuRow::action(tr(uk, "New Game", "Нова гра")),
                PluginMenuRow::option(tr(uk, "Round Timer", "Таймер раунду"), timer_lbl),
                PluginMenuRow::option(tr(uk, "Game Length", "Кількість раундів"), len_lbl),
                PluginMenuRow::submenu(tr(uk, "Help", "Довідка")),
                PluginMenuRow::action(tr(uk, "Exit", "Вихід")),
            ];
            render_native_plugin_menu(
                ui,
                t,
                header,
                tr(uk, "Music Quiz", "Вгадай мелодію"),
                &rows,
                sel,
            );
            return;
        }

        ui.plugin_begin(t, t.bg_rgb, Some(header));
        let sw = 1024.0f32;
        let cx = sw * 0.5;
        let inner_w = sw - 64.0;

        if let QuizPhase::SelectSource { sel } = self.phase {
            ui.plugin_draw_text(
                cx,
                224.0,
                tr(uk, "Choose Quiz Source", "Оберіть джерело вікторини"),
                34.0,
                3,
                1,
                t.fg_rgb,
            );
            let opt0 = format!(
                "{} ({})",
                tr(
                    uk,
                    "Play with Current Queue",
                    "Грати з поточною чергою"
                ),
                self.queue_pool.len()
            );
            let opt1 = format!(
                "{} ({})",
                tr(uk, "All Library", "Уся медіатека"),
                self.library_pool.len()
            );
            let opts = [&opt0, &opt1];
            let card_h = 116.0f32;
            let gap = 24.0f32;
            let top_y = 296.0f32;
            for (idx, lbl) in opts.iter().enumerate() {
                let cy = top_y + (idx as f32) * (card_h + gap);
                let (fill_c, border_c, border_w, txt_c) = if idx == sel {
                    (t.fg_rgb, t.fg_rgb, 0.0, t.bg_rgb)
                } else {
                    (t.bg_rgb, t.fg1_rgb, 3.0, t.fg_rgb)
                };
                ui.plugin_fill_rect(32.0, cy, inner_w, card_h, 18.0, fill_c);
                if border_w > 0.0 {
                    ui.plugin_stroke_rect(32.0, cy, inner_w, card_h, 18.0, border_w, border_c);
                }
                ui.plugin_draw_text(cx, cy + card_h * 0.5, lbl, 32.0, 2, 1, txt_c);
            }
            return;
        }

        let hud_x = 32.0f32;
        let hud_y = CONTENT_TOP_Y;
        let hud_h = 110.0f32;
        ui.plugin_stroke_rect(hud_x, hud_y, inner_w, hud_h, 18.0, 3.0, t.fg1_rgb);

        let round_lbl = match self.len_cfg.limit() {
            Some(lim) => format!("{} {}/{}", tr(uk, "Round", "Раунд"), self.round, lim),
            None => format!("{} {}", tr(uk, "Round", "Раунд"), self.round),
        };
        ui.plugin_draw_text(hud_x + 26.0, hud_y + 36.0, &round_lbl, 30.0, 3, 0, t.fg_rgb);

        let (status_txt, status_col, status_wt) = match self.phase {
            QuizPhase::Guessing => (
                tr(uk, "Guess the Track", "Вгадайте трек"),
                t.fg2_rgb,
                1,
            ),
            QuizPhase::Reveal { won: true, .. } => (
                tr(uk, "Correct! +1 point", "Правильно! +1 очко"),
                t.fg_rgb,
                3,
            ),
            QuizPhase::Reveal { picked: None, .. } => {
                (tr(uk, "Time's up!", "Час вийшов!"), t.fg_rgb, 3)
            }
            QuizPhase::Reveal { won: false, .. } => {
                (tr(uk, "Wrong answer!", "Неправильно!"), t.fg_rgb, 3)
            }
            QuizPhase::Summary => (
                tr(uk, "Quiz Complete!", "Гру завершено!"),
                t.fg_rgb,
                3,
            ),
            QuizPhase::SelectSource { .. } => ("", t.fg_rgb, 1),
        };
        ui.plugin_draw_text(
            hud_x + 26.0,
            hud_y + 78.0,
            status_txt,
            26.0,
            status_wt,
            0,
            status_col,
        );

        // Center 12-bar live audio equalizer pill
        let eq_total_w = 12.0 * 10.0 + 11.0 * 6.0;
        let eq_x0 = (sw - eq_total_w) * 0.5;
        let eq_base_y = hud_y + hud_h - 18.0;
        for (i, &amp) in self.eq_bars.iter().enumerate() {
            let bx = eq_x0 + (i as f32) * 16.0;
            let bh = (amp * 74.0).max(8.0);
            let col = if amp > 0.62 {
                t.fg_rgb
            } else if amp > 0.30 {
                t.fg2_rgb
            } else {
                t.fg1_rgb
            };
            ui.plugin_fill_rect(bx, eq_base_y - bh, 10.0, bh, 4.0, col);
        }

        let score_lbl = format!("{}: {}", tr(uk, "Score", "Рахунок"), self.score);
        ui.plugin_draw_text(
            hud_x + inner_w - 26.0,
            hud_y + 36.0,
            &score_lbl,
            32.0,
            3,
            2,
            t.fg_rgb,
        );
        let best_lbl = format!("{}: {}", tr(uk, "Best", "Рекорд"), self.best);
        ui.plugin_draw_text(
            hud_x + inner_w - 26.0,
            hud_y + 78.0,
            &best_lbl,
            26.0,
            1,
            2,
            t.fg2_rgb,
        );

        let bar_y = hud_y + hud_h + 14.0;
        let progress = match (self.phase, self.timer_cfg.sec()) {
            (QuizPhase::Guessing, Some(lim)) => (1.0 - self.elapsed_sec / lim).clamp(0.0, 1.0),
            (QuizPhase::Reveal { .. }, Some(_)) => 0.0,
            _ => (self.elapsed_sec / 10.0).fract(),
        };
        ui.plugin_draw_progress_bar(t, 32.0, bar_y, inner_w, 22.0, progress);

        let cards_top = bar_y + 36.0;
        let card_h = 96.0f32;
        let card_gap = 14.0f32;
        for slot in 0..4usize {
            let cy = cards_top + (slot as f32) * (card_h + card_gap);
            let song_lbl = self.choice_labels[slot].as_str();

            let (fill_c, border_c, border_w, txt_c, badge_bg, badge_fg, right_tag) =
                match self.phase {
                    QuizPhase::Guessing | QuizPhase::SelectSource { .. } => {
                        if slot == self.cursor {
                            (t.fg_rgb, t.fg_rgb, 0.0, t.bg_rgb, t.bg_rgb, t.fg_rgb, None)
                        } else {
                            (t.bg_rgb, t.fg1_rgb, 3.0, t.fg_rgb, t.fg1_rgb, t.bg_rgb, None)
                        }
                    }
                    QuizPhase::Reveal { picked, won } => {
                        if slot == self.correct_slot {
                            (
                                t.fg_rgb,
                                t.fg2_rgb,
                                4.0,
                                t.bg_rgb,
                                t.bg_rgb,
                                t.fg_rgb,
                                Some(if won { "+1" } else { "✓" }),
                            )
                        } else if picked == Some(slot) {
                            (
                                t.fg1_rgb,
                                t.fg2_rgb,
                                3.0,
                                t.fg_rgb,
                                t.fg2_rgb,
                                t.bg_rgb,
                                Some("✕"),
                            )
                        } else {
                            (t.bg_rgb, t.fg1_rgb, 2.0, t.fg2_rgb, t.fg1_rgb, t.bg_rgb, None)
                        }
                    }
                    QuizPhase::Summary => {
                        (t.bg_rgb, t.fg1_rgb, 2.0, t.fg_rgb, t.fg1_rgb, t.bg_rgb, None)
                    }
                };

            ui.plugin_fill_rect(32.0, cy, inner_w, card_h, 18.0, fill_c);
            if border_w > 0.0 {
                ui.plugin_stroke_rect(32.0, cy, inner_w, card_h, 18.0, border_w, border_c);
            }

            ui.plugin_fill_rect(54.0, cy + 23.0, 50.0, 50.0, 12.0, badge_bg);
            ui.plugin_draw_text(
                79.0,
                cy + card_h * 0.5,
                &(slot + 1).to_string(),
                28.0,
                3,
                1,
                badge_fg,
            );

            ui.plugin_draw_text(124.0, cy + card_h * 0.5, song_lbl, 28.0, 2, 0, txt_c);
            if let Some(tag) = right_tag {
                ui.plugin_draw_text(
                    32.0 + inner_w - 28.0,
                    cy + card_h * 0.5,
                    tag,
                    30.0,
                    3,
                    2,
                    txt_c,
                );
            }
        }

        if self.summary_popup.open {
            let mut c = WasmUiCanvas(ui, t);
            self.summary_popup.draw(&mut c, to_sdk_theme(t));
        }
    }
}

/* ============================================================================
 * 8. SOUND RACER — 1:1 with `plugins/sound-racer/src/lib.rs`
 * ========================================================================== */
#[path = "../../../plugins/sound-racer/src/sprites.rs"]
mod sprites;
#[path = "../../../plugins/sound-racer/src/highway.rs"]
mod highway;

const SR_VX: f32 = highway::VIEW_X;
const SR_VY: f32 = highway::VIEW_Y;
const SR_VW: f32 = highway::VIEW_W;
const SR_VH: f32 = highway::VIEW_H;
const SR_OBSTACLE_MIN_Z_VIS: f32 = highway::OBSTACLE_MIN_Z_VIS;
const SR_HIT_BLINK_DURATION_SEC: f32 = 0.42;
const SR_HIT_BLINK_PERIOD_MS: u64 = 60;

#[derive(Clone, Copy, PartialEq, Eq)]
enum SrBlockKind {
    Heavy,
    Medium,
    Light,
    Spike,
}

#[derive(Clone, Copy)]
struct SrBlock {
    lane: usize,
    z: f32,
    kind: SrBlockKind,
}

const WASM_RACER_HELP: PluginHelpContent = PluginHelpContent {
    title_en: "Sound Racer — Help",
    title_uk: "Sound Racer — Довідка",
    controls: &[
        HelpControl {
            key_en: "{LEFT} / {RIGHT}",
            key_uk: "{LEFT} / {RIGHT}",
            action_en: "Switch highway lane",
            action_uk: "Змінити смугу траси",
        },
        HelpControl {
            key_en: "{A}",
            key_uk: "{A}",
            action_en: "Jump / Start paused track",
            action_uk: "Стрибок / Увімкнути трек",
        },
        HelpControl {
            key_en: "{START} / {MENU}",
            key_uk: "{START} / {MENU}",
            action_en: "Pause, tracks & options",
            action_uk: "Пауза, треки та опції",
        },
    ],
    rules_en: &[
        "Catch rhythm blocks on the 3-lane highway synced to your active track.",
        "Match 3+ blocks in the Collector matrix for cluster bonuses; jump over X-spikes.",
    ],
    rules_uk: &[
        "Ловіть ритм-блоки на 3-смуговій трасі під поточний музичний трек.",
        "Збирайте 3+ блоки в Колекторі для бонусів і перестрибуйте шипи з хрестиком.",
    ],
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum SrMenu {
    Launch { sel: usize },
    None,
    Main { sel: usize },
    Options { sel: usize },
}

pub struct SoundRacerGame {
    lane: usize,
    ship_pos: f32,
    jump_rem: f32,
    hit_blink_rem: f32,
    blocks: Vec<SrBlock>,
    tray: [[u8; 7]; 3],
    matched_mask: [[bool; 7]; 3],
    fuse_rem: Option<f32>,
    score: u32,
    hi_score: u32,
    chain: u32,
    streak_hits: u32,
    cluster_mode: bool,
    difficulty: u8, // 0=Chill, 1=Normal, 2=Pro
    energy_avg: f32,
    spawn_cd: f32,
    scroll_phase: f32,
    road_curve: f32,
    target_curve: f32,
    intensity: f32,
    live_bars: [f32; 16],
    live_kick: f32,
    now_ms: u64,
    launch_pos_ms: u32,
    track_display: String,
    cur_pos_ms: u32,
    cur_dur_ms: u32,
    was_playing_before_menu: bool,
    menu: SrMenu,
    callout: Option<(String, f32)>,
    splash: Option<(String, f32)>,
    rng: Rng64,
    elevation: highway::ElevationController,
    roadside: highway::RoadsideController,
    sprites: sprites::CarSpriteCache,
}

struct WasmRoadCanvas<'a>(&'a mut UiEngine);

impl highway::RoadCanvas for WasmRoadCanvas<'_> {
    #[inline]
    fn fill_rect(&mut self, x: f32, y: f32, w: f32, h: f32, radius: f32, rgb: u32) {
        self.0.plugin_fill_rect(x, y, w, h, radius, rgb);
    }

    #[inline]
    fn stroke_rect(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        stroke_w: f32,
        rgb: u32,
    ) {
        self.0.plugin_stroke_rect(x, y, w, h, radius, stroke_w, rgb);
    }

    #[inline]
    fn fill_circle(&mut self, cx: f32, cy: f32, r: f32, rgb: u32) {
        self.0.plugin_fill_circle(cx, cy, r, rgb);
    }

    #[inline]
    fn draw_line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, stroke_w: f32, rgb: u32) {
        self.0.plugin_draw_line(x0, y0, x1, y1, stroke_w, rgb);
    }

    #[inline]
    fn draw_rgba(
        &mut self,
        tex_key: u64,
        src_w: u32,
        src_h: u32,
        rgba: &[u8],
        dst_x: f32,
        dst_y: f32,
        dst_w: f32,
        dst_h: f32,
        radius: f32,
    ) {
        self.0.plugin_draw_rgba_image(
            tex_key, src_w, src_h, rgba, dst_x, dst_y, dst_w, dst_h, radius,
        );
    }
}

impl SoundRacerGame {
    fn new(pos_ms: u32) -> Self {
        Self {
            lane: 1,
            ship_pos: 1.0,
            jump_rem: 0.0,
            hit_blink_rem: 0.0,
            blocks: Vec::new(),
            tray: [[0; 7]; 3],
            matched_mask: [[false; 7]; 3],
            fuse_rem: None,
            score: 0,
            hi_score: 0,
            chain: 1,
            streak_hits: 0,
            cluster_mode: false,
            difficulty: 1,
            energy_avg: 0.08,
            spawn_cd: 0.22,
            scroll_phase: 0.0,
            road_curve: 0.0,
            target_curve: 0.0,
            intensity: 0.35,
            live_bars: [0.0; 16],
            live_kick: 0.0,
            now_ms: 0,
            launch_pos_ms: pos_ms,
            track_display: String::new(),
            cur_pos_ms: pos_ms,
            cur_dur_ms: 0,
            was_playing_before_menu: true,
            menu: SrMenu::Launch { sel: 0 },
            callout: None,
            splash: None,
            rng: Rng64::new(0x50AD_4ACE_CAFE_1234),
            elevation: highway::ElevationController::new(),
            roadside: highway::RoadsideController::new(),
            sprites: sprites::CarSpriteCache::new(),
        }
    }

    fn reset_run(&mut self) {
        self.score = 0;
        self.chain = 1;
        self.streak_hits = 0;
        self.hit_blink_rem = 0.0;
        self.blocks.clear();
        self.tray = [[0; 7]; 3];
        self.matched_mask = [[false; 7]; 3];
        self.fuse_rem = None;
        self.elevation.reset();
        self.roadside.reset();
    }

    fn recompute_matches(&mut self) {
        self.matched_mask = [[false; 7]; 3];
        let mut visited = [[false; 7]; 3];
        let mut any = false;
        for c in 0..3 {
            for r in 0..7 {
                let v = self.tray[c][r];
                if v == 0 || v == 4 || visited[c][r] {
                    continue;
                }
                let mut st = vec![(c, r)];
                let mut comp = Vec::new();
                visited[c][r] = true;
                while let Some((cc, cr)) = st.pop() {
                    comp.push((cc, cr));
                    for (dc, dr) in [(-1i32, 0), (1, 0), (0, -1), (0, 1)] {
                        let nc = cc as i32 + dc;
                        let nr = cr as i32 + dr;
                        if (0..3).contains(&nc) && (0..7).contains(&nr) {
                            let (uc, ur) = (nc as usize, nr as usize);
                            if !visited[uc][ur] && self.tray[uc][ur] == v {
                                visited[uc][ur] = true;
                                st.push((uc, ur));
                            }
                        }
                    }
                }
                if comp.len() >= 3 {
                    any = true;
                    for (mc, mr) in comp {
                        self.matched_mask[mc][mr] = true;
                    }
                }
            }
        }
        if any {
            if self.fuse_rem.is_none() {
                self.fuse_rem = Some(0.32);
            }
        } else {
            self.fuse_rem = None;
        }
    }

    fn push_tray(&mut self, col: usize, kind: SrBlockKind) -> bool {
        let code = match kind {
            SrBlockKind::Heavy => 1,
            SrBlockKind::Medium => 2,
            SrBlockKind::Light => 3,
            SrBlockKind::Spike => 4,
        };
        for r in 0..7 {
            if self.tray[col][r] == 0 {
                self.tray[col][r] = code;
                self.recompute_matches();
                return false;
            }
        }
        self.tray[col] = [0; 7];
        self.recompute_matches();
        true
    }

    fn poll_cash_in(&mut self, dt: f32, force: bool) -> Option<(usize, u32)> {
        if let Some(ref mut rem) = self.fuse_rem {
            *rem -= dt;
            if !force && *rem > 0.0 {
                return None;
            }
        } else if !force {
            return None;
        }

        let mut cleared = 0usize;
        for c in 0..3 {
            for r in 0..7 {
                if self.matched_mask[c][r] {
                    self.tray[c][r] = 0;
                    cleared += 1;
                }
            }
        }
        if cleared == 0 {
            self.fuse_rem = None;
            return None;
        }
        for c in 0..3 {
            let mut next_col = [0u8; 7];
            let mut dst = 0usize;
            for r in 0..7 {
                if self.tray[c][r] != 0 {
                    next_col[dst] = self.tray[c][r];
                    dst += 1;
                }
            }
            self.tray[c] = next_col;
        }
        self.fuse_rem = None;
        self.recompute_matches();
        let pts = (cleared as u32) * (cleared as u32) * 35;
        Some((cleared, pts))
    }

    #[inline]
    fn to_render_kind(k: SrBlockKind) -> highway::RenderBlockKind {
        match k {
            SrBlockKind::Heavy => highway::RenderBlockKind::Heavy,
            SrBlockKind::Medium => highway::RenderBlockKind::Medium,
            SrBlockKind::Light => highway::RenderBlockKind::Light,
            SrBlockKind::Spike => highway::RenderBlockKind::Spike,
        }
    }

    fn update(
        &mut self,
        dt: f32,
        pressed: u32,
        pcm: &[i16],
        audio: AudioSnapshot<'_>,
        uk: bool,
    ) -> PluginAction {
        if self.track_display != audio.track_title {
            self.track_display = audio.track_title.to_string();
            self.elevation.reset();
            self.roadside.reset();
        }
        self.cur_pos_ms = audio.pos_ms;
        self.cur_dur_ms = audio.dur_ms;

        if let Some((_, ref mut rem)) = self.splash {
            *rem -= dt;
            if *rem <= 0.0 {
                self.splash = None;
            }
        }

        match self.menu {
            SrMenu::Launch { mut sel } => {
                self.launch_pos_ms = audio.pos_ms;
                let (back, act, _) = nav_menu_input(pressed, &mut sel, 2);
                self.menu = SrMenu::Launch { sel };
                if back {
                    return PluginAction::Exit;
                }
                if act && (pressed & btn::A) != 0 {
                    self.menu = SrMenu::None;
                    self.reset_run();
                    if sel == 0 {
                        return PluginAction::SeekMs(0);
                    } else {
                        return PluginAction::EnsurePlaying;
                    }
                }
                return PluginAction::Continue;
            }
            SrMenu::Main { mut sel } => {
                let (back, act, _) = nav_menu_input(pressed, &mut sel, 7);
                self.menu = SrMenu::Main { sel };
                if back || (pressed & btn::START) != 0 {
                    self.menu = SrMenu::None;
                    if self.was_playing_before_menu {
                        return PluginAction::SetPlaying(true);
                    }
                    return PluginAction::Click;
                }
                if act && (pressed & btn::A) != 0 {
                    match sel {
                        0 => {
                            self.menu = SrMenu::None;
                            if self.was_playing_before_menu {
                                return PluginAction::SetPlaying(true);
                            }
                        }
                        1 => {
                            self.menu = SrMenu::None;
                            self.reset_run();
                            return PluginAction::SeekMs(0);
                        }
                        2 => {
                            self.menu = SrMenu::None;
                            self.reset_run();
                            return PluginAction::NextTrack;
                        }
                        3 => {
                            self.menu = SrMenu::None;
                            self.reset_run();
                            return PluginAction::PrevTrack;
                        }
                        4 => self.menu = SrMenu::Options { sel: 0 },
                        5 => {
                            return PluginAction::OpenHelp {
                                title: WASM_RACER_HELP.header_title(uk),
                                body: WASM_RACER_HELP.format_markdown(uk),
                            };
                        }
                        _ => return PluginAction::Exit,
                    }
                    return PluginAction::Click;
                }
                return PluginAction::Continue;
            }
            SrMenu::Options { mut sel } => {
                let (back, act, _) = nav_menu_input(pressed, &mut sel, 3);
                self.menu = SrMenu::Options { sel };
                if back {
                    self.menu = SrMenu::Main { sel: 4 };
                    return PluginAction::Click;
                }
                if act {
                    match sel {
                        0 => {
                            self.cluster_mode = !self.cluster_mode;
                            self.reset_run();
                        }
                        1 => self.difficulty = (self.difficulty + 1) % 3,
                        _ => {
                            self.hi_score = 0;
                            self.splash = Some((
                                tr(uk, "Track Hi-Score reset", "Рекорд треку скинуто").into(),
                                0.75,
                            ));
                        }
                    }
                    return PluginAction::Click;
                }
                return PluginAction::Continue;
            }
            SrMenu::None => {}
        }

        self.now_ms = self.now_ms.saturating_add((dt * 1000.0).round() as u64);

        if (pressed & (btn::START | btn::MENU)) != 0 {
            self.was_playing_before_menu = audio.playing;
            self.menu = SrMenu::Main { sel: 0 };
            if audio.playing {
                return PluginAction::SetPlaying(false);
            }
            return PluginAction::Click;
        }
        if (pressed & btn::L2) != 0 {
            self.reset_run();
            return PluginAction::PrevTrack;
        }
        if (pressed & btn::R2) != 0 {
            self.reset_run();
            return PluginAction::NextTrack;
        }
        if (pressed & (btn::LEFT | btn::L1)) != 0 && self.lane > 0 {
            self.lane -= 1;
        } else if (pressed & (btn::RIGHT | btn::R1)) != 0 && self.lane < 2 {
            self.lane += 1;
        }

        if (pressed & (btn::A | btn::UP)) != 0 {
            if !audio.playing {
                return PluginAction::EnsurePlaying;
            } else if self.jump_rem <= 0.0 {
                self.jump_rem = 0.36;
            }
        }
        if (pressed & (btn::B | btn::X)) != 0 {
            if let Some((cnt, base_pts)) = self.poll_cash_in(0.0, true) {
                let gained = base_pts * self.chain;
                self.score += gained;
                self.hi_score = self.hi_score.max(self.score);
                self.chain = (self.chain + 1).min(8);
                self.callout = Some((
                    format!("{} x{}  +{}", tr(uk, "CASH IN", "КАСКАД"), cnt, gained),
                    0.95,
                ));
            }
        }

        self.ship_pos += ((self.lane as f32) - self.ship_pos) * (dt * 20.0).min(1.0);
        self.road_curve += (self.target_curve - self.road_curve) * (dt * 3.2).min(1.0);
        if self.jump_rem > 0.0 {
            self.jump_rem = (self.jump_rem - dt).max(0.0);
        }
        if self.hit_blink_rem > 0.0 {
            self.hit_blink_rem = (self.hit_blink_rem - dt).max(0.0);
        }
        if let Some((_, ref mut rem)) = self.callout {
            *rem -= dt;
            if *rem <= 0.0 {
                self.callout = None;
            }
        }

        // Analyze live stereo PCM into 16 spectrum bars + low/high/pan features
        let frames = (pcm.len() / 2).min(512);
        if audio.playing && frames >= 32 {
            let chunk = (frames / 16).max(1);
            let mut sum_l = 0.0f32;
            let mut sum_r = 0.0f32;
            let mut low_acc = 0.0f32;
            let mut high_acc = 0.0f32;
            let mut prev_m = 0.0f32;
            let mut lp_slow = 0.0f32;
            let mut low_sq = 0.0f32;
            for i in 0..frames {
                let l = pcm[2 * i] as f32 / 32768.0;
                let r = pcm[2 * i + 1] as f32 / 32768.0;
                let m = 0.5 * (l + r);
                sum_l += l * l;
                sum_r += r * r;
                lp_slow += 0.055 * (m - lp_slow);
                low_sq += lp_slow * lp_slow;
                high_acc += (m - prev_m).abs();
                prev_m = m;
            }
            let pcm_bass = ((low_sq / frames as f32).sqrt() * 2.15).clamp(0.0, 1.0);
            for b in 0..16 {
                let s0 = b * chunk;
                let s1 = ((b + 1) * chunk).min(frames);
                let mut pk = 0.0f32;
                for i in s0..s1 {
                    let m =
                        0.5 * ((pcm[2 * i] as f32).abs() + (pcm[2 * i + 1] as f32).abs()) / 32768.0;
                    pk = pk.max(m);
                }
                let src = (pk * 2.2).clamp(0.0, 1.0);
                if b < 4 {
                    low_acc += src * 0.25;
                }
                let dst = &mut self.live_bars[b];
                *dst = if src > *dst {
                    *dst * 0.35 + src * 0.65
                } else {
                    *dst * 0.82 + src * 0.18
                };
            }
            let live_intel = uipod_track_intel::read_live_frame();
            if live_intel.status == 1 {
                self.live_kick = self.live_kick.max(live_intel.kick_impulse);
                for b in 0..16 {
                    let k0 = b * 4;
                    let sp = live_intel.spectrum_64[k0]
                        .max(live_intel.spectrum_64[k0 + 1])
                        .max(live_intel.spectrum_64[k0 + 2])
                        .max(live_intel.spectrum_64[k0 + 3]);
                    let sv = (sp as f32) * (1.0 / 255.0);
                    let sub_v = (live_intel.beat_substeps_16[b] as f32) * (1.0 / 255.0);
                    self.live_bars[b] = self.live_bars[b].max((sv * 0.80 + sub_v * 0.20).min(1.0));
                }
                if live_intel.has_analysis != 0 {
                    self.intensity =
                        (self.intensity * 0.90 + live_intel.structural_energy * 0.10).clamp(0.08, 1.0);
                }
            }
            let rms_l = (sum_l / frames as f32).sqrt();
            let rms_r = (sum_r / frames as f32).sqrt();
            let energy = 0.5 * (rms_l + rms_r);
            let high = (high_acc / frames as f32 * 3.5).clamp(0.0, 1.0);
            let pan = ((rms_r - rms_l) * 3.0).clamp(-1.0, 1.0);

            let apu = uipod_codecs::get_nsf_apu_telemetry();
            let (apu_lead, apu_bass, apu_perc, apu_pan) =
                if uipod_codecs::get_nsf_active_chip_flags().is_some() && apu.channel_count > 0 {
                    let vol = |idx: usize| -> f32 {
                        let ch = &apu.channels[idx];
                        if ch.active != 0 && ch.muted == 0 {
                            ch.volume.clamp(0.0, 1.0)
                        } else {
                            0.0
                        }
                    };
                    let trig = |idx: usize| -> bool {
                        let ch = &apu.channels[idx];
                        ch.active != 0 && ch.muted == 0 && ch.onset_trigger != 0
                    };
                    let p1 = vol(0);
                    let p2 = vol(1);
                    let exp1 = vol(5);
                    let exp2 = vol(6);
                    let lead = trig(0) || trig(1) || trig(5) || trig(6);
                    let bass = trig(2) || trig(7) || vol(2) > 0.65;
                    let perc = trig(3) || trig(4);
                    let pan_est = ((p2 + exp2) - (p1 + exp1)).clamp(-1.0, 1.0);
                    for (c, ch) in apu.channels[..(apu.channel_count as usize).min(8)]
                        .iter()
                        .enumerate()
                    {
                        if ch.muted == 0 && ch.active != 0 {
                            let b0 = (c * 2).min(15);
                            let b1 = (c * 2 + 1).min(15);
                            let v = ch.volume.clamp(0.0, 1.0);
                            self.live_bars[b0] = self.live_bars[b0].max(v);
                            self.live_bars[b1] = self.live_bars[b1].max(v * 0.85);
                        }
                    }
                    (lead, bass, perc, Some(pan_est))
                } else {
                    (false, false, false, None)
                };

            self.energy_avg = self.energy_avg * 0.94 + energy * 0.06;
            let rel_int = (energy / (self.energy_avg.max(0.02) * 1.45)).clamp(0.05, 1.0);
            self.intensity = self.intensity * 0.88 + rel_int * 0.12;
            let eff_pan = apu_pan.unwrap_or(pan);
            self.target_curve = (eff_pan * 1.4 + (high - low_acc) * 0.6).clamp(-1.0, 1.0);
            let mut kick_src = (low_acc * 1.25).clamp(0.0, 1.0);
            if apu_perc || apu_bass {
                kick_src = kick_src.max(0.88);
            }
            self.live_kick = (self.live_kick * 0.72).max(kick_src);

            let speed = (0.63 + self.intensity * 0.06).min(1.0 / highway::TRAVEL_TIME_S);
            self.scroll_phase =
                (self.scroll_phase - dt * speed * (highway::GRID_LINE_COUNT as f32)).rem_euclid(1.0);

            let raw_bass = if apu_bass {
                0.88
            } else if live_intel.status == 1 {
                highway::extract_bass_30_140(
                    &live_intel.bands_5,
                    &live_intel.spectrum_64,
                    live_intel.kick_impulse,
                )
                .max(pcm_bass * 0.85)
            } else {
                pcm_bass
            };
            let seed_u32 = self.cur_pos_ms ^ (self.now_ms as u32);
            self.elevation.update(dt, raw_bass, seed_u32);
            self.roadside.update_with_telemetry(
                dt,
                speed,
                live_intel.status == 1,
                live_intel.beat_index,
                live_intel.bar_beat,
                self.live_kick,
                seed_u32,
            );

            self.spawn_cd -= dt;
            let min_gap = match self.difficulty {
                0 => 0.28,
                1 => 0.19,
                _ => 0.13,
            };
            let beat = apu_lead || apu_bass || apu_perc || energy > (self.energy_avg * 1.15).max(0.045);
            if self.spawn_cd <= 0.0 && (beat || self.spawn_cd < -0.32) {
                self.spawn_cd = if beat { min_gap } else { min_gap + 0.12 };
                let lane = if apu_bass && !apu_lead {
                    1
                } else if eff_pan < -0.08 {
                    0
                } else if eff_pan > 0.08 {
                    2
                } else {
                    self.rng.range(3)
                };
                let kind = if (apu_perc && self.rng.range(3) == 0)
                    || (energy > self.energy_avg * 1.55 && self.rng.range(4) == 0)
                {
                    SrBlockKind::Spike
                } else if apu_bass || !self.cluster_mode || energy > self.energy_avg * 1.28 {
                    SrBlockKind::Heavy
                } else if apu_lead || energy > self.energy_avg * 1.02 {
                    SrBlockKind::Medium
                } else {
                    SrBlockKind::Light
                };
                self.blocks.push(SrBlock { lane, z: 1.0, kind });
            }

            let airborne = self.jump_rem > 0.04;
            let ship_lane = (self.ship_pos.round() as i32).clamp(0, 2) as usize;
            let old_blocks = std::mem::take(&mut self.blocks);
            let mut rem_blocks = Vec::with_capacity(old_blocks.len());
            for mut b in old_blocks {
                b.z -= dt * speed;
                if (-0.04..=0.06).contains(&b.z) && b.lane == ship_lane && !airborne {
                    if b.kind == SrBlockKind::Spike {
                        self.chain = 1;
                        self.streak_hits = 0;
                        self.hit_blink_rem = SR_HIT_BLINK_DURATION_SEC;
                        let _ = self.push_tray(ship_lane, SrBlockKind::Spike);
                        self.callout = Some((
                            tr(uk, "CRASH!  Chain x1", "АВАРІЯ!  Комбо скинуто").into(),
                            0.80,
                        ));
                    } else {
                        self.streak_hits += 1;
                        if self.streak_hits % 6 == 0 {
                            self.chain = (self.chain + 1).min(8);
                        }
                        self.score += 15 * self.chain;
                        self.hi_score = self.hi_score.max(self.score);
                        if self.push_tray(ship_lane, b.kind) {
                            self.chain = 1;
                            self.streak_hits = 0;
                            self.callout = Some((
                                tr(uk, "COLUMN OVERFILL!", "ПЕРЕПОВНЕННЯ!").into(),
                                0.85,
                            ));
                        }
                    }
                    continue;
                }
                if b.z > SR_OBSTACLE_MIN_Z_VIS {
                    rem_blocks.push(b);
                }
            }
            self.blocks = rem_blocks;

            if let Some((cnt, base_pts)) = self.poll_cash_in(dt, false) {
                let gained = base_pts * self.chain;
                self.score += gained;
                self.hi_score = self.hi_score.max(self.score);
                self.chain = (self.chain + 1).min(8);
                self.callout = Some((
                    format!("{} x{}  +{}", tr(uk, "CLUSTER", "КЛАСТЕР"), cnt, gained),
                    0.95,
                ));
            }
        } else {
            self.live_kick *= 0.85;
            for dst in &mut self.live_bars {
                *dst *= 0.88;
            }
        }

        PluginAction::Continue
    }

    fn render(
        &mut self,
        ui: &mut UiEngine,
        t: ThemeColors,
        header: &HeaderState<'_>,
        uk: bool,
    ) {
        match self.menu {
            SrMenu::Launch { sel } => {
                let s = self.launch_pos_ms / 1000;
                let cont_badge = format!("{:02}:{:02}", s / 60, s % 60);
                let rows = [
                    if self.hi_score > 0 {
                        PluginMenuRow::option(
                            tr(uk, "Start song from beginning", "Почати трек спочатку"),
                            &format!("Hi: {}", self.hi_score),
                        )
                    } else {
                        PluginMenuRow::action(tr(
                            uk,
                            "Start song from beginning",
                            "Почати трек спочатку",
                        ))
                    },
                    PluginMenuRow::option(tr(uk, "Continue", "Продовжити"), &cont_badge),
                ];
                render_native_plugin_menu(ui, t, header, "Sound Racer", &rows, sel);
                return;
            }
            SrMenu::Main { sel } => {
                let rows = [
                    PluginMenuRow::action(tr(uk, "Continue", "Продовжити")),
                    PluginMenuRow::action(tr(
                        uk,
                        "Start song from beginning",
                        "Почати трек спочатку",
                    )),
                    PluginMenuRow::action(tr(uk, "Next Track", "Наступний трек")),
                    PluginMenuRow::action(tr(uk, "Previous Track", "Попередній трек")),
                    PluginMenuRow::submenu(tr(uk, "Options", "Налаштування")),
                    PluginMenuRow::submenu(tr(uk, "Help", "Довідка")),
                    PluginMenuRow::action(tr(uk, "Exit", "Вихід")),
                ];
                render_native_plugin_menu(ui, t, header, "Sound Racer", &rows, sel);
                return;
            }
            SrMenu::Options { sel } => {
                let mode_lbl = if self.cluster_mode {
                    tr(uk, "Cluster (3-Tone)", "Кластери")
                } else {
                    tr(uk, "Mono", "Моно")
                };
                let diff_lbl = match self.difficulty {
                    0 => tr(uk, "Chill", "Легка"),
                    1 => tr(uk, "Normal", "Звичайна"),
                    _ => tr(uk, "Pro", "Профі"),
                };
                let hi_lbl = if self.hi_score > 0 {
                    self.hi_score.to_string()
                } else {
                    String::from("—")
                };
                let rows = [
                    PluginMenuRow::option(tr(uk, "Game Mode", "Режим гри"), mode_lbl),
                    PluginMenuRow::option(tr(uk, "Difficulty", "Складність"), diff_lbl),
                    PluginMenuRow::option(
                        tr(uk, "Reset Track Hi-Score", "Скинути рекорд треку"),
                        &hi_lbl,
                    ),
                ];
                render_native_plugin_menu(
                    ui,
                    t,
                    header,
                    tr(uk, "Options", "Налаштування"),
                    &rows,
                    sel,
                );
                let _ = &self.splash;
                return;
            }
            SrMenu::None => {}
        }

        self.sprites.ensure_tinted(t.fg_rgb, t.fg2_rgb);
        ui.plugin_begin(t, t.bg_rgb, Some(header));

        // Top Live Track Ribbon (`y = 132..170`, 1:1 with `plugins/sound-racer/src/lib.rs`)
        if !self.track_display.is_empty() {
            ui.plugin_draw_text(
                SR_VX,
                148.0,
                &self.track_display,
                26.0,
                2,
                0,
                t.fg_rgb,
            );
            let ps = self.cur_pos_ms / 1000;
            let ds = self.cur_dur_ms / 1000;
            let time_lbl = format!("{:02}:{:02} / {:02}:{:02}", ps / 60, ps % 60, ds / 60, ds % 60);
            ui.plugin_draw_text(992.0, 142.0, &time_lbl, 24.0, 1, 2, t.fg2_rgb);
            let prog = if self.cur_dur_ms > 0 {
                (self.cur_pos_ms as f32 / self.cur_dur_ms as f32).clamp(0.0, 1.0)
            } else {
                0.0
            };
            ui.plugin_draw_progress_bar(t, 752.0, 158.0, 240.0, 10.0, prog);
        } else {
            ui.plugin_draw_text(
                SR_VX,
                148.0,
                tr(uk, "Music Paused", "Музика на паузі"),
                26.0,
                2,
                0,
                t.fg2_rgb,
            );
        }

        // Main 3D Highway Viewport (`700 x 562`, 1:1 shared `highway::render_highway_viewport`)
        let mut vis: Vec<highway::VisibleBlock> = self
            .blocks
            .iter()
            .filter(|b| (SR_OBSTACLE_MIN_Z_VIS..=highway::OBSTACLE_MAX_Z_VIS).contains(&b.z))
            .map(|b| highway::VisibleBlock {
                z: b.z.clamp(SR_OBSTACLE_MIN_Z_VIS, 1.0),
                lane: b.lane,
                kind: Self::to_render_kind(b.kind),
            })
            .collect();
        vis.sort_unstable_by(|a, b| b.z.partial_cmp(&a.z).unwrap_or(std::cmp::Ordering::Equal));

        let jump_frac = if self.jump_rem > 0.0 {
            let u = 1.0 - self.jump_rem / 0.36;
            (4.0 * u * (1.0 - u)).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let hit_blink_hidden =
            self.hit_blink_rem > 0.0 && ((self.now_ms / SR_HIT_BLINK_PERIOD_MS) & 1) == 1;

        let mut canvas = WasmRoadCanvas(ui);
        highway::render_highway_viewport(
            &mut canvas,
            &self.sprites,
            &highway::HighwayRenderInput {
                pal: highway::Palette4 {
                    bg: t.bg_rgb,
                    fg: t.fg_rgb,
                    fg1: t.fg1_rgb,
                    fg2: t.fg2_rgb,
                },
                road_curve: self.road_curve,
                scroll_phase: self.scroll_phase,
                live_bars: &self.live_bars,
                live_kick: self.live_kick,
                ship_pos: self.ship_pos,
                player_lane: self.lane,
                jump_frac,
                hit_blink_hidden,
                elevation: self.elevation.snapshot(),
                roadside: &self.roadside,
                sorted_blocks_far_to_near: &vis,
            },
        );

        if let Some((ref txt, _)) = self.callout {
            let tw = ui.plugin_measure_text(txt, 28.0, 3);
            let bw = (tw + 52.0).clamp(240.0, SR_VW - 40.0);
            let bx = (SR_VX + (SR_VW - bw) * 0.5).round();
            let by = (SR_VY + 14.0).round();
            {
                let mut c = WasmUiCanvas(ui, t);
                draw_popup_card_frame(&mut c, to_sdk_theme(t), bx, by, bw, 58.0);
            }
            ui.plugin_draw_text(
                bx + bw * 0.5,
                by + 29.0,
                txt,
                28.0,
                3,
                1,
                t.fg_rgb,
            );
        }

        // Right Sidebar (`x = 752..992`)
        let rx = 752.0f32;
        let rw = 240.0f32;
        ui.plugin_stroke_rect(rx, SR_VY, rw, 134.0, 10.0, 3.5, t.fg1_rgb);
        let hdr_txt = format!(
            "{}  ×{}",
            tr(uk, "SCORE", "РАХУНОК"),
            self.chain
        );
        ui.plugin_draw_text(rx + rw * 0.5, SR_VY + 26.0, &hdr_txt, 24.0, 3, 1, t.fg2_rgb);
        ui.plugin_draw_text(
            rx + rw * 0.5,
            SR_VY + 68.0,
            &self.score.to_string(),
            40.0,
            3,
            1,
            t.fg_rgb,
        );
        let hi_txt = format!("Hi: {}", self.hi_score);
        ui.plugin_draw_text(rx + rw * 0.5, SR_VY + 110.0, &hi_txt, 24.0, 2, 1, t.fg2_rgb);

        // 3 x 7 Collector Matrix
        let tray_y = SR_VY + 148.0;
        let tray_h = 292.0f32;
        ui.plugin_stroke_rect(rx, tray_y, rw, tray_h, 10.0, 3.5, t.fg1_rgb);
        ui.plugin_draw_text(
            rx + rw * 0.5,
            tray_y + 24.0,
            tr(uk, "COLLECTOR", "КОЛЕКТОР"),
            24.0,
            2,
            1,
            t.fg2_rgb,
        );

        let gx = rx + 18.0;
        let gy = tray_y + 44.0;
        let gw = rw - 36.0;
        let gh = tray_h - 60.0;
        let cw = gw / 3.0;
        let ch = gh / 7.0;
        ui.plugin_stroke_rect(gx, gy, gw, gh, 4.0, 2.0, t.fg1_rgb);
        for c in 1..3 {
            let lx = gx + (c as f32) * cw;
            ui.plugin_draw_line(lx, gy, lx, gy + gh, 1.5, t.fg1_rgb);
        }
        for r in 1..7 {
            let ly = gy + (r as f32) * ch;
            ui.plugin_draw_line(gx, ly, gx + gw, ly, 1.5, t.fg1_rgb);
        }
        let marker_x = gx + (self.lane as f32) * cw + cw * 0.22;
        ui.plugin_fill_rect(marker_x, tray_y + tray_h - 11.0, cw * 0.56, 5.0, 2.0, t.fg_rgb);

        let flash_on = (self.now_ms / 70) % 2 == 0;
        for col in 0..3 {
            let cx = gx + (col as f32) * cw + 3.0;
            let cell_w = cw - 6.0;
            for row in 0..7 {
                let v = self.tray[col][row];
                if v == 0 {
                    continue;
                }
                let cy = gy + ((6 - row) as f32) * ch + 2.5;
                let cell_h = ch - 5.0;
                if self.matched_mask[col][row] && flash_on {
                    ui.plugin_fill_rect(cx, cy, cell_w, cell_h, 3.0, t.fg_rgb);
                    ui.plugin_fill_rect(
                        cx + 4.0,
                        cy + 4.0,
                        cell_w - 8.0,
                        cell_h - 8.0,
                        1.5,
                        t.bg_rgb,
                    );
                } else {
                    match v {
                        1 => ui.plugin_fill_rect(cx, cy, cell_w, cell_h, 3.0, t.fg_rgb),
                        2 => ui.plugin_fill_rect(cx, cy, cell_w, cell_h, 3.0, t.fg2_rgb),
                        3 => {
                            ui.plugin_fill_rect(cx, cy, cell_w, cell_h, 3.0, t.fg1_rgb);
                            ui.plugin_stroke_rect(cx, cy, cell_w, cell_h, 3.0, 2.0, t.fg_rgb);
                        }
                        _ => {
                            ui.plugin_draw_line(
                                cx + 4.0,
                                cy + 3.0,
                                cx + cell_w - 4.0,
                                cy + cell_h - 3.0,
                                2.2,
                                t.fg_rgb,
                            );
                            ui.plugin_draw_line(
                                cx + cell_w - 4.0,
                                cy + 3.0,
                                cx + 4.0,
                                cy + cell_h - 3.0,
                                2.2,
                                t.fg_rgb,
                            );
                        }
                    }
                }
            }
        }

        let bot_y = tray_y + tray_h + 14.0;
        let bot_h = SR_VY + SR_VH - bot_y;
        ui.plugin_stroke_rect(rx, bot_y, rw, bot_h, 10.0, 3.5, t.fg1_rgb);
        let slope_lbl = self.elevation.slope_label(self.intensity, uk);
        ui.plugin_draw_text(
            rx + rw * 0.5,
            bot_y + 30.0,
            tr(uk, "ELEVATION", "РЕЛЬЄФ"),
            24.0,
            2,
            1,
            t.fg2_rgb,
        );
        ui.plugin_draw_text(rx + rw * 0.5, bot_y + 72.0, slope_lbl, 28.0, 3, 1, t.fg_rgb);

        let _ = &self.splash;
    }
}


/* ============================================================================
 * 8. BEAT STACK — 1:1 with `plugins/beat-stack/src/{lib,rhythm}.rs`
 * ========================================================================== */

const BS_COLS: usize = 12;
const BS_ROWS: usize = 7;
const BS_MAX_CRANES: usize = 4;
const BS_SYNC_OFFSETS_MS: [i32; 5] = [0, 25, 50, 100, 150];
const BS_MIN_ARM_BEATS: f32 = 0.48;
const BS_MIN_ARM_SEC: f32 = 0.15;

const WASM_BEAT_STACK_HELP: PluginHelpContent = PluginHelpContent {
    title_en: "Beat Stack — Help",
    title_uk: "Біт Стек — Довідка",
    controls: &[
        HelpControl {
            key_en: "{LEFT} / {RIGHT}",
            key_uk: "{LEFT} / {RIGHT}",
            action_en: "Move & push single crate",
            action_uk: "Рух і штовхання ящика",
        },
        HelpControl {
            key_en: "{B}",
            key_uk: "{B}",
            action_en: "Jump vertically",
            action_uk: "Вертикальний стрибок",
        },
        HelpControl {
            key_en: "{L1} / {R1}  •  {B}+{LEFT}/{RIGHT}",
            key_uk: "{L1} / {R1}  •  {B}+{LEFT}/{RIGHT}",
            action_en: "Diagonal leap onto crate",
            action_uk: "Діагональний стрибок",
        },
        HelpControl {
            key_en: "{L2} / {R2}",
            key_uk: "{L2} / {R2}",
            action_en: "Previous / Next track",
            action_uk: "Попередній / Наступний трек",
        },
        HelpControl {
            key_en: "{START} / {MENU}",
            key_uk: "{START} / {MENU}",
            action_en: "Pause, sync & difficulty",
            action_uk: "Пауза, синхр. та складність",
        },
    ],
    rules_en: &[
        "Push crates into 2×2+ matching color squares or a full 12-crate floor row.",
        "Armed crate groups detonate on Strong Beats (1 & 3); dodge falling crates!",
    ],
    rules_uk: &[
        "Збирайте ящики одного типу у квадрати 2×2+ або повний ряд із 12 ящиків.",
        "Групи вибухають на Сильні долі (1 і 3); уникайте падіння ящиків на голову!",
    ],
};

struct BsLayoutSpec {
    outer_pad_x: f32,
    outer_top_offset: f32,
    outer_bottom_pad: f32,
    hud_gap_y: f32,
    hud_bar_h: f32,
    hud_radius: f32,
    frame_radius: f32,
    wall_stroke: f32,
    thin_stroke: f32,
    crane_zone_ratio: f32,
    floor_plate_ratio: f32,
    rail_top_ratio: f32,
    rail_h_ratio: f32,
    crate_inset_ratio: f32,
    crate_radius_ratio: f32,
    min_tile: f32,
    max_tile: f32,
    font_hud_val: f32,
    font_hud_lbl: f32,
    font_callout: f32,
}

const BS_SPEC: BsLayoutSpec = BsLayoutSpec {
    outer_pad_x: 24.0,
    outer_top_offset: 8.0,
    outer_bottom_pad: 12.0,
    hud_gap_y: 10.0,
    hud_bar_h: 68.0,
    hud_radius: 10.0,
    frame_radius: 8.0,
    wall_stroke: 3.5,
    thin_stroke: 2.0,
    crane_zone_ratio: 1.50,
    floor_plate_ratio: 0.28,
    rail_top_ratio: 0.14,
    rail_h_ratio: 0.16,
    crate_inset_ratio: 0.04,
    crate_radius_ratio: 0.08,
    min_tile: 26.0,
    max_tile: 70.0,
    font_hud_val: 28.0,
    font_hud_lbl: 20.0,
    font_callout: 26.0,
};

#[derive(Clone, Copy)]
struct BsComputedLayout {
    tile: f32,
    shaft_x: f32,
    shaft_y: f32,
    shaft_w: f32,
    shaft_h: f32,
    floor_plate_h: f32,
    grid_x: f32,
    grid_y: f32,
    grid_w: f32,
    grid_h: f32,
    hud_x: f32,
    hud_y: f32,
    hud_w: f32,
    hud_h: f32,
}

impl BsComputedLayout {
    fn compute(win_w: f32, win_h: f32) -> Self {
        let top_y = CONTENT_TOP_Y + BS_SPEC.outer_top_offset;
        let avail_w = (win_w - BS_SPEC.outer_pad_x * 2.0).max(280.0);
        let avail_h = (win_h
            - top_y
            - BS_SPEC.outer_bottom_pad
            - BS_SPEC.hud_gap_y
            - BS_SPEC.hud_bar_h)
            .max(220.0);
        let total_w_tiles = (BS_COLS as f32) + 0.25;
        let total_h_tiles =
            (BS_ROWS as f32) + BS_SPEC.crane_zone_ratio + BS_SPEC.floor_plate_ratio;

        let tile = (avail_w / total_w_tiles)
            .min(avail_h / total_h_tiles)
            .floor()
            .clamp(BS_SPEC.min_tile, BS_SPEC.max_tile);

        let crane_zone_h = (tile * BS_SPEC.crane_zone_ratio).round();
        let floor_plate_h = (tile * BS_SPEC.floor_plate_ratio).round().max(10.0);
        let grid_w = tile * (BS_COLS as f32);
        let grid_h = tile * (BS_ROWS as f32);
        let wall_pad = BS_SPEC.wall_stroke;

        let shaft_w = grid_w + wall_pad * 2.0;
        let shaft_h = crane_zone_h + grid_h + floor_plate_h;
        let total_block_h = shaft_h + BS_SPEC.hud_gap_y + BS_SPEC.hud_bar_h;

        let shaft_x = ((win_w - shaft_w) * 0.5).floor();
        let extra_y = ((win_h - top_y - BS_SPEC.outer_bottom_pad - total_block_h) * 0.5).max(0.0);
        let shaft_y = (top_y + extra_y).floor();
        let grid_x = shaft_x + wall_pad;
        let grid_y = shaft_y + crane_zone_h;
        let hud_y = shaft_y + shaft_h + BS_SPEC.hud_gap_y;

        Self {
            tile,
            shaft_x,
            shaft_y,
            shaft_w,
            shaft_h,
            floor_plate_h,
            grid_x,
            grid_y,
            grid_w,
            grid_h,
            hud_x: shaft_x,
            hud_y,
            hud_w: shaft_w,
            hud_h: BS_SPEC.hud_bar_h,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum BsCrateKind {
    Light = 1,
    Checker = 2,
    Medium = 3,
    Heavy = 4,
}

#[derive(Clone, Copy)]
struct BsGroundedCrate {
    kind: BsCrateKind,
    armed_square: bool,
    armed_row: bool,
    armed_sec: f32,
    armed_beats: f32,
    settle_px_frac: u8,
}

impl BsGroundedCrate {
    const fn new(kind: BsCrateKind) -> Self {
        Self {
            kind,
            armed_square: false,
            armed_row: false,
            armed_sec: 0.0,
            armed_beats: 0.0,
            settle_px_frac: 0,
        }
    }
    const fn is_armed(self) -> bool {
        self.armed_square || self.armed_row
    }
    fn ready_to_detonate(self) -> bool {
        self.is_armed()
            && self.armed_beats >= BS_MIN_ARM_BEATS
            && self.armed_sec >= BS_MIN_ARM_SEC
    }
}

#[derive(Clone, Copy)]
struct BsFallingCrate {
    col: usize,
    row: usize,
    kind: BsCrateKind,
    snap_anim: f32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum BsCraneMode {
    Carrying,
    Telegraph,
    EmptyReturn,
}

#[derive(Clone, Copy)]
struct BsCrane {
    active: bool,
    col: i32,
    vis_col: f32,
    dir: i32,
    target_col: usize,
    cargo: Option<BsCrateKind>,
    mode: BsCraneMode,
    telegraph_beats: f32,
    rail_steps_loaded: u8,
    open_flash: f32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum BsLoseReason {
    Crushed,
    ShaftJammed,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum BsWorkerAction {
    Idle,
    Walking { from_col: i32, progress: f32 },
    Pushing { dir: i32, progress: f32 },
    Jumping {
        from_col: f32,
        from_row: f32,
        to_col: i32,
        to_row: i32,
        progress: f32,
        blocked_wall: bool,
        steered_apex: bool,
    },
    Falling { vis_row: f32 },
}

#[derive(Clone, Copy)]
struct BsBurst {
    x: f32,
    y: f32,
    vx: f32,
    vy: f32,
    life: f32,
    shade: u8,
}

struct BsBeatClock {
    comp_beats: f64,
    audio_latency_sec: f64,
    live_bpm: f32,
    since_onset: f32,
    initialized: bool,
}

impl BsBeatClock {
    fn new(latency_sec: f64) -> Self {
        Self {
            comp_beats: 0.0,
            audio_latency_sec: latency_sec.clamp(0.0, 0.30),
            live_bpm: 120.0,
            since_onset: 1.0,
            initialized: false,
        }
    }

    fn reset_full(&mut self) {
        self.comp_beats = 0.0;
        self.live_bpm = 120.0;
        self.initialized = false;
        self.on_track_change();
    }

    fn on_track_change(&mut self) {
        self.since_onset = 1.0;
    }

    fn fold_bpm(mut bpm: f32) -> f32 {
        if !bpm.is_finite() || bpm <= 0.0 {
            return 120.0;
        }
        bpm = bpm.clamp(30.0, 360.0);
        while bpm < 75.0 {
            bpm *= 2.0;
        }
        while bpm > 180.0 {
            bpm *= 0.5;
        }
        bpm.clamp(75.0, 180.0)
    }

    fn step(
        &mut self,
        dt: f32,
        playing: bool,
        apu_pulse: f32,
    ) -> (f32, f32, f32, bool, bool, bool, bool) {
        let dt = dt.clamp(0.0, 0.1);
        let prev_comp = self.comp_beats;

        if playing {
            let live_intel = uipod_track_intel::read_live_frame();
            if live_intel.status == 1 {
                let (ibpm, offset_ms) = uipod_track_intel::read_active_analysis()
                    .filter(|r| live_intel.has_analysis != 0 && r.key_hash == live_intel.track_key_hash)
                    .map(|r| (r.bpm, r.first_beat_offset_ms))
                    .unwrap_or((live_intel.bpm, 0));
                let folded = Self::fold_bpm(ibpm);
                self.live_bpm = folded;
                self.since_onset += dt;
                let raw_onset = if live_intel.kick_impulse.max(apu_pulse) >= 0.56
                    && self.since_onset >= 0.18
                {
                    self.since_onset = 0.0;
                    true
                } else {
                    false
                };
                let trim_ms = (self.audio_latency_sec * 1000.0).clamp(0.0, 300.0);
                let target_b = (((live_intel.playhead_ms as f64)
                    - trim_ms
                    - (offset_ms as f64))
                    * (folded as f64 / 60_000.0))
                    .max(0.0);
                let nom_step = (dt as f64) * (folded as f64 / 60.0);
                if !self.initialized {
                    self.comp_beats = target_b;
                } else {
                    let err = target_b - self.comp_beats;
                    if err.abs() > 3.0 {
                        let tf = target_b.rem_euclid(2.0);
                        let cb = (self.comp_beats * 0.5).floor() * 2.0;
                        let mut nb = cb + tf;
                        if nb < self.comp_beats {
                            nb += 2.0;
                        }
                        self.comp_beats = nb;
                    } else {
                        let rm = (1.0 + err * 1.8).clamp(0.84, 1.18);
                        self.comp_beats += nom_step * rm;
                    }
                }
                let (fire_beat, fire_half) = if !self.initialized {
                    self.initialized = true;
                    (false, false)
                } else {
                    (
                        (self.comp_beats.floor() as i64) > (prev_comp.floor() as i64),
                        ((self.comp_beats * 2.0).floor() as i64)
                            > ((prev_comp * 2.0).floor() as i64),
                    )
                };
                let beat_index = self.comp_beats.floor().max(0.0) as u64;
                let fire_strong = fire_beat && (beat_index & 1) == 0;
                let bf = ((self.comp_beats - (beat_index as f64)) as f32).clamp(0.0, 0.999_99);
                let actual_step = (self.comp_beats - prev_comp).max(0.0) as f32;
                return (
                    folded,
                    bf,
                    actual_step,
                    fire_beat,
                    fire_strong,
                    fire_half,
                    raw_onset,
                );
            }
        }

        // Silent / paused internal 120.0 BPM fallback clock
        self.live_bpm += (120.0 - self.live_bpm) * (dt * 3.0).clamp(0.0, 1.0);
        let bpm = self.live_bpm.clamp(75.0, 180.0);
        let step_b = (dt * bpm / 60.0) as f64;
        self.comp_beats += step_b;

        let (fire_beat, fire_half) = if !self.initialized {
            self.initialized = true;
            (false, false)
        } else {
            (
                (self.comp_beats.floor() as i64) > (prev_comp.floor() as i64),
                ((self.comp_beats * 2.0).floor() as i64) > ((prev_comp * 2.0).floor() as i64),
            )
        };

        let beat_index = self.comp_beats.floor().max(0.0) as u64;
        let fire_strong = fire_beat && (beat_index & 1) == 0;
        let bf = ((self.comp_beats - (beat_index as f64)) as f32).clamp(0.0, 0.999_99);
        let actual_step = (self.comp_beats - prev_comp).max(0.0) as f32;
        (bpm, bf, actual_step, fire_beat, fire_strong, fire_half, false)
    }
}

pub struct BeatStackPlugin {
    grid: [[Option<BsGroundedCrate>; BS_COLS]; BS_ROWS],
    falling: Vec<BsFallingCrate>,
    cranes: [BsCrane; BS_MAX_CRANES],
    worker_col: i32,
    worker_row: i32,
    worker_facing: i32,
    worker_action: BsWorkerAction,
    worker_walk_phase: u8,
    worker_danger: bool,

    score: u32,
    hi_score: u32,
    chain: u32,
    max_chain: u32,
    chain_active: bool,
    cleared_crates: u32,
    wave: u32,
    drops_done: u32,

    difficulty: u8, // 0 Chill, 1 Normal, 2 Overtime
    latency_idx: usize,
    clock: BsBeatClock,
    effective_bpm: f32,
    beat_frac: f32,
    bpm_pulse: f32,
    strong_pulse: f32,
    show_hint: bool,
    hint_pinned: bool,
    music_playing: bool,
    track_title: String,

    lose_reason: Option<BsLoseReason>,
    pub(crate) menu_open: bool,
    menu_sel: usize,
    lose_popup: NativeConfirmPopup,

    bag: [BsCrateKind; 8],
    bag_pos: usize,
    rng: Rng64,
    gravity_accum: f32,
    move_cooldown: f32,
    particles: Vec<BsBurst>,
    callout: Option<(String, f32, f32, f32)>,
    pub splash: Option<(String, f32)>,
}

impl BeatStackPlugin {
    pub fn new(seed: u64) -> Self {
        let mut p = Self {
            grid: [[None; BS_COLS]; BS_ROWS],
            falling: Vec::with_capacity(8),
            cranes: [BsCrane {
                active: false,
                col: 0,
                vis_col: 0.0,
                dir: 1,
                target_col: 4,
                cargo: None,
                mode: BsCraneMode::EmptyReturn,
                telegraph_beats: 0.0,
                rail_steps_loaded: 0,
                open_flash: 0.0,
            }; BS_MAX_CRANES],
            worker_col: 5,
            worker_row: (BS_ROWS - 1) as i32,
            worker_facing: 1,
            worker_action: BsWorkerAction::Idle,
            worker_walk_phase: 0,
            worker_danger: false,
            score: 0,
            hi_score: 0,
            chain: 1,
            max_chain: 1,
            chain_active: false,
            cleared_crates: 0,
            wave: 1,
            drops_done: 0,
            difficulty: 1,
            latency_idx: 1,
            clock: BsBeatClock::new(0.025),
            effective_bpm: 120.0,
            beat_frac: 0.0,
            bpm_pulse: 0.0,
            strong_pulse: 0.0,
            show_hint: true,
            hint_pinned: false,
            music_playing: false,
            track_title: String::new(),
            lose_reason: None,
            menu_open: false,
            menu_sel: 0,
            lose_popup: NativeConfirmPopup::default(),
            bag: [
                BsCrateKind::Light,
                BsCrateKind::Light,
                BsCrateKind::Checker,
                BsCrateKind::Checker,
                BsCrateKind::Medium,
                BsCrateKind::Medium,
                BsCrateKind::Heavy,
                BsCrateKind::Heavy,
            ],
            bag_pos: 8,
            rng: Rng64::new(seed ^ 0x57AC_CA7E),
            gravity_accum: 0.0,
            move_cooldown: 0.0,
            particles: Vec::with_capacity(64),
            callout: None,
            splash: None,
        };
        p.reset_round();
        p
    }

    fn reset_round(&mut self) {
        self.grid = [[None; BS_COLS]; BS_ROWS];
        self.falling.clear();
        for c in &mut self.cranes {
            c.active = false;
        }
        self.worker_col = 5;
        self.worker_row = (BS_ROWS - 1) as i32;
        self.worker_facing = 1;
        self.worker_action = BsWorkerAction::Idle;
        self.worker_walk_phase = 0;
        self.worker_danger = false;
        self.score = 0;
        self.chain = 1;
        self.max_chain = 1;
        self.chain_active = false;
        self.cleared_crates = 0;
        self.wave = 1;
        self.drops_done = 0;
        self.show_hint = true;
        self.hint_pinned = false;
        self.lose_reason = None;
        self.lose_popup.close();
        self.gravity_accum = 0.0;
        self.move_cooldown = 0.0;
        self.particles.clear();
        self.callout = None;
        self.clock.reset_full();

        let bottom = BS_ROWS - 1;
        for col in [0usize, 1, 3, 8, 10, 11] {
            let k = self.draw_kind();
            self.grid[bottom][col] = Some(BsGroundedCrate::new(k));
        }
        self.recompute_armed();
        self.ensure_cranes();
    }

    fn draw_kind(&mut self) -> BsCrateKind {
        if self.bag_pos >= 8 {
            self.bag = [
                BsCrateKind::Light,
                BsCrateKind::Light,
                BsCrateKind::Checker,
                BsCrateKind::Checker,
                BsCrateKind::Medium,
                BsCrateKind::Medium,
                BsCrateKind::Heavy,
                BsCrateKind::Heavy,
            ];
            for i in (1..8).rev() {
                let j = self.rng.range(i + 1);
                self.bag.swap(i, j);
            }
            self.bag_pos = 0;
        }
        let k = self.bag[self.bag_pos];
        self.bag_pos += 1;
        k
    }

    fn max_cranes(&self) -> usize {
        if self.drops_done < 2 && self.difficulty != 2 {
            return 1;
        }
        let base = match self.wave {
            1..=2 => 2,
            3..=5 => 3,
            _ => 4,
        };
        match self.difficulty {
            0 => base.min(3),
            1 => base.min(BS_MAX_CRANES),
            _ => (base + 1).min(BS_MAX_CRANES),
        }
    }

    fn col_height(&self, col: usize) -> usize {
        let mut h = 0;
        for r in (0..BS_ROWS).rev() {
            if self.grid[r][col].is_some() {
                h = BS_ROWS - r;
            }
        }
        h
    }

    fn col_has_telegraph_other(&self, col: usize, self_idx: Option<usize>) -> bool {
        self.cranes.iter().enumerate().any(|(j, c)| {
            Some(j) != self_idx
                && c.active
                && c.mode == BsCraneMode::Telegraph
                && c.col.clamp(0, (BS_COLS - 1) as i32) as usize == col
        })
    }

    fn col_targeted_by_other(&self, col: usize, self_idx: Option<usize>) -> bool {
        self.cranes.iter().enumerate().any(|(j, c)| {
            Some(j) != self_idx
                && c.active
                && c.mode != BsCraneMode::EmptyReturn
                && c.target_col == col
        })
    }

    fn pick_drop_col(&mut self, from: i32, self_idx: Option<usize>) -> usize {
        let seed_off = self.rng.range(BS_COLS);
        let mut best = None;
        let mut best_s = i32::MIN;
        for step in 0..BS_COLS {
            let cand = (seed_off + step * 5) % BS_COLS;
            if self.grid[0][cand].is_some() {
                continue;
            }
            let h = self.col_height(cand) as i32;
            let dist = ((cand as i32) - from).abs();
            let high_drop = self.falling.iter().any(|f| f.col == cand && f.row <= 2);
            let pen = (if self.col_has_telegraph_other(cand, self_idx) { 50 } else { 0 })
                + (if high_drop { 28 } else { 0 })
                + (if self.col_targeted_by_other(cand, self_idx) { 22 } else { 0 });
            let jit = (self.rng.range(7) as i32) - 3;
            let s = (dist.min(6) * 3) - (h * 6) - pen + jit;
            if s > best_s {
                best_s = s;
                best = Some(cand);
            }
        }
        best.unwrap_or_else(|| from.clamp(0, (BS_COLS - 1) as i32) as usize)
    }

    fn resolve_free_drop_col(&self, preferred: usize, self_idx: usize) -> usize {
        let pref = preferred.min(BS_COLS - 1);
        if self.grid[0][pref].is_none() && !self.col_has_telegraph_other(pref, Some(self_idx)) {
            return pref;
        }
        for d in 1..BS_COLS {
            for sign in [-1i32, 1i32] {
                let c = (pref as i32) + sign * (d as i32);
                if (0..BS_COLS as i32).contains(&c) {
                    let cu = c as usize;
                    if self.grid[0][cu].is_none()
                        && !self.col_has_telegraph_other(cu, Some(self_idx))
                    {
                        return cu;
                    }
                }
            }
        }
        for cu in 0..BS_COLS {
            if self.grid[0][cu].is_none() {
                return cu;
            }
        }
        pref
    }

    fn ensure_cranes(&mut self) {
        let wanted = self.max_cranes();
        if self.cranes.iter().filter(|c| c.active).count() >= wanted {
            return;
        }
        for i in 0..wanted {
            if !self.cranes[i].active {
                let left = i % 2 == 0;
                let sc = if left { 0 } else { (BS_COLS - 1) as i32 };
                let cargo = self.draw_kind();
                let tgt = self.pick_drop_col(sc, Some(i));
                let dir = if (tgt as i32) >= sc { 1 } else { -1 };
                self.cranes[i] = BsCrane {
                    active: true,
                    col: sc,
                    vis_col: sc as f32,
                    dir,
                    target_col: tgt,
                    cargo: Some(cargo),
                    mode: BsCraneMode::Carrying,
                    telegraph_beats: 0.0,
                    rail_steps_loaded: 0,
                    open_flash: 0.0,
                };
                break;
            }
        }
    }

    fn is_solid(&self, c: i32, r: i32) -> bool {
        if c < 0 || c >= (BS_COLS as i32) || r >= (BS_ROWS as i32) {
            return true;
        }
        if r < 0 {
            return false;
        }
        self.grid[r as usize][c as usize].is_some()
    }

    fn has_falling_at(&self, c: i32, r: i32) -> bool {
        if c < 0 || c >= (BS_COLS as i32) || r < 0 || r >= (BS_ROWS as i32) {
            return false;
        }
        self.falling
            .iter()
            .any(|f| f.col == c as usize && f.row == r as usize)
    }

    fn has_unsupported_crates(&self) -> bool {
        for c in 0..BS_COLS {
            let mut seen_empty = false;
            for r in (0..BS_ROWS).rev() {
                if self.grid[r][c].is_none() {
                    seen_empty = true;
                } else if seen_empty {
                    return true;
                }
            }
        }
        false
    }

    fn any_crate_armed(&self) -> bool {
        for r in 0..BS_ROWS {
            for c in 0..BS_COLS {
                if let Some(cell) = self.grid[r][c] {
                    if cell.is_armed() {
                        return true;
                    }
                }
            }
        }
        false
    }

    fn trigger_lose(&mut self, reason: BsLoseReason) {
        self.lose_reason = Some(reason);
        self.hi_score = self.hi_score.max(self.score);
        let cx = self.worker_col as f32 + 0.5;
        let cy = self.worker_row as f32 + 0.5;
        self.spawn_burst(cx, cy, 12);
    }

    fn spawn_burst(&mut self, cx: f32, cy: f32, count: usize) {
        for i in 0..count {
            if self.particles.len() >= 64 {
                break;
            }
            let ang = (i as f32 / count.max(1) as f32) * core::f32::consts::TAU;
            let spd = 2.8 + (self.rng.range(100) as f32) * 0.035;
            self.particles.push(BsBurst {
                x: cx,
                y: cy,
                vx: ang.cos() * spd,
                vy: ang.sin() * spd - 2.4,
                life: 1.0,
                shade: ((i % 2) + 2) as u8,
            });
        }
    }

    fn drop_unsupported_once(&mut self) -> bool {
        let mut moved = false;
        for c in 0..BS_COLS {
            for r in (0..BS_ROWS - 1).rev() {
                if self.grid[r][c].is_some() && self.grid[r + 1][c].is_none() {
                    let mut cell = self.grid[r][c].take().unwrap();
                    cell.settle_px_frac = 100;
                    self.grid[r + 1][c] = Some(cell);
                    moved = true;
                }
            }
        }
        if moved {
            self.recompute_armed();
        }
        moved
    }

    fn recompute_armed(&mut self) {
        let mut sq = [[false; BS_COLS]; BS_ROWS];
        for r in 0..(BS_ROWS - 1) {
            for c in 0..(BS_COLS - 1) {
                if let (Some(a), Some(b), Some(d), Some(e)) = (
                    self.grid[r][c],
                    self.grid[r][c + 1],
                    self.grid[r + 1][c],
                    self.grid[r + 1][c + 1],
                ) {
                    if a.kind == b.kind && a.kind == d.kind && a.kind == e.kind {
                        sq[r][c] = true;
                        sq[r][c + 1] = true;
                        sq[r + 1][c] = true;
                        sq[r + 1][c + 1] = true;
                    }
                }
            }
        }
        let fr = BS_ROWS - 1;
        let full_row = (0..BS_COLS).all(|c| self.grid[fr][c].is_some());
        for r in 0..BS_ROWS {
            for c in 0..BS_COLS {
                if let Some(ref mut cell) = self.grid[r][c] {
                    let was_armed = cell.is_armed();
                    cell.armed_square = sq[r][c];
                    cell.armed_row = r == fr && full_row;
                    if !cell.is_armed() || !was_armed {
                        cell.armed_sec = 0.0;
                        cell.armed_beats = 0.0;
                    }
                }
            }
        }
    }

    fn try_walk_or_push(&mut self, dir: i32) -> bool {
        self.worker_facing = dir;
        let c = self.worker_col;
        let r = self.worker_row;
        let nx = c + dir;
        if !(0..BS_COLS as i32).contains(&nx) {
            return false;
        }
        if !self.is_solid(nx, r) {
            if self.has_falling_at(nx, r) {
                self.worker_col = nx;
                self.trigger_lose(BsLoseReason::Crushed);
                return true;
            }
            self.worker_col = nx;
            self.worker_action = BsWorkerAction::Walking {
                from_col: c,
                progress: 0.0,
            };
            self.move_cooldown = 0.11;
            return true;
        }
        let nnx = nx + dir;
        if !(0..BS_COLS as i32).contains(&nnx)
            || self.is_solid(nnx, r)
            || self.has_falling_at(nnx, r)
        {
            return false;
        }
        if r > 0 && (self.is_solid(nx, r - 1) || self.has_falling_at(nx, r - 1)) {
            return false;
        }
        let mut moved = self.grid[r as usize][nx as usize].take().unwrap();
        moved.armed_sec = 0.0;
        moved.armed_beats = 0.0;
        self.grid[r as usize][nnx as usize] = Some(moved);
        self.worker_col = nx;
        self.worker_action = BsWorkerAction::Pushing { dir, progress: 0.0 };
        self.move_cooldown = 0.135;
        if (r as usize) + 1 < BS_ROWS && self.grid[(r as usize) + 1][nnx as usize].is_none() {
            let _ = self.drop_unsupported_once();
        } else {
            self.recompute_armed();
        }
        true
    }

    fn try_vertical_jump(&mut self) -> bool {
        let c = self.worker_col;
        let r = self.worker_row;
        if r <= 0 || self.is_solid(c, r - 1) {
            return false;
        }
        if self.has_falling_at(c, r - 1) {
            self.worker_row = r - 1;
            self.trigger_lose(BsLoseReason::Crushed);
            return true;
        }
        self.worker_action = BsWorkerAction::Jumping {
            from_col: c as f32,
            from_row: r as f32,
            to_col: c,
            to_row: r - 1,
            progress: 0.0,
            blocked_wall: false,
            steered_apex: false,
        };
        true
    }

    fn try_diagonal_jump(&mut self, dir: i32) -> bool {
        self.worker_facing = dir;
        let c = self.worker_col;
        let r = self.worker_row;
        if r <= 0 || self.is_solid(c, r - 1) {
            return false;
        }
        let nx = c + dir;
        if !(0..BS_COLS as i32).contains(&nx) {
            return self.try_vertical_jump();
        }
        if self.has_falling_at(c, r - 1) {
            self.worker_row = r - 1;
            self.trigger_lose(BsLoseReason::Crushed);
            return true;
        }
        let blocked = self.is_solid(nx, r - 1);
        if !blocked && self.has_falling_at(nx, r - 1) {
            self.worker_col = nx;
            self.worker_row = r - 1;
            self.trigger_lose(BsLoseReason::Crushed);
            return true;
        }
        self.worker_action = BsWorkerAction::Jumping {
            from_col: c as f32,
            from_row: r as f32,
            to_col: if blocked { c } else { nx },
            to_row: if blocked { r } else { r - 1 },
            progress: 0.0,
            blocked_wall: blocked,
            steered_apex: true,
        };
        true
    }

    fn step_strong_beat_detonation(&mut self, uk: bool) -> u32 {
        let mut visited = [[false; BS_COLS]; BS_ROWS];
        let mut clear = [[false; BS_COLS]; BS_ROWS];
        let mut groups = 0u32;
        let mut mono_row = false;
        let mut center = (6.0f32, 4.0f32);

        for r in 0..BS_ROWS {
            for c in 0..BS_COLS {
                if visited[r][c] {
                    continue;
                }
                let Some(seed) = self.grid[r][c] else {
                    continue;
                };
                if !seed.armed_square {
                    continue;
                }
                let mut st = vec![(c, r)];
                let mut mem = Vec::with_capacity(8);
                let mut min_c = c;
                let mut max_c = c;
                let mut ready = false;
                visited[r][c] = true;
                while let Some((cx, cy)) = st.pop() {
                    mem.push((cx, cy));
                    min_c = min_c.min(cx);
                    max_c = max_c.max(cx);
                    if let Some(cell) = self.grid[cy][cx] {
                        if cell.ready_to_detonate() {
                            ready = true;
                        }
                    }
                    for (dx, dy) in [(-1i32, 0i32), (1, 0), (0, -1), (0, 1)] {
                        let nx = cx as i32 + dx;
                        let ny = cy as i32 + dy;
                        if (0..BS_COLS as i32).contains(&nx) && (0..BS_ROWS as i32).contains(&ny) {
                            let ux = nx as usize;
                            let uy = ny as usize;
                            if !visited[uy][ux] {
                                if let Some(nb) = self.grid[uy][ux] {
                                    if nb.armed_square && nb.kind == seed.kind {
                                        visited[uy][ux] = true;
                                        st.push((ux, uy));
                                    }
                                }
                            }
                        }
                    }
                }
                if ready {
                    for &(mx, my) in &mem {
                        clear[my][mx] = true;
                    }
                    groups += 1;
                    center = ((min_c + max_c) as f32 * 0.5 + 0.5, mem[0].1 as f32);
                }
            }
        }

        let fr = BS_ROWS - 1;
        let floor_armed =
            (0..BS_COLS).all(|c| self.grid[fr][c].map(|x| x.armed_row).unwrap_or(false));
        if floor_armed {
            let row_ready = (0..BS_COLS).any(|c| {
                self.grid[fr][c]
                    .map(|x| x.ready_to_detonate())
                    .unwrap_or(false)
            });
            if row_ready {
                let fk = self.grid[fr][0].map(|x| x.kind);
                let is_mono =
                    fk.is_some() && (0..BS_COLS).all(|c| self.grid[fr][c].map(|x| x.kind) == fk);
                for c in 0..BS_COLS {
                    clear[fr][c] = true;
                }
                groups += 1;
                mono_row = is_mono;
                center = (6.0, fr as f32);
            }
        }

        if groups > 0 {
            let mut crates = 0u32;
            for r in 0..BS_ROWS {
                for c in 0..BS_COLS {
                    if clear[r][c] && self.grid[r][c].take().is_some() {
                        crates += 1;
                        self.spawn_burst(c as f32 + 0.5, r as f32 + 0.5, 6);
                    }
                }
            }
            if crates > 0 {
                if self.chain_active {
                    self.chain = (self.chain + 1).min(16);
                } else {
                    self.chain = 1;
                    self.chain_active = true;
                }
                self.max_chain = self.max_chain.max(self.chain);
                let mono_mult = if mono_row { 3 } else { 1 };
                let gained =
                    (crates * 50 + groups.saturating_sub(1) * 100) * mono_mult * self.chain;
                self.score = self.score.saturating_add(gained);
                self.hi_score = self.hi_score.max(self.score);
                self.cleared_crates += crates;
                self.wave = 1 + (self.cleared_crates / 12);
                if !self.hint_pinned {
                    self.show_hint = false;
                }
                let txt = if mono_row && self.chain > 1 {
                    format!(
                        "+{}  MONO ×3 · {} ×{}",
                        gained,
                        tr(uk, "CHAIN", "ЛАНЦЮГ"),
                        self.chain
                    )
                } else if mono_row {
                    format!("+{}  {}", gained, tr(uk, "MONO ROW ×3", "МОНО РЯД ×3"))
                } else if self.chain > 1 {
                    format!(
                        "+{}  {} ×{}",
                        gained,
                        tr(uk, "CHAIN", "ЛАНЦЮГ"),
                        self.chain
                    )
                } else {
                    format!("+{}", gained)
                };
                self.callout = Some((
                    txt,
                    center.0.clamp(2.4, 9.6),
                    center.1.clamp(1.2, 5.8),
                    1.10,
                ));
                let _ = self.drop_unsupported_once();
                self.recompute_armed();
                return crates;
            }
        }

        if !self.any_crate_armed() && !self.has_unsupported_crates() {
            self.chain_active = false;
            self.chain = 1;
        }
        0
    }

    fn step_cranes(&mut self, step_beats: f32, fire_beat: bool, fire_half: bool) {
        self.ensure_cranes();
        for i in 0..BS_MAX_CRANES {
            if !self.cranes[i].active {
                continue;
            }
            if self.cranes[i].mode != BsCraneMode::EmptyReturn && self.cranes[i].cargo.is_none() {
                self.cranes[i].mode = BsCraneMode::EmptyReturn;
            }
            match self.cranes[i].mode {
                BsCraneMode::Telegraph => {
                    self.cranes[i].telegraph_beats += step_beats;
                    if (fire_beat && self.cranes[i].telegraph_beats >= 0.72)
                        || self.cranes[i].telegraph_beats >= 1.25
                    {
                        let dc = (self.cranes[i].col.clamp(0, (BS_COLS - 1) as i32)) as usize;
                        if let Some(kind) = self.cranes[i].cargo.take() {
                            if self.grid[0][dc].is_some() {
                                self.trigger_lose(BsLoseReason::ShaftJammed);
                                return;
                            }
                            if self.worker_col == dc as i32 && self.worker_row == 0 {
                                self.trigger_lose(BsLoseReason::Crushed);
                                return;
                            }
                            self.falling.push(BsFallingCrate {
                                col: dc,
                                row: 0,
                                kind,
                                snap_anim: -0.65,
                            });
                            self.drops_done += 1;
                        }
                        self.cranes[i].mode = BsCraneMode::EmptyReturn;
                        self.cranes[i].telegraph_beats = 0.0;
                        self.cranes[i].rail_steps_loaded = 0;
                        self.cranes[i].open_flash = 1.0;
                        self.cranes[i].dir = if dc < BS_COLS / 2 { -1 } else { 1 };
                    }
                }
                BsCraneMode::Carrying => {
                    let tgt = self.cranes[i].target_col as i32;
                    let reached = if self.cranes[i].dir >= 0 {
                        self.cranes[i].col >= tgt
                    } else {
                        self.cranes[i].col <= tgt
                    };
                    let watchdog = self.cranes[i].rail_steps_loaded >= (BS_COLS as u8 + 2);
                    if (reached && (fire_beat || fire_half)) || watchdog {
                        let vc = self.resolve_free_drop_col(self.cranes[i].target_col, i);
                        if vc == self.cranes[i].target_col
                            || watchdog
                            || self.cranes[i].col == vc as i32
                        {
                            self.cranes[i].col = vc as i32;
                            self.cranes[i].target_col = vc;
                            self.cranes[i].mode = BsCraneMode::Telegraph;
                            self.cranes[i].telegraph_beats = 0.0;
                            self.cranes[i].rail_steps_loaded = 0;
                        } else {
                            self.cranes[i].target_col = vc;
                            self.cranes[i].dir =
                                if (vc as i32) >= self.cranes[i].col { 1 } else { -1 };
                        }
                    } else if fire_half {
                        let dir = if tgt >= self.cranes[i].col { 1 } else { -1 };
                        self.cranes[i].dir = dir;
                        self.cranes[i].col =
                            (self.cranes[i].col + dir).clamp(0, (BS_COLS - 1) as i32);
                        self.cranes[i].rail_steps_loaded =
                            self.cranes[i].rail_steps_loaded.saturating_add(1);
                    }
                }
                BsCraneMode::EmptyReturn => {
                    if fire_half {
                        let dir = if self.cranes[i].dir >= 0 { 1 } else { -1 };
                        let next_c = (self.cranes[i].col + dir).clamp(0, (BS_COLS - 1) as i32);
                        if next_c <= 0 || next_c >= (BS_COLS as i32 - 1) {
                            let bay = if next_c <= 0 { 0 } else { (BS_COLS - 1) as i32 };
                            let nk = self.draw_kind();
                            let tgt = self.pick_drop_col(bay, Some(i));
                            let nd = if (tgt as i32) >= bay { 1 } else { -1 };
                            self.cranes[i].col = bay;
                            self.cranes[i].cargo = Some(nk);
                            self.cranes[i].target_col = tgt;
                            self.cranes[i].dir = nd;
                            self.cranes[i].telegraph_beats = 0.0;
                            self.cranes[i].rail_steps_loaded = 0;
                            self.cranes[i].mode = BsCraneMode::Carrying;
                        } else {
                            self.cranes[i].col = next_c;
                        }
                    }
                }
            }
        }
        self.ensure_cranes();
    }

    pub fn update(
        &mut self,
        dt: f32,
        pressed: u32,
        held: u32,
        pcm: &[i16],
        audio: AudioSnapshot<'_>,
        uk: bool,
    ) -> PluginAction {
        let dt = dt.clamp(1.0 / 240.0, 0.05);
        self.music_playing = audio.playing;

        if self.track_title != audio.track_title {
            let had_prev = !self.track_title.is_empty();
            self.track_title = audio.track_title.to_string();
            self.clock.on_track_change();
            if had_prev && !self.track_title.is_empty() {
                self.splash = Some((format!("♪ {}", self.track_title), 1.4));
            }
        }

        if self.menu_open {
            let (back, act, dir) = nav_menu_input(pressed, &mut self.menu_sel, 7);
            if back || (pressed & btn::START) != 0 {
                self.menu_open = false;
                return PluginAction::Click;
            }
            if act {
                match self.menu_sel {
                    0 if dir > 0 && (pressed & btn::A) != 0 => {
                        self.menu_open = false;
                    }
                    1 if (pressed & btn::A) != 0 => {
                        self.reset_round();
                        self.menu_open = false;
                    }
                    2 if (pressed & btn::A) != 0 => {
                        return PluginAction::TogglePlayPause;
                    }
                    3 => {
                        self.difficulty = if dir < 0 {
                            (self.difficulty + 2) % 3
                        } else {
                            (self.difficulty + 1) % 3
                        };
                    }
                    4 => {
                        let n = BS_SYNC_OFFSETS_MS.len();
                        self.latency_idx = if dir < 0 {
                            (self.latency_idx + n - 1) % n
                        } else {
                            (self.latency_idx + 1) % n
                        };
                        self.clock.audio_latency_sec =
                            (BS_SYNC_OFFSETS_MS[self.latency_idx] as f64) * 0.001;
                    }
                    5 if (pressed & btn::A) != 0 => {
                        return PluginAction::OpenHelp {
                            title: WASM_BEAT_STACK_HELP.header_title(uk),
                            body: WASM_BEAT_STACK_HELP.format_markdown(uk),
                        };
                    }
                    6 if (pressed & btn::A) != 0 => {
                        return PluginAction::Exit;
                    }
                    _ => {}
                }
                return PluginAction::Click;
            }
            return PluginAction::Continue;
        }

        // `START` / `MENU` opens Pause Menu (`B` & `Hold B` NEVER exit gameplay!)
        if (pressed & (btn::START | btn::MENU)) != 0 {
            self.menu_open = true;
            self.menu_sel = 0;
            return PluginAction::Click;
        }
        if (pressed & btn::L2) != 0 {
            return PluginAction::PrevTrack;
        }
        if (pressed & btn::R2) != 0 {
            return PluginAction::NextTrack;
        }

        if let Some(reason) = self.lose_reason {
            if !self.lose_popup.open {
                let headline = match reason {
                    BsLoseReason::Crushed => tr(uk, "Crushed!", "Придавило!"),
                    BsLoseReason::ShaftJammed => {
                        tr(uk, "Shaft Jammed!", "Шахту заблоковано!")
                    }
                };
                let stats = format!(
                    "{}: {}  •  {}: {}  •  ×{}",
                    tr(uk, "Score", "Рахунок"),
                    self.score,
                    tr(uk, "High", "Рекорд"),
                    self.hi_score.max(self.score),
                    self.max_chain
                );
                self.lose_popup.open_result(
                    headline,
                    &stats,
                    &[tr(uk, "New Game", "Нова гра"), tr(uk, "Quit", "Вихід")],
                );
            }
            match self.lose_popup.handle_input(map_wasm_mask(pressed)) {
                PopupAction::Selected(0) => {
                    self.reset_round();
                    return PluginAction::Click;
                }
                PopupAction::Selected(_) => return PluginAction::Exit,
                PopupAction::Moved => return PluginAction::Click,
                PopupAction::None | PopupAction::Cancelled => {}
            }
        }

        let apu = uipod_codecs::get_nsf_apu_telemetry();
        let apu_pulse = if audio.playing
            && uipod_codecs::get_nsf_active_chip_flags().is_some()
            && apu.channel_count > 0
        {
            let ch_trig = |idx: usize, boost: f32| -> f32 {
                let c = &apu.channels[idx];
                if c.active != 0 && c.muted == 0 {
                    let mut v = c.volume.clamp(0.0, 1.0);
                    if c.onset_trigger != 0 {
                        v = (v + boost).min(1.0);
                    }
                    v
                } else {
                    0.0
                }
            };
            ch_trig(3, 0.45)
                .max(ch_trig(4, 0.50))
                .max(ch_trig(2, 0.35) * 0.85)
        } else {
            0.0
        };

        let _ = pcm;
        let (bpm, bf, step_beats, fire_beat, fire_strong, fire_half, raw_onset) =
            self.clock.step(dt, audio.playing, apu_pulse);
        self.effective_bpm = bpm;
        self.beat_frac = bf;
        if fire_strong {
            self.strong_pulse = 1.0;
            self.bpm_pulse = 1.0;
        } else if fire_beat || raw_onset {
            self.bpm_pulse = self.bpm_pulse.max(0.75);
            self.strong_pulse = (self.strong_pulse - dt * 3.4).max(0.0);
        } else {
            self.bpm_pulse = (self.bpm_pulse - dt * 4.5).max(0.0);
            self.strong_pulse = (self.strong_pulse - dt * 3.4).max(0.0);
        }

        for r in 0..BS_ROWS {
            for c in 0..BS_COLS {
                if let Some(ref mut cell) = self.grid[r][c] {
                    if cell.settle_px_frac > 0 {
                        cell.settle_px_frac =
                            cell.settle_px_frac.saturating_sub(((dt * 1200.0) as u8).max(1));
                    }
                }
            }
        }
        self.particles.retain_mut(|p| {
            p.x += p.vx * dt;
            p.y += p.vy * dt;
            p.vy += 18.0 * dt;
            p.life -= dt * 2.4;
            p.life > 0.0
        });
        if let Some((_, _, ref mut ry, ref mut rem)) = self.callout {
            *ry -= dt * 0.9;
            *rem -= dt;
            if *rem <= 0.0 {
                self.callout = None;
            }
        }

        if self.lose_reason.is_some() {
            return PluginAction::Continue;
        }

        for r in 0..BS_ROWS {
            for c in 0..BS_COLS {
                if let Some(ref mut cell) = self.grid[r][c] {
                    if cell.is_armed() {
                        cell.armed_sec += dt;
                        cell.armed_beats += step_beats;
                    }
                }
            }
        }

        // Settled / beat cascade gravity
        if fire_half && self.has_unsupported_crates() {
            let _ = self.drop_unsupported_once();
            self.gravity_accum = 0.0;
        } else {
            self.gravity_accum += dt;
            while self.gravity_accum >= 0.085 {
                self.gravity_accum -= 0.085;
                if !self.drop_unsupported_once() {
                    self.gravity_accum = 0.0;
                    break;
                }
            }
        }

        // Worker input & physics (`B` = Jump, `B + Left/Right` & `L1/R1` = Diag Jump, ZERO `X`/`Y` jump)
        let mut move_dir = 0;
        if (held & btn::LEFT) != 0 {
            move_dir -= 1;
        }
        if (held & btn::RIGHT) != 0 {
            move_dir += 1;
        }
        if self.move_cooldown > 0.0 {
            self.move_cooldown = (self.move_cooldown - dt).max(0.0);
        }

        if matches!(self.worker_action, BsWorkerAction::Idle)
            && self.worker_row < (BS_ROWS as i32 - 1)
            && !self.is_solid(self.worker_col, self.worker_row + 1)
        {
            self.worker_action = BsWorkerAction::Falling {
                vis_row: self.worker_row as f32,
            };
        }

        match self.worker_action {
            BsWorkerAction::Walking {
                from_col,
                mut progress,
            } => {
                progress += dt / 0.090;
                if progress >= 1.0 {
                    self.worker_walk_phase = self.worker_walk_phase.wrapping_add(1);
                    if self.worker_row < (BS_ROWS as i32 - 1)
                        && !self.is_solid(self.worker_col, self.worker_row + 1)
                    {
                        self.worker_action = BsWorkerAction::Falling {
                            vis_row: self.worker_row as f32,
                        };
                    } else {
                        self.worker_action = BsWorkerAction::Idle;
                    }
                } else {
                    self.worker_action = BsWorkerAction::Walking { from_col, progress };
                }
            }
            BsWorkerAction::Pushing { dir, mut progress } => {
                progress += dt / 0.115;
                if progress >= 1.0 {
                    self.worker_walk_phase = self.worker_walk_phase.wrapping_add(1);
                    if self.worker_row < (BS_ROWS as i32 - 1)
                        && !self.is_solid(self.worker_col, self.worker_row + 1)
                    {
                        self.worker_action = BsWorkerAction::Falling {
                            vis_row: self.worker_row as f32,
                        };
                    } else {
                        self.worker_action = BsWorkerAction::Idle;
                    }
                } else {
                    self.worker_action = BsWorkerAction::Pushing { dir, progress };
                }
            }
            BsWorkerAction::Jumping {
                from_col,
                from_row,
                mut to_col,
                to_row,
                mut progress,
                blocked_wall,
                mut steered_apex,
            } => {
                if !steered_apex
                    && !blocked_wall
                    && (to_col as f32 - from_col).abs() < 0.01
                    && (0.20..=0.78).contains(&progress)
                    && move_dir != 0
                {
                    let cand = self.worker_col + move_dir;
                    if (0..BS_COLS as i32).contains(&cand)
                        && !self.is_solid(cand, to_row)
                        && !self.has_falling_at(cand, to_row)
                    {
                        self.worker_facing = move_dir;
                        to_col = cand;
                        steered_apex = true;
                    }
                }
                progress += dt / 0.195;
                if progress >= 1.0 {
                    if !blocked_wall {
                        self.worker_col = to_col;
                        self.worker_row = to_row;
                    }
                    if self.has_falling_at(self.worker_col, self.worker_row) {
                        self.trigger_lose(BsLoseReason::Crushed);
                        return PluginAction::Continue;
                    }
                    if self.worker_row < (BS_ROWS as i32 - 1)
                        && !self.is_solid(self.worker_col, self.worker_row + 1)
                    {
                        self.worker_action = BsWorkerAction::Falling {
                            vis_row: self.worker_row as f32,
                        };
                    } else {
                        self.worker_action = BsWorkerAction::Idle;
                    }
                } else {
                    self.worker_action = BsWorkerAction::Jumping {
                        from_col,
                        from_row,
                        to_col,
                        to_row,
                        progress,
                        blocked_wall,
                        steered_apex,
                    };
                }
            }
            BsWorkerAction::Falling { mut vis_row } => {
                vis_row += dt * 10.5;
                let nr = vis_row.floor() as i32;
                while self.worker_row < nr && self.worker_row < (BS_ROWS as i32 - 1) {
                    if self.is_solid(self.worker_col, self.worker_row + 1) {
                        self.worker_action = BsWorkerAction::Idle;
                        break;
                    }
                    self.worker_row += 1;
                    if self.has_falling_at(self.worker_col, self.worker_row) {
                        self.trigger_lose(BsLoseReason::Crushed);
                        return PluginAction::Continue;
                    }
                }
                if self.worker_row >= (BS_ROWS as i32 - 1)
                    || self.is_solid(self.worker_col, self.worker_row + 1)
                {
                    self.worker_row = self.worker_row.min(BS_ROWS as i32 - 1);
                    self.worker_action = BsWorkerAction::Idle;
                } else if matches!(self.worker_action, BsWorkerAction::Falling { .. }) {
                    self.worker_action = BsWorkerAction::Falling { vis_row };
                }
            }
            BsWorkerAction::Idle => {
                let jump_b = (pressed & btn::B) != 0;
                let held_b = (held & btn::B) != 0;
                let press_l = (pressed & btn::LEFT) != 0;
                let press_r = (pressed & btn::RIGHT) != 0;
                let diag_l = (pressed & btn::L1) != 0
                    || (jump_b && move_dir < 0)
                    || (held_b && press_l);
                let diag_r = (pressed & btn::R1) != 0
                    || (jump_b && move_dir > 0)
                    || (held_b && press_r);
                if diag_l {
                    self.try_diagonal_jump(-1);
                } else if diag_r {
                    self.try_diagonal_jump(1);
                } else if jump_b {
                    self.try_vertical_jump();
                } else {
                    let dir = if press_l {
                        -1
                    } else if press_r {
                        1
                    } else if self.move_cooldown <= 0.0 {
                        move_dir
                    } else {
                        0
                    };
                    if dir != 0 {
                        self.try_walk_or_push(dir);
                    }
                }
            }
        }
        if self.lose_reason.is_some() {
            return PluginAction::Continue;
        }

        // Strong-Beat Detonation (`Beats 1 & 3`)
        if fire_strong {
            self.step_strong_beat_detonation(uk);
        }

        // Falling crates on beat / half-beat
        let fast_fall =
            (self.difficulty == 1 && self.wave >= 8) || (self.difficulty == 2 && self.wave >= 4);
        if if fast_fall { fire_half } else { fire_beat } {
            self.falling.sort_by(|a, b| b.row.cmp(&a.row));
            let mut i = 0;
            while i < self.falling.len() {
                let col = self.falling[i].col;
                let row = self.falling[i].row;
                let kind = self.falling[i].kind;
                if self.worker_col == col as i32 && self.worker_row == row as i32 {
                    self.trigger_lose(BsLoseReason::Crushed);
                    return PluginAction::Continue;
                }
                if row + 1 >= BS_ROWS || self.grid[row + 1][col].is_some() {
                    self.falling.remove(i);
                    self.grid[row][col] = Some(BsGroundedCrate::new(kind));
                    self.recompute_armed();
                    continue;
                }
                let next_r = row + 1;
                if self.worker_col == col as i32 && self.worker_row == next_r as i32 {
                    self.falling[i].row = next_r;
                    self.trigger_lose(BsLoseReason::Crushed);
                    return PluginAction::Continue;
                }
                if next_r + 1 >= BS_ROWS || self.grid[next_r + 1][col].is_some() {
                    self.falling.remove(i);
                    let mut landed = BsGroundedCrate::new(kind);
                    landed.settle_px_frac = 65;
                    self.grid[next_r][col] = Some(landed);
                    self.recompute_armed();
                } else {
                    self.falling[i].row = next_r;
                    self.falling[i].snap_anim = -1.0;
                    i += 1;
                }
            }
        }

        for fc in &mut self.falling {
            fc.snap_anim = (fc.snap_anim + dt * 13.0).min(0.0);
        }
        for cr in &mut self.cranes {
            if cr.active {
                cr.vis_col += ((cr.col as f32) - cr.vis_col) * (dt * 18.0).min(1.0);
                cr.open_flash = (cr.open_flash - dt * 3.2).max(0.0);
            }
        }

        self.step_cranes(step_beats, fire_beat, fire_half);
        if self.lose_reason.is_some() {
            return PluginAction::Continue;
        }

        let wc = self.worker_col as usize;
        let wr = self.worker_row as usize;
        self.worker_danger = self.falling.iter().any(|f| f.col == wc && f.row <= wr)
            || self
                .cranes
                .iter()
                .any(|c| c.active && c.mode == BsCraneMode::Telegraph && c.col as usize == wc);

        PluginAction::Continue
    }

    fn worker_vis(&self) -> (f32, f32, bool, i32) {
        match self.worker_action {
            BsWorkerAction::Idle => (self.worker_col as f32, self.worker_row as f32, false, 0),
            BsWorkerAction::Walking { from_col, progress } => {
                let x = from_col as f32 + (self.worker_col as f32 - from_col as f32) * progress;
                let hop = (progress * core::f32::consts::PI).sin() * 0.08;
                (x, self.worker_row as f32 - hop, false, 0)
            }
            BsWorkerAction::Pushing { dir, progress } => {
                let fc = (self.worker_col - dir) as f32;
                (fc + (dir as f32) * progress, self.worker_row as f32, false, dir)
            }
            BsWorkerAction::Jumping {
                from_col,
                from_row,
                to_col,
                to_row,
                progress,
                blocked_wall,
                ..
            } => {
                let x = if blocked_wall {
                    from_col
                        + (progress * core::f32::consts::PI).sin()
                            * (self.worker_facing as f32)
                            * 0.28
                } else {
                    from_col + (to_col as f32 - from_col) * progress
                };
                let ly = from_row + (to_row as f32 - from_row) * progress;
                let arc = 4.0 * progress * (1.0 - progress) * 0.85;
                (x, ly - arc, true, 0)
            }
            BsWorkerAction::Falling { vis_row } => (self.worker_col as f32, vis_row, true, 0),
        }
    }

    fn draw_crate_wasm(
        ui: &mut UiEngine,
        t: ThemeColors,
        x: f32,
        y: f32,
        tile: f32,
        kind: BsCrateKind,
        armed: bool,
        telegraph_flash: bool,
        beat_frac: f32,
    ) {
        let inset = (tile * BS_SPEC.crate_inset_ratio).round().max(1.5);
        let bx = x + inset;
        let by = y + inset;
        let bw = (tile - inset * 2.0).max(8.0);
        let bh = bw;
        let rad = (tile * BS_SPEC.crate_radius_ratio).round().max(2.0);
        let border = (tile * 0.065).clamp(2.0, 4.0);

        match kind {
            BsCrateKind::Light => {
                ui.plugin_fill_rect(bx, by, bw, bh, rad, t.bg_rgb);
                ui.plugin_stroke_rect(bx, by, bw, bh, rad, border, t.fg_rgb);
                let in_pad = border + 2.0;
                ui.plugin_stroke_rect(
                    bx + in_pad,
                    by + in_pad,
                    bw - in_pad * 2.0,
                    bh - in_pad * 2.0,
                    1.5,
                    border,
                    t.fg2_rgb,
                );
                let rv = (tile * 0.11).clamp(3.0, 6.5);
                let roff = in_pad + border + 2.0;
                for (rx, ry) in [
                    (bx + roff, by + roff),
                    (bx + bw - roff - rv, by + roff),
                    (bx + roff, by + bh - roff - rv),
                    (bx + bw - roff - rv, by + bh - roff - rv),
                ] {
                    ui.plugin_fill_rect(rx, ry, rv, rv, 1.0, t.fg2_rgb);
                }
            }
            BsCrateKind::Checker => {
                ui.plugin_fill_rect(bx, by, bw, bh, rad, t.fg1_rgb);
                let inner = border;
                let iw = (bw - inner * 2.0).max(4.0);
                let cell = iw / 4.0;
                for sr in 0..4 {
                    for sc in 0..4 {
                        if (sr + sc) % 2 == 1 {
                            ui.plugin_fill_rect(
                                bx + inner + (sc as f32) * cell,
                                by + inner + (sr as f32) * cell,
                                cell.ceil(),
                                cell.ceil(),
                                0.0,
                                t.fg2_rgb,
                            );
                        }
                    }
                }
                ui.plugin_draw_line(
                    bx + inner + 2.0,
                    by + bh - inner - 2.0,
                    bx + bw - inner - 2.0,
                    by + inner + 2.0,
                    border * 1.15,
                    t.fg_rgb,
                );
                ui.plugin_stroke_rect(bx, by, bw, bh, rad, border, t.fg_rgb);
            }
            BsCrateKind::Medium => {
                ui.plugin_fill_rect(bx, by, bw, bh, rad, t.fg2_rgb);
                let sh = (bh * 0.13).clamp(3.0, 7.0);
                let px = (bw * 0.18).round();
                let sw = (bw - px * 2.0).max(4.0);
                ui.plugin_fill_rect(bx + px, by + bh * 0.28, sw, sh, 1.0, t.bg_rgb);
                ui.plugin_fill_rect(bx + px, by + bh - bh * 0.28 - sh, sw, sh, 1.0, t.bg_rgb);
                ui.plugin_stroke_rect(bx, by, bw, bh, rad, border, t.fg_rgb);
            }
            BsCrateKind::Heavy => {
                ui.plugin_fill_rect(bx, by, bw, bh, rad, t.fg_rgb);
                let pad = (bw * 0.22).round();
                ui.plugin_draw_line(
                    bx + pad,
                    by + pad,
                    bx + bw - pad,
                    by + bh - pad,
                    border * 1.1,
                    t.bg_rgb,
                );
                ui.plugin_draw_line(
                    bx + bw - pad,
                    by + pad,
                    bx + pad,
                    by + bh - pad,
                    border * 1.1,
                    t.bg_rgb,
                );
                ui.plugin_stroke_rect(
                    bx + border,
                    by + border,
                    bw - border * 2.0,
                    bh - border * 2.0,
                    1.5,
                    1.5,
                    t.fg2_rgb,
                );
            }
        }

        if telegraph_flash {
            ui.plugin_stroke_rect(bx - 1.0, by - 1.0, bw + 2.0, bh + 2.0, rad, border + 1.5, t.fg_rgb);
            ui.plugin_stroke_rect(
                bx + border,
                by + border,
                bw - border * 2.0,
                bh - border * 2.0,
                2.0,
                border,
                t.bg_rgb,
            );
        } else if armed {
            let pulse = beat_frac < 0.52;
            ui.plugin_stroke_rect(
                bx + border * 0.8,
                by + border * 0.8,
                bw - border * 1.6,
                bh - border * 1.6,
                2.0,
                border,
                if pulse { t.bg_rgb } else { t.fg1_rgb },
            );
            let core = if pulse {
                (bw * 0.26).max(6.0)
            } else {
                (bw * 0.18).max(4.5)
            };
            ui.plugin_fill_rect(
                bx + (bw - core) * 0.5,
                by + (bh - core) * 0.5,
                core,
                core,
                2.0,
                t.bg_rgb,
            );
            ui.plugin_stroke_rect(
                bx + (bw - core) * 0.5,
                by + (bh - core) * 0.5,
                core,
                core,
                2.0,
                2.0,
                t.fg_rgb,
            );
        }
    }

    fn draw_armed_highlights(&self, ui: &mut UiEngine, t: ThemeColors, lay: &BsComputedLayout) {
        let tile = lay.tile;
        let pulse_bright = self.beat_frac < 0.52;
        let outer_col = if pulse_bright { t.fg_rgb } else { t.fg2_rgb };
        let inner_col = if pulse_bright { t.bg_rgb } else { t.fg_rgb };
        let w_outer = 5.0;
        let w_inner = 2.2;

        for r in 0..BS_ROWS {
            for c in 0..BS_COLS {
                let Some(cell) = self.grid[r][c] else {
                    continue;
                };
                if !cell.armed_square {
                    continue;
                }
                let x0 = lay.grid_x + (c as f32) * tile;
                let y0 = lay.grid_y + (r as f32) * tile;
                let x1 = x0 + tile;
                let y1 = y0 + tile;

                let same_at = |nc: i32, nr: i32| -> bool {
                    if !(0..BS_COLS as i32).contains(&nc) || !(0..BS_ROWS as i32).contains(&nr) {
                        return false;
                    }
                    self.grid[nr as usize][nc as usize]
                        .map(|nb| nb.armed_square && nb.kind == cell.kind)
                        .unwrap_or(false)
                };

                if !same_at(c as i32, r as i32 - 1) {
                    ui.plugin_draw_line(x0, y0, x1, y0, w_outer, outer_col);
                    ui.plugin_draw_line(x0, y0, x1, y0, w_inner, inner_col);
                }
                if !same_at(c as i32, r as i32 + 1) {
                    ui.plugin_draw_line(x0, y1, x1, y1, w_outer, outer_col);
                    ui.plugin_draw_line(x0, y1, x1, y1, w_inner, inner_col);
                }
                if !same_at(c as i32 - 1, r as i32) {
                    ui.plugin_draw_line(x0, y0, x0, y1, w_outer, outer_col);
                    ui.plugin_draw_line(x0, y0, x0, y1, w_inner, inner_col);
                }
                if !same_at(c as i32 + 1, r as i32) {
                    ui.plugin_draw_line(x1, y0, x1, y1, w_outer, outer_col);
                    ui.plugin_draw_line(x1, y0, x1, y1, w_inner, inner_col);
                }
            }
        }

        let fr = BS_ROWS - 1;
        let floor_armed =
            (0..BS_COLS).all(|c| self.grid[fr][c].map(|x| x.armed_row).unwrap_or(false));
        if floor_armed {
            let rx = lay.grid_x + 1.0;
            let ry = lay.grid_y + (fr as f32) * tile + 1.0;
            let rw = lay.grid_w - 2.0;
            let rh = tile - 2.0;
            ui.plugin_stroke_rect(rx, ry, rw, rh, 4.0, w_outer, outer_col);
            ui.plugin_stroke_rect(rx + 2.0, ry + 2.0, rw - 4.0, rh - 4.0, 3.0, w_inner, inner_col);
        }
    }

    pub fn render(
        &self,
        ui: &mut UiEngine,
        t: ThemeColors,
        header: &HeaderState<'_>,
        uk: bool,
        win_w: u32,
        win_h: u32,
    ) {
        if self.menu_open {
            let music_lbl = if self.music_playing {
                tr(uk, "Pause Music", "Пауза музики")
            } else {
                tr(uk, "Play Music", "Увімкнути музику")
            };
            let diff_lbl = match self.difficulty {
                0 => tr(uk, "Chill", "Легка"),
                2 => tr(uk, "Overtime", "Хардкор"),
                _ => tr(uk, "Normal", "Стандарт"),
            };
            let sync_lbl = format!("+{} ms", BS_SYNC_OFFSETS_MS[self.latency_idx]);
            let items = [
                PluginMenuRow::action(tr(uk, "Resume", "Продовжити")),
                PluginMenuRow::action(tr(uk, "Restart", "Почати знову")),
                PluginMenuRow::action(music_lbl),
                PluginMenuRow::option(tr(uk, "Difficulty", "Складність"), diff_lbl),
                PluginMenuRow::option(tr(uk, "Audio Sync", "Синхронізація"), &sync_lbl),
                PluginMenuRow::submenu(tr(uk, "Help", "Довідка")),
                PluginMenuRow::action(tr(uk, "Quit", "Вихід")),
            ];
            render_native_plugin_menu(
                ui,
                t,
                header,
                tr(uk, "Beat Stack", "Біт Стек"),
                &items,
                self.menu_sel,
            );
            return;
        }

        let (lw, lh) = ui.plugin_begin_ex(t, t.bg_rgb, Some(header), win_w, win_h, true);
        let lay = BsComputedLayout::compute(lw, lh);
        let tile = lay.tile;
        let bf = self.beat_frac;
        let strong_hi = self.strong_pulse > 0.35;

        // 1. Symmetric Outer Warehouse Shaft Frame (ZERO left girder protrusion & ZERO Sweep Line!)
        ui.plugin_stroke_rect(
            lay.shaft_x,
            lay.shaft_y,
            lay.shaft_w,
            lay.shaft_h,
            BS_SPEC.frame_radius,
            BS_SPEC.wall_stroke,
            t.fg_rgb,
        );

        // 2. Gantry Rail + Strong-Beat Rhythm Tick Markers & Column Guides
        let rail_y = lay.shaft_y + tile * BS_SPEC.rail_top_ratio;
        let rail_h = tile * BS_SPEC.rail_h_ratio;
        ui.plugin_fill_rect(lay.grid_x, rail_y, lay.grid_w, rail_h, 0.0, t.fg2_rgb);
        ui.plugin_draw_line(lay.grid_x, rail_y, lay.grid_x + lay.grid_w, rail_y, 2.5, t.fg_rgb);
        ui.plugin_draw_line(
            lay.grid_x,
            rail_y + rail_h,
            lay.grid_x + lay.grid_w,
            rail_y + rail_h,
            2.5,
            t.fg_rgb,
        );
        for c in 0..BS_COLS {
            let tx = lay.grid_x + (c as f32 + 0.5) * tile;
            let tick_pad = if strong_hi { 1.0 } else { rail_h * 0.24 };
            ui.plugin_draw_line(
                tx,
                rail_y + tick_pad,
                tx,
                rail_y + rail_h - tick_pad,
                if strong_hi { 2.5 } else { 1.5 },
                if strong_hi { t.bg_rgb } else { t.fg1_rgb },
            );
        }

        ui.plugin_draw_line(
            lay.grid_x + 2.0,
            lay.grid_y,
            lay.grid_x + lay.grid_w - 2.0,
            lay.grid_y,
            if strong_hi { 2.2 } else { 1.5 },
            if strong_hi { t.fg2_rgb } else { t.fg1_rgb },
        );
        for c in 1..BS_COLS {
            let gx = lay.grid_x + (c as f32) * tile;
            ui.plugin_draw_line(
                gx,
                lay.grid_y + 4.0,
                gx,
                lay.grid_y + lay.grid_h - 4.0,
                1.0,
                t.fg1_rgb,
            );
        }

        // 3. Roller Floor Plate
        let floor_y = lay.grid_y + lay.grid_h;
        ui.plugin_fill_rect(lay.grid_x, floor_y, lay.grid_w, lay.floor_plate_h, 0.0, t.fg2_rgb);
        ui.plugin_draw_line(
            lay.grid_x,
            floor_y,
            lay.grid_x + lay.grid_w,
            floor_y,
            BS_SPEC.wall_stroke,
            t.fg_rgb,
        );
        let rr = (lay.floor_plate_h * 0.28).clamp(2.5, 5.5);
        for c in 0..BS_COLS {
            ui.plugin_fill_circle(
                lay.grid_x + (c as f32 + 0.5) * tile,
                floor_y + lay.floor_plate_h * 0.54,
                rr,
                t.bg_rgb,
            );
        }

        // 4. Grounded Crates + Pulsing Armed Group Highlights & Falling Crates
        for r in 0..BS_ROWS {
            for c in 0..BS_COLS {
                if let Some(cell) = self.grid[r][c] {
                    let x = lay.grid_x + (c as f32) * tile;
                    let off = (cell.settle_px_frac as f32 * 0.01) * tile * 0.65;
                    let y = lay.grid_y + (r as f32) * tile - off;
                    Self::draw_crate_wasm(ui, t, x, y, tile, cell.kind, cell.is_armed(), false, bf);
                }
            }
        }
        self.draw_armed_highlights(ui, t, &lay);

        for fc in &self.falling {
            let x = lay.grid_x + (fc.col as f32) * tile;
            let y = lay.grid_y + ((fc.row as f32) + fc.snap_anim * 0.45) * tile;
            Self::draw_crate_wasm(ui, t, x, y, tile, fc.kind, false, false, bf);
        }

        // 5. Cranes
        for crane in &self.cranes {
            if !crane.active {
                continue;
            }
            let cx = lay.grid_x + (crane.vis_col + 0.5) * tile;
            let hw = tile * 0.58;
            let hh = tile * 0.34;
            let hx = cx - hw * 0.5;
            let hy = rail_y - 2.0;
            let flash = crane.mode == BsCraneMode::Telegraph && bf < 0.5;
            ui.plugin_fill_rect(hx, hy, hw, hh, 3.0, if flash { t.bg_rgb } else { t.fg_rgb });
            ui.plugin_stroke_rect(hx, hy, hw, hh, 3.0, 2.5, t.fg_rgb);
            let ec = if flash { t.fg_rgb } else { t.bg_rgb };
            let es = (tile * 0.08).max(3.0);
            ui.plugin_fill_rect(cx - hw * 0.24, hy + hh * 0.34, es, es, 1.0, ec);
            ui.plugin_fill_rect(cx + hw * 0.24 - es, hy + hh * 0.34, es, es, 1.0, ec);
            let st_top = hy + hh;
            let st_bot = st_top + tile * 0.16;
            ui.plugin_draw_line(cx, st_top, cx, st_bot, 3.5, t.fg_rgb);
            let sp = if crane.cargo.is_some() {
                if flash { tile * 0.54 } else { tile * 0.48 }
            } else {
                tile * (0.56 + crane.open_flash * 0.12)
            };
            let jb = st_bot + tile * 0.44;
            ui.plugin_draw_line(cx - sp, st_bot, cx + sp, st_bot, 3.0, t.fg_rgb);
            ui.plugin_draw_line(cx - sp, st_bot, cx - sp, jb, 3.0, t.fg_rgb);
            ui.plugin_draw_line(cx + sp, st_bot, cx + sp, jb, 3.0, t.fg_rgb);
            if let Some(kind) = crane.cargo {
                let cy = st_bot + tile * 0.04;
                Self::draw_crate_wasm(ui, t, cx - tile * 0.5, cy, tile, kind, false, flash, bf);
                if crane.mode == BsCraneMode::Telegraph {
                    let ay = cy + tile + 3.0;
                    let aw = tile * 0.22;
                    let col = if flash { t.fg_rgb } else { t.fg2_rgb };
                    ui.plugin_draw_line(cx - aw, ay, cx, ay + aw * 0.65, 3.0, col);
                    ui.plugin_draw_line(cx + aw, ay, cx, ay + aw * 0.65, 3.0, col);
                }
            }
        }

        // 6. Worker
        let (vx, vy, airborne, push_dir) = self.worker_vis();
        let dir = self.worker_facing as f32;
        let wx = lay.grid_x + vx * tile;
        let wy = lay.grid_y + vy * tile;
        let wcx = wx + tile * 0.5 + (push_dir as f32) * tile * 0.08;
        if !airborne {
            ui.plugin_fill_rect(
                wcx - tile * 0.28,
                wy + tile - 4.0,
                tile * 0.56,
                4.0,
                2.0,
                t.fg2_rgb,
            );
        }
        let leg_y = wy + tile * 0.72;
        let leg_h = if airborne { tile * 0.18 } else { tile * 0.25 };
        let leg_w = (tile * 0.15).max(4.0);
        let stride = if matches!(self.worker_action, BsWorkerAction::Walking { .. })
            || self.worker_walk_phase % 2 == 1
        {
            tile * 0.06
        } else {
            0.0
        };
        ui.plugin_fill_rect(wcx - tile * 0.20 - stride, leg_y, leg_w, leg_h, 2.0, t.fg_rgb);
        ui.plugin_fill_rect(wcx + tile * 0.06 + stride, leg_y, leg_w, leg_h, 2.0, t.fg_rgb);
        let bw = tile * 0.44;
        let bh = tile * 0.36;
        let bx = wcx - bw * 0.5;
        let by = wy + tile * 0.40;
        ui.plugin_fill_rect(bx, by, bw, bh, 3.0, t.fg_rgb);
        let stw = (tile * 0.08).max(2.5);
        ui.plugin_fill_rect(bx + tile * 0.07, by + 3.0, stw, bh * 0.52, 1.0, t.bg_rgb);
        ui.plugin_fill_rect(bx + bw - tile * 0.07 - stw, by + 3.0, stw, bh * 0.52, 1.0, t.bg_rgb);
        if push_dir != 0 {
            let ax = if push_dir > 0 {
                bx + bw - 2.0
            } else {
                bx - tile * 0.20
            };
            ui.plugin_fill_rect(ax, by + tile * 0.05, tile * 0.22, (tile * 0.11).max(3.5), 2.0, t.fg_rgb);
        }
        let hdw = tile * 0.36;
        let hdh = tile * 0.24;
        let hdx = wcx - hdw * 0.5;
        let hdy = wy + tile * 0.18;
        ui.plugin_fill_rect(hdx, hdy, hdw, hdh, 2.0, t.bg_rgb);
        ui.plugin_stroke_rect(hdx, hdy, hdw, hdh, 2.0, 2.2, t.fg_rgb);
        ui.plugin_fill_rect(
            wcx + dir * tile * 0.06 - 1.5,
            hdy + hdh * 0.32,
            3.5,
            3.5,
            1.0,
            t.fg_rgb,
        );
        let nx = if dir > 0.0 {
            hdx + hdw - 1.0
        } else {
            hdx - tile * 0.09
        };
        ui.plugin_fill_rect(nx, hdy + hdh * 0.38, tile * 0.10, (tile * 0.08).max(2.5), 1.0, t.fg_rgb);
        let hat_w = tile * 0.44;
        let hat_h = tile * 0.16;
        let hat_x = wcx - hat_w * 0.5;
        let hat_y = wy + tile * 0.05;
        ui.plugin_fill_rect(hat_x, hat_y, hat_w, hat_h, 3.0, t.fg2_rgb);
        ui.plugin_stroke_rect(hat_x, hat_y, hat_w, hat_h, 3.0, 2.2, t.fg_rgb);
        let brim_x = if dir > 0.0 {
            hat_x
        } else {
            hat_x - tile * 0.10
        };
        ui.plugin_fill_rect(brim_x, hat_y + hat_h - 3.0, hat_w + tile * 0.10, 3.5, 1.0, t.fg_rgb);
        if self.worker_danger && bf < 0.72 {
            let sy = hat_y - tile * 0.16;
            ui.plugin_draw_line(wcx, sy - 6.0, wcx, sy + 1.0, 3.0, t.fg_rgb);
            ui.plugin_fill_circle(wcx, sy + 5.0, 2.0, t.fg_rgb);
        }

        // 7. Shatter Particles & Combo Callouts
        for p in &self.particles {
            let px = lay.grid_x + p.x * tile;
            let py = lay.grid_y + p.y * tile;
            let sz = (p.life * tile * 0.17).max(2.5);
            ui.plugin_fill_rect(
                px - sz * 0.5,
                py - sz * 0.5,
                sz,
                sz,
                1.5,
                if p.shade >= 3 { t.fg_rgb } else { t.fg2_rgb },
            );
        }
        if let Some((ref txt, cc, ry, _)) = self.callout {
            let cx = lay.grid_x + cc * tile;
            let cy = lay.grid_y + ry * tile;
            let tw = ui.plugin_measure_text(txt, BS_SPEC.font_callout, 3) + 24.0;
            ui.plugin_fill_rect(cx - tw * 0.5, cy - 18.0, tw, 36.0, 8.0, t.fg_rgb);
            ui.plugin_draw_text(cx, cy, txt, BS_SPEC.font_callout, 3, 1, t.bg_rgb);
        }

        // 8. Floor HUD Strip (`SCORE`, `HIGH`, `CHAIN ×N`, `BPM`)
        ui.plugin_fill_rect(
            lay.hud_x,
            lay.hud_y,
            lay.hud_w,
            lay.hud_h,
            BS_SPEC.hud_radius,
            t.bg_rgb,
        );
        ui.plugin_stroke_rect(
            lay.hud_x,
            lay.hud_y,
            lay.hud_w,
            lay.hud_h,
            BS_SPEC.hud_radius,
            if strong_hi {
                BS_SPEC.thin_stroke + 0.8
            } else {
                BS_SPEC.thin_stroke
            },
            if strong_hi { t.fg_rgb } else { t.fg2_rgb },
        );
        let col_w = lay.hud_w / 4.0;
        let lbl_y = lay.hud_y + 20.0;
        let val_y = lay.hud_y + 48.0;

        let c0 = lay.hud_x + col_w * 0.5;
        ui.plugin_draw_text(
            c0,
            lbl_y,
            tr(uk, "SCORE", "РАХУНОК"),
            BS_SPEC.font_hud_lbl,
            2,
            1,
            t.fg2_rgb,
        );
        ui.plugin_draw_text(
            c0,
            val_y,
            &self.score.to_string(),
            BS_SPEC.font_hud_val,
            3,
            1,
            t.fg_rgb,
        );

        let c1 = lay.hud_x + col_w * 1.5;
        ui.plugin_draw_text(
            c1,
            lbl_y,
            tr(uk, "HIGH", "РЕКОРД"),
            BS_SPEC.font_hud_lbl,
            2,
            1,
            t.fg2_rgb,
        );
        ui.plugin_draw_text(
            c1,
            val_y,
            &self.hi_score.max(self.score).to_string(),
            BS_SPEC.font_hud_val,
            3,
            1,
            t.fg_rgb,
        );

        let c2 = lay.hud_x + col_w * 2.5;
        let w_lbl = format!(
            "{} {} · {}",
            tr(uk, "W", "ХВ"),
            self.wave,
            tr(uk, "CHAIN", "СЕРІЯ")
        );
        ui.plugin_draw_text(c2, lbl_y, &w_lbl, BS_SPEC.font_hud_lbl, 2, 1, t.fg2_rgb);
        ui.plugin_draw_text(
            c2,
            val_y,
            &format!("×{}", self.chain),
            BS_SPEC.font_hud_val,
            3,
            1,
            t.fg_rgb,
        );

        let c3 = lay.hud_x + col_w * 3.5;
        let src_lbl = if self.music_playing {
            tr(uk, "LIVE AUDIO", "ЖИВИЙ ЗВУК")
        } else {
            tr(uk, "120 BPM", "120 BPM")
        };
        ui.plugin_draw_text(c3, lbl_y, src_lbl, BS_SPEC.font_hud_lbl, 2, 1, t.fg2_rgb);
        let bpm_s = format!("{:.0} BPM", self.effective_bpm.round());
        let bpm_w = ui.plugin_measure_text(&bpm_s, BS_SPEC.font_hud_val, 3);
        ui.plugin_fill_circle(
            c3 - bpm_w * 0.5 - 14.0,
            val_y,
            5.0 + self.bpm_pulse * 2.0 + self.strong_pulse * 2.8,
            if self.strong_pulse > 0.35 || self.bpm_pulse > 0.55 {
                t.fg_rgb
            } else {
                t.fg2_rgb
            },
        );
        ui.plugin_draw_text(
            c3 + 4.0,
            val_y,
            &bpm_s,
            BS_SPEC.font_hud_val + self.strong_pulse * 1.5,
            3,
            1,
            t.fg_rgb,
        );

        for d in 1..4 {
            let dx = lay.hud_x + col_w * (d as f32);
            ui.plugin_draw_line(dx, lay.hud_y + 10.0, dx, lay.hud_y + lay.hud_h - 10.0, 1.5, t.fg1_rgb);
        }

        if self.lose_popup.open {
            let mut c = WasmUiCanvas(ui, t);
            self.lose_popup.draw_w(&mut c, to_sdk_theme(t), lw, lh);
        } else if let Some(reason) = self.lose_reason {
            let mut tmp = NativeConfirmPopup::default();
            let headline = match reason {
                BsLoseReason::Crushed => tr(uk, "Crushed!", "Придавило!"),
                BsLoseReason::ShaftJammed => tr(uk, "Shaft Jammed!", "Шахту заблоковано!"),
            };
            let stats = format!(
                "{}: {}  •  {}: {}  •  ×{}",
                tr(uk, "Score", "Рахунок"),
                self.score,
                tr(uk, "High", "Рекорд"),
                self.hi_score.max(self.score),
                self.max_chain
            );
            tmp.open_result(
                headline,
                &stats,
                &[tr(uk, "New Game", "Нова гра"), tr(uk, "Quit", "Вихід")],
            );
            let mut c = WasmUiCanvas(ui, t);
            tmp.draw_w(&mut c, to_sdk_theme(t), lw, lh);
        }
    }
}

/* ============================================================================
 * 10. DJ MIXER — 1:1 with `plugins/dj-mixer/src/lib.rs` + `uipod_dj::ManualDjCore`
 * ========================================================================== */

use std::sync::Mutex as StdMutex;
use uipod_dj::ManualDjCore;
use uipod_plugin_sdk::{DjCueAction, DjDeckId, DjTempoMode, PluginDjDeckTelemetry, PluginDjTelemetry};

static WASM_MANUAL_DJ: StdMutex<Option<ManualDjCore>> = StdMutex::new(None);

pub fn with_wasm_manual_dj<R>(f: impl FnOnce(&mut ManualDjCore) -> R) -> R {
    let mut guard = WASM_MANUAL_DJ.lock().unwrap_or_else(|e| e.into_inner());
    let core = guard.get_or_insert_with(|| ManualDjCore::new(48_000));
    f(core)
}

const WASM_DJ_HELP: PluginHelpContent = PluginHelpContent {
    title_en: "DJ Mixer — Help",
    title_uk: "DJ Мікшер — Довідка",
    controls: &[
        HelpControl {
            key_en: "{SELECT}",
            key_uk: "{SELECT}",
            action_en: "Switch Deck A / Deck B focus",
            action_uk: "Перемкнути фокус Деки A / B",
        },
        HelpControl {
            key_en: "{L2} / {R2}",
            key_uk: "{L2} / {R2}",
            action_en: "Quick Track Loader",
            action_uk: "Швидкий вибір треку",
        },
        HelpControl {
            key_en: "{LEFT} / {RIGHT}",
            key_uk: "{LEFT} / {RIGHT}",
            action_en: "Crossfader (2x tap: Cut)",
            action_uk: "Кроссфейдер (2x: Зріз)",
        },
        HelpControl {
            key_en: "{UP} / {DOWN}",
            key_uk: "{UP} / {DOWN}",
            action_en: "Bipolar LPF / HPF Filter",
            action_uk: "Біполярний LPF / HPF фільтр",
        },
        HelpControl {
            key_en: "{A} / {B}",
            key_uk: "{A} / {B}",
            action_en: "Play/Pause · Cue & Stutter",
            action_uk: "Грати/Пауза · Cue та Stutter",
        },
        HelpControl {
            key_en: "{X} / {Y}",
            key_uk: "{X} / {Y}",
            action_en: "Beat Loop · Beat Sync",
            action_uk: "Біт-луп · Біт-синхронізація",
        },
        HelpControl {
            key_en: "{L1} / {R1}",
            key_uk: "{L1} / {R1}",
            action_en: "Phase Bend / ±4 Beat Jump",
            action_uk: "Підгін фази / ±4 долі",
        },
        HelpControl {
            key_en: "{START} / {MENU}",
            key_uk: "{START} / {MENU}",
            action_en: "DJ Menu & Layout",
            action_uk: "Меню DJ та макет",
        },
    ],
    rules_en: &[
        "Load tracks into Deck A and Deck B, lock Beat Sync ({Y}), and align the 4-beat grid.",
        "Blend smoothly with the Equal-Power Crossfader, Bass Swap, and resonant Filter.",
    ],
    rules_uk: &[
        "Завантажте треки у Деку A та B, увімкніть Sync ({Y}) і вирівняйте сітку часток.",
        "Зводьте треки кроссфейдером із Bass Swap, петлями та резонансним фільтром.",
    ],
};

struct DjWasmLayoutSpec {
    margin_x: f32,
    deck_top_y: f32,
    deck_gap: f32,
    deck_h: f32,
    deck_radius: f32,
    deck_pad_x: f32,
    deck_focus_stroke: f32,
    deck_idle_stroke: f32,
    deck_header_cy_off: f32,
    deck_loop_cy_off: f32,
    deck_meta_cy_off: f32,
    deck_prog_y_off: f32,
    deck_prog_h: f32,
    wave_y_off: f32,
    wave_h: f32,
    wave_bar_gap: f32,
    wave_bar_radius: f32,
    pills_y: f32,
    pills_h: f32,
    pills_gap: f32,
    pills_radius: f32,
    pill_sync_w: f32,
    pill_filter_w: f32,
    pill_bass_w: f32,
    xfader_margin_x: f32,
    xfader_y: f32,
    xfader_h: f32,
    xfader_radius: f32,
    xfader_track_inset: f32,
    xfader_track_h: f32,
    xfader_cap_w: f32,
    xfader_cap_h: f32,
    xfader_cap_radius: f32,
    font_deck_title: f32,
    font_loop_badge: f32,
    font_meta: f32,
    font_pill: f32,
    font_xfader_ab: f32,
}

impl DjWasmLayoutSpec {
    fn compute(_sw: f32, sh: f32) -> Self {
        let extra_h = (sh - 768.0).max(0.0);
        let deck_h = 366.0 + extra_h * 0.52;
        let deck_top_y = CONTENT_TOP_Y + 6.0;
        let pills_y = deck_top_y + deck_h + 20.0 + extra_h * 0.14;
        let xfader_y = pills_y + 68.0 + 20.0 + extra_h * 0.14;
        Self {
            margin_x: 32.0,
            deck_top_y,
            deck_gap: 24.0,
            deck_h,
            deck_radius: 18.0,
            deck_pad_x: 24.0,
            deck_focus_stroke: 2.5,
            deck_idle_stroke: 1.2,
            deck_header_cy_off: 38.0,
            deck_loop_cy_off: 68.0,
            deck_meta_cy_off: 100.0,
            deck_prog_y_off: 124.0,
            deck_prog_h: 8.0,
            wave_y_off: 148.0,
            wave_h: (deck_h - 170.0).max(120.0),
            wave_bar_gap: 3.5,
            wave_bar_radius: 2.5,
            pills_y,
            pills_h: 68.0,
            pills_gap: 20.0,
            pills_radius: 16.0,
            pill_sync_w: 144.0,
            pill_filter_w: 164.0,
            pill_bass_w: 156.0,
            xfader_margin_x: 48.0,
            xfader_y,
            xfader_h: 114.0,
            xfader_radius: 18.0,
            xfader_track_inset: 92.0,
            xfader_track_h: 12.0,
            xfader_cap_w: 36.0,
            xfader_cap_h: 86.0,
            xfader_cap_radius: 14.0,
            font_deck_title: 34.0,
            font_loop_badge: 22.0,
            font_meta: 24.0,
            font_pill: 24.0,
            font_xfader_ab: 40.0,
        }
    }
}

pub struct DjMixerWasmPlugin {
    pub menu_open: bool,
    pub menu_sel: usize,
    pub loader_open: bool,
    pub loader_target: DjDeckId,
    pub loader_sel: usize,
    pub track_pool: Vec<(String, u32)>,
    pub deck_track_indices: [usize; 2],
    pub acquired_sent: bool,
    pub focused_deck: DjDeckId,
    pub crossfader: f32,
    pub xfade_hold_sec: f32,
    pub clock_ms: u64,
    pub last_left_tap_ms: u64,
    pub last_right_tap_ms: u64,
    pub bass_swap: bool,
    pub tempo_mode: DjTempoMode,
    pub single_deck_layout: bool,
    pub deck_filters: [f32; 2],
    pub filter_detent_until_ms: [u64; 2],
    pub deck_ratios: [f32; 2],
    pub cue_preview_held: [bool; 2],
    pub cue_latched_play: [bool; 2],
    pub last_b_tap_ms: [u64; 2],
    pub last_tel: PluginDjTelemetry,
    pub splash: Option<(String, f32)>,
}

impl DjMixerWasmPlugin {
    pub fn new(track_labels: &[(String, u32)]) -> Self {
        with_wasm_manual_dj(|c| {
            c.reset_session();
            c.set_crossfader(0.0, true);
        });
        Self {
            menu_open: false,
            menu_sel: 0,
            loader_open: false,
            loader_target: DjDeckId::DeckB,
            loader_sel: 0,
            track_pool: track_labels.to_vec(),
            deck_track_indices: [0, if track_labels.len() > 1 { 1 } else { 0 }],
            acquired_sent: false,
            focused_deck: DjDeckId::DeckA,
            crossfader: 0.0,
            xfade_hold_sec: 0.0,
            clock_ms: 0,
            last_left_tap_ms: 0,
            last_right_tap_ms: 0,
            bass_swap: true,
            tempo_mode: DjTempoMode::MasterTempo,
            single_deck_layout: false,
            deck_filters: [0.0, 0.0],
            filter_detent_until_ms: [0, 0],
            deck_ratios: [1.0, 1.0],
            cue_preview_held: [false, false],
            cue_latched_play: [false, false],
            last_b_tap_ms: [0, 0],
            last_tel: PluginDjTelemetry::default(),
            splash: None,
        }
    }

    pub fn promoted_exit_state(&self) -> (usize, u32, bool) {
        let snap = with_wasm_manual_dj(|c| c.snapshot_telemetry(false));
        let dom = if snap.crossfader <= 0.5 { 0usize } else { 1usize };
        let chosen = if snap.decks[dom].loaded != 0 {
            dom
        } else {
            1 - dom
        };
        (
            self.deck_track_indices[chosen],
            snap.decks[chosen].elapsed_ms,
            snap.decks[chosen].playing != 0,
        )
    }

    pub fn update(&mut self, dt: f32, pressed: u32, held: u32, uk: bool) -> PluginAction {
        self.clock_ms = self.clock_ms.saturating_add((dt * 1000.0).round() as u64);
        let now_ms = self.clock_ms;

        if !self.acquired_sent {
            self.acquired_sent = true;
            return PluginAction::ManualDjAcquire;
        }

        self.last_tel = with_wasm_manual_dj(|c| c.snapshot_telemetry(true));

        if self.menu_open {
            let (cancel, act, _) = nav_menu_input(pressed, &mut self.menu_sel, 8);
            if cancel || (pressed & btn::START) != 0 {
                self.menu_open = false;
                return PluginAction::Click;
            }
            if act {
                match self.menu_sel {
                    0 if (pressed & btn::A) != 0 => {
                        self.menu_open = false;
                        self.loader_target = DjDeckId::DeckA;
                        self.loader_open = true;
                    }
                    1 if (pressed & btn::A) != 0 => {
                        self.menu_open = false;
                        self.loader_target = DjDeckId::DeckB;
                        self.loader_open = true;
                    }
                    2 => {
                        self.tempo_mode = match self.tempo_mode {
                            DjTempoMode::MasterTempo => DjTempoMode::Vinyl,
                            DjTempoMode::Vinyl => DjTempoMode::MasterTempo,
                        };
                        let r0 = self.deck_ratios[0];
                        let r1 = self.deck_ratios[1];
                        let tm = self.tempo_mode;
                        with_wasm_manual_dj(|c| {
                            c.set_deck_tempo(DjDeckId::DeckA, r0, tm, 0.0);
                            c.set_deck_tempo(DjDeckId::DeckB, r1, tm, 0.0);
                        });
                    }
                    3 => {
                        self.bass_swap = !self.bass_swap;
                        let xf = self.crossfader;
                        let bs = self.bass_swap;
                        with_wasm_manual_dj(|c| c.set_crossfader(xf, bs));
                    }
                    4 if (pressed & btn::A) != 0 => {
                        let fidx = self.focused_deck.index();
                        self.deck_filters[fidx] = 0.0;
                        let fd = self.focused_deck;
                        with_wasm_manual_dj(|c| c.set_deck_filter(fd, 0.0));
                        self.menu_open = false;
                    }
                    5 => {
                        self.single_deck_layout = !self.single_deck_layout;
                    }
                    6 if (pressed & btn::A) != 0 => {
                        return PluginAction::OpenHelp {
                            title: WASM_DJ_HELP.header_title(uk),
                            body: WASM_DJ_HELP.format_markdown(uk),
                        };
                    }
                    7 if (pressed & btn::A) != 0 => {
                        let (track_idx, pos_ms, playing) = self.promoted_exit_state();
                        with_wasm_manual_dj(|c| c.reset_session());
                        return PluginAction::ManualDjExit {
                            track_idx,
                            pos_ms,
                            playing,
                        };
                    }
                    _ => {}
                }
                return PluginAction::Click;
            }
            return PluginAction::Continue;
        }

        if (pressed & (btn::START | btn::MENU)) != 0 {
            self.loader_open = false;
            self.menu_open = true;
            self.cue_preview_held = [false, false];
            return PluginAction::Click;
        }

        if self.loader_open {
            if (pressed & (btn::B | btn::L2 | btn::R2)) != 0 {
                self.loader_open = false;
                return PluginAction::Click;
            }
            if (pressed & btn::SELECT) != 0 {
                self.loader_target = self.loader_target.opposite();
                return PluginAction::Click;
            }
            if !self.track_pool.is_empty() {
                let n = self.track_pool.len();
                if (pressed & btn::UP) != 0 {
                    self.loader_sel = (self.loader_sel + n - 1) % n;
                    return PluginAction::Click;
                }
                if (pressed & btn::DOWN) != 0 {
                    self.loader_sel = (self.loader_sel + 1) % n;
                    return PluginAction::Click;
                }
                if (pressed & btn::A) != 0 {
                    let target = self.loader_target;
                    let chosen_idx = self.loader_sel;
                    self.deck_track_indices[target.index()] = chosen_idx;
                    self.deck_filters[target.index()] = 0.0;
                    self.deck_ratios[target.index()] = 1.0;
                    self.focused_deck = target;
                    self.loader_open = false;
                    return PluginAction::ManualDjLoadDeck(target as u8, chosen_idx);
                }
            }
            return PluginAction::Continue;
        }

        let focus = self.focused_deck;
        let fidx = focus.index();
        let dt_focus = self.last_tel.decks[fidx];
        let mut wake_audio = false;

        if (pressed & btn::SELECT) != 0 {
            let r = self.deck_ratios[fidx];
            let tm = self.tempo_mode;
            with_wasm_manual_dj(|c| c.set_deck_tempo(focus, r, tm, 0.0));
            self.focused_deck = focus.opposite();
        }

        if (pressed & (btn::L2 | btn::R2)) != 0 {
            self.loader_target = if (pressed & btn::L2) != 0 && (pressed & btn::R2) == 0 {
                if self.last_tel.decks[0].playing == 0 {
                    DjDeckId::DeckA
                } else if self.last_tel.decks[1].playing == 0 {
                    DjDeckId::DeckB
                } else {
                    self.focused_deck
                }
            } else if self.last_tel.decks[1].playing == 0 {
                DjDeckId::DeckB
            } else if self.last_tel.decks[0].playing == 0 {
                DjDeckId::DeckA
            } else {
                self.focused_deck
            };
            self.loader_open = true;
            return PluginAction::Click;
        }

        let held_l = (held & btn::LEFT) != 0 && (held & btn::RIGHT) == 0;
        let held_r = (held & btn::RIGHT) != 0 && (held & btn::LEFT) == 0;
        if (pressed & btn::LEFT) != 0 && !held_r {
            if now_ms.saturating_sub(self.last_left_tap_ms) <= 230 {
                self.crossfader = if self.crossfader > 0.55 { 0.5 } else { 0.0 };
                let xf = self.crossfader;
                let bs = self.bass_swap;
                with_wasm_manual_dj(|c| c.set_crossfader(xf, bs));
            }
            self.last_left_tap_ms = now_ms;
        }
        if (pressed & btn::RIGHT) != 0 && !held_l {
            if now_ms.saturating_sub(self.last_right_tap_ms) <= 230 {
                self.crossfader = if self.crossfader < 0.45 { 0.5 } else { 1.0 };
                let xf = self.crossfader;
                let bs = self.bass_swap;
                with_wasm_manual_dj(|c| c.set_crossfader(xf, bs));
            }
            self.last_right_tap_ms = now_ms;
        }
        if held_l || held_r {
            self.xfade_hold_sec = (self.xfade_hold_sec + dt).min(1.5);
            let speed = 0.52 + 0.95 * (self.xfade_hold_sec / 0.75).min(1.0);
            let dir = if held_r { 1.0 } else { -1.0 };
            self.crossfader = (self.crossfader + dir * speed * dt).clamp(0.0, 1.0);
            let xf = self.crossfader;
            let bs = self.bass_swap;
            with_wasm_manual_dj(|c| c.set_crossfader(xf, bs));
        } else {
            self.xfade_hold_sec = 0.0;
        }

        let held_up = (held & btn::UP) != 0 && (held & btn::DOWN) == 0;
        let held_dn = (held & btn::DOWN) != 0 && (held & btn::UP) == 0;
        if (held_up || held_dn) && now_ms >= self.filter_detent_until_ms[fidx] {
            let dir = if held_up { 1.0 } else { -1.0 };
            let prev = self.deck_filters[fidx];
            let mut next = (prev + dir * 0.78 * dt).clamp(-1.0, 1.0);
            if (prev < -0.005 && next >= -0.005) || (prev > 0.005 && next <= 0.005) {
                next = 0.0;
                self.filter_detent_until_ms[fidx] = now_ms + 180;
            }
            self.deck_filters[fidx] = next;
            with_wasm_manual_dj(|c| c.set_deck_filter(focus, next));
        }

        if (pressed & btn::A) != 0 && dt_focus.loaded != 0 {
            if self.cue_preview_held[fidx] {
                self.cue_latched_play[fidx] = true;
            } else {
                let next_play = dt_focus.playing == 0;
                let quant = dt_focus.sync_locked != 0;
                with_wasm_manual_dj(|c| c.set_deck_playing(focus, next_play, quant));
                if next_play {
                    wake_audio = true;
                }
            }
        }

        if (pressed & btn::B) != 0 && dt_focus.loaded != 0 {
            let rapid = now_ms.saturating_sub(self.last_b_tap_ms[fidx]) <= 340;
            self.last_b_tap_ms[fidx] = now_ms;
            if dt_focus.playing != 0 {
                if rapid {
                    with_wasm_manual_dj(|c| c.trigger_cue(focus, DjCueAction::CueStutter));
                    self.cue_preview_held[fidx] = true;
                    self.cue_latched_play[fidx] = true;
                    wake_audio = true;
                } else {
                    with_wasm_manual_dj(|c| c.trigger_cue(focus, DjCueAction::CueReturn));
                    self.cue_preview_held[fidx] = false;
                    self.cue_latched_play[fidx] = false;
                }
            } else if dt_focus.elapsed_ms.abs_diff(dt_focus.cue_ms) > 35 {
                with_wasm_manual_dj(|c| c.trigger_cue(focus, DjCueAction::SetCueHere));
                self.splash = Some((
                    tr(uk, "Cue Set", "Cue встановлено").to_string(),
                    1.0,
                ));
            } else {
                with_wasm_manual_dj(|c| c.trigger_cue(focus, DjCueAction::CueStutter));
                self.cue_preview_held[fidx] = true;
                self.cue_latched_play[fidx] = false;
                wake_audio = true;
            }
        }
        if self.cue_preview_held[fidx] && (held & btn::B) == 0 {
            self.cue_preview_held[fidx] = false;
            if !self.cue_latched_play[fidx] {
                with_wasm_manual_dj(|c| c.trigger_cue(focus, DjCueAction::CueReturn));
            }
        }

        if (pressed & btn::X) != 0 && dt_focus.loaded != 0 {
            let next_loop = dt_focus.loop_length().next_cycle();
            with_wasm_manual_dj(|c| c.set_deck_loop(focus, next_loop));
        }

        if (pressed & btn::Y) != 0 && dt_focus.loaded != 0 {
            let next_sync = dt_focus.sync_locked == 0;
            with_wasm_manual_dj(|c| c.set_deck_sync(focus, next_sync));
            if !next_sync {
                self.deck_ratios[fidx] = 1.0;
            }
        }

        let mut bend = 0.0f32;
        if dt_focus.playing != 0 {
            if (held & btn::L1) != 0 && (held & btn::R1) == 0 {
                bend = -0.04;
            } else if (held & btn::R1) != 0 && (held & btn::L1) == 0 {
                bend = 0.04;
            }
        } else {
            if (pressed & btn::L1) != 0 {
                with_wasm_manual_dj(|c| c.seek_beats(focus, -4));
            }
            if (pressed & btn::R1) != 0 {
                with_wasm_manual_dj(|c| c.seek_beats(focus, 4));
            }
        }
        if dt_focus.sync_locked != 0 && dt_focus.native_bpm > 20.0 {
            self.deck_ratios[fidx] =
                (dt_focus.effective_bpm / dt_focus.native_bpm).clamp(0.75, 1.25);
        }
        let r_cur = self.deck_ratios[fidx];
        let tm_cur = self.tempo_mode;
        with_wasm_manual_dj(|c| {
            c.set_deck_tempo(focus, r_cur, tm_cur, bend);
            if self.last_tel.decks[0].playing == 0 && self.last_tel.decks[1].playing == 0 {
                c.step_idle_controls();
            }
        });

        self.last_tel = with_wasm_manual_dj(|c| c.snapshot_telemetry(true));
        if wake_audio {
            PluginAction::ManualDjWake
        } else {
            PluginAction::Continue
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_deck(
        &self,
        ui: &mut UiEngine,
        spec: &DjWasmLayoutSpec,
        t: ThemeColors,
        uk: bool,
        deck: DjDeckId,
        dt: &PluginDjDeckTelemetry,
        focused: bool,
        filter_val: f32,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
    ) {
        ui.plugin_fill_rect(x, y, w, h, spec.deck_radius, t.bg_rgb);
        ui.plugin_stroke_rect(
            x,
            y,
            w,
            h,
            spec.deck_radius,
            if focused {
                spec.deck_focus_stroke
            } else {
                spec.deck_idle_stroke
            },
            if focused { t.fg_rgb } else { t.fg1_rgb },
        );

        let inner_x = x + spec.deck_pad_x;
        let inner_w = (w - spec.deck_pad_x * 2.0).max(60.0);
        let right_x = inner_x + inner_w;
        let hdr_cy = y + spec.deck_header_cy_off;
        let deck_name = match deck {
            DjDeckId::DeckA => "DECK A",
            DjDeckId::DeckB => "DECK B",
        };
        let end_x = ui.plugin_draw_text(
            inner_x,
            hdr_cy,
            deck_name,
            spec.font_deck_title,
            3,
            0,
            t.fg_rgb,
        );
        if dt.loaded != 0 {
            let dot_cx = end_x + 14.0;
            if dt.playing != 0 {
                ui.plugin_fill_circle(dot_cx, hdr_cy, 5.5, t.fg_rgb);
            } else {
                ui.plugin_stroke_rect(dot_cx - 5.0, hdr_cy - 5.0, 10.0, 10.0, 5.0, 1.6, t.fg1_rgb);
            }
        }

        let bpm_txt = if dt.loaded != 0 {
            format!("{:.1} BPM", dt.effective_bpm)
        } else {
            "--.- BPM".to_string()
        };
        ui.plugin_draw_text(
            right_x,
            hdr_cy,
            &bpm_txt,
            spec.font_deck_title,
            3,
            2,
            if dt.loaded != 0 { t.fg_rgb } else { t.fg1_rgb },
        );

        if let Some(loop_lbl) = dt.loop_length().badge_label() {
            ui.plugin_draw_text(
                right_x,
                y + spec.deck_loop_cy_off,
                loop_lbl,
                spec.font_loop_badge,
                2,
                2,
                t.fg_rgb,
            );
        } else if filter_val.abs() > 0.05 && !focused {
            let flt_b = if filter_val < 0.0 {
                format!("LPF {:.0}%", (-filter_val * 100.0).round())
            } else {
                format!("HPF +{:.0}%", (filter_val * 100.0).round())
            };
            ui.plugin_draw_text(
                right_x,
                y + spec.deck_loop_cy_off,
                &flt_b,
                spec.font_loop_badge - 2.0,
                1,
                2,
                t.fg1_rgb,
            );
        }

        let meta_cy = y + spec.deck_meta_cy_off;
        let rem_sec = (dt.remaining_ms + 500) / 1000;
        let rem_s = if dt.loaded != 0 {
            format!("-{:02}:{:02}", rem_sec / 60, rem_sec % 60)
        } else {
            "-00:00".to_string()
        };
        let rem_w = ui.plugin_measure_text(&rem_s, spec.font_meta, 1);
        ui.plugin_draw_text(
            right_x,
            meta_cy,
            &rem_s,
            spec.font_meta,
            1,
            2,
            if dt.loaded != 0 { t.fg_rgb } else { t.fg1_rgb },
        );

        let raw_meta = if dt.loaded != 0 {
            let a = dt.artist_str();
            let ti = dt.title_str();
            if !a.is_empty() && !ti.is_empty() {
                format!("{a} — {ti}")
            } else if !ti.is_empty() {
                ti.to_string()
            } else {
                tr(uk, "Untitled Track", "Без назви").to_string()
            }
        } else {
            tr(uk, "No Track Loaded", "Трек не завантажено").to_string()
        };
        let max_meta_w = (inner_w - rem_w - 16.0).max(20.0);
        let mut clipped = raw_meta.clone();
        if ui.plugin_measure_text(&clipped, spec.font_meta, 1) > max_meta_w {
            clipped.clear();
            for ch in raw_meta.chars() {
                clipped.push(ch);
                if ui.plugin_measure_text(&format!("{clipped}…"), spec.font_meta, 1) > max_meta_w {
                    clipped.pop();
                    break;
                }
            }
            clipped.push('…');
        }
        ui.plugin_draw_text(
            inner_x,
            meta_cy,
            &clipped,
            spec.font_meta,
            1,
            0,
            if dt.loaded != 0 { t.fg_rgb } else { t.fg1_rgb },
        );

        let prog_y = y + spec.deck_prog_y_off;
        let prog_h = spec.deck_prog_h;
        let prog_r = prog_h * 0.5;
        ui.plugin_fill_rect(inner_x, prog_y, inner_w, prog_h, prog_r, t.fg2_rgb);
        ui.plugin_stroke_rect(inner_x, prog_y, inner_w, prog_h, prog_r, 1.0, t.fg1_rgb);
        if dt.loaded != 0 && dt.duration_ms > 0 {
            let frac = ((dt.elapsed_ms as f32) / (dt.duration_ms as f32)).clamp(0.0, 1.0);
            let fw = (inner_w * frac).max(if frac > 0.002 { prog_h } else { 0.0 });
            if fw > 0.5 {
                ui.plugin_fill_rect(inner_x, prog_y, fw, prog_h, prog_r, t.fg_rgb);
            }
            let cue_x = inner_x + inner_w * ((dt.cue_ms as f32) / (dt.duration_ms as f32)).clamp(0.0, 1.0);
            ui.plugin_draw_line(cue_x, prog_y - 3.0, cue_x, prog_y + prog_h + 3.0, 2.0, t.fg_rgb);
        }

        let wave_x = inner_x;
        let wave_y = y + spec.wave_y_off;
        let wave_w = inner_w;
        let wave_h = (y + h - 22.0 - wave_y).max(spec.wave_h.min(80.0));
        let wave_bottom = wave_y + wave_h;
        let wave_cx = wave_x + wave_w * 0.5;

        if let Some(loop_beats) = dt.loop_length().beats_f32() {
            let box_w = (wave_w * (loop_beats.min(3.4) / 4.0)).clamp(36.0, wave_w - 24.0);
            ui.plugin_fill_rect(
                wave_cx - box_w * 0.5,
                wave_y + 2.0,
                box_w,
                wave_h - 4.0,
                8.0,
                t.fg2_rgb,
            );
        }

        ui.plugin_draw_line(wave_x, wave_y + 4.0, wave_x, wave_bottom, 1.0, t.fg1_rgb);
        ui.plugin_draw_line(
            wave_x + wave_w,
            wave_y + 4.0,
            wave_x + wave_w,
            wave_bottom,
            1.0,
            t.fg1_rgb,
        );

        let phase = dt.beat_phase.clamp(0.0, 0.9999);
        for n in -2i32..=2i32 {
            let rel_beats = (n as f32) - phase;
            if rel_beats > -1.98 && rel_beats < 1.98 {
                let gx = wave_cx + (rel_beats * 0.25) * wave_w;
                ui.plugin_draw_line(gx, wave_y + 2.0, gx, wave_bottom, 1.1, t.fg1_rgb);
            }
        }

        let slot_w = wave_w / 24.0;
        let bar_w = (slot_w - spec.wave_bar_gap).max(4.0);
        let max_bar_h = wave_h - 14.0;
        let center_sub = (phase * 6.0).floor() as i32;

        for i in 0..24usize {
            let pk = dt.bars_peak_24[i];
            let kk = dt.bars_kick_24[i];
            if dt.loaded == 0 || pk == 0 {
                continue;
            }
            let rel_sub = (i as i32) - 12;
            let is_beat_slot = (center_sub + rel_sub).rem_euclid(6) == 0;
            let norm = (pk as f32) * (1.0 / 255.0);
            let boost = if is_beat_slot && kk >= 115 { 1.12 } else { 1.0 };
            let bar_h = (norm * max_bar_h * boost).clamp(12.0, max_bar_h);
            let bx = wave_x + (i as f32) * slot_w + (slot_w - bar_w) * 0.5;
            let by = wave_bottom - bar_h;
            let col = if (is_beat_slot && kk >= 105) || (kk >= 165 && pk >= 135) {
                t.fg_rgb
            } else if i < 12 || pk >= 120 {
                t.fg1_rgb
            } else {
                t.fg2_rgb
            };
            ui.plugin_fill_rect(bx, by, bar_w, bar_h, spec.wave_bar_radius, col);
        }

        ui.plugin_draw_line(wave_cx, wave_y, wave_cx, wave_bottom + 2.0, 2.5, t.fg_rgb);
    }

    pub fn render(
        &self,
        ui: &mut UiEngine,
        t: ThemeColors,
        header: &HeaderState<'_>,
        uk: bool,
        win_w: u32,
        win_h: u32,
    ) {
        if self.menu_open {
            let tempo_lbl = match self.tempo_mode {
                DjTempoMode::MasterTempo => "Master Tempo",
                DjTempoMode::Vinyl => "Vinyl",
            };
            let bass_lbl = if self.bass_swap {
                tr(uk, "On", "Увімк.")
            } else {
                tr(uk, "Off", "Вимк.")
            };
            let lay_lbl = if self.single_deck_layout {
                tr(uk, "Single-Deck CDJ", "1 Дека CDJ")
            } else {
                tr(uk, "Dual-Deck", "2 Деки")
            };
            let items = [
                PluginMenuRow::submenu(tr(uk, "Load Track to Deck A", "Завантажити трек у Деку A")),
                PluginMenuRow::submenu(tr(uk, "Load Track to Deck B", "Завантажити трек у Деку B")),
                PluginMenuRow::option(tr(uk, "Tempo Mode", "Режим темпу"), tempo_lbl),
                PluginMenuRow::option(tr(uk, "Bass Swap", "Обмін басу"), bass_lbl),
                PluginMenuRow::action(tr(uk, "Reset Filter", "Скинути фільтр")),
                PluginMenuRow::option(tr(uk, "Layout", "Макет"), lay_lbl),
                PluginMenuRow::submenu(tr(uk, "Help", "Довідка")),
                PluginMenuRow::action(tr(uk, "Quit DJ Mixer", "Вийти з DJ Мікшера")),
            ];
            render_native_plugin_menu(
                ui,
                t,
                header,
                tr(uk, "DJ Menu", "Меню DJ"),
                &items,
                self.menu_sel,
            );
            return;
        }

        let mut hdr = *header;
        hdr.title = tr(uk, "DJ Mixer", "DJ Мікшер");
        let (sw, sh) = ui.plugin_begin_ex(t, t.bg_rgb, Some(&hdr), win_w, win_h, true);
        let spec = DjWasmLayoutSpec::compute(sw, sh);

        if self.single_deck_layout {
            let fidx = self.focused_deck.index();
            self.draw_deck(
                ui,
                &spec,
                t,
                uk,
                self.focused_deck,
                &self.last_tel.decks[fidx],
                true,
                self.deck_filters[fidx],
                spec.margin_x,
                spec.deck_top_y,
                (sw - spec.margin_x * 2.0).max(320.0),
                spec.deck_h,
            );
        } else {
            let card_w = ((sw - spec.margin_x * 2.0 - spec.deck_gap).max(320.0)) * 0.5;
            self.draw_deck(
                ui,
                &spec,
                t,
                uk,
                DjDeckId::DeckA,
                &self.last_tel.decks[0],
                self.focused_deck == DjDeckId::DeckA,
                self.deck_filters[0],
                spec.margin_x,
                spec.deck_top_y,
                card_w,
                spec.deck_h,
            );
            self.draw_deck(
                ui,
                &spec,
                t,
                uk,
                DjDeckId::DeckB,
                &self.last_tel.decks[1],
                self.focused_deck == DjDeckId::DeckB,
                self.deck_filters[1],
                spec.margin_x + card_w + spec.deck_gap,
                spec.deck_top_y,
                card_w,
                spec.deck_h,
            );
        }

        // Status Pills (`SYNC`, `FILTER`, `BASS SWAP`)
        let fidx = self.focused_deck.index();
        let sync_on = self.last_tel.decks[fidx].sync_locked != 0;
        let flt_v = self.deck_filters[fidx];
        let total_pw =
            spec.pill_sync_w + spec.pill_filter_w + spec.pill_bass_w + spec.pills_gap * 2.0;
        let px0 = (sw - total_pw) * 0.5;
        let py = spec.pills_y;
        let ph = spec.pills_h;

        ui.plugin_fill_rect(
            px0,
            py,
            spec.pill_sync_w,
            ph,
            spec.pills_radius,
            if sync_on { t.fg_rgb } else { t.fg2_rgb },
        );
        ui.plugin_draw_text(
            px0 + spec.pill_sync_w * 0.5,
            py + ph * 0.5,
            "SYNC",
            spec.font_pill + 1.0,
            3,
            1,
            if sync_on { t.bg_rgb } else { t.fg_rgb },
        );

        let x_flt = px0 + spec.pill_sync_w + spec.pills_gap;
        ui.plugin_fill_rect(x_flt, py, spec.pill_filter_w, ph, spec.pills_radius, t.fg2_rgb);
        if flt_v.abs() > 0.05 {
            ui.plugin_stroke_rect(
                x_flt,
                py,
                spec.pill_filter_w,
                ph,
                spec.pills_radius,
                2.0,
                t.fg_rgb,
            );
        }
        let (fl1, fl2) = if flt_v < -0.05 {
            ("LPF".to_string(), format!("-{}%", ((-flt_v) * 100.0).round() as i32))
        } else if flt_v > 0.05 {
            ("HPF".to_string(), format!("+{}%", (flt_v * 100.0).round() as i32))
        } else {
            ("FILTER:".to_string(), "0".to_string())
        };
        ui.plugin_draw_text(
            x_flt + spec.pill_filter_w * 0.5,
            py + ph * 0.34,
            &fl1,
            spec.font_pill - 1.0,
            3,
            1,
            t.fg_rgb,
        );
        ui.plugin_draw_text(
            x_flt + spec.pill_filter_w * 0.5,
            py + ph * 0.71,
            &fl2,
            spec.font_pill,
            3,
            1,
            t.fg_rgb,
        );

        let x_bs = x_flt + spec.pill_filter_w + spec.pills_gap;
        ui.plugin_fill_rect(
            x_bs,
            py,
            spec.pill_bass_w,
            ph,
            spec.pills_radius,
            if self.bass_swap { t.fg2_rgb } else { t.bg_rgb },
        );
        ui.plugin_stroke_rect(
            x_bs,
            py,
            spec.pill_bass_w,
            ph,
            spec.pills_radius,
            1.4,
            if self.bass_swap { t.fg1_rgb } else { t.fg2_rgb },
        );
        ui.plugin_draw_text(
            x_bs + spec.pill_bass_w * 0.5,
            py + ph * 0.34,
            "BASS",
            spec.font_pill - 1.0,
            3,
            1,
            if self.bass_swap { t.fg_rgb } else { t.fg1_rgb },
        );
        ui.plugin_draw_text(
            x_bs + spec.pill_bass_w * 0.5,
            py + ph * 0.71,
            if self.bass_swap { "SWAP" } else { "OFF" },
            spec.font_pill - 1.0,
            3,
            1,
            if self.bass_swap { t.fg_rgb } else { t.fg1_rgb },
        );

        // Crossfader Card
        let cx_x = spec.xfader_margin_x;
        let cx_y = spec.xfader_y;
        let cx_w = (sw - spec.xfader_margin_x * 2.0).max(200.0);
        let cx_h = spec.xfader_h;
        let cy = cx_y + cx_h * 0.5;
        ui.plugin_fill_rect(cx_x, cx_y, cx_w, cx_h, spec.xfader_radius, t.bg_rgb);
        ui.plugin_stroke_rect(cx_x, cx_y, cx_w, cx_h, spec.xfader_radius, 1.5, t.fg1_rgb);
        ui.plugin_draw_text(cx_x + 44.0, cy, "A", spec.font_xfader_ab, 3, 1, t.fg_rgb);
        ui.plugin_draw_text(
            cx_x + cx_w - 44.0,
            cy,
            "B",
            spec.font_xfader_ab,
            3,
            1,
            t.fg_rgb,
        );
        let trk_x = cx_x + spec.xfader_track_inset;
        let trk_w = (cx_w - spec.xfader_track_inset * 2.0).max(80.0);
        ui.plugin_fill_rect(
            trk_x,
            cy - spec.xfader_track_h * 0.5,
            trk_w,
            spec.xfader_track_h,
            spec.xfader_track_h * 0.5,
            t.fg2_rgb,
        );
        let mid_x = trk_x + trk_w * 0.5;
        ui.plugin_draw_line(mid_x, cy - 18.0, mid_x, cy + 18.0, 1.2, t.fg1_rgb);
        let cap_x = trk_x + self.crossfader.clamp(0.0, 1.0) * (trk_w - spec.xfader_cap_w).max(1.0);
        ui.plugin_fill_rect(
            cap_x,
            cy - spec.xfader_cap_h * 0.5,
            spec.xfader_cap_w,
            spec.xfader_cap_h,
            spec.xfader_cap_radius,
            t.fg_rgb,
        );

        // Quick Track Loader Modal (zero inline control hints)
        if self.loader_open {
            let mw = (sw - 112.0).clamp(480.0, 912.0);
            let mh = (sh - CONTENT_TOP_Y - 56.0).clamp(360.0, 560.0);
            let mx = (sw - mw) * 0.5;
            let my = CONTENT_TOP_Y + 20.0;
            ui.plugin_fill_rect(mx + 6.0, my + 6.0, mw, mh, 20.0, t.fg2_rgb);
            ui.plugin_fill_rect(mx, my, mw, mh, 20.0, t.bg_rgb);
            ui.plugin_stroke_rect(mx, my, mw, mh, 20.0, 2.5, t.fg_rgb);

            let dlbl = match self.loader_target {
                DjDeckId::DeckA => "DECK A",
                DjDeckId::DeckB => "DECK B",
            };
            let htxt = if uk {
                format!("Завантажити у {dlbl} (пауза)")
            } else {
                format!("Load to {dlbl} (Paused)")
            };
            ui.plugin_draw_text(mx + 28.0, my + 36.0, &htxt, 28.0, 3, 0, t.fg_rgb);
            ui.plugin_draw_line(mx + 20.0, my + 68.0, mx + mw - 20.0, my + 68.0, 1.2, t.fg2_rgb);

            let list_y = my + 80.0;
            let list_h = mh - 96.0;
            let row_h = 58.0;
            let vis = ((list_h / row_h).floor() as usize).max(1);
            let total = self.track_pool.len();
            if total > 0 {
                let sel = self.loader_sel.min(total - 1);
                let start = if total <= vis {
                    0
                } else if sel >= vis {
                    (sel + 1 - vis).min(total - vis)
                } else {
                    0
                };
                let end = (start + vis).min(total);
                let row_w = mw - 44.0;
                for (vi, idx) in (start..end).enumerate() {
                    let ry = list_y + (vi as f32) * row_h;
                    let rcy = ry + row_h * 0.5;
                    let is_sel = idx == sel;
                    if is_sel {
                        ui.plugin_fill_rect(mx + 22.0, ry + 3.0, row_w, row_h - 6.0, 12.0, t.fg_rgb);
                    }
                    ui.plugin_draw_text(
                        mx + 38.0,
                        rcy,
                        &self.track_pool[idx].0,
                        24.0,
                        2,
                        0,
                        if is_sel { t.bg_rgb } else { t.fg_rgb },
                    );
                }
            }
        }
    }
}

/* ============================================================================
 * 11–13. SOLITAIRE, CHESS & SUDOKU — 100% Shared Crate Parity (`plugins/{solitaire,chess,sudoku}`)
 * ========================================================================== */

struct WasmUiCanvas<'a>(&'a mut UiEngine, ThemeColors);

impl uipod_plugin_sdk::puzzle_kit::PluginCanvas for WasmUiCanvas<'_> {
    #[inline]
    fn has_host_header(&self) -> bool {
        true
    }

    #[inline]
    fn fill_rect(&mut self, x: f32, y: f32, w: f32, h: f32, radius: f32, rgb: u32) {
        self.0.plugin_fill_rect(x, y, w, h, radius, rgb);
    }

    #[inline]
    fn stroke_rect(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        stroke_w: f32,
        rgb: u32,
    ) {
        self.0.plugin_stroke_rect(x, y, w, h, radius, stroke_w, rgb);
    }

    #[inline]
    fn fill_circle(&mut self, cx: f32, cy: f32, r: f32, rgb: u32) {
        self.0.plugin_fill_circle(cx, cy, r, rgb);
    }

    #[inline]
    fn draw_line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, stroke_w: f32, rgb: u32) {
        self.0.plugin_draw_line(x0, y0, x1, y1, stroke_w, rgb);
    }

    #[inline]
    fn draw_text(
        &mut self,
        x: f32,
        y: f32,
        text: &str,
        font_size: f32,
        weight: uipod_plugin_sdk::FontWeight,
        align: uipod_plugin_sdk::TextAlign,
        rgb: u32,
    ) -> f32 {
        self.0
            .plugin_draw_text(x, y, text, font_size, weight as u8, align as u8, rgb)
    }

    #[inline]
    fn measure_text(
        &mut self,
        text: &str,
        font_size: f32,
        weight: uipod_plugin_sdk::FontWeight,
    ) -> f32 {
        self.0.plugin_measure_text(text, font_size, weight as u8)
    }

    #[inline]
    fn draw_scrollbar(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        total: usize,
        start: usize,
        visible: usize,
    ) {
        self.0
            .plugin_draw_scrollbar(self.1, x, y, w, h, total, start, visible);
    }

    #[inline]
    fn draw_rgba_image(
        &mut self,
        tex_key: u64,
        src_w: u32,
        src_h: u32,
        rgba: &[u8],
        dst_x: f32,
        dst_y: f32,
        dst_w: f32,
        dst_h: f32,
        radius: f32,
    ) {
        self.0.plugin_draw_rgba_image(
            tex_key, src_w, src_h, rgba, dst_x, dst_y, dst_w, dst_h, radius,
        );
    }
}

#[inline]
fn to_sdk_theme(t: ThemeColors) -> uipod_plugin_sdk::PluginTheme {
    uipod_plugin_sdk::PluginTheme {
        bg: t.bg_rgb,
        fg: t.fg_rgb,
        fg1: t.fg1_rgb,
        fg2: t.fg2_rgb,
    }
}

#[inline]
fn map_wasm_mask(mask: u32) -> u32 {
    if (mask & btn::MENU) != 0 {
        (mask & !btn::MENU) | uipod_plugin_sdk::btn::MENU
    } else {
        mask
    }
}

fn render_sdk_native_menu(
    ui: &mut UiEngine,
    theme: ThemeColors,
    header: &HeaderState<'_>,
    menu: &uipod_plugin_sdk::puzzle_kit::NativeMenuDesc,
) {
    let rows: Vec<PluginMenuRow> = menu
        .rows
        .iter()
        .map(|r| PluginMenuRow {
            label: r.label.clone(),
            right: r.value.clone(),
            has_chevron: r.has_chevron,
        })
        .collect();
    render_native_plugin_menu(ui, theme, header, &menu.title, &rows, menu.sel);
}

pub struct WasmSolitairePlugin {
    pub inner: solitaire::SolitaireSuite,
    cache: solitaire::render::SolitaireRenderCache,
    audio: uipod_plugin_sdk::puzzle_kit::HudAudioState,
    repeater: uipod_plugin_sdk::puzzle_kit::KeyRepeat,
    now_ms: u64,
    pub dirty_save: bool,
}

impl WasmSolitairePlugin {
    pub fn new(saved: Option<&[u8]>, seed: u64) -> Self {
        let inner = saved
            .and_then(solitaire::SolitaireSuite::deserialize)
            .unwrap_or_else(|| solitaire::SolitaireSuite::new(seed ^ 0xA5A5_5A5A_1357_2468));
        Self {
            inner,
            cache: solitaire::render::SolitaireRenderCache::default(),
            audio: uipod_plugin_sdk::puzzle_kit::HudAudioState::default(),
            repeater: uipod_plugin_sdk::puzzle_kit::KeyRepeat::default(),
            now_ms: 1_000,
            dirty_save: false,
        }
    }

    fn update(
        &mut self,
        dt: f32,
        pressed: u32,
        held: u32,
        pcm: &[i16],
        audio: AudioSnapshot<'_>,
        uk: bool,
    ) -> PluginAction {
        let dt_ms = ((dt * 1000.0).round() as u32).clamp(1, 100);
        self.now_ms = self.now_ms.wrapping_add(dt_ms as u64);
        self.audio
            .sync_from_wasm(audio.playing, audio.track_title, pcm, self.now_ms);
        self.inner.set_uk(uk);
        let p_sdk = map_wasm_mask(pressed);
        let h_sdk = map_wasm_mask(held);
        let menu_req = (pressed & btn::MENU) != 0;
        let eff = self.repeater.filter(p_sdk, h_sdk, self.now_ms, false);
        let out = self.inner.step(dt_ms, eff, menu_req, self.now_ms);
        if self.inner.take_help_request() {
            return PluginAction::OpenHelp {
                title: solitaire::SOLITAIRE_HELP.header_title(uk),
                body: solitaire::SOLITAIRE_HELP.format_markdown(uk),
            };
        }
        match out {
            solitaire::StepOutcome::Continue => PluginAction::Continue,
            solitaire::StepOutcome::StateMutated => {
                self.dirty_save = true;
                PluginAction::Click
            }
            solitaire::StepOutcome::Exit => {
                self.dirty_save = true;
                PluginAction::Exit
            }
        }
    }

    fn render(&mut self, ui: &mut UiEngine, theme: ThemeColors, header: &HeaderState<'_>, uk: bool) {
        if let Some(menu) = self.inner.native_menu(uk) {
            render_sdk_native_menu(ui, theme, header, &menu);
            return;
        }
        ui.plugin_begin(theme, theme.bg_rgb, Some(header));
        let mut c = WasmUiCanvas(ui, theme);
        self.inner.render(
            &mut c,
            to_sdk_theme(theme),
            &self.audio,
            &mut self.cache,
            self.now_ms,
            uk,
        );
    }
}

pub struct WasmChessPlugin {
    pub inner: chess::ChessApp,
    cache: chess::render::ChessRenderCache,
    audio: uipod_plugin_sdk::puzzle_kit::HudAudioState,
    repeater: uipod_plugin_sdk::puzzle_kit::KeyRepeat,
    now_ms: u64,
    pub dirty_save: bool,
}

impl WasmChessPlugin {
    pub fn new(saved: Option<&[u8]>, seed: u64) -> Self {
        let inner = saved
            .and_then(chess::ChessApp::deserialize)
            .unwrap_or_else(|| chess::ChessApp::new(seed ^ 0xC4E5_5A17_9876_5432));
        Self {
            inner,
            cache: chess::render::ChessRenderCache::default(),
            audio: uipod_plugin_sdk::puzzle_kit::HudAudioState::default(),
            repeater: uipod_plugin_sdk::puzzle_kit::KeyRepeat::default(),
            now_ms: 1_000,
            dirty_save: false,
        }
    }

    fn update(
        &mut self,
        dt: f32,
        pressed: u32,
        held: u32,
        pcm: &[i16],
        audio: AudioSnapshot<'_>,
        uk: bool,
    ) -> PluginAction {
        let dt_ms = ((dt * 1000.0).round() as u32).clamp(1, 100);
        self.now_ms = self.now_ms.wrapping_add(dt_ms as u64);
        self.audio
            .sync_from_wasm(audio.playing, audio.track_title, pcm, self.now_ms);
        self.inner.set_uk(uk);
        let p_sdk = map_wasm_mask(pressed);
        let h_sdk = map_wasm_mask(held);
        let menu_req = (pressed & btn::MENU) != 0;
        let eff = self.repeater.filter(p_sdk, h_sdk, self.now_ms, false);
        let out = self.inner.step(dt_ms, eff, menu_req, self.now_ms);
        if self.inner.take_help_request() {
            return PluginAction::OpenHelp {
                title: chess::CHESS_HELP.header_title(uk),
                body: chess::CHESS_HELP.format_markdown(uk),
            };
        }
        match out {
            chess::StepOutcome::Continue => PluginAction::Continue,
            chess::StepOutcome::StateMutated => {
                self.dirty_save = true;
                PluginAction::Click
            }
            chess::StepOutcome::Exit => {
                self.dirty_save = true;
                PluginAction::Exit
            }
        }
    }

    fn render(&mut self, ui: &mut UiEngine, theme: ThemeColors, header: &HeaderState<'_>, uk: bool) {
        if let Some(menu) = self.inner.native_menu(uk) {
            render_sdk_native_menu(ui, theme, header, &menu);
            return;
        }
        ui.plugin_begin(theme, theme.bg_rgb, Some(header));
        let mut c = WasmUiCanvas(ui, theme);
        self.inner.render(
            &mut c,
            to_sdk_theme(theme),
            &self.audio,
            &mut self.cache,
            self.now_ms,
            uk,
        );
    }
}

pub struct WasmSudokuPlugin {
    pub inner: sudoku::SudokuApp,
    cache: sudoku::render::SudokuRenderCache,
    audio: uipod_plugin_sdk::puzzle_kit::HudAudioState,
    repeater: uipod_plugin_sdk::puzzle_kit::KeyRepeat,
    now_ms: u64,
    pub dirty_save: bool,
}

impl WasmSudokuPlugin {
    pub fn new(saved: Option<&[u8]>, seed: u64) -> Self {
        let inner = saved
            .and_then(sudoku::SudokuApp::deserialize)
            .unwrap_or_else(|| sudoku::SudokuApp::new(seed ^ 0x5D0C_1122_3344_5566));
        Self {
            inner,
            cache: sudoku::render::SudokuRenderCache::default(),
            audio: uipod_plugin_sdk::puzzle_kit::HudAudioState::default(),
            repeater: uipod_plugin_sdk::puzzle_kit::KeyRepeat::default(),
            now_ms: 1_000,
            dirty_save: false,
        }
    }

    fn update(
        &mut self,
        dt: f32,
        pressed: u32,
        held: u32,
        pcm: &[i16],
        audio: AudioSnapshot<'_>,
        uk: bool,
    ) -> PluginAction {
        let dt_ms = ((dt * 1000.0).round() as u32).clamp(1, 100);
        self.now_ms = self.now_ms.wrapping_add(dt_ms as u64);
        self.audio
            .sync_from_wasm(audio.playing, audio.track_title, pcm, self.now_ms);
        self.inner.set_uk(uk);
        let p_sdk = map_wasm_mask(pressed);
        let h_sdk = map_wasm_mask(held);
        let menu_req = (pressed & btn::MENU) != 0;
        let suppress = self.inner.is_dial_suppressing_dpad()
            || (h_sdk & uipod_plugin_sdk::btn::A) != 0;
        let eff = self.repeater.filter(p_sdk, h_sdk, self.now_ms, suppress);
        let out = self.inner.step(dt_ms, eff, h_sdk, menu_req, self.now_ms);
        if self.inner.take_help_request() {
            return PluginAction::OpenHelp {
                title: sudoku::SUDOKU_HELP.header_title(uk),
                body: sudoku::SUDOKU_HELP.format_markdown(uk),
            };
        }
        match out {
            sudoku::StepOutcome::Continue => PluginAction::Continue,
            sudoku::StepOutcome::StateMutated => {
                self.dirty_save = true;
                PluginAction::Click
            }
            sudoku::StepOutcome::Exit => {
                self.dirty_save = true;
                PluginAction::Exit
            }
        }
    }

    fn render(&mut self, ui: &mut UiEngine, theme: ThemeColors, header: &HeaderState<'_>, uk: bool) {
        if let Some(menu) = self.inner.native_menu(uk) {
            render_sdk_native_menu(ui, theme, header, &menu);
            return;
        }
        ui.plugin_begin(theme, theme.bg_rgb, Some(header));
        let mut c = WasmUiCanvas(ui, theme);
        self.inner.render(
            &mut c,
            to_sdk_theme(theme),
            &self.audio,
            &mut self.cache,
            self.now_ms,
            uk,
        );
    }
}

pub struct WasmNonogramPlugin {
    pub inner: nonogram::NonogramApp,
    cache: nonogram::render::NonogramRenderCache,
    audio: uipod_plugin_sdk::puzzle_kit::HudAudioState,
    repeater: uipod_plugin_sdk::puzzle_kit::KeyRepeat,
    now_ms: u64,
    pub dirty_save: bool,
}

impl WasmNonogramPlugin {
    pub fn new(saved: Option<&[u8]>, seed: u64) -> Self {
        let inner = saved
            .and_then(nonogram::NonogramApp::deserialize)
            .unwrap_or_else(|| nonogram::NonogramApp::new(seed ^ 0x4E4F_4E4F_2026));
        Self {
            inner,
            cache: nonogram::render::NonogramRenderCache::default(),
            audio: uipod_plugin_sdk::puzzle_kit::HudAudioState::default(),
            repeater: uipod_plugin_sdk::puzzle_kit::KeyRepeat::default(),
            now_ms: 1_000,
            dirty_save: false,
        }
    }

    fn update(
        &mut self,
        dt: f32,
        pressed: u32,
        held: u32,
        pcm: &[i16],
        audio: AudioSnapshot<'_>,
        uk: bool,
    ) -> PluginAction {
        let dt_ms = ((dt * 1000.0).round() as u32).clamp(1, 100);
        self.now_ms = self.now_ms.wrapping_add(dt_ms as u64);
        self.audio
            .sync_from_wasm(audio.playing, audio.track_title, pcm, self.now_ms);
        self.inner.set_uk(uk);
        let p_sdk = map_wasm_mask(pressed);
        let h_sdk = map_wasm_mask(held);
        let menu_req = (pressed & btn::MENU) != 0;
        let eff = nonogram::filter_dpad_repeat(&mut self.repeater, p_sdk, h_sdk, self.now_ms);
        let out = self.inner.step(dt_ms, eff, h_sdk, menu_req, self.now_ms);
        if self.inner.take_help_request() {
            return PluginAction::OpenHelp {
                title: nonogram::NONOGRAM_HELP.header_title(uk),
                body: nonogram::NONOGRAM_HELP.format_markdown(uk),
            };
        }
        match out {
            nonogram::StepOutcome::Continue => PluginAction::Continue,
            nonogram::StepOutcome::StateMutated => {
                self.dirty_save = true;
                PluginAction::Click
            }
            nonogram::StepOutcome::Exit => {
                self.dirty_save = true;
                PluginAction::Exit
            }
        }
    }

    fn render(&mut self, ui: &mut UiEngine, theme: ThemeColors, header: &HeaderState<'_>, uk: bool) {
        if let Some(menu) = self.inner.native_menu(uk) {
            render_sdk_native_menu(ui, theme, header, &menu);
            return;
        }
        ui.plugin_begin(theme, theme.bg_rgb, Some(header));
        let mut c = WasmUiCanvas(ui, theme);
        self.inner.render(
            &mut c,
            to_sdk_theme(theme),
            &self.audio,
            &mut self.cache,
            self.now_ms,
            uk,
        );
    }
}

pub struct WasmMahjongPlugin {
    pub inner: mahjong::MahjongApp,
    cache: mahjong::render::MahjongRenderCache,
    audio: uipod_plugin_sdk::puzzle_kit::HudAudioState,
    repeater: uipod_plugin_sdk::puzzle_kit::KeyRepeat,
    now_ms: u64,
    pub dirty_save: bool,
}

impl WasmMahjongPlugin {
    pub fn new(saved: Option<&[u8]>, seed: u64) -> Self {
        let inner = saved
            .and_then(mahjong::MahjongApp::deserialize)
            .unwrap_or_else(|| mahjong::MahjongApp::new(seed ^ 0x4D41_484A_2026));
        Self {
            inner,
            cache: mahjong::render::MahjongRenderCache::default(),
            audio: uipod_plugin_sdk::puzzle_kit::HudAudioState::default(),
            repeater: uipod_plugin_sdk::puzzle_kit::KeyRepeat::default(),
            now_ms: 1_000,
            dirty_save: false,
        }
    }

    fn update(
        &mut self,
        dt: f32,
        pressed: u32,
        held: u32,
        pcm: &[i16],
        audio: AudioSnapshot<'_>,
        uk: bool,
    ) -> PluginAction {
        let dt_ms = ((dt * 1000.0).round() as u32).clamp(1, 100);
        self.now_ms = self.now_ms.wrapping_add(dt_ms as u64);
        self.audio
            .sync_from_wasm(audio.playing, audio.track_title, pcm, self.now_ms);
        self.inner.set_uk(uk);
        let p_sdk = map_wasm_mask(pressed);
        let h_sdk = map_wasm_mask(held);
        let menu_req = (pressed & btn::MENU) != 0;
        let eff = mahjong::filter_dpad_repeat(&mut self.repeater, p_sdk, h_sdk, self.now_ms);
        let out = self.inner.step(dt_ms, eff, menu_req, self.now_ms);
        if self.inner.take_help_request() {
            return PluginAction::OpenHelp {
                title: mahjong::MAHJONG_HELP.header_title(uk),
                body: mahjong::MAHJONG_HELP.format_markdown(uk),
            };
        }
        match out {
            mahjong::StepOutcome::Continue => PluginAction::Continue,
            mahjong::StepOutcome::StateMutated => {
                self.dirty_save = true;
                PluginAction::Click
            }
            mahjong::StepOutcome::Exit => {
                self.dirty_save = true;
                PluginAction::Exit
            }
        }
    }

    fn render(&mut self, ui: &mut UiEngine, theme: ThemeColors, header: &HeaderState<'_>, uk: bool) {
        if let Some(menu) = self.inner.native_menu(uk) {
            render_sdk_native_menu(ui, theme, header, &menu);
            return;
        }
        ui.plugin_begin(theme, theme.bg_rgb, Some(header));
        let mut c = WasmUiCanvas(ui, theme);
        self.inner.render(
            &mut c,
            to_sdk_theme(theme),
            &self.audio,
            &mut self.cache,
            self.now_ms,
            uk,
        );
    }
}

#[cfg(test)]
mod beat_stack_wasm_tests {
    use super::*;

    fn silent_snap() -> AudioSnapshot<'static> {
        AudioSnapshot {
            playing: false,
            track_title: "",
            pos_ms: 0,
            dur_ms: 0,
            sample_rate: 48_000,
        }
    }

    #[test]
    fn wasm_beat_stack_140_bpm_cranes_strong_beat_and_b_jump_parity() {
        // 1. Verify 140 BPM lock via unified `uipod-track-intel` analysis + live frame
        let sr = 48_000u32;
        let total = (16.0 * (sr as f32)) as usize;
        let mut pcm = vec![0i16; total * 2];
        let beat_sec = 60.0 / 140.0;
        for f in 0..total {
            let t = (f as f32) / (sr as f32);
            let bp = t / beat_sec;
            let in_b = (bp - bp.floor()) * beat_sec;
            let kick = if in_b < 0.075 {
                (2.0 * core::f32::consts::PI * 62.0 * in_b).sin()
                    * (1.0 - in_b / 0.075).powi(2)
                    * 0.80
            } else {
                0.0
            };
            let eighth = t % (beat_sec * 0.5);
            let hat = if eighth < 0.025 {
                (2.0 * core::f32::consts::PI * 2600.0 * t).sin() * (1.0 - eighth / 0.025) * 0.45
            } else {
                0.0
            };
            let s = ((kick + hat).clamp(-0.98, 0.98) * 32767.0) as i16;
            pcm[f * 2] = s;
            pcm[f * 2 + 1] = s;
        }
        let req = uipod_track_intel::AnalyzeRequest {
            key_hash: 0x1400_BEEF_CAFE_0001,
            fs_path: String::new(),
            subtrack_index: uipod_track_intel::SUBTRACK_NONE,
            slice_start_ms: 0,
            duration_ms: 16_000,
            sample_rate_hint: sr,
            title: "140 Test".to_string(),
            artist: String::new(),
            album: String::new(),
            genre: String::new(),
            tag_tbpm: None,
            high_priority: true,
        };
        let rec = uipod_track_intel::analyze_pcm_s16_buffer(&pcm, sr, 0, &req);
        uipod_track_intel::publish_active_analysis(Some(&rec));
        let mut live_eng = uipod_track_intel::LiveTelemetryEngine::new();

        let mut p = BeatStackPlugin::new(99);
        let mut cur = 0.0f32;
        while cur < 2.0 {
            cur += 1.0 / 60.0;
            let ef = ((cur * (sr as f32)) as usize).min(total);
            let sf = ef.saturating_sub(1024);
            let pos_ms = (cur * 1000.0) as u32;
            let lf = live_eng.step(
                1,
                rec.key_hash,
                pos_ms,
                16_000,
                0.0,
                1.0 / 60.0,
                &pcm[sf * 2..ef * 2],
                sr,
                None,
                Some(&rec),
            );
            uipod_track_intel::publish_live_frame(&lf);
            let _ = p.update(
                1.0 / 60.0,
                0,
                0,
                &pcm[sf * 2..ef * 2],
                AudioSnapshot {
                    playing: true,
                    track_title: "140 Test",
                    pos_ms,
                    dur_ms: 16_000,
                    sample_rate: sr,
                },
                false,
            );
        }
        uipod_track_intel::publish_active_analysis(None);
        assert!(
            (p.effective_bpm - 140.0).abs() <= 0.5,
            "expected 140 BPM ± 0.5, got {:.2}",
            p.effective_bpm
        );

        // 2. Verify B jumps, Hold B never exits, and X/Y never jump
        let mut g = BeatStackPlugin::new(42);
        g.grid = [[None; BS_COLS]; BS_ROWS];
        g.falling.clear();
        for c in &mut g.cranes {
            c.active = false;
        }
        let floor = BS_ROWS - 1;
        g.worker_col = 4;
        g.worker_row = floor as i32;

        // X toggles hint without jumping; Y does not jump
        let act_xy = g.update(1.0 / 60.0, btn::X | btn::Y, 0, &[], silent_snap(), false);
        assert!(matches!(act_xy, PluginAction::Continue));
        assert_eq!(g.worker_action, BsWorkerAction::Idle);

        // B jumps vertically, and holding B for > 1.5s NEVER returns PluginAction::Exit!
        let act_b = g.update(1.0 / 60.0, btn::B, btn::B, &[], silent_snap(), false);
        assert!(matches!(act_b, PluginAction::Continue));
        assert!(matches!(g.worker_action, BsWorkerAction::Jumping { .. }));
        for _ in 0..100 {
            let act_hold = g.update(1.0 / 60.0, 0, btn::B, &[], silent_snap(), false);
            assert!(matches!(act_hold, PluginAction::Continue));
        }

        // 3. Verify Strong-Beat 2x2 detonation
        for c in &mut g.cranes {
            c.active = false;
        }
        g.grid[floor][2] = Some(BsGroundedCrate::new(BsCrateKind::Heavy));
        g.grid[floor][3] = Some(BsGroundedCrate::new(BsCrateKind::Heavy));
        g.grid[floor - 1][2] = Some(BsGroundedCrate::new(BsCrateKind::Heavy));
        g.grid[floor - 1][3] = Some(BsGroundedCrate::new(BsCrateKind::Heavy));
        g.recompute_armed();
        for r in (floor - 1)..=floor {
            for c in 2..=3 {
                if let Some(ref mut cell) = g.grid[r][c] {
                    cell.armed_sec = 0.4;
                    cell.armed_beats = 1.0;
                }
            }
        }
        assert_eq!(g.step_strong_beat_detonation(false), 4);
        assert_eq!(g.cleared_crates, 4);

        // 4. Verify cranes drop 20+ crates continuously without freezing after drop #2
        let mut cgame = BeatStackPlugin::new(777);
        for _ in 0..(45 * 60) {
            for r in 2..BS_ROWS {
                for c in 0..BS_COLS {
                    cgame.grid[r][c] = None;
                }
            }
            cgame.falling.retain(|f| f.row < 2);
            cgame.worker_col = 0;
            cgame.worker_row = floor as i32;
            let _ = cgame.update(1.0 / 60.0, 0, 0, &[], silent_snap(), false);
        }
        assert!(cgame.drops_done >= 20, "drops_done={}", cgame.drops_done);
    }
}
