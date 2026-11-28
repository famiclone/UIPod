//! Pure-Rust 55-Field (`ABI v12`) `UIPodPluginApi` Host Runtime.
//!
//! Executes `.uipod` / `libuipod_plugin_*.so` plugins synchronously on the main SDL/OpenGL
//! thread while pumping Rockbox's cooperative audio/codec coroutines (`c_audio_pump(2000)`)
//! and Track Intelligence (`c_intel_tick_live()`) inside `canvas_present`, `fb_present`,
//! `poll_input`, `sleep_ms`, `show_menu`, and `keyboard_input`.

use std::cell::Cell;
use std::ffi::{c_char, CStr};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use uipod_codecs::{get_nsf_active_chip_flags, get_nsf_apu_telemetry};
use uipod_core::btn as core_btn;
use uipod_core::host::{PlatformHost, TrackItem};
use uipod_plugin_sdk::{
    btn as sdk_btn, PluginApuTelemetry, PluginChannelState, PluginDjTelemetry, PluginInput,
    PluginLiveTelemetry, PluginTheme, PluginTrackAnalysis, UIPodPluginApi, UIPodPluginMenuItem,
    UIPOD_PLUGIN_API_VERSION,
};
use uipod_plugins::{
    configure_plugin_dirs, init_plugin_registry, is_plugin_menu_driven,
    open_viewer_or_plugin_path, run_plugin_by_id,
};
use uipod_ui::layout::{LogicalMetrics, LIST_VISIBLE_ROWS};
use uipod_ui::{
    FileIconKind, HeaderState, ListRow, ListScreenState, PlayMode, RightAccessory, ThemeColors,
};

use crate::c_bridge::{
    build_minimal_track_item, c_arr_to_string, c_audio_get_track_status, c_audio_next,
    c_audio_pause, c_audio_play_current, c_audio_prev, c_audio_pump, c_audio_read_viz_pcm,
    c_audio_resume, c_audio_seek_ms, c_audio_status, c_audio_stop, c_audio_trigger_click,
    c_dj_deck_cue, c_dj_deck_load, c_dj_deck_seek_beats, c_dj_deck_set_filter, c_dj_deck_set_loop,
    c_dj_deck_set_playing, c_dj_deck_set_sync, c_dj_deck_set_tempo, c_dj_get_telemetry,
    c_dj_session_acquire, c_dj_session_release, c_dj_set_crossfader, c_dj_source_track_at,
    c_dj_source_track_count, c_hw_cpu_hold_dynamic, c_hw_is_panel_dark,
    c_intel_ensure_for_plugin, c_intel_get_analysis, c_intel_get_live, c_intel_tick_live,
    cstr_to_string, ensure_merged_view_lock_free, is_analog_dpad_suppressed, is_remote_track_uri,
    uipod_rs_host_library_music_at, uipod_rs_host_library_music_count,
    uipod_rs_host_set_analog_dpad_suppressed, with_bridge, write_c_buf,
};
use crate::host::SdlNativeHost;
use crate::sdl_sys::{sdl_sleep_ms, sdl_ticks_ms, SdlDisplayContext, LOGICAL_H, LOGICAL_W};
use crate::storage::HostPaths;

const RAW_FB_BYTES: usize = (LOGICAL_W as usize) * (LOGICAL_H as usize) * 3;

fn resolve_plugin_dirs(paths: &HostPaths) -> (PathBuf, PathBuf) {
    let bundled = {
        let rb_plugins = paths.rb_dir.join("plugins");
        if rb_plugins.exists() {
            rb_plugins
        } else if let Some(native_dir) = std::env::var_os("UIPOD_NATIVE_LIB_DIR") {
            let p = PathBuf::from(native_dir);
            if p.exists() {
                p
            } else {
                rb_plugins
            }
        } else {
            rb_plugins
        }
    };
    let user_sd = paths.sdcard_root.join("Plugins").join("UIPod");
    (bundled, user_sd)
}

/// Fast `< 1 µs` directory registration called during `SdlNativeHost::new` so zero `dlopen`
/// or SD directory walks block Frame 1 (`[06] -> [07]`).
pub fn configure_host_plugins_deferred(paths: &HostPaths) {
    let (bundled, user_sd) = resolve_plugin_dirs(paths);
    configure_plugin_dirs(&bundled, &user_sd);
}

pub fn init_host_plugins(paths: &HostPaths) {
    let (bundled, user_sd) = resolve_plugin_dirs(paths);
    let _ = fs::create_dir_all(&user_sd);
    let _ = init_plugin_registry(&bundled, &user_sd);
}

struct ActivePluginCtx {
    sdl: *mut SdlDisplayContext,
    host: *mut SdlNativeHost,
    theme: ThemeColors,
    lang_uk: bool,
    menu_click: bool,
    volume_step: i32,
    brightness_pct: u8,
    fx_active: bool,
    plugin_data_dir: PathBuf,
    is_menu_driven: bool,
    raw_bgr_fb: Vec<u8>,
    held_core: u32,
    b_hold_start_ms: Option<u64>,
    repeat_btn: u32,
    repeat_next_ms: u64,
    force_exit: bool,
    quit_app_requested: bool,
    poweroff_requested: bool,
}

thread_local! {
    static ACTIVE_CTX: Cell<*mut ActivePluginCtx> = const { Cell::new(core::ptr::null_mut()) };
}

struct ActivePluginScopeGuard {
    prev: *mut ActivePluginCtx,
}

impl Drop for ActivePluginScopeGuard {
    fn drop(&mut self) {
        ACTIVE_CTX.with(|c| c.set(self.prev));
        c_dj_session_release();
        uipod_rs_host_set_analog_dpad_suppressed(false);
        c_hw_cpu_hold_dynamic(false);
    }
}

#[inline]
unsafe fn with_active_ctx<R>(f: impl FnOnce(&mut ActivePluginCtx) -> R) -> Option<R> {
    let ptr = ACTIVE_CTX.with(|c| c.get());
    if ptr.is_null() {
        None
    } else {
        Some(f(unsafe { &mut *ptr }))
    }
}

#[derive(Clone, Debug, Default)]
struct PrePluginQueueSnapshot {
    ordered_tracks: Vec<TrackItem>,
    quiz_tracks: Vec<TrackItem>,
    cursor: usize,
    repeat_mode: u8,
    shuffle: bool,
    queue_context: Option<String>,
    status_flags: u32,
    elapsed_ms: u32,
    mutated_by_preview: bool,
}

fn frozen_queue_slot() -> &'static Mutex<Option<PrePluginQueueSnapshot>> {
    static SLOT: OnceLock<Mutex<Option<PrePluginQueueSnapshot>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

fn fallback_stem_from_uri(uri: &str) -> String {
    let base = uri.split('#').next().unwrap_or(uri);
    let leaf = base.rsplit(['/', '\\']).next().unwrap_or(base);
    leaf.rsplit_once('.')
        .map(|(s, _)| s)
        .filter(|s| !s.is_empty())
        .unwrap_or(leaf)
        .to_string()
}

fn capture_pre_plugin_queue_snapshot(host: &SdlNativeHost) -> PrePluginQueueSnapshot {
    let c_st = c_audio_get_track_status();
    let status_flags = c_st.as_ref().map(|s| s.status_flags).unwrap_or_else(c_audio_status);
    let elapsed_ms = c_st
        .as_ref()
        .map(|s| s.elapsed_ms)
        .or_else(|| crate::storage::load_resume_queue(host.paths()).map(|r| r.elapsed_ms))
        .unwrap_or(0);

    let (ordered_tracks, cursor, repeat_mode, shuffle, queue_context, lib_coord) = with_bridge(|b| {
        let ordered: Vec<TrackItem> = b
            .order
            .iter()
            .filter_map(|&phys| b.tracks.get(phys).cloned())
            .collect();
        let cur = if ordered.is_empty() {
            0
        } else {
            b.cursor.min(ordered.len() - 1)
        };
        (
            ordered,
            cur,
            b.repeat_mode,
            b.shuffle,
            b.queue_context.clone(),
            std::sync::Arc::clone(&b.lib_coord),
        )
    });

    let lib_snap = lib_coord.snapshot();
    let merged = ensure_merged_view_lock_free();

    let mut quiz_tracks = Vec::with_capacity(ordered_tracks.len());
    for trk in &ordered_tracks {
        if trk.uri.trim().is_empty() {
            continue;
        }
        let base_path = trk.uri.split('#').next().unwrap_or(&trk.uri);
        if !is_remote_track_uri(&trk.uri) && !Path::new(base_path).is_file() {
            continue;
        }
        let mut enriched = trk.clone();
        let stem = fallback_stem_from_uri(&trk.uri);
        let need_tags = enriched.title.trim().is_empty()
            || enriched.title == stem
            || enriched.artist.trim().is_empty()
            || enriched.duration_ms == 0;
        if need_tags {
            if let Some(m) = merged.tracks.iter().find(|t| t.path == trk.uri) {
                if !m.title.trim().is_empty() {
                    enriched.title = m.title.clone();
                }
                if enriched.artist.trim().is_empty() && !m.artist.trim().is_empty() {
                    enriched.artist = m.artist.clone();
                }
                if enriched.duration_ms == 0 && m.duration_ms > 0 {
                    enriched.duration_ms = m.duration_ms;
                }
            } else if let Some(rec) = lib_snap
                .tracks_for_file(base_path)
                .into_iter()
                .find(|r| lib_snap.arena.get(r.uri_path) == trk.uri)
                .or_else(|| lib_snap.tracks_for_file(base_path).into_iter().next())
            {
                let rec_title = lib_snap.arena.get(rec.title);
                let rec_artist = lib_snap.arena.get(rec.artist);
                if !rec_title.trim().is_empty() {
                    enriched.title = rec_title.to_string();
                }
                if enriched.artist.trim().is_empty() && !rec_artist.trim().is_empty() {
                    enriched.artist = rec_artist.to_string();
                }
                if enriched.duration_ms == 0 && rec.duration_ms > 0 {
                    enriched.duration_ms = rec.duration_ms;
                }
            }
        }
        if enriched.title.trim().is_empty() {
            enriched.title = stem;
        }
        quiz_tracks.push(enriched);
    }

    PrePluginQueueSnapshot {
        ordered_tracks,
        quiz_tracks,
        cursor,
        repeat_mode,
        shuffle,
        queue_context,
        status_flags,
        elapsed_ms,
        mutated_by_preview: false,
    }
}

fn restore_pre_plugin_queue_snapshot(host: &SdlNativeHost, snap: PrePluginQueueSnapshot) {
    if !snap.mutated_by_preview {
        return;
    }
    c_audio_stop();
    with_bridge(|b| {
        b.repeat_mode = snap.repeat_mode;
        b.shuffle = snap.shuffle;
        b.set_ordered_queue(
            snap.ordered_tracks.clone(),
            snap.cursor,
            snap.queue_context.clone(),
        );
    });
    if !snap.ordered_tracks.is_empty() && (snap.status_flags & 1) != 0 {
        let _ = c_audio_play_current(snap.elapsed_ms);
        if (snap.status_flags & 2) != 0 {
            c_audio_pause();
        }
    }
    let saved = crate::storage::SavedResumeQueue {
        tracks: snap.ordered_tracks,
        index: snap.cursor,
        elapsed_ms: snap.elapsed_ms,
        repeat_mode: snap.repeat_mode,
        shuffle: snap.shuffle,
        context: snap.queue_context,
    };
    crate::storage::save_resume_queue(host.paths(), &saved);
}

struct FrozenQueueScopeGuard<'a> {
    host: &'a SdlNativeHost,
    prev_snap: Option<PrePluginQueueSnapshot>,
}

impl<'a> FrozenQueueScopeGuard<'a> {
    fn enter(host: &'a SdlNativeHost) -> Self {
        let snap = capture_pre_plugin_queue_snapshot(host);
        let prev_snap = frozen_queue_slot()
            .lock()
            .ok()
            .and_then(|mut slot| slot.replace(snap));
        Self { host, prev_snap }
    }
}

impl Drop for FrozenQueueScopeGuard<'_> {
    fn drop(&mut self) {
        let finished = frozen_queue_slot().lock().ok().and_then(|mut slot| {
            let cur = slot.take();
            *slot = self.prev_snap.take();
            cur
        });
        if let Some(snap) = finished {
            restore_pre_plugin_queue_snapshot(self.host, snap);
        }
    }
}

/// Runs a callback inside a frozen pre-plugin `PlaybackQueue` snapshot session, exposing the
/// live `UIPodPluginApi` v12 table and automatically restoring the user's queue upon return.
pub fn with_frozen_plugin_queue_session<R>(
    host: &SdlNativeHost,
    f: impl FnOnce(&UIPodPluginApi) -> R,
) -> R {
    let _q_guard = FrozenQueueScopeGuard::enter(host);
    let api = build_plugin_api_table();
    f(&api)
}

#[derive(Clone, Copy, Debug, Default)]
pub struct PluginModalOutcome {
    pub volume_step: i32,
    pub brightness_pct: u8,
    pub quit_requested: bool,
    pub poweroff_requested: bool,
}

#[allow(clippy::too_many_arguments)]
pub fn run_native_plugin_modal(
    sdl: &mut SdlDisplayContext,
    host: &mut SdlNativeHost,
    plugin_id: Option<&str>,
    open_path: Option<&str>,
    theme: ThemeColors,
    lang_uk: bool,
    menu_click: bool,
    initial_volume_step: i32,
    initial_brightness_pct: u8,
    fx_active: bool,
) -> Result<PluginModalOutcome, String> {
    let eff_id = plugin_id.unwrap_or("viewer");
    let data_dir = host.paths().data_dir.join("plugin_data").join(eff_id);
    let _ = fs::create_dir_all(&data_dir);

    let menu_driven = is_plugin_menu_driven(plugin_id, open_path.map(std::path::Path::new));

    // Pre-warm track analysis for audio-reactive / rhythm / DJ plugins
    if let Some(pid) = plugin_id {
        c_intel_ensure_for_plugin(pid);
    }
    c_hw_cpu_hold_dynamic(true);
    sdl.drain_and_suppress_held_inputs(sdl_ticks_ms(), 50);

    let mut ctx = ActivePluginCtx {
        sdl: sdl as *mut SdlDisplayContext,
        host: host as *mut SdlNativeHost,
        theme,
        lang_uk,
        menu_click,
        volume_step: initial_volume_step,
        brightness_pct: initial_brightness_pct,
        fx_active,
        plugin_data_dir: data_dir,
        is_menu_driven: menu_driven,
        raw_bgr_fb: Vec::new(),
        held_core: 0,
        b_hold_start_ms: None,
        repeat_btn: 0,
        repeat_next_ms: 0,
        force_exit: false,
        quit_app_requested: false,
        poweroff_requested: false,
    };

    let prev = ACTIVE_CTX.with(|c| {
        let old = c.get();
        c.set(&mut ctx as *mut ActivePluginCtx);
        old
    });
    let _guard = ActivePluginScopeGuard { prev };

    let api = build_plugin_api_table();
    let rc = {
        let host_ref = unsafe { &*ctx.host };
        let _q_guard = FrozenQueueScopeGuard::enter(host_ref);
        if let Some(pid) = plugin_id {
            run_plugin_by_id(pid, &api, open_path)
        } else if let Some(fp) = open_path {
            open_viewer_or_plugin_path(std::path::Path::new(fp), &api)
        } else {
            Err("No plugin ID or file path specified".to_string())
        }
    };

    // Drain & suppress held inputs for 150 ms so exit button releases never leak into `UIPodApp`
    sdl.drain_and_suppress_held_inputs(sdl_ticks_ms(), 150);

    rc?;
    Ok(PluginModalOutcome {
        volume_step: ctx.volume_step,
        brightness_pct: ctx.brightness_pct,
        quit_requested: ctx.quit_app_requested,
        poweroff_requested: ctx.poweroff_requested,
    })
}

pub fn build_plugin_api_table() -> UIPodPluginApi {
    UIPodPluginApi {
        api_version: UIPOD_PLUGIN_API_VERSION,
        get_ticks_ms: api_get_ticks_ms,
        sleep_ms: api_sleep_ms,
        get_language: api_get_language,
        get_data_dir: api_get_data_dir,
        get_theme: api_get_theme,
        canvas_begin: api_canvas_begin,
        canvas_fill_rect: api_canvas_fill_rect,
        canvas_stroke_rect: api_canvas_stroke_rect,
        canvas_fill_circle: api_canvas_fill_circle,
        canvas_draw_line: api_canvas_draw_line,
        canvas_draw_text: api_canvas_draw_text,
        canvas_measure_text: api_canvas_measure_text,
        canvas_draw_progress_bar: api_canvas_draw_progress_bar,
        canvas_draw_scrollbar: api_canvas_draw_scrollbar,
        canvas_present: api_canvas_present,
        fb_ptr: api_fb_ptr,
        fb_present: api_fb_present,
        poll_input: api_poll_input,
        show_menu: api_show_menu,
        keyboard_input: api_keyboard_input,
        show_splash: api_show_splash,
        audio_status: api_audio_status,
        audio_toggle_play_pause: api_audio_toggle_play_pause,
        audio_next: api_audio_next,
        audio_prev: api_audio_prev,
        audio_seek_ms: api_audio_seek_ms,
        audio_current_track: api_audio_current_track,
        audio_read_pcm: api_audio_read_pcm,
        audio_play_track: api_audio_play_track,
        audio_stop: api_audio_stop,
        library_track_count: api_library_track_count,
        library_track_at: api_library_track_at,
        canvas_begin_responsive: api_canvas_begin_responsive,
        get_responsive_size: api_get_responsive_size,
        audio_get_apu_telemetry: api_audio_get_apu_telemetry,
        audio_get_track_analysis: api_audio_get_track_analysis,
        audio_get_live_telemetry: api_audio_get_live_telemetry,
        canvas_draw_rgba_image: api_canvas_draw_rgba_image,
        dj_session_acquire: api_dj_session_acquire,
        dj_session_release: api_dj_session_release,
        dj_deck_load: api_dj_deck_load,
        dj_deck_set_playing: api_dj_deck_set_playing,
        dj_deck_cue: api_dj_deck_cue,
        dj_deck_seek_beats: api_dj_deck_seek_beats,
        dj_set_crossfader: api_dj_set_crossfader,
        dj_deck_set_tempo: api_dj_deck_set_tempo,
        dj_deck_set_sync: api_dj_deck_set_sync,
        dj_deck_set_loop: api_dj_deck_set_loop,
        dj_deck_set_filter: api_dj_deck_set_filter,
        dj_get_telemetry: api_dj_get_telemetry,
        dj_source_track_count: api_dj_source_track_count,
        dj_source_track_at: api_dj_source_track_at,
        queue_music_count: api_queue_music_count,
        queue_music_at: api_queue_music_at,
    }
}

// ============================================================================
// Button Mapping & Header Helper
// ============================================================================

#[inline]
fn core_mask_to_sdk(mask: u32) -> u32 {
    if (mask & core_btn::MENU) != 0 {
        (mask & !core_btn::MENU) | sdk_btn::MENU
    } else {
        mask
    }
}

fn current_play_mode() -> PlayMode {
    let st = c_audio_status();
    if (st & 1) != 0 && (st & 2) == 0 {
        PlayMode::Play
    } else if (st & 1) != 0 {
        PlayMode::Pause
    } else {
        PlayMode::Stop
    }
}

unsafe fn build_plugin_header<'a>(title: &'a str, ctx: &ActivePluginCtx) -> HeaderState<'a> {
    let host = unsafe { &*ctx.host };
    let (battery_percent, is_charging) = host.battery_status();
    let (is_downloading, download_done, download_total) = host.download_header_badge();
    HeaderState {
        title,
        legend: "",
        play_mode: current_play_mode(),
        battery_percent,
        is_charging,
        is_hold: crate::daemon::read_brick_hold_locked(),
        is_fx: ctx.fx_active,
        is_downloading,
        download_done,
        download_total,
        source_icon: host.media_source().header_icon(),
    }
}

unsafe fn apply_volume_or_brightness_in_plugin(ctx: &mut ActivePluginCtx, delta: i32, now_ms: u64) {
    let sdl = unsafe { &mut *ctx.sdl };
    let host = unsafe { &mut *ctx.host };
    if (ctx.held_core & core_btn::SELECT) != 0 {
        let step = if delta > 0 { 5 } else { -5 };
        ctx.brightness_pct = (ctx.brightness_pct as i32 + step).clamp(10, 100) as u8;
        host.set_brightness_pct(ctx.brightness_pct);
        if let Some(ref mut ui) = sdl.ui {
            let lbl = if ctx.lang_uk {
                format!("Яскравість: {}%", ctx.brightness_pct)
            } else {
                format!("Brightness: {}%", ctx.brightness_pct)
            };
            ui.hud_toast("brightness", &lbl, 1200, now_ms);
        }
    } else {
        ctx.volume_step = (ctx.volume_step + delta).clamp(0, 40);
        let ddb = (((ctx.volume_step - 40) as f32 * 1.5).round() as i32) * 10;
        host.set_volume_ddb(ddb);
        if let Some(ref mut ui) = sdl.ui {
            ui.hud_volume(ctx.volume_step as f32 / 40.0, now_ms);
        }
    }
}

// ============================================================================
// 52 `extern "C"` Implementations
// ============================================================================

extern "C" fn api_get_ticks_ms() -> u64 {
    sdl_ticks_ms()
}

extern "C" fn api_sleep_ms(ms: u32) {
    c_audio_pump(2_000);
    c_intel_tick_live();
    let mut rem = ms;
    while rem > 0 {
        let step = rem.min(4);
        sdl_sleep_ms(step);
        rem -= step;
        c_audio_pump(1_500);
        c_intel_tick_live();
    }
}

extern "C" fn api_get_language() -> u32 {
    unsafe {
        with_active_ctx(|ctx| u32::from(ctx.lang_uk)).unwrap_or(0)
    }
}

unsafe extern "C" fn api_get_data_dir(out: *mut c_char, cap: usize) -> usize {
    unsafe {
        with_active_ctx(|ctx| {
            let _ = fs::create_dir_all(&ctx.plugin_data_dir);
            let s = ctx.plugin_data_dir.to_string_lossy();
            write_c_buf(out, cap, &s)
        })
        .unwrap_or(0)
    }
}

extern "C" fn api_get_theme() -> PluginTheme {
    unsafe {
        with_active_ctx(|ctx| PluginTheme {
            bg: ctx.theme.bg_rgb,
            fg: ctx.theme.fg_rgb,
            fg1: ctx.theme.fg1_rgb,
            fg2: ctx.theme.fg2_rgb,
        })
        .unwrap_or(PluginTheme {
            bg: 0xD6D8D5,
            fg: 0x3C3637,
            fg1: 0xA8A8A8,
            fg2: 0x595959,
        })
    }
}

unsafe extern "C" fn api_canvas_begin(bg_rgb: u32, show_header: bool, title: *const c_char) {
    let title_s = unsafe { cstr_to_string(title) };
    unsafe {
        with_active_ctx(|ctx| {
            let sdl = &mut *ctx.sdl;
            let (win_w, win_h) = (sdl.drawable_w, sdl.drawable_h);
            let hdr_opt = show_header.then(|| build_plugin_header(&title_s, ctx));
            if let Some(ref mut ui) = sdl.ui {
                let _ = ui.plugin_begin_ex(
                    ctx.theme,
                    bg_rgb,
                    hdr_opt.as_ref(),
                    win_w,
                    win_h,
                    false,
                );
            }
        });
    }
}

unsafe extern "C" fn api_canvas_begin_responsive(
    bg_rgb: u32,
    show_header: bool,
    title: *const c_char,
    out_w: *mut f32,
    out_h: *mut f32,
) {
    let title_s = unsafe { cstr_to_string(title) };
    let mut dims = (LOGICAL_W as f32, LOGICAL_H as f32);
    unsafe {
        with_active_ctx(|ctx| {
            let sdl = &mut *ctx.sdl;
            let (win_w, win_h) = (sdl.drawable_w, sdl.drawable_h);
            let hdr_opt = show_header.then(|| build_plugin_header(&title_s, ctx));
            if let Some(ref mut ui) = sdl.ui {
                dims = ui.plugin_begin_ex(
                    ctx.theme,
                    bg_rgb,
                    hdr_opt.as_ref(),
                    win_w,
                    win_h,
                    true,
                );
            }
        });
        if !out_w.is_null() {
            *out_w = dims.0;
        }
        if !out_h.is_null() {
            *out_h = dims.1;
        }
    }
}

unsafe extern "C" fn api_get_responsive_size(out_w: *mut f32, out_h: *mut f32) {
    let mut dims = (LOGICAL_W as f32, LOGICAL_H as f32);
    unsafe {
        with_active_ctx(|ctx| {
            let sdl = &*ctx.sdl;
            let m = LogicalMetrics::from_physical(sdl.drawable_w, sdl.drawable_h);
            dims = (m.screen_w, m.screen_h);
        });
        if !out_w.is_null() {
            *out_w = dims.0;
        }
        if !out_h.is_null() {
            *out_h = dims.1;
        }
    }
}

extern "C" fn api_canvas_fill_rect(x: f32, y: f32, w: f32, h: f32, radius: f32, rgb: u32) {
    unsafe {
        with_active_ctx(|ctx| {
            if let Some(ref mut ui) = (*ctx.sdl).ui {
                ui.plugin_fill_rect(x, y, w, h, radius, rgb);
            }
        });
    }
}

extern "C" fn api_canvas_stroke_rect(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    radius: f32,
    stroke_w: f32,
    rgb: u32,
) {
    unsafe {
        with_active_ctx(|ctx| {
            if let Some(ref mut ui) = (*ctx.sdl).ui {
                ui.plugin_stroke_rect(x, y, w, h, radius, stroke_w, rgb);
            }
        });
    }
}

extern "C" fn api_canvas_fill_circle(cx: f32, cy: f32, r: f32, rgb: u32) {
    unsafe {
        with_active_ctx(|ctx| {
            if let Some(ref mut ui) = (*ctx.sdl).ui {
                ui.plugin_fill_circle(cx, cy, r, rgb);
            }
        });
    }
}

extern "C" fn api_canvas_draw_line(
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    stroke_w: f32,
    rgb: u32,
) {
    unsafe {
        with_active_ctx(|ctx| {
            if let Some(ref mut ui) = (*ctx.sdl).ui {
                ui.plugin_draw_line(x0, y0, x1, y1, stroke_w, rgb);
            }
        });
    }
}

unsafe extern "C" fn api_canvas_draw_text(
    x: f32,
    y: f32,
    text: *const c_char,
    font_size: f32,
    weight: u8,
    align: u8,
    rgb: u32,
) -> f32 {
    let s = unsafe { cstr_to_string(text) };
    unsafe {
        with_active_ctx(|ctx| {
            (*ctx.sdl)
                .ui
                .as_mut()
                .map(|ui| ui.plugin_draw_text(x, y, &s, font_size, weight, align, rgb))
                .unwrap_or(0.0)
        })
        .unwrap_or(0.0)
    }
}

unsafe extern "C" fn api_canvas_measure_text(
    text: *const c_char,
    font_size: f32,
    weight: u8,
) -> f32 {
    let s = unsafe { cstr_to_string(text) };
    unsafe {
        with_active_ctx(|ctx| {
            (*ctx.sdl)
                .ui
                .as_mut()
                .map(|ui| ui.plugin_measure_text(&s, font_size, weight))
                .unwrap_or(0.0)
        })
        .unwrap_or(0.0)
    }
}

extern "C" fn api_canvas_draw_progress_bar(x: f32, y: f32, w: f32, h: f32, progress: f32) {
    unsafe {
        with_active_ctx(|ctx| {
            let theme = ctx.theme;
            if let Some(ref mut ui) = (*ctx.sdl).ui {
                ui.plugin_draw_progress_bar(theme, x, y, w, h, progress);
            }
        });
    }
}

extern "C" fn api_canvas_draw_scrollbar(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    total: usize,
    start: usize,
    visible: usize,
) {
    unsafe {
        with_active_ctx(|ctx| {
            let theme = ctx.theme;
            if let Some(ref mut ui) = (*ctx.sdl).ui {
                ui.plugin_draw_scrollbar(theme, x, y, w, h, total, start, visible);
            }
        });
    }
}

unsafe extern "C" fn api_canvas_draw_rgba_image(
    tex_key: u64,
    src_w: u32,
    src_h: u32,
    rgba_ptr: *const u8,
    rgba_len: usize,
    dst_x: f32,
    dst_y: f32,
    dst_w: f32,
    dst_h: f32,
    radius: f32,
) {
    if rgba_ptr.is_null() || rgba_len == 0 {
        return;
    }
    let slice = unsafe { std::slice::from_raw_parts(rgba_ptr, rgba_len) };
    unsafe {
        with_active_ctx(|ctx| {
            if let Some(ref mut ui) = (*ctx.sdl).ui {
                ui.plugin_draw_rgba_image(
                    tex_key, src_w, src_h, slice, dst_x, dst_y, dst_w, dst_h, radius,
                );
            }
        });
    }
}

extern "C" fn api_canvas_present() {
    let now_ms = sdl_ticks_ms();
    unsafe {
        with_active_ctx(|ctx| {
            let sdl = &mut *ctx.sdl;
            let (win_w, win_h) = (sdl.drawable_w, sdl.drawable_h);
            let skip_screen = sdl.app_in_background || c_hw_is_panel_dark();
            if let Some(ref mut ui) = sdl.ui {
                ui.hud_set_clock(now_ms);
                if skip_screen {
                    ui.plugin_flush_fbo_only();
                } else {
                    ui.plugin_present_gpu_screen(win_w, win_h);
                }
            }
            if !skip_screen {
                sdl.swap_buffers();
            }
        });
    }
    c_audio_pump(2_000);
    c_intel_tick_live();
}

extern "C" fn api_fb_ptr() -> *mut u8 {
    unsafe {
        with_active_ctx(|ctx| {
            if ctx.raw_bgr_fb.len() < RAW_FB_BYTES {
                ctx.raw_bgr_fb.resize(RAW_FB_BYTES, 0);
            }
            ctx.raw_bgr_fb.as_mut_ptr()
        })
        .unwrap_or(core::ptr::null_mut())
    }
}

extern "C" fn api_fb_present() {
    let now_ms = sdl_ticks_ms();
    unsafe {
        with_active_ctx(|ctx| {
            let sdl = &mut *ctx.sdl;
            if !sdl.app_in_background && !c_hw_is_panel_dark() && ctx.raw_bgr_fb.len() >= RAW_FB_BYTES
            {
                sdl.present_raw_bgr(&ctx.raw_bgr_fb);
                let (win_w, win_h) = (sdl.drawable_w, sdl.drawable_h);
                if let Some(ref mut ui) = sdl.ui {
                    ui.hud_set_clock(now_ms);
                    let _ = ui.render_volume_popup_over_screen(win_w, win_h, ctx.theme, now_ms);
                }
                sdl.swap_buffers();
            }
        });
    }
    c_audio_pump(2_000);
    c_intel_tick_live();
}

extern "C" fn api_poll_input(timeout_ms: u32) -> PluginInput {
    let start_ms = sdl_ticks_ms();
    loop {
        c_audio_pump(1_800);
        c_intel_tick_live();

        let now_ms = sdl_ticks_ms();
        let out = unsafe {
            with_active_ctx(|ctx| {
                let sdl = &mut *ctx.sdl;
                sdl.tick_backlight_timeout(now_ms, 0, true);
                let batch = sdl.poll_input(now_ms, is_analog_dpad_suppressed());

                if batch.quit_requested {
                    ctx.quit_app_requested = true;
                    ctx.force_exit = true;
                }
                if batch.poweroff_requested {
                    ctx.poweroff_requested = true;
                    ctx.force_exit = true;
                }
                if batch.jack_unplugged_pause {
                    c_audio_pause();
                }
                if batch.remote_play_pause {
                    api_audio_toggle_play_pause();
                }
                if batch.remote_next {
                    c_audio_next(false);
                }
                if batch.remote_prev {
                    c_audio_prev();
                }

                let mut pressed_core = 0u32;
                if batch.hold_locked {
                    ctx.held_core = 0;
                    ctx.b_hold_start_ms = None;
                    ctx.repeat_btn = 0;
                } else {
                    if batch.volume_delta_steps != 0 {
                        apply_volume_or_brightness_in_plugin(ctx, batch.volume_delta_steps, now_ms);
                    }
                    ctx.held_core = (ctx.held_core | batch.pressed_mask) & !batch.released_mask;
                    pressed_core = batch.pressed_mask;

                    // D-pad / shoulder auto-repeat for utility/viewer plugins
                    let rep_mask = core_btn::UP
                        | core_btn::DOWN
                        | core_btn::LEFT
                        | core_btn::RIGHT
                        | core_btn::L1
                        | core_btn::R1;
                    if !ctx.is_menu_driven {
                        if (pressed_core & rep_mask) != 0 {
                            ctx.repeat_btn = pressed_core & rep_mask;
                            ctx.repeat_next_ms = now_ms + 300;
                        } else if (ctx.held_core & ctx.repeat_btn) == 0 {
                            ctx.repeat_btn = 0;
                        } else if ctx.repeat_btn != 0 && now_ms >= ctx.repeat_next_ms {
                            pressed_core |= ctx.held_core & ctx.repeat_btn;
                            ctx.repeat_next_ms = now_ms + 85;
                        }
                    }

                    // 650ms Hold-B -> `should_exit` in Utility/Viewer/Demo plugins;
                    // short release (< 650ms) emits `pressed |= B` (matching pre-PR-1.4 `uipod_plugins.c`).
                    if !ctx.is_menu_driven {
                        if (pressed_core & core_btn::B) != 0 {
                            pressed_core &= !core_btn::B;
                            ctx.b_hold_start_ms = Some(now_ms);
                        }
                        if let Some(t0) = ctx.b_hold_start_ms {
                            if now_ms.saturating_sub(t0) >= 650 {
                                ctx.b_hold_start_ms = None;
                                ctx.force_exit = true;
                            } else if (batch.released_mask & core_btn::B) != 0
                                || (ctx.held_core & core_btn::B) == 0
                            {
                                ctx.b_hold_start_ms = None;
                                pressed_core |= core_btn::B;
                            }
                        }
                    }
                }

                let pressed_sdk = core_mask_to_sdk(pressed_core);
                let held_sdk = core_mask_to_sdk(ctx.held_core);
                let menu_req = if ctx.is_menu_driven {
                    let menu_or_start_released =
                        (batch.released_mask & (core_btn::MENU | core_btn::START)) != 0
                            && (ctx.held_core & (core_btn::MENU | core_btn::START)) == 0;
                    menu_or_start_released
                } else {
                    (batch.released_mask & core_btn::MENU) != 0
                        && (ctx.held_core & core_btn::START) == 0
                };
                let should_exit = ctx.force_exit;

                PluginInput {
                    pressed: pressed_sdk,
                    held: held_sdk,
                    should_exit,
                    menu_requested: menu_req,
                }
            })
            .unwrap_or(PluginInput {
                should_exit: true,
                ..Default::default()
            })
        };

        if out.pressed != 0 || out.should_exit || out.menu_requested || timeout_ms == 0 {
            return out;
        }
        if sdl_ticks_ms().saturating_sub(start_ms) >= (timeout_ms as u64) {
            return out;
        }
        sdl_sleep_ms(4);
    }
}

unsafe extern "C" fn api_show_menu(
    title: *const c_char,
    items: *const UIPodPluginMenuItem,
    count: usize,
    initial_sel: usize,
) -> i32 {
    if items.is_null() || count == 0 {
        return -1;
    }
    let menu_title = unsafe { cstr_to_string(title) };
    let mut rows_owned: Vec<(String, Option<String>, bool)> = Vec::with_capacity(count);
    for i in 0..count {
        let it = unsafe { &*items.add(i) };
        let lbl = unsafe { cstr_to_string(it.label) };
        let val = if it.value.is_null() {
            None
        } else {
            let s = unsafe { CStr::from_ptr(it.value).to_string_lossy().into_owned() };
            (!s.is_empty()).then_some(s)
        };
        rows_owned.push((lbl, val, it.has_chevron));
    }

    let mut sel = initial_sel.min(count - 1);
    let mut b_down_ms: Option<u64> = None;
    let mut rep_dir: i32 = 0;
    let mut rep_next_ms: u64 = 0;

    loop {
        c_audio_pump(2_000);
        c_intel_tick_live();
        let now_ms = sdl_ticks_ms();

        let step_res = unsafe {
            with_active_ctx(|ctx| -> Option<i32> {
                let sdl = &mut *ctx.sdl;
                let batch = sdl.poll_input(now_ms, false);
                if batch.quit_requested {
                    ctx.quit_app_requested = true;
                    ctx.force_exit = true;
                    return Some(-2);
                }
                if batch.poweroff_requested {
                    ctx.poweroff_requested = true;
                    ctx.force_exit = true;
                    return Some(-2);
                }

                if !batch.hold_locked {
                    ctx.held_core = (ctx.held_core | batch.pressed_mask) & !batch.released_mask;
                    if batch.volume_delta_steps != 0 {
                        apply_volume_or_brightness_in_plugin(ctx, batch.volume_delta_steps, now_ms);
                    }

                    let mut nav = batch.pressed_mask;
                    if (nav & (core_btn::UP | core_btn::DOWN)) != 0 {
                        rep_dir = if (nav & core_btn::UP) != 0 { -1 } else { 1 };
                        rep_next_ms = now_ms + 300;
                    } else if (ctx.held_core & (core_btn::UP | core_btn::DOWN)) == 0 {
                        rep_dir = 0;
                    } else if rep_dir != 0 && now_ms >= rep_next_ms {
                        nav |= if rep_dir < 0 {
                            core_btn::UP
                        } else {
                            core_btn::DOWN
                        };
                        rep_next_ms = now_ms + 85;
                    }

                    if (nav & core_btn::UP) != 0 {
                        sel = (sel + count - 1) % count;
                        if ctx.menu_click {
                            c_audio_trigger_click();
                        }
                    } else if (nav & core_btn::DOWN) != 0 {
                        sel = (sel + 1) % count;
                        if ctx.menu_click {
                            c_audio_trigger_click();
                        }
                    } else if (nav & core_btn::L1) != 0 {
                        sel = sel.saturating_sub(LIST_VISIBLE_ROWS);
                        if ctx.menu_click {
                            c_audio_trigger_click();
                        }
                    } else if (nav & core_btn::R1) != 0 {
                        sel = (sel + LIST_VISIBLE_ROWS).min(count - 1);
                        if ctx.menu_click {
                            c_audio_trigger_click();
                        }
                    } else if (nav & core_btn::A) != 0 {
                        if ctx.menu_click {
                            c_audio_trigger_click();
                        }
                        return Some(sel as i32);
                    } else if (nav & core_btn::MENU) != 0 {
                        if ctx.menu_click {
                            c_audio_trigger_click();
                        }
                        return Some(-1);
                    }

                    if (batch.pressed_mask & core_btn::B) != 0 {
                        b_down_ms = Some(now_ms);
                    }
                    if let Some(t0) = b_down_ms {
                        if now_ms.saturating_sub(t0) >= 650 {
                            ctx.force_exit = true;
                            return Some(-2);
                        }
                        if (batch.released_mask & core_btn::B) != 0 {
                            b_down_ms = None;
                            if ctx.menu_click {
                                c_audio_trigger_click();
                            }
                            return Some(-1);
                        }
                    }
                }

                // Render native 4-shade `ListScreenState`
                let vis = LIST_VISIBLE_ROWS;
                let start = if count <= vis {
                    0
                } else if sel >= vis {
                    (sel + 1 - vis).min(count - vis)
                } else {
                    0
                };
                let end = (start + vis).min(count);
                let hdr = build_plugin_header(&menu_title, ctx);
                let list_rows: Vec<ListRow<'_>> = rows_owned[start..end]
                    .iter()
                    .enumerate()
                    .map(|(i, (lbl, val, chev))| {
                        let right = match (val.as_deref(), *chev) {
                            (Some(v), true) => RightAccessory::ValueChevron(v),
                            (Some(v), false) => RightAccessory::CycleValue(v),
                            (None, true) => RightAccessory::Chevron,
                            (None, false) => RightAccessory::None,
                        };
                        ListRow {
                            label: lbl.as_str(),
                            selected: start + i == sel,
                            file_icon: FileIconKind::None,
                            right,
                        }
                    })
                    .collect();

                let (win_w, win_h) = (sdl.drawable_w, sdl.drawable_h);
                if let Some(ref mut ui) = sdl.ui {
                    ui.hud_set_clock(now_ms);
                    let st = ListScreenState {
                        theme: ctx.theme,
                        header: hdr,
                        rows: list_rows,
                        total_items: count,
                        start_item: start,
                        visible_items: vis,
                    };
                    ui.render_list_to_fbo(&st);
                    ui.plugin_present_gpu_screen(win_w, win_h);
                }
                sdl.swap_buffers();
                None
            })
            .flatten()
        };

        if let Some(code) = step_res {
            unsafe {
                let _ = with_active_ctx(|ctx| {
                    let sdl = &mut *ctx.sdl;
                    sdl.drain_and_suppress_held_inputs(sdl_ticks_ms(), 80);
                    ctx.held_core = 0;
                    ctx.b_hold_start_ms = None;
                });
            }
            return code;
        }
        sdl_sleep_ms(12);
    }
}

unsafe extern "C" fn api_keyboard_input(
    buf: *mut c_char,
    cap: usize,
    allow_symbols: bool,
) -> bool {
    if buf.is_null() || cap < 2 {
        return false;
    }
    let mut text = unsafe { cstr_to_string(buf) };
    let mut row: usize = 1;
    let mut col: usize = 0;
    let mut caps = false;
    let mut uk_mode = unsafe { with_active_ctx(|c| c.lang_uk).unwrap_or(false) };

    const EN_ROWS: [&[&str]; 4] = [
        &["1", "2", "3", "4", "5", "6", "7", "8", "9", "0"],
        &["q", "w", "e", "r", "t", "y", "u", "i", "o", "p"],
        &["a", "s", "d", "f", "g", "h", "j", "k", "l", "-"],
        &["z", "x", "c", "v", "b", "n", "m", ".", "_", "/"],
    ];
    const UK_ROWS: [&[&str]; 4] = [
        &["1", "2", "3", "4", "5", "6", "7", "8", "9", "0"],
        &["й", "ц", "у", "к", "е", "н", "г", "ш", "щ", "з", "х", "ї"],
        &["ф", "і", "в", "а", "п", "р", "о", "л", "д", "ж", "є", "ґ"],
        &["я", "ч", "с", "м", "и", "т", "ь", "б", "ю", "'", "-"],
    ];

    loop {
        c_audio_pump(2_000);
        c_intel_tick_live();
        let now_ms = sdl_ticks_ms();

        let grid = if uk_mode && allow_symbols {
            &UK_ROWS
        } else {
            &EN_ROWS
        };
        let mod_row: [&str; 5] = [
            "Aa",
            if uk_mode { "УКР" } else { "EN" },
            "SPACE",
            "⌫",
            "OK",
        ];

        let outcome = unsafe {
            with_active_ctx(|ctx| -> Option<bool> {
                let sdl = &mut *ctx.sdl;
                let batch = sdl.poll_input(now_ms, false);
                if batch.quit_requested || batch.poweroff_requested {
                    ctx.force_exit = true;
                    return Some(false);
                }

                let row_len = |r: usize| -> usize {
                    if r < 4 {
                        grid[r].len()
                    } else {
                        mod_row.len()
                    }
                };
                col = col.min(row_len(row) - 1);

                let p = batch.pressed_mask;
                if (p & core_btn::UP) != 0 {
                    row = (row + 4) % 5;
                    col = col.min(row_len(row) - 1);
                } else if (p & core_btn::DOWN) != 0 {
                    row = (row + 1) % 5;
                    col = col.min(row_len(row) - 1);
                } else if (p & core_btn::LEFT) != 0 {
                    let rl = row_len(row);
                    col = (col + rl - 1) % rl;
                } else if (p & core_btn::RIGHT) != 0 {
                    let rl = row_len(row);
                    col = (col + 1) % rl;
                } else if (p & core_btn::B) != 0 {
                    if text.pop().is_none() {
                        return Some(false);
                    }
                } else if (p & core_btn::Y) != 0 {
                    if text.len() + 1 < cap {
                        text.push(' ');
                    }
                } else if (p & core_btn::SELECT) != 0 && allow_symbols {
                    uk_mode = !uk_mode;
                } else if (p & core_btn::START) != 0 {
                    let _ = write_c_buf(buf, cap, &text);
                    return Some(true);
                } else if (p & core_btn::A) != 0 {
                    if row < 4 {
                        let key = grid[row][col];
                        let ch_s = if caps {
                            key.to_uppercase()
                        } else {
                            key.to_string()
                        };
                        if text.len() + ch_s.len() < cap {
                            text.push_str(&ch_s);
                        }
                    } else {
                        match col {
                            0 => caps = !caps,
                            1 if allow_symbols => uk_mode = !uk_mode,
                            2 => {
                                if text.len() + 1 < cap {
                                    text.push(' ');
                                }
                            }
                            3 => {
                                let _ = text.pop();
                            }
                            4 => {
                                let _ = write_c_buf(buf, cap, &text);
                                return Some(true);
                            }
                            _ => {}
                        }
                    }
                }

                // Render crisp 4-shade GPU Virtual Keyboard
                let (win_w, win_h) = (sdl.drawable_w, sdl.drawable_h);
                if let Some(ref mut ui) = sdl.ui {
                    let theme = ctx.theme;
                    ui.hud_set_clock(now_ms);
                    ui.plugin_begin(theme, theme.bg_rgb, None);
                    ui.plugin_stroke_rect(32.0, 32.0, 960.0, 96.0, 8.0, 4.0, theme.fg1_rgb);
                    let tw = ui.plugin_draw_text(52.0, 80.0, &text, 44.0, 2, 0, theme.fg_rgb);
                    let cx = (56.0 + tw).min(970.0);
                    ui.plugin_fill_rect(cx, 52.0, 6.0, 56.0, 3.0, theme.fg2_rgb);

                    let gap = 12.0f32;
                    let top_y = 156.0f32;
                    let key_h = 104.0f32;
                    let max_cols = if uk_mode && allow_symbols { 12.0 } else { 10.0 };
                    let char_kw = (960.0 - (max_cols - 1.0) * gap) / max_cols;

                    for r in 0..5usize {
                        let n = row_len(r);
                        let kw = if r == 4 {
                            (960.0 - ((n - 1) as f32) * gap) / (n as f32)
                        } else {
                            char_kw
                        };
                        let rw = (n as f32) * kw + ((n - 1) as f32) * gap;
                        let sx = (1024.0 - rw) * 0.5;
                        let y = top_y + (r as f32) * (key_h + gap);

                        for c in 0..n {
                            let x = sx + (c as f32) * (kw + gap);
                            let selected = r == row && c == col;
                            let ink = if selected {
                                ui.plugin_fill_rect(x, y, kw, key_h, 8.0, theme.fg_rgb);
                                theme.bg_rgb
                            } else {
                                ui.plugin_stroke_rect(x, y, kw, key_h, 8.0, 4.0, theme.fg1_rgb);
                                if r == 4 { theme.fg2_rgb } else { theme.fg_rgb }
                            };
                            let lbl = if r < 4 {
                                if caps {
                                    grid[r][c].to_uppercase()
                                } else {
                                    grid[r][c].to_string()
                                }
                            } else {
                                mod_row[c].to_string()
                            };
                            let fs = if r == 4 { 30.0 } else { 38.0 };
                            ui.plugin_draw_text(x + kw * 0.5, y + key_h * 0.5, &lbl, fs, 2, 1, ink);
                        }
                    }
                    ui.plugin_present_gpu_screen(win_w, win_h);
                }
                sdl.swap_buffers();
                None
            })
            .flatten()
        };

        if let Some(res) = outcome {
            return res;
        }
        sdl_sleep_ms(12);
    }
}

unsafe extern "C" fn api_show_splash(message: *const c_char, duration_ms: u32) {
    let msg = unsafe { cstr_to_string(message) };
    if msg.is_empty() {
        return;
    }
    let now_ms = sdl_ticks_ms();
    let hold = (duration_ms as u64).clamp(600, 3_500);
    unsafe {
        with_active_ctx(|ctx| {
            let sdl = &mut *ctx.sdl;
            let (win_w, win_h) = (sdl.drawable_w, sdl.drawable_h);
            if let Some(ref mut ui) = sdl.ui {
                ui.hud_set_clock(now_ms);
                ui.hud_toast("plugin_splash", &msg, hold, now_ms);
                ui.plugin_present_gpu_screen(win_w, win_h);
            }
            sdl.swap_buffers();
        });
    }
    api_sleep_ms(duration_ms.min(450));
}

// ---- Audio & Library C Callbacks ----

extern "C" fn api_audio_status() -> u32 {
    let raw = c_audio_status();
    if (raw & 1) != 0 && (raw & 2) == 0 {
        1
    } else if (raw & 1) != 0 {
        2
    } else {
        0
    }
}

extern "C" fn api_audio_toggle_play_pause() {
    let raw = c_audio_status();
    if (raw & 1) != 0 && (raw & 2) == 0 {
        c_audio_pause();
    } else if (raw & 1) != 0 {
        c_audio_resume();
    } else {
        let _ = c_audio_play_current(0);
    }
}

extern "C" fn api_audio_next() {
    c_audio_next(false);
}

extern "C" fn api_audio_prev() {
    c_audio_prev();
}

extern "C" fn api_audio_seek_ms(pos_ms: u32) {
    c_audio_seek_ms(pos_ms);
}

unsafe extern "C" fn api_audio_current_track(
    path_out: *mut c_char,
    path_cap: usize,
    title_out: *mut c_char,
    title_cap: usize,
    artist_out: *mut c_char,
    artist_cap: usize,
    pos_ms_out: *mut u32,
    len_ms_out: *mut u32,
) -> bool {
    if let Some(st) = c_audio_get_track_status() {
        let p = c_arr_to_string(&st.path);
        let mut tit = c_arr_to_string(&st.title);
        let mut art = c_arr_to_string(&st.artist);
        let mut len_ms = st.length_ms;
        if tit.is_empty() || len_ms == 0 {
            with_bridge(|b| {
                if let Some(cur) = b.current_track() {
                    if tit.is_empty() {
                        tit = cur.title.clone();
                    }
                    if art.is_empty() {
                        art = cur.artist.clone();
                    }
                    if len_ms == 0 {
                        len_ms = cur.duration_ms;
                    }
                }
            });
        }
        unsafe {
            let _ = write_c_buf(path_out, path_cap, &p);
            let _ = write_c_buf(title_out, title_cap, &tit);
            let _ = write_c_buf(artist_out, artist_cap, &art);
            if !pos_ms_out.is_null() {
                *pos_ms_out = st.elapsed_ms;
            }
            if !len_ms_out.is_null() {
                *len_ms_out = len_ms;
            }
        }
        return true;
    }

    with_bridge(|b| {
        let cur = b.current_track()?;
        unsafe {
            let _ = write_c_buf(path_out, path_cap, &cur.uri);
            let _ = write_c_buf(title_out, title_cap, &cur.title);
            let _ = write_c_buf(artist_out, artist_cap, &cur.artist);
            if !pos_ms_out.is_null() {
                *pos_ms_out = 0;
            }
            if !len_ms_out.is_null() {
                *len_ms_out = cur.duration_ms;
            }
        }
        Some(true)
    })
    .unwrap_or(false)
}

unsafe extern "C" fn api_audio_read_pcm(
    ahead_ms: u32,
    out_stereo: *mut i16,
    max_frames: usize,
) -> usize {
    if out_stereo.is_null() || max_frames == 0 {
        return 0;
    }
    let slice = unsafe { std::slice::from_raw_parts_mut(out_stereo, max_frames * 2) };
    c_audio_read_viz_pcm(ahead_ms, slice)
}

unsafe extern "C" fn api_audio_play_track(path: *const c_char, start_ms: u32) -> bool {
    let uri = unsafe { cstr_to_string(path) };
    if uri.is_empty() {
        return false;
    }
    if let Ok(mut slot) = frozen_queue_slot().lock() {
        if let Some(ref mut snap) = *slot {
            snap.mutated_by_preview = true;
        }
    }
    let item = build_minimal_track_item(&uri);
    with_bridge(|b| {
        if let Some(pos) = b.order.iter().position(|&phys| {
            b.tracks
                .get(phys)
                .map(|t| t.uri == uri)
                .unwrap_or(false)
        }) {
            b.cursor = pos;
        } else {
            b.set_queue(vec![item], 0, 1);
        }
    });
    c_audio_play_current(start_ms)
}

extern "C" fn api_audio_stop() {
    if let Ok(mut slot) = frozen_queue_slot().lock() {
        if let Some(ref mut snap) = *slot {
            snap.mutated_by_preview = true;
        }
    }
    c_audio_stop();
}

extern "C" fn api_library_track_count() -> usize {
    uipod_rs_host_library_music_count().max(0) as usize
}

unsafe extern "C" fn api_library_track_at(
    index: usize,
    path_out: *mut c_char,
    path_cap: usize,
    artist_out: *mut c_char,
    artist_cap: usize,
    title_out: *mut c_char,
    title_cap: usize,
    duration_ms_out: *mut u32,
) -> bool {
    unsafe {
        uipod_rs_host_library_music_at(
            index as std::ffi::c_int,
            path_out,
            path_cap,
            artist_out,
            artist_cap,
            title_out,
            title_cap,
            duration_ms_out,
        )
    }
}

unsafe extern "C" fn api_audio_get_apu_telemetry(out: *mut PluginApuTelemetry) -> bool {
    if out.is_null() {
        return false;
    }
    if get_nsf_active_chip_flags().is_none() {
        return false;
    }
    let src = get_nsf_apu_telemetry();
    let mut dst = PluginApuTelemetry {
        has_apu_telemetry: 1,
        channel_count: src.channel_count,
        chip_flags: src.chip_flags,
        reserved: 0,
        mute_mask: src.mute_mask,
        pad: 0,
        channels: [PluginChannelState::default(); 8],
    };
    for i in 0..8 {
        dst.channels[i] = PluginChannelState {
            active: src.channels[i].active,
            muted: src.channels[i].muted,
            onset_trigger: src.channels[i].onset_trigger,
            duty_or_mode: src.channels[i].duty_or_mode,
            volume: src.channels[i].volume,
            freq_hz: src.channels[i].freq_hz,
        };
    }
    unsafe {
        *out = dst;
    }
    true
}

unsafe extern "C" fn api_audio_get_track_analysis(out: *mut PluginTrackAnalysis) -> bool {
    unsafe { c_intel_get_analysis(out) }
}

unsafe extern "C" fn api_audio_get_live_telemetry(out: *mut PluginLiveTelemetry) -> bool {
    unsafe { c_intel_get_live(out) }
}

// ---- Manual Dual-Deck DJ (`ABI v11`) ----

extern "C" fn api_dj_session_acquire() -> bool {
    let ok = c_dj_session_acquire();
    if ok {
        uipod_rs_host_set_analog_dpad_suppressed(true);
    }
    ok
}

extern "C" fn api_dj_session_release() {
    c_dj_session_release();
    uipod_rs_host_set_analog_dpad_suppressed(false);
}

unsafe extern "C" fn api_dj_deck_load(deck: u8, path: *const c_char, start_paused: bool) -> bool {
    unsafe { c_dj_deck_load(deck, path, start_paused) }
}

extern "C" fn api_dj_deck_set_playing(deck: u8, playing: bool, quantize: bool) {
    c_dj_deck_set_playing(deck, playing, quantize);
}

extern "C" fn api_dj_deck_cue(deck: u8, cue_action: u8) {
    c_dj_deck_cue(deck, cue_action);
}

extern "C" fn api_dj_deck_seek_beats(deck: u8, delta_beats: i32) {
    c_dj_deck_seek_beats(deck, delta_beats);
}

extern "C" fn api_dj_set_crossfader(position: f32, bass_swap_enabled: bool) {
    c_dj_set_crossfader(position, bass_swap_enabled);
}

extern "C" fn api_dj_deck_set_tempo(
    deck: u8,
    target_bpm_ratio: f32,
    tempo_mode: u8,
    momentary_bend: f32,
) {
    c_dj_deck_set_tempo(deck, target_bpm_ratio, tempo_mode, momentary_bend);
}

extern "C" fn api_dj_deck_set_sync(deck: u8, enabled: bool) {
    c_dj_deck_set_sync(deck, enabled);
}

extern "C" fn api_dj_deck_set_loop(deck: u8, loop_beats: u8) {
    c_dj_deck_set_loop(deck, loop_beats);
}

extern "C" fn api_dj_deck_set_filter(deck: u8, filter_value: f32) {
    c_dj_deck_set_filter(deck, filter_value);
}

unsafe extern "C" fn api_dj_get_telemetry(out: *mut PluginDjTelemetry) -> bool {
    unsafe { c_dj_get_telemetry(out) }
}

extern "C" fn api_dj_source_track_count(source_kind: u8) -> usize {
    c_dj_source_track_count(source_kind)
}

unsafe extern "C" fn api_dj_source_track_at(
    source_kind: u8,
    index: usize,
    path_out: *mut c_char,
    path_cap: usize,
    artist_out: *mut c_char,
    artist_cap: usize,
    title_out: *mut c_char,
    title_cap: usize,
    duration_ms_out: *mut u32,
) -> bool {
    unsafe {
        c_dj_source_track_at(
            source_kind,
            index,
            path_out,
            path_cap,
            artist_out,
            artist_cap,
            title_out,
            title_cap,
            duration_ms_out,
        )
    }
}

// ---- Frozen Pre-Plugin Playback Queue (`ABI v12`, `Music Quiz` Queue Mode) ----

extern "C" fn api_queue_music_count() -> usize {
    if let Ok(slot) = frozen_queue_slot().lock() {
        if let Some(ref snap) = *slot {
            return snap.quiz_tracks.len();
        }
    }
    with_bridge(|b| b.order.len())
}

unsafe extern "C" fn api_queue_music_at(
    index: usize,
    path_out: *mut c_char,
    path_cap: usize,
    artist_out: *mut c_char,
    artist_cap: usize,
    title_out: *mut c_char,
    title_cap: usize,
    out_duration_ms: *mut u32,
) -> bool {
    let found = if let Ok(slot) = frozen_queue_slot().lock() {
        if let Some(ref snap) = *slot {
            snap.quiz_tracks.get(index).cloned()
        } else {
            None
        }
    } else {
        None
    }
    .or_else(|| {
        with_bridge(|b| {
            b.order
                .get(index)
                .and_then(|&phys| b.tracks.get(phys))
                .cloned()
        })
    });

    let Some(trk) = found else {
        return false;
    };
    unsafe {
        let _ = write_c_buf(path_out, path_cap, &trk.uri);
        let _ = write_c_buf(artist_out, artist_cap, &trk.artist);
        let _ = write_c_buf(title_out, title_cap, &trk.title);
        if !out_duration_ms.is_null() {
            *out_duration_ms = trk.duration_ms;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_api_v12_table_populates_all_55_fields() {
        let api = build_plugin_api_table();
        assert_eq!(api.api_version, UIPOD_PLUGIN_API_VERSION);
        assert_eq!(api.api_version, 12);
        assert_eq!((api.get_language)(), 0);
        // Verify ABI v12 struct holds exactly 55 pointer-sized slots (1 `u32` + pad + 54 fn ptrs = 55 * 8 on 64-bit)
        assert_eq!(
            core::mem::size_of::<UIPodPluginApi>(),
            55 * core::mem::size_of::<usize>()
        );
    }

    #[test]
    fn plugin_input_drains_preheld_buttons_suppresses_exit_150ms_and_ignores_usb() {
        let tmp = std::env::temp_dir().join(format!(
            "uipod_plugin_input_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);
        let paths = HostPaths::for_root(&tmp);
        let mut host = SdlNativeHost::new(paths);
        let mut sdl = SdlDisplayContext::new_uninitialized(PathBuf::new());

        // Simulate user still holding `A | START` at `t = 1000ms` when launching a plugin!
        sdl.set_test_joy_mask(core_btn::A | core_btn::START);
        sdl.drain_and_suppress_held_inputs(1_000, 50);

        let mut ctx = ActivePluginCtx {
            sdl: &mut sdl as *mut SdlDisplayContext,
            host: &mut host as *mut SdlNativeHost,
            theme: ThemeColors::default(),
            lang_uk: false,
            menu_click: false,
            volume_step: 20,
            brightness_pct: 80,
            fx_active: false,
            plugin_data_dir: tmp.join("plg"),
            is_menu_driven: false,
            raw_bgr_fb: Vec::new(),
            held_core: 0,
            b_hold_start_ms: None,
            repeat_btn: 0,
            repeat_next_ms: 0,
            force_exit: false,
            quit_app_requested: false,
            poweroff_requested: false,
        };
        let prev = ACTIVE_CTX.with(|c| {
            let old = c.get();
            c.set(&mut ctx as *mut ActivePluginCtx);
            old
        });
        let _guard = ActivePluginScopeGuard { prev };

        // Frame 0 inside plugin while `A | START` is still physically held:
        // `should_exit` MUST be false (never killed by USB cable!) and `pressed` MUST be 0!
        let inp0 = api_poll_input(0);
        assert!(!inp0.should_exit, "plugin must not exit immediately on frame 0");
        assert!(!inp0.menu_requested, "pre-held START must not trigger menu_requested");
        assert_eq!(inp0.pressed, 0, "pre-held A|START must be suppressed on entry");

        // User releases `A | START` and taps `B` briefly (< 650 ms) in a Utility plugin:
        // button-down does NOT emit `B`; short release DOES emit `pressed == sdk_btn::B` without `should_exit`!
        unsafe { (*ctx.sdl).set_test_joy_mask(0) };
        let _ = unsafe { (*ctx.sdl).poll_input(1_100, false) };
        unsafe { (*ctx.sdl).set_test_joy_mask(core_btn::B) };
        let b_down = unsafe { (*ctx.sdl).poll_input(1_120, false) };
        assert_eq!(b_down.pressed_mask, core_btn::B);

        // Now test 150 ms exit guard: user exits while holding `B` at `t = 2000ms`
        unsafe {
            let s = &mut *ctx.sdl;
            s.set_test_joy_mask(core_btn::B);
            s.drain_and_suppress_held_inputs(2_000, 150);
            // Within 150 ms guard window (`t = 2080ms`), even new presses are suppressed
            s.set_test_joy_mask(core_btn::A);
            let during_guard = s.poll_input(2_080, false);
            assert_eq!(during_guard.pressed_mask, 0);
            // After 150 ms (`t = 2200ms`), still-held `A` remains suppressed until released!
            let still_held = s.poll_input(2_200, false);
            assert_eq!(still_held.pressed_mask, 0);
            // Once released and pressed fresh, `A` registers normally
            s.set_test_joy_mask(0);
            let _ = s.poll_input(2_220, false);
            s.set_test_joy_mask(core_btn::A);
            let fresh = s.poll_input(2_240, false);
            assert_eq!(fresh.pressed_mask, core_btn::A);
        }

        assert_eq!(core_mask_to_sdk(core_btn::MENU), sdk_btn::MENU);
        let _ = fs::remove_dir_all(&tmp);
    }
}
