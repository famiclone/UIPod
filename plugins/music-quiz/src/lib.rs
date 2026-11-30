//! Classic iPod-inspired `Music Quiz` (`Вгадай мелодію`) game plugin for UIPod.
//!
//! Picks a random track from UIPod's unified Music library (`Local` + `Navidrome` + `Jellyfin`),
//! jumps directly into a random mid-song snippet (`20%..65%`), presents 4 distinct
//! `Artist - Track` choices, and awards `+1` point for each right guess.

use std::fs;
use std::path::Path;

use uipod_plugin_sdk::ui::{
    show_context_menu_step, HelpControl, MenuDirOutcome, NativeConfirmPopup, PluginHelpContent,
    PopupAction,
};
use uipod_plugin_sdk::{
    btn, uipod_declare_plugin, FontWeight, HostContext, LibraryTrack, MenuItem,
    PluginCategory, PluginKind, TextAlign, CONTENT_TOP_Y, SCREEN_HEIGHT, SCREEN_WIDTH,
};

const MUSIC_QUIZ_HELP: PluginHelpContent = PluginHelpContent {
    title_en: "Music Quiz — Help",
    title_uk: "Вгадай мелодію — Довідка",
    controls: &[
        HelpControl {
            key_en: "Up / Down",
            key_uk: "Вгору / Вниз",
            action_en: "Select answer card",
            action_uk: "Обрати варіант відповіді",
        },
        HelpControl {
            key_en: "A",
            key_uk: "A",
            action_en: "Confirm answer / Next round",
            action_uk: "Підтвердити / Далі",
        },
        HelpControl {
            key_en: "X",
            key_uk: "X",
            action_en: "Play another snippet",
            action_uk: "Інший уривок треку",
        },
        HelpControl {
            key_en: "Start / Menu",
            key_uk: "Start / Menu",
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

#[derive(Debug, Clone)]
struct QuizSong {
    path: String,
    label: String,
    norm_key: String,
    duration_ms: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TimerSetting {
    Sec15,
    Sec10,
    Off,
}

impl TimerSetting {
    fn duration_ms(self) -> Option<u64> {
        match self {
            Self::Sec15 => Some(15_000),
            Self::Sec10 => Some(10_000),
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GameLength {
    Endless,
    Rounds10,
    Rounds20,
}

impl GameLength {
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

#[derive(Debug, Clone, Copy)]
struct QuizSave {
    best_score: u32,
    timer: TimerSetting,
    length: GameLength,
}

impl Default for QuizSave {
    fn default() -> Self {
        Self {
            best_score: 0,
            timer: TimerSetting::Sec15,
            length: GameLength::Endless,
        }
    }
}

/// Tiny deterministic xorshift64 PRNG seeded from `ticks_ms()`.
struct Rng64(u64);

impl Rng64 {
    fn new(seed: u64) -> Self {
        Self(seed ^ 0x9E37_79B9_7F4A_7C15)
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        if x == 0 {
            x = 0xD1B5_4A32_D192_ED03;
        }
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn gen_range(&mut self, upper: usize) -> usize {
        if upper <= 1 {
            0
        } else {
            (self.next_u64() as usize) % upper
        }
    }

    fn shuffle<T>(&mut self, slice: &mut [T]) {
        for i in (1..slice.len()).rev() {
            let j = self.gen_range(i + 1);
            slice.swap(i, j);
        }
    }
}

fn clean_filename_stem(path: &str) -> String {
    let no_frag = path.split('#').next().unwrap_or(path);
    let base = no_frag.rsplit('/').next().unwrap_or(no_frag);
    let stem = match base.rfind('.') {
        Some(dot) if dot > 0 => &base[..dot],
        _ => base,
    };
    // Strip leading "01 - " or "01. " track number prefixes if present
    let trimmed = stem.trim();
    let bytes = trimmed.as_bytes();
    let mut digits = 0usize;
    while digits < bytes.len() && digits < 3 && bytes[digits].is_ascii_digit() {
        digits += 1;
    }
    if digits > 0 && digits < trimmed.len() {
        let rest = trimmed[digits..].trim_start();
        if let Some(after) = rest.strip_prefix('-').or_else(|| rest.strip_prefix('.')) {
            let candidate = after.trim();
            if !candidate.is_empty() {
                return candidate.to_string();
            }
        }
    }
    trimmed.to_string()
}

fn format_artist_track(artist_raw: &str, title_raw: &str, path: &str, unknown_artist: &str) -> String {
    let title = {
        let t = title_raw.trim();
        if t.is_empty() {
            clean_filename_stem(path)
        } else {
            t.to_string()
        }
    };
    let artist = {
        let a = artist_raw.trim();
        if a.is_empty() {
            unknown_artist
        } else {
            a
        }
    };
    format!("{artist} - {title}")
}

fn normalize_key(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_ws = false;
    for ch in s.chars() {
        if ch.is_whitespace() {
            if !prev_ws && !out.is_empty() {
                out.push(' ');
            }
            prev_ws = true;
        } else {
            prev_ws = false;
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
        }
    }
    out.trim().to_string()
}

fn build_song_pool(raw_tracks: Vec<LibraryTrack>, unknown_artist: &str) -> Vec<QuizSong> {
    let mut songs = Vec::with_capacity(raw_tracks.len());
    let mut seen_keys = std::collections::HashSet::new();

    for tr in raw_tracks {
        if tr.path.trim().is_empty() {
            continue;
        }
        let label = format_artist_track(&tr.artist, &tr.title, &tr.path, unknown_artist);
        let norm_key = normalize_key(&label);
        if norm_key.is_empty() || !seen_keys.insert(norm_key.clone()) {
            continue;
        }
        songs.push(QuizSong {
            path: tr.path,
            label,
            norm_key,
            duration_ms: tr.duration_ms,
        });
    }
    songs
}

/// Picks a random snippet offset inside `[20% .. 65%]` of `duration_ms` so intros/outros are skipped
/// and at least ~15s of music remains.
fn pick_snippet_start_ms(duration_ms: u32, rng: &mut Rng64) -> u32 {
    if duration_ms < 32_000 {
        return 0;
    }
    let min_ms = (duration_ms / 5).max(8_000);
    let max_by_pct = (duration_ms.saturating_mul(65)) / 100;
    let max_by_tail = duration_ms.saturating_sub(16_000);
    let max_ms = max_by_pct.min(max_by_tail);
    if max_ms <= min_ms {
        return min_ms.min(duration_ms / 3);
    }
    let span = (max_ms - min_ms) as usize;
    min_ms + (rng.gen_range(span + 1) as u32)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum QuizSourceMode {
    CurrentQueue,
    AllLibrary,
}

#[inline]
fn default_source_selector_index(queue_len: usize) -> usize {
    if queue_len >= 4 {
        0
    } else {
        1
    }
}

/// Builds 4 distinct choice labels containing `target_pool[target_idx].label`.
/// - When `target_pool.len() >= 4`, all 3 distractors come strictly from `target_pool`.
/// - When `1 <= target_pool.len() < 4` (e.g. a 2- or 3-song queue), remaining distractors are
///   padded from `fallback_library_pool`, and finally from localized mystery fallback labels if
///   the entire device library also has `< 4` tracks!
fn build_four_choice_labels(
    target_pool: &[QuizSong],
    target_idx: usize,
    fallback_library_pool: &[QuizSong],
    is_uk: bool,
    rng: &mut Rng64,
) -> ([String; 4], usize) {
    let target_label = target_pool[target_idx].label.clone();
    let target_norm = target_pool[target_idx].norm_key.clone();

    let mut chosen_labels: Vec<String> = Vec::with_capacity(4);
    let mut chosen_norms: Vec<String> = Vec::with_capacity(4);
    chosen_labels.push(target_label);
    chosen_norms.push(target_norm.clone());

    let push_from_pool = |src: &[QuizSong],
                          labels: &mut Vec<String>,
                          norms: &mut Vec<String>,
                          rng: &mut Rng64| {
        if src.is_empty() || labels.len() >= 4 {
            return;
        }
        let mut attempts = 0usize;
        while labels.len() < 4 && attempts < 192 {
            attempts += 1;
            let cand = &src[rng.gen_range(src.len())];
            if !norms.iter().any(|k| k == &cand.norm_key) {
                labels.push(cand.label.clone());
                norms.push(cand.norm_key.clone());
            }
        }
        if labels.len() < 4 {
            for cand in src {
                if labels.len() >= 4 {
                    break;
                }
                if !norms.iter().any(|k| k == &cand.norm_key) {
                    labels.push(cand.label.clone());
                    norms.push(cand.norm_key.clone());
                }
            }
        }
    };

    // 1. Draw distractors from `target_pool` first (satisfies all 4 when `N >= 4`)
    push_from_pool(target_pool, &mut chosen_labels, &mut chosen_norms, rng);

    // 2. If `1 <= N < 4`, pad remaining distractor slots from `All Library`
    if chosen_labels.len() < 4 {
        push_from_pool(
            fallback_library_pool,
            &mut chosen_labels,
            &mut chosen_norms,
            rng,
        );
    }

    // 3. Ultimate safety net if library itself has `< 4` songs
    let mut pad_n = 1usize;
    while chosen_labels.len() < 4 {
        let fb = if is_uk {
            format!("Невідомий виконавець - Таємний трек {pad_n}")
        } else {
            format!("Unknown Artist - Mystery Track {pad_n}")
        };
        pad_n += 1;
        let nk = normalize_key(&fb);
        if !chosen_norms.iter().any(|k| k == &nk) {
            chosen_labels.push(fb);
            chosen_norms.push(nk);
        }
    }

    let mut indices = [0usize, 1, 2, 3];
    rng.shuffle(&mut indices);
    let correct_slot = indices.iter().position(|&orig| orig == 0).unwrap_or(0);
    let out = [
        chosen_labels[indices[0]].clone(),
        chosen_labels[indices[1]].clone(),
        chosen_labels[indices[2]].clone(),
        chosen_labels[indices[3]].clone(),
    ];
    (out, correct_slot)
}

fn load_save(ctx: &HostContext) -> QuizSave {
    let path = ctx.data_dir().join("music_quiz.cfg");
    let Ok(txt) = fs::read_to_string(path) else {
        return QuizSave::default();
    };
    let mut sv = QuizSave::default();
    for line in txt.lines() {
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        match k.trim() {
            "best" => {
                if let Ok(n) = v.trim().parse::<u32>() {
                    sv.best_score = n;
                }
            }
            "timer" => {
                sv.timer = match v.trim() {
                    "10" => TimerSetting::Sec10,
                    "off" => TimerSetting::Off,
                    _ => TimerSetting::Sec15,
                };
            }
            "length" => {
                sv.length = match v.trim() {
                    "10" => GameLength::Rounds10,
                    "20" => GameLength::Rounds20,
                    _ => GameLength::Endless,
                };
            }
            _ => {}
        }
    }
    sv
}

fn save_state(ctx: &HostContext, sv: QuizSave) {
    let path = ctx.data_dir().join("music_quiz.cfg");
    let timer_s = match sv.timer {
        TimerSetting::Sec15 => "15",
        TimerSetting::Sec10 => "10",
        TimerSetting::Off => "off",
    };
    let len_s = match sv.length {
        GameLength::Endless => "endless",
        GameLength::Rounds10 => "10",
        GameLength::Rounds20 => "20",
    };
    let body = format!("best={}\ntimer={}\nlength={}\n", sv.best_score, timer_s, len_s);
    let _ = fs::write(path, body);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RoundPhase {
    Guessing,
    Reveal { picked: Option<usize>, won: bool, until_ms: u64 },
    Summary,
}

struct RoundData {
    song_idx: usize,
    choices: [String; 4],
    correct_slot: usize,
    started_ms: u64,
    deferred_seek_done: bool,
}

fn truncate_to_width(
    ctx: &HostContext,
    text: &str,
    font_size: f32,
    weight: FontWeight,
    max_w: f32,
) -> String {
    if ctx.measure_text(text, font_size, weight) <= max_w {
        return text.to_string();
    }
    let ellipsis = "...";
    let ell_w = ctx.measure_text(ellipsis, font_size, weight);
    let budget = (max_w - ell_w).max(20.0);
    let mut acc = String::new();
    for ch in text.chars() {
        acc.push(ch);
        if ctx.measure_text(&acc, font_size, weight) > budget {
            acc.pop();
            break;
        }
    }
    format!("{acc}{ellipsis}")
}

fn draw_empty_library_notice(ctx: &mut HostContext) {
    let mut popup = NativeConfirmPopup::default();
    popup.open_result(
        ctx.tr("Need 4+ Songs", "Потрібно 4+ треків"),
        ctx.tr(
            "Add music in Settings -> Library",
            "Додайте музику в Налаштування -> Медіатека",
        ),
        [ctx.tr("Exit", "Вихід")],
    );
    loop {
        let theme = ctx.theme();
        let title = ctx.tr("Music Quiz", "Вгадай мелодію");
        ctx.begin_frame(theme.bg, true, title);
        popup.draw(ctx, theme);
        ctx.present();

        let inp = ctx.poll_input(25);
        if inp.should_exit || inp.menu_requested {
            break;
        }
        if matches!(
            popup.handle_input(inp.pressed),
            PopupAction::Selected(_) | PopupAction::Cancelled
        ) {
            break;
        }
    }
}

fn is_playable_local_or_remote(path: &str) -> bool {
    if path.starts_with("uipod-nd://") || path.starts_with("uipod-jf://") {
        return true;
    }
    let base = path.split('#').next().unwrap_or(path);
    Path::new(base).is_file()
}

fn run_startup_source_selector(
    ctx: &mut HostContext,
    queue_count: usize,
    library_count: usize,
) -> Option<QuizSourceMode> {
    let mut sel = default_source_selector_index(queue_count);
    let mut menu_sel = 0usize;
    loop {
        let theme = ctx.theme();
        let title = ctx.tr("Music Quiz", "Вгадай мелодію");
        ctx.begin_frame(theme.bg, true, title);

        let inner_w = 960.0f32;
        ctx.draw_text(
            512.0,
            224.0,
            ctx.tr("Choose Quiz Source", "Оберіть джерело вікторини"),
            34.0,
            FontWeight::Bold,
            TextAlign::Center,
            theme.fg,
        );

        let opt0 = format!(
            "{} ({})",
            ctx.tr("Play with Current Queue", "Грати з поточною чергою"),
            queue_count
        );
        let opt1 = format!(
            "{} ({})",
            ctx.tr("All Library", "Уся медіатека"),
            library_count
        );
        let options = [&opt0, &opt1];

        let card_h = 116.0f32;
        let gap = 24.0f32;
        let top_y = 296.0f32;
        for (idx, lbl) in options.iter().enumerate() {
            let cy = top_y + (idx as f32) * (card_h + gap);
            let selected = idx == sel;
            let (fill_rgb, border_rgb, border_w, text_rgb) = if selected {
                (theme.fg, theme.fg, 0.0, theme.bg)
            } else {
                (theme.bg, theme.fg1, 3.0, theme.fg)
            };
            ctx.fill_rect(32.0, cy, inner_w, card_h, 18.0, fill_rgb);
            if border_w > 0.0 {
                ctx.stroke_rect(32.0, cy, inner_w, card_h, 18.0, border_w, border_rgb);
            }
            let fitted = truncate_to_width(ctx, lbl, 32.0, FontWeight::SemiBold, inner_w - 64.0);
            ctx.draw_text(
                512.0,
                cy + card_h * 0.5,
                &fitted,
                32.0,
                FontWeight::SemiBold,
                TextAlign::Center,
                text_rgb,
            );
        }

        ctx.present();

        let inp = ctx.poll_input(20);
        if inp.should_exit || inp.pressed(btn::B) {
            return None;
        }
        if inp.menu_requested {
            loop {
                let items = [
                    MenuItem::action(ctx.tr("Continue", "Продовжити")),
                    MenuItem::submenu(ctx.tr("Help", "Довідка")),
                    MenuItem::action(ctx.tr("Exit", "Вихід")),
                ];
                let Some(outcome) = show_context_menu_step(
                    ctx,
                    title,
                    &items,
                    &mut menu_sel,
                    1,
                    &MUSIC_QUIZ_HELP,
                ) else {
                    continue;
                };
                match outcome {
                    MenuDirOutcome::Activated { index: 0, .. } | MenuDirOutcome::Cancelled => break,
                    _ => return None,
                }
            }
            continue;
        }
        if inp.pressed(btn::UP | btn::DOWN) {
            sel = 1 - sel;
        } else if inp.pressed(btn::A | btn::START) {
            if sel == 0 {
                if queue_count == 0 {
                    ctx.show_splash(ctx.tr("Queue is empty", "Черга порожня"), 1500);
                    continue;
                }
                return Some(QuizSourceMode::CurrentQueue);
            } else {
                return Some(QuizSourceMode::AllLibrary);
            }
        }
    }
}

fn start_next_round(
    ctx: &HostContext,
    target_pool: &[QuizSong],
    fallback_library_pool: &[QuizSong],
    deck: &mut Vec<usize>,
    deck_pos: &mut usize,
    rng: &mut Rng64,
) -> RoundData {
    // Pick the next playable track in the shuffled deck
    let mut song_idx = 0usize;
    let max_tries = deck.len().max(1);
    for _ in 0..max_tries {
        if *deck_pos >= deck.len() {
            rng.shuffle(deck);
            *deck_pos = 0;
        }
        let cand = deck[*deck_pos];
        *deck_pos += 1;
        song_idx = cand;
        if is_playable_local_or_remote(&target_pool[cand].path) {
            break;
        }
    }

    let song = &target_pool[song_idx];
    let start_ms = pick_snippet_start_ms(song.duration_ms, rng);
    let _ = ctx.audio_play_track(&song.path, start_ms);

    let (choices, correct_slot) = build_four_choice_labels(
        target_pool,
        song_idx,
        fallback_library_pool,
        ctx.is_ukrainian(),
        rng,
    );
    RoundData {
        song_idx,
        choices,
        correct_slot,
        started_ms: ctx.ticks_ms(),
        deferred_seek_done: song.duration_ms >= 32_000,
    }
}

fn run_pause_menu(
    ctx: &mut HostContext,
    save: &mut QuizSave,
    round_started_ms: &mut u64,
) -> Option<bool> {
    let pause_at = ctx.ticks_ms();
    let was_playing = ctx.audio_status() == 1;
    if was_playing {
        ctx.audio_toggle_play_pause();
    }

    let mut sel = 0usize;
    let res = loop {
        let timer_lbl = match save.timer {
            TimerSetting::Sec15 => ctx.tr("15s", "15с"),
            TimerSetting::Sec10 => ctx.tr("10s", "10с"),
            TimerSetting::Off => ctx.tr("Off", "Вимк."),
        };
        let len_lbl = match save.length {
            GameLength::Endless => ctx.tr("Endless", "Нескінченно"),
            GameLength::Rounds10 => "10",
            GameLength::Rounds20 => "20",
        };
        let title = ctx.tr("Music Quiz", "Вгадай мелодію");
        let items = [
            MenuItem::action(ctx.tr("Continue", "Продовжити")),
            MenuItem::action(ctx.tr("New Game", "Нова гра")),
            MenuItem::option(ctx.tr("Round Timer", "Таймер раунду"), timer_lbl),
            MenuItem::option(ctx.tr("Game Length", "Кількість раундів"), len_lbl),
            MenuItem::submenu(ctx.tr("Help", "Довідка")),
            MenuItem::action(ctx.tr("Exit", "Вихід")),
        ];
        let Some(outcome) =
            show_context_menu_step(ctx, title, &items, &mut sel, 4, &MUSIC_QUIZ_HELP)
        else {
            continue;
        };
        match outcome {
            MenuDirOutcome::Activated { index: 0, .. } | MenuDirOutcome::Cancelled => {
                break Some(false);
            }
            MenuDirOutcome::Activated { index: 1, dir } if dir >= 0 => break Some(true),
            MenuDirOutcome::Activated { index: 1, .. } => {}
            MenuDirOutcome::Activated { index: 2, .. } => {
                save.timer = save.timer.next();
                save_state(ctx, *save);
            }
            MenuDirOutcome::Activated { index: 3, .. } => {
                save.length = save.length.next();
                save_state(ctx, *save);
            }
            _ => break None,
        }
    };

    let paused_dur = ctx.ticks_ms().saturating_sub(pause_at);
    *round_started_ms = round_started_ms.saturating_add(paused_dur);

    if matches!(res, Some(false)) && was_playing && ctx.audio_status() == 2 {
        ctx.audio_toggle_play_pause();
    }
    res
}

fn run_music_quiz(ctx: &mut HostContext, _file: Option<&Path>) -> i32 {
    // Legacy fallback snapshot when hosted by an older `< v12` runtime; on ABI v12+, the host
    // freezes and restores the full `PlaybackQueue` + `current_index` + `elapsed_ms` automatically.
    let prev_track = (ctx.api_version() < 12).then(|| ctx.audio_track_info()).flatten();

    let unknown_artist = ctx.tr("Unknown Artist", "Невідомий виконавець");

    // 1. Collect frozen pre-quiz `PlaybackQueue` tracks (`ABI v12+`)
    let total_queue = ctx.queue_music_count();
    let mut raw_queue_tracks = Vec::with_capacity(total_queue.min(4096));
    for i in 0..total_queue.min(4096) {
        if let Some(t) = ctx.queue_music_at(i) {
            if !t.path.trim().is_empty() {
                raw_queue_tracks.push(t);
            }
        }
    }
    let queue_pool = build_song_pool(raw_queue_tracks, unknown_artist);

    // 2. Collect unified `All Library` tracks
    let total_lib = ctx.library_track_count();
    let max_scan = 4096usize;
    let mut raw_tracks = Vec::with_capacity(total_lib.min(max_scan));
    if total_lib <= max_scan {
        for i in 0..total_lib {
            if let Some(t) = ctx.library_track_at(i) {
                if t.path.starts_with('/') {
                    raw_tracks.push(t);
                }
            }
        }
    } else {
        let mut rng_scan = Rng64::new(ctx.ticks_ms());
        let offset = rng_scan.gen_range(total_lib);
        for s in 0..max_scan {
            let idx = (offset + s.saturating_mul(total_lib) / max_scan) % total_lib;
            if let Some(t) = ctx.library_track_at(idx) {
                if t.path.starts_with('/') {
                    raw_tracks.push(t);
                }
            }
        }
    }
    let library_pool = build_song_pool(raw_tracks, unknown_artist);

    // 3. Startup Prompt: `Play with Current Queue (N)` vs `All Library (M)`
    let Some(source_mode) =
        run_startup_source_selector(ctx, queue_pool.len(), library_pool.len())
    else {
        return 0;
    };

    let pool: Vec<QuizSong> = match source_mode {
        QuizSourceMode::CurrentQueue => queue_pool,
        QuizSourceMode::AllLibrary => {
            if library_pool.len() < 4 {
                draw_empty_library_notice(ctx);
                return 0;
            }
            library_pool.clone()
        }
    };
    if pool.is_empty() {
        draw_empty_library_notice(ctx);
        return 0;
    }

    let mut save = load_save(ctx);
    let mut rng = Rng64::new(ctx.ticks_ms());
    let mut deck: Vec<usize> = (0..pool.len()).collect();
    rng.shuffle(&mut deck);
    let mut deck_pos = 0usize;

    let mut score: u32 = 0;
    let mut round_num: u32 = 1;
    let mut cursor: usize = 0;
    let mut phase = RoundPhase::Guessing;
    let mut round = start_next_round(
        ctx,
        &pool,
        &library_pool,
        &mut deck,
        &mut deck_pos,
        &mut rng,
    );

    let mut eq_bars = [0.12f32; 12];
    let mut pcm_buf = [0i16; 256 * 2];
    let mut summary_popup = NativeConfirmPopup::default();

    loop {
        let now = ctx.ticks_ms();

        // If track duration wasn't in DB tags, jump to a mid-song snippet as soon as codec reports length
        if !round.deferred_seek_done && matches!(phase, RoundPhase::Guessing) {
            if let Some(info) = ctx.audio_track_info() {
                if info.path == pool[round.song_idx].path && info.duration_ms >= 32_000 {
                    round.deferred_seek_done = true;
                    let jump_ms = pick_snippet_start_ms(info.duration_ms, &mut rng);
                    ctx.audio_seek_ms(jump_ms);
                    round.started_ms = ctx.ticks_ms();
                }
            }
        }

        // Sample live PCM to animate the mystery-melody mini equalizer
        let got_pcm = ctx.audio_read_pcm(0, &mut pcm_buf);
        if got_pcm >= 24 {
            let chunk = got_pcm / 12;
            for (b, slot) in eq_bars.iter_mut().enumerate() {
                let start = b * chunk;
                let end = ((b + 1) * chunk).min(got_pcm);
                let mut peak = 0.0f32;
                for f in start..end {
                    let l = (pcm_buf[2 * f] as f32).abs() / 32768.0;
                    let r = (pcm_buf[2 * f + 1] as f32).abs() / 32768.0;
                    peak = peak.max(0.5 * (l + r));
                }
                let target = (peak * 2.6).clamp(0.10, 1.0);
                *slot += (target - *slot) * 0.38;
            }
        } else {
            for slot in &mut eq_bars {
                *slot = (*slot * 0.88).max(0.08);
            }
        }

        // Check round timer expiration while guessing
        if matches!(phase, RoundPhase::Guessing) {
            if let Some(limit_ms) = save.timer.duration_ms() {
                if now.saturating_sub(round.started_ms) >= limit_ms {
                    phase = RoundPhase::Reveal {
                        picked: None,
                        won: false,
                        until_ms: now + 1_500,
                    };
                }
            }
        }

        // Auto-advance after reveal pause
        if let RoundPhase::Reveal { until_ms, .. } = phase {
            if now >= until_ms {
                if let Some(max_rounds) = save.length.limit() {
                    if round_num >= max_rounds {
                        phase = RoundPhase::Summary;
                        let max_r = save.length.limit().unwrap_or(round_num);
                        let stats = format!(
                            "{}: {}/{}  •  {}: {}",
                            ctx.tr("Score", "Рахунок"),
                            score,
                            max_r,
                            ctx.tr("Best", "Рекорд"),
                            save.best_score
                        );
                        summary_popup.open_result(
                            ctx.tr("Quiz Complete!", "Гру завершено!"),
                            &stats,
                            &[ctx.tr("Play Again", "Ще раз"), ctx.tr("Exit", "Вихід")],
                        );
                    }
                }
                if !matches!(phase, RoundPhase::Summary) {
                    round_num += 1;
                    cursor = 0;
                    phase = RoundPhase::Guessing;
                    round = start_next_round(
                        ctx,
                        &pool,
                        &library_pool,
                        &mut deck,
                        &mut deck_pos,
                        &mut rng,
                    );
                }
            }
        }

        // ---- Render Responsive 4-Shade GPU Canvas ----
        let theme = ctx.theme();
        let hdr_title = ctx.tr("Music Quiz", "Вгадай мелодію");
        let (sw, sh) = ctx.begin_responsive_frame(theme.bg, true, hdr_title);
        let inner_w = (sw - 64.0).max(320.0);

        {
            // Top HUD Card (Round + Live Mystery Equalizer + Score / Best)
            let hud_x = 32.0;
            let hud_y = CONTENT_TOP_Y;
            let hud_w = inner_w;
            let hud_h = 110.0;
            ctx.stroke_rect(hud_x, hud_y, hud_w, hud_h, 18.0, 3.0, theme.fg1);

            let round_lbl = match save.length.limit() {
                Some(lim) => format!("{} {}/{}", ctx.tr("Round", "Раунд"), round_num, lim),
                None => format!("{} {}", ctx.tr("Round", "Раунд"), round_num),
            };
            ctx.draw_text(
                hud_x + 26.0,
                hud_y + 36.0,
                &round_lbl,
                30.0,
                FontWeight::Bold,
                TextAlign::Left,
                theme.fg,
            );

            let status_txt = match phase {
                RoundPhase::Guessing => ctx.tr("Guess the Track", "Вгадайте трек"),
                RoundPhase::Reveal { won: true, .. } => {
                    ctx.tr("Correct! +1 point", "Правильно! +1 очко")
                }
                RoundPhase::Reveal { picked: None, .. } => {
                    ctx.tr("Time's up!", "Час вийшов!")
                }
                RoundPhase::Reveal { won: false, .. } => {
                    ctx.tr("Wrong answer!", "Неправильно!")
                }
                RoundPhase::Summary => ctx.tr("Quiz Complete!", "Гру завершено!"),
            };
            let status_col = match phase {
                RoundPhase::Guessing => theme.fg2,
                _ => theme.fg,
            };
            ctx.draw_text(
                hud_x + 26.0,
                hud_y + 78.0,
                status_txt,
                26.0,
                if matches!(phase, RoundPhase::Guessing) {
                    FontWeight::Medium
                } else {
                    FontWeight::Bold
                },
                TextAlign::Left,
                status_col,
            );

            // Center 12-bar live audio equalizer pill
            let eq_total_w = 12.0 * 10.0 + 11.0 * 6.0; // 186 px
            let eq_x0 = (sw - eq_total_w) * 0.5;
            let eq_base_y = hud_y + hud_h - 18.0;
            let eq_max_h = 74.0;
            for (i, &amp) in eq_bars.iter().enumerate() {
                let bx = eq_x0 + (i as f32) * 16.0;
                let bh = (amp * eq_max_h).max(8.0);
                let col = if amp > 0.62 {
                    theme.fg
                } else if amp > 0.30 {
                    theme.fg2
                } else {
                    theme.fg1
                };
                ctx.fill_rect(bx, eq_base_y - bh, 10.0, bh, 4.0, col);
            }

            // Right: Score (+1 per right guess) & Best
            let score_lbl = format!("{}: {}", ctx.tr("Score", "Рахунок"), score);
            ctx.draw_text(
                hud_x + hud_w - 26.0,
                hud_y + 36.0,
                &score_lbl,
                32.0,
                FontWeight::Bold,
                TextAlign::Right,
                theme.fg,
            );
            let best_lbl = format!("{}: {}", ctx.tr("Best", "Рекорд"), save.best_score);
            ctx.draw_text(
                hud_x + hud_w - 26.0,
                hud_y + 78.0,
                &best_lbl,
                26.0,
                FontWeight::Medium,
                TextAlign::Right,
                theme.fg2,
            );

            // Progress / Countdown Bar
            let bar_y = hud_y + hud_h + 14.0; // 260
            let progress = match (phase, save.timer.duration_ms()) {
                (RoundPhase::Guessing, Some(limit_ms)) => {
                    let elapsed = now.saturating_sub(round.started_ms).min(limit_ms);
                    1.0 - (elapsed as f32) / (limit_ms as f32)
                }
                (RoundPhase::Reveal { .. }, Some(_)) => 0.0,
                _ => {
                    // Gentle rhythmic progress wave when timer is Off
                    let cyc = ((now.saturating_sub(round.started_ms) % 10_000) as f32) / 10_000.0;
                    cyc
                }
            };
            ctx.draw_progress_bar(32.0, bar_y, inner_w, 22.0, progress);

            // 4 Choice Cards (`Artist - Track name`)
            let cards_top = bar_y + 36.0; // 296
            let card_h = 96.0;
            let card_gap = 14.0;
            for slot in 0..4usize {
                let cy = cards_top + (slot as f32) * (card_h + card_gap);
                let song_label = &round.choices[slot];

                let (fill_rgb, border_rgb, border_w, text_rgb, badge_bg, badge_fg, right_tag) =
                    match phase {
                        RoundPhase::Guessing => {
                            if slot == cursor {
                                (theme.fg, theme.fg, 0.0, theme.bg, theme.bg, theme.fg, None)
                            } else {
                                (theme.bg, theme.fg1, 3.0, theme.fg, theme.fg1, theme.bg, None)
                            }
                        }
                        RoundPhase::Reveal { picked, won, .. } => {
                            if slot == round.correct_slot {
                                let badge = if won { "+1" } else { "✓" };
                                (
                                    theme.fg,
                                    theme.fg2,
                                    4.0,
                                    theme.bg,
                                    theme.bg,
                                    theme.fg,
                                    Some(badge),
                                )
                            } else if picked == Some(slot) {
                                (
                                    theme.fg1,
                                    theme.fg,
                                    4.0,
                                    theme.fg,
                                    theme.fg,
                                    theme.bg,
                                    Some("✗"),
                                )
                            } else {
                                (theme.bg, theme.fg1, 2.0, theme.fg2, theme.fg1, theme.bg, None)
                            }
                        }
                        RoundPhase::Summary => {
                            (theme.bg, theme.fg1, 2.0, theme.fg, theme.fg1, theme.bg, None)
                        }
                    };

                ctx.fill_rect(32.0, cy, inner_w, card_h, 16.0, fill_rgb);
                if border_w > 0.0 {
                    ctx.stroke_rect(32.0, cy, inner_w, card_h, 16.0, border_w, border_rgb);
                }

                // Numbered pill badge (`1`..`4`)
                let bx = 54.0;
                let by = cy + (card_h - 48.0) * 0.5;
                ctx.fill_rect(bx, by, 48.0, 48.0, 12.0, badge_bg);
                let num_s = format!("{}", slot + 1);
                ctx.draw_text(
                    bx + 24.0,
                    cy + card_h * 0.5,
                    &num_s,
                    26.0,
                    FontWeight::Bold,
                    TextAlign::Center,
                    badge_fg,
                );

                let reserve_right = if right_tag.is_some() { 96.0 } else { 28.0 };
                let text_x = bx + 68.0;
                let max_text_w = (32.0 + inner_w) - text_x - reserve_right;
                let fitted =
                    truncate_to_width(ctx, song_label, 30.0, FontWeight::SemiBold, max_text_w);
                ctx.draw_text(
                    text_x,
                    cy + card_h * 0.5,
                    &fitted,
                    30.0,
                    FontWeight::SemiBold,
                    TextAlign::Left,
                    text_rgb,
                );

                if let Some(tag) = right_tag {
                    ctx.draw_text(
                        32.0 + inner_w - 28.0,
                        cy + card_h * 0.5,
                        tag,
                        32.0,
                        FontWeight::Bold,
                        TextAlign::Right,
                        text_rgb,
                    );
                }
            }

            if summary_popup.open {
                summary_popup.draw_w(ctx, theme, sw, sh);
            }

            let _ = (SCREEN_WIDTH, SCREEN_HEIGHT);
        }

        ctx.present();

        // ---- Poll Input (~60 FPS) ----
        let inp = ctx.poll_input(16);
        if inp.should_exit {
            break;
        }

        if inp.suspend_to_menu() {
            save_state(ctx, save);
            if summary_popup.open {
                continue;
            }
        }
        if inp.menu_requested || inp.suspend_to_menu() {
            save_state(ctx, save);
            match run_pause_menu(ctx, &mut save, &mut round.started_ms) {
                Some(false) => continue,
                Some(true) => {
                    summary_popup.close();
                    score = 0;
                    round_num = 1;
                    cursor = 0;
                    rng.shuffle(&mut deck);
                    deck_pos = 0;
                    phase = RoundPhase::Guessing;
                    round = start_next_round(
                        ctx,
                        &pool,
                        &library_pool,
                        &mut deck,
                        &mut deck_pos,
                        &mut rng,
                    );
                    continue;
                }
                None => break,
            }
        }

        match phase {
            RoundPhase::Guessing => {
                if inp.pressed(btn::UP) {
                    cursor = (cursor + 3) % 4;
                } else if inp.pressed(btn::DOWN) {
                    cursor = (cursor + 1) % 4;
                } else if inp.pressed(btn::X) {
                    // Jump to another random snippet of the current mystery song
                    let dur = ctx
                        .audio_track_info()
                        .map(|t| t.duration_ms.max(pool[round.song_idx].duration_ms))
                        .unwrap_or(pool[round.song_idx].duration_ms);
                    let next_pos = pick_snippet_start_ms(dur, &mut rng);
                    ctx.audio_seek_ms(next_pos);
                } else if inp.pressed(btn::A) {
                    let won = cursor == round.correct_slot;
                    if won {
                        score += 1;
                        if score > save.best_score {
                            save.best_score = score;
                            save_state(ctx, save);
                        }
                    }
                    phase = RoundPhase::Reveal {
                        picked: Some(cursor),
                        won,
                        until_ms: ctx.ticks_ms() + 1_350,
                    };
                }
            }
            RoundPhase::Reveal { .. } => {
                if inp.pressed(btn::A) {
                    if let Some(max_rounds) = save.length.limit() {
                        if round_num >= max_rounds {
                            phase = RoundPhase::Summary;
                            let stats = format!(
                                "{}: {}/{}  •  {}: {}",
                                ctx.tr("Score", "Рахунок"),
                                score,
                                max_rounds,
                                ctx.tr("Best", "Рекорд"),
                                save.best_score
                            );
                            summary_popup.open_result(
                                ctx.tr("Quiz Complete!", "Гру завершено!"),
                                &stats,
                                &[ctx.tr("Play Again", "Ще раз"), ctx.tr("Exit", "Вихід")],
                            );
                            continue;
                        }
                    }
                    round_num += 1;
                    cursor = 0;
                    phase = RoundPhase::Guessing;
                    round = start_next_round(
                        ctx,
                        &pool,
                        &library_pool,
                        &mut deck,
                        &mut deck_pos,
                        &mut rng,
                    );
                }
            }
            RoundPhase::Summary => {
                match summary_popup.handle_input(inp.pressed) {
                    PopupAction::Selected(0) => {
                        summary_popup.close();
                        score = 0;
                        round_num = 1;
                        cursor = 0;
                        rng.shuffle(&mut deck);
                        deck_pos = 0;
                        phase = RoundPhase::Guessing;
                        round = start_next_round(
                            ctx,
                            &pool,
                            &library_pool,
                            &mut deck,
                            &mut deck_pos,
                            &mut rng,
                        );
                    }
                    PopupAction::Selected(_) => break,
                    PopupAction::None | PopupAction::Moved | PopupAction::Cancelled => {}
                }
            }
        }
    }

    save_state(ctx, save);

    // Stop active quiz snippet; on ABI v12+, host `FrozenQueueScopeGuard` restores the user's
    // full pre-quiz `PlaybackQueue` + `current_index` + `elapsed_ms` + play/pause state!
    if ctx.api_version() >= 12 {
        ctx.audio_stop();
    } else if let Some(prev) = prev_track {
        if !prev.path.is_empty() {
            let _ = ctx.audio_play_track(&prev.path, prev.position_ms);
            if prev.status != 1 && ctx.audio_status() == 1 {
                ctx.audio_toggle_play_pause();
            }
        } else {
            ctx.audio_stop();
        }
    } else {
        ctx.audio_stop();
    }

    0
}

uipod_declare_plugin! {
    id: "music_quiz",
    name: "Music Quiz",
    name_uk: "Вгадай мелодію",
    author: "UIPod",
    version: "0.1.0",
    category: PluginCategory::Game,
    kind: PluginKind::MenuDriven,
    extensions: "",
    entry: run_music_quiz,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_artist_track_and_strips_track_prefix_from_untagged_files() {
        let lbl1 = format_artist_track("Daft Punk", "Veridis Quo", "/music/03.mp3", "Unknown");
        assert_eq!(lbl1, "Daft Punk - Veridis Quo");

        let lbl2 = format_artist_track("", "", "/music/04 - Midnight City.flac", "Unknown");
        assert_eq!(lbl2, "Unknown - Midnight City");
    }

    #[test]
    fn four_choices_are_distinct_and_include_exact_target() {
        let raw = vec![
            LibraryTrack {
                path: "/m/1.mp3".into(),
                artist: "Artist A".into(),
                title: "Song 1".into(),
                duration_ms: 180_000,
            },
            LibraryTrack {
                path: "/m/2.mp3".into(),
                artist: "Artist B".into(),
                title: "Song 2".into(),
                duration_ms: 200_000,
            },
            LibraryTrack {
                path: "/m/3.mp3".into(),
                artist: "Artist C".into(),
                title: "Song 3".into(),
                duration_ms: 210_000,
            },
            LibraryTrack {
                path: "/m/4.mp3".into(),
                artist: "Artist D".into(),
                title: "Song 4".into(),
                duration_ms: 240_000,
            },
            // Duplicate Artist - Title at different path should be deduplicated by build_song_pool
            LibraryTrack {
                path: "/m/4_remaster.flac".into(),
                artist: "artist d".into(),
                title: "SONG 4".into(),
                duration_ms: 240_000,
            },
        ];

        let pool = build_song_pool(raw, "Unknown");
        assert_eq!(pool.len(), 4);

        let mut rng = Rng64::new(42);
        for target in 0..pool.len() {
            let (choices, correct_slot) =
                build_four_choice_labels(&pool, target, &[], false, &mut rng);
            assert_eq!(choices[correct_slot], pool[target].label);
            let mut uniq = choices.to_vec();
            uniq.sort();
            uniq.dedup();
            assert_eq!(uniq.len(), 4);
        }
    }

    #[test]
    fn queue_mode_default_cursor_and_small_queue_distractor_padding() {
        assert_eq!(default_source_selector_index(0), 1);
        assert_eq!(default_source_selector_index(2), 1);
        assert_eq!(default_source_selector_index(3), 1);
        assert_eq!(default_source_selector_index(4), 0);
        assert_eq!(default_source_selector_index(10), 0);

        let queue_two = build_song_pool(
            vec![
                LibraryTrack {
                    path: "/q/1.flac".into(),
                    artist: "Boards of Canada".into(),
                    title: "Roygbiv".into(),
                    duration_ms: 140_000,
                },
                LibraryTrack {
                    path: "/q/2.nsf#3".into(),
                    artist: "Konami".into(),
                    title: "Vampire Killer".into(),
                    duration_ms: 120_000,
                },
            ],
            "Unknown",
        );
        let lib_extra = build_song_pool(
            vec![
                LibraryTrack {
                    path: "/lib/a.flac".into(),
                    artist: "Aphex Twin".into(),
                    title: "Xtal".into(),
                    duration_ms: 290_000,
                },
                LibraryTrack {
                    path: "/lib/b.flac".into(),
                    artist: "Burial".into(),
                    title: "Archangel".into(),
                    duration_ms: 240_000,
                },
            ],
            "Unknown",
        );

        let mut rng = Rng64::new(777);
        for target in 0..queue_two.len() {
            let (choices, correct_slot) =
                build_four_choice_labels(&queue_two, target, &lib_extra, false, &mut rng);
            assert_eq!(choices[correct_slot], queue_two[target].label);
            let mut uniq = choices.to_vec();
            uniq.sort();
            uniq.dedup();
            assert_eq!(uniq.len(), 4, "2-song queue must pad to 4 distinct choices");
        }

        // Even with 0 library tracks, a 2-song queue pads cleanly with fallback mystery labels!
        let (fb_choices, fb_correct) =
            build_four_choice_labels(&queue_two, 0, &[], true, &mut rng);
        assert_eq!(fb_choices[fb_correct], queue_two[0].label);
        let mut uniq_fb = fb_choices.to_vec();
        uniq_fb.sort();
        uniq_fb.dedup();
        assert_eq!(uniq_fb.len(), 4);
    }

    #[test]
    fn snippet_offset_lands_mid_track_away_from_intro_and_outro() {
        let mut rng = Rng64::new(12345);
        for _ in 0..50 {
            let pos = pick_snippet_start_ms(200_000, &mut rng);
            assert!((40_000..=130_000).contains(&pos), "unexpected snippet offset: {pos}");
        }
        assert_eq!(pick_snippet_start_ms(20_000, &mut rng), 0);
    }

    #[test]
    fn startup_selector_handles_0_2_and_10_queue_tracks_end_to_end() {
        use std::cell::RefCell;
        use std::ffi::{c_char, CStr};
        use uipod_plugin_sdk::{
            PluginApuTelemetry, PluginDjTelemetry, PluginInput, PluginLiveTelemetry, PluginTheme,
            PluginTrackAnalysis, UIPodPluginApi, UIPodPluginMenuItem, UIPOD_PLUGIN_API_VERSION,
        };

        struct MockQuizEnv {
            data_dir: std::path::PathBuf,
            queue_tracks: Vec<LibraryTrack>,
            lib_tracks: Vec<LibraryTrack>,
            inputs: std::collections::VecDeque<PluginInput>,
            played_paths: Vec<String>,
            splashes: Vec<String>,
            stopped_count: usize,
        }

        thread_local! {
            static MOCK_ENV: RefCell<Option<MockQuizEnv>> = const { RefCell::new(None) };
        }

        fn write_c(dst: *mut c_char, cap: usize, s: &str) {
            if dst.is_null() || cap == 0 {
                return;
            }
            let b = s.as_bytes();
            let n = b.len().min(cap - 1);
            unsafe {
                std::ptr::copy_nonoverlapping(b.as_ptr(), dst as *mut u8, n);
                *dst.add(n) = 0;
            }
        }

        extern "C" fn m_ticks() -> u64 {
            1_000
        }
        extern "C" fn m_sleep(_: u32) {}
        extern "C" fn m_lang() -> u32 {
            0
        }
        unsafe extern "C" fn m_data_dir(out: *mut c_char, cap: usize) -> usize {
            MOCK_ENV.with(|e| {
                let b = e.borrow();
                let s = b.as_ref().unwrap().data_dir.to_string_lossy().into_owned();
                write_c(out, cap, &s);
                s.len()
            })
        }
        extern "C" fn m_theme() -> PluginTheme {
            PluginTheme {
                bg: 0,
                fg: 0xFFFFFF,
                fg1: 0x555555,
                fg2: 0xAAAAAA,
            }
        }
        unsafe extern "C" fn m_begin(_: u32, _: bool, _: *const c_char) {}
        extern "C" fn m_rect(_: f32, _: f32, _: f32, _: f32, _: f32, _: u32) {}
        extern "C" fn m_srect(_: f32, _: f32, _: f32, _: f32, _: f32, _: f32, _: u32) {}
        extern "C" fn m_circ(_: f32, _: f32, _: f32, _: u32) {}
        extern "C" fn m_line(_: f32, _: f32, _: f32, _: f32, _: f32, _: u32) {}
        unsafe extern "C" fn m_text(
            _: f32,
            _: f32,
            _: *const c_char,
            _: f32,
            _: u8,
            _: u8,
            _: u32,
        ) -> f32 {
            40.0
        }
        unsafe extern "C" fn m_measure(t: *const c_char, sz: f32, _: u8) -> f32 {
            if t.is_null() {
                0.0
            } else {
                unsafe { CStr::from_ptr(t) }.to_bytes().len() as f32 * sz * 0.5
            }
        }
        extern "C" fn m_prog(_: f32, _: f32, _: f32, _: f32, _: f32) {}
        extern "C" fn m_sbar(_: f32, _: f32, _: f32, _: f32, _: usize, _: usize, _: usize) {}
        extern "C" fn m_pres() {}
        extern "C" fn m_fb() -> *mut u8 {
            std::ptr::null_mut()
        }
        extern "C" fn m_poll(_: u32) -> PluginInput {
            MOCK_ENV.with(|e| {
                e.borrow_mut()
                    .as_mut()
                    .unwrap()
                    .inputs
                    .pop_front()
                    .unwrap_or(PluginInput {
                        pressed: 0,
                        held: 0,
                        should_exit: true,
                        menu_requested: false,
                    })
            })
        }
        unsafe extern "C" fn m_menu(
            _: *const c_char,
            _: *const UIPodPluginMenuItem,
            _: usize,
            _: usize,
        ) -> i32 {
            -2
        }
        unsafe extern "C" fn m_kbd(_: *mut c_char, _: usize, _: bool) -> bool {
            false
        }
        unsafe extern "C" fn m_splash(msg: *const c_char, _: u32) {
            let s = unsafe { CStr::from_ptr(msg) }.to_string_lossy().into_owned();
            MOCK_ENV.with(|e| e.borrow_mut().as_mut().unwrap().splashes.push(s));
        }
        extern "C" fn m_astat() -> u32 {
            1
        }
        extern "C" fn m_void() {}
        extern "C" fn m_seek(_: u32) {}
        unsafe extern "C" fn m_cur(
            _: *mut c_char,
            _: usize,
            _: *mut c_char,
            _: usize,
            _: *mut c_char,
            _: usize,
            _: *mut u32,
            _: *mut u32,
        ) -> bool {
            false
        }
        unsafe extern "C" fn m_pcm(_: u32, _: *mut i16, _: usize) -> usize {
            0
        }
        unsafe extern "C" fn m_play(path: *const c_char, _: u32) -> bool {
            let p = unsafe { CStr::from_ptr(path) }.to_string_lossy().into_owned();
            MOCK_ENV.with(|e| e.borrow_mut().as_mut().unwrap().played_paths.push(p));
            true
        }
        extern "C" fn m_stop() {
            MOCK_ENV.with(|e| e.borrow_mut().as_mut().unwrap().stopped_count += 1);
        }
        extern "C" fn m_lib_cnt() -> usize {
            MOCK_ENV.with(|e| e.borrow().as_ref().unwrap().lib_tracks.len())
        }
        unsafe extern "C" fn m_lib_at(
            idx: usize,
            p: *mut c_char,
            pc: usize,
            a: *mut c_char,
            ac: usize,
            t: *mut c_char,
            tc: usize,
            dur: *mut u32,
        ) -> bool {
            MOCK_ENV.with(|e| {
                let b = e.borrow();
                let Some(tr) = b.as_ref().unwrap().lib_tracks.get(idx) else {
                    return false;
                };
                write_c(p, pc, &tr.path);
                write_c(a, ac, &tr.artist);
                write_c(t, tc, &tr.title);
                if !dur.is_null() {
                    unsafe { *dur = tr.duration_ms };
                }
                true
            })
        }
        unsafe extern "C" fn m_begin_resp(_: u32, _: bool, _: *const c_char, w: *mut f32, h: *mut f32) {
            unsafe {
                if !w.is_null() {
                    *w = 1024.0;
                }
                if !h.is_null() {
                    *h = 768.0;
                }
            }
        }
        unsafe extern "C" fn m_resp_sz(w: *mut f32, h: *mut f32) {
            unsafe {
                if !w.is_null() {
                    *w = 1024.0;
                }
                if !h.is_null() {
                    *h = 768.0;
                }
            }
        }
        unsafe extern "C" fn m_apu(_: *mut PluginApuTelemetry) -> bool {
            false
        }
        unsafe extern "C" fn m_ana(_: *mut PluginTrackAnalysis) -> bool {
            false
        }
        unsafe extern "C" fn m_live(_: *mut PluginLiveTelemetry) -> bool {
            false
        }
        unsafe extern "C" fn m_rgba(
            _: u64,
            _: u32,
            _: u32,
            _: *const u8,
            _: usize,
            _: f32,
            _: f32,
            _: f32,
            _: f32,
            _: f32,
        ) {
        }
        extern "C" fn m_dj_acq() -> bool {
            false
        }
        unsafe extern "C" fn m_dj_load(_: u8, _: *const c_char, _: bool) -> bool {
            false
        }
        extern "C" fn m_dj_play(_: u8, _: bool, _: bool) {}
        extern "C" fn m_dj_cue(_: u8, _: u8) {}
        extern "C" fn m_dj_sb(_: u8, _: i32) {}
        extern "C" fn m_dj_xf(_: f32, _: bool) {}
        extern "C" fn m_dj_tp(_: u8, _: f32, _: u8, _: f32) {}
        extern "C" fn m_dj_sy(_: u8, _: bool) {}
        extern "C" fn m_dj_lp(_: u8, _: u8) {}
        extern "C" fn m_dj_fl(_: u8, _: f32) {}
        unsafe extern "C" fn m_dj_tel(_: *mut PluginDjTelemetry) -> bool {
            false
        }
        extern "C" fn m_dj_cnt(_: u8) -> usize {
            0
        }
        unsafe extern "C" fn m_dj_at(
            _: u8,
            _: usize,
            _: *mut c_char,
            _: usize,
            _: *mut c_char,
            _: usize,
            _: *mut c_char,
            _: usize,
            _: *mut u32,
        ) -> bool {
            false
        }
        extern "C" fn m_q_cnt() -> usize {
            MOCK_ENV.with(|e| e.borrow().as_ref().unwrap().queue_tracks.len())
        }
        unsafe extern "C" fn m_q_at(
            idx: usize,
            p: *mut c_char,
            pc: usize,
            a: *mut c_char,
            ac: usize,
            t: *mut c_char,
            tc: usize,
            dur: *mut u32,
        ) -> bool {
            MOCK_ENV.with(|e| {
                let b = e.borrow();
                let Some(tr) = b.as_ref().unwrap().queue_tracks.get(idx) else {
                    return false;
                };
                write_c(p, pc, &tr.path);
                write_c(a, ac, &tr.artist);
                write_c(t, tc, &tr.title);
                if !dur.is_null() {
                    unsafe { *dur = tr.duration_ms };
                }
                true
            })
        }

        let api = UIPodPluginApi {
            api_version: UIPOD_PLUGIN_API_VERSION,
            get_ticks_ms: m_ticks,
            sleep_ms: m_sleep,
            get_language: m_lang,
            get_data_dir: m_data_dir,
            get_theme: m_theme,
            canvas_begin: m_begin,
            canvas_fill_rect: m_rect,
            canvas_stroke_rect: m_srect,
            canvas_fill_circle: m_circ,
            canvas_draw_line: m_line,
            canvas_draw_text: m_text,
            canvas_measure_text: m_measure,
            canvas_draw_progress_bar: m_prog,
            canvas_draw_scrollbar: m_sbar,
            canvas_present: m_pres,
            fb_ptr: m_fb,
            fb_present: m_pres,
            poll_input: m_poll,
            show_menu: m_menu,
            keyboard_input: m_kbd,
            show_splash: m_splash,
            audio_status: m_astat,
            audio_toggle_play_pause: m_void,
            audio_next: m_void,
            audio_prev: m_void,
            audio_seek_ms: m_seek,
            audio_current_track: m_cur,
            audio_read_pcm: m_pcm,
            audio_play_track: m_play,
            audio_stop: m_stop,
            library_track_count: m_lib_cnt,
            library_track_at: m_lib_at,
            canvas_begin_responsive: m_begin_resp,
            get_responsive_size: m_resp_sz,
            audio_get_apu_telemetry: m_apu,
            audio_get_track_analysis: m_ana,
            audio_get_live_telemetry: m_live,
            canvas_draw_rgba_image: m_rgba,
            dj_session_acquire: m_dj_acq,
            dj_session_release: m_void,
            dj_deck_load: m_dj_load,
            dj_deck_set_playing: m_dj_play,
            dj_deck_cue: m_dj_cue,
            dj_deck_seek_beats: m_dj_sb,
            dj_set_crossfader: m_dj_xf,
            dj_deck_set_tempo: m_dj_tp,
            dj_deck_set_sync: m_dj_sy,
            dj_deck_set_loop: m_dj_lp,
            dj_deck_set_filter: m_dj_fl,
            dj_get_telemetry: m_dj_tel,
            dj_source_track_count: m_dj_cnt,
            dj_source_track_at: m_dj_at,
            queue_music_count: m_q_cnt,
            queue_music_at: m_q_at,
        };

        let tmp = std::env::temp_dir().join(format!("uipod_mquiz_e2e_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        let make_disk_track = |prefix: &str, idx: usize| -> LibraryTrack {
            let p = tmp.join(format!("{prefix}_{idx}.wav"));
            fs::write(&p, b"RIFF_DUMMY").unwrap();
            LibraryTrack {
                path: p.to_string_lossy().into_owned(),
                artist: format!("{prefix} Artist {idx}"),
                title: format!("{prefix} Title {idx}"),
                duration_ms: 180_000,
            }
        };

        let lib_tracks: Vec<LibraryTrack> = (1..=6).map(|i| make_disk_track("Lib", i)).collect();
        let queue_10: Vec<LibraryTrack> = (1..=10).map(|i| make_disk_track("Queue", i)).collect();

        let press = |mask: u32| PluginInput {
            pressed: mask,
            held: mask,
            should_exit: false,
            menu_requested: false,
        };

        // 1. `N == 0` queue tracks: default cursor is `1` (`All Library`); moving `UP` to `0` (`Queue`)
        //    and pressing `A` emits `"Queue is empty"` toast and stays on selector, then `DOWN` + `A`
        //    starts `All Library`!
        MOCK_ENV.with(|e| {
            *e.borrow_mut() = Some(MockQuizEnv {
                data_dir: tmp.clone(),
                queue_tracks: Vec::new(),
                lib_tracks: lib_tracks.clone(),
                inputs: std::collections::VecDeque::from(vec![
                    press(btn::UP),   // highlight `Play with Current Queue (0)`
                    press(btn::A),    // -> toast "Queue is empty", stays on selector!
                    press(btn::DOWN), // highlight `All Library (6)`
                    press(btn::A),    // -> starts All Library round 1!
                ]),
                played_paths: Vec::new(),
                splashes: Vec::new(),
                stopped_count: 0,
            });
        });
        unsafe {
            let mut ctx = HostContext::from_raw(&api);
            assert_eq!(run_music_quiz(&mut ctx, None), 0);
        }
        MOCK_ENV.with(|e| {
            let b = e.borrow();
            let env = b.as_ref().unwrap();
            assert_eq!(env.splashes, vec!["Queue is empty".to_string()]);
            assert_eq!(env.played_paths.len(), 1);
            assert!(
                lib_tracks.iter().any(|t| t.path == env.played_paths[0]),
                "N=0 fallback must play from All Library"
            );
            assert_eq!(env.stopped_count, 1);
        });

        // 2. `N == 2` queue tracks: default cursor is `1` (`All Library`); moving `UP` to `0` and
        //    pressing `A` plays both queue tracks across 2 rounds without soft-lock!
        let queue_2 = queue_10[0..2].to_vec();
        MOCK_ENV.with(|e| {
            *e.borrow_mut() = Some(MockQuizEnv {
                data_dir: tmp.clone(),
                queue_tracks: queue_2.clone(),
                lib_tracks: lib_tracks.clone(),
                inputs: std::collections::VecDeque::from(vec![
                    press(btn::UP), // select `Play with Current Queue (2)`
                    press(btn::A),  // start round 1
                    press(btn::A),  // answer round 1 -> Reveal
                    press(btn::A),  // advance to round 2!
                ]),
                played_paths: Vec::new(),
                splashes: Vec::new(),
                stopped_count: 0,
            });
        });
        unsafe {
            let mut ctx = HostContext::from_raw(&api);
            assert_eq!(run_music_quiz(&mut ctx, None), 0);
        }
        MOCK_ENV.with(|e| {
            let b = e.borrow();
            let env = b.as_ref().unwrap();
            assert!(env.splashes.is_empty());
            assert_eq!(env.played_paths.len(), 2);
            let mut played_sorted = env.played_paths.clone();
            played_sorted.sort();
            let mut expected_sorted: Vec<String> = queue_2.iter().map(|t| t.path.clone()).collect();
            expected_sorted.sort();
            assert_eq!(
                played_sorted, expected_sorted,
                "2-track queue mode must play both queue tracks"
            );
        });

        // 3. `N == 10` queue tracks: default cursor is ALREADY `0` (`Play with Current Queue (10)`),
        //    so pressing `A` immediately starts Queue mode and plays strictly from `queue_10`!
        MOCK_ENV.with(|e| {
            *e.borrow_mut() = Some(MockQuizEnv {
                data_dir: tmp.clone(),
                queue_tracks: queue_10.clone(),
                lib_tracks: lib_tracks.clone(),
                inputs: std::collections::VecDeque::from(vec![
                    press(btn::A), // immediate `A` -> `Play with Current Queue (10)`!
                    press(btn::A), // answer round 1
                    press(btn::A), // advance round 2
                ]),
                played_paths: Vec::new(),
                splashes: Vec::new(),
                stopped_count: 0,
            });
        });
        unsafe {
            let mut ctx = HostContext::from_raw(&api);
            assert_eq!(run_music_quiz(&mut ctx, None), 0);
        }
        MOCK_ENV.with(|e| {
            let b = e.borrow();
            let env = b.as_ref().unwrap();
            assert_eq!(env.played_paths.len(), 2);
            for p in &env.played_paths {
                assert!(
                    queue_10.iter().any(|t| &t.path == p),
                    "10-track queue mode must play strictly from queue_10, got {p}"
                );
            }
        });

        let _ = fs::remove_dir_all(&tmp);
    }
}
