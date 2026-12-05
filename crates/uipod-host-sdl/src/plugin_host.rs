//! Pure-Rust 55-Field (`ABI v12`) `UIPodPluginApi` Host Runtime.
//!
//! Executes `.uipod` / `libuipod_plugin_*.so` plugins synchronously on the main SDL/OpenGL
//! thread while preemptive `uipod_audio::AudioEngine` OS threads decode/render audio in the
//! background and `tick_live_intel` updates 60 Hz beat/spectrum telemetry.

use std::cell::Cell;
use std::ffi::{c_char, CStr};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use uipod_audio::seqlock::PlaybackStatus;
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

use crate::host::SdlNativeHost;
use crate::hw_bridge::{hw_cpu_hold_dynamic, hw_has_woke_flag, hw_is_panel_dark};
use crate::runtime_state::{
    active_engine, build_minimal_track_item, cstr_to_string, dj_deck_cue, dj_deck_load,
    dj_deck_seek_beats, dj_deck_set_filter, dj_deck_set_loop, dj_deck_set_playing,
    dj_deck_set_sync, dj_deck_set_tempo, dj_get_telemetry, dj_session_acquire, dj_session_release,
    dj_set_crossfader, dj_source_track_at, dj_source_track_count, enrich_track_item_in_place,
    ensure_intel_for_plugin, ensure_merged_view_lock_free, get_active_intel_analysis,
    get_live_intel_telemetry, is_analog_dpad_suppressed, is_remote_track_uri, library_music_at,
    library_music_count, set_analog_dpad_suppressed, sync_audible_track_for_plugin,
    take_sink_disconnected, tick_live_intel, with_runtime, write_c_buf,
};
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
    minimize_requested: bool,
    pending_panel_sleep: bool,
    sleep_accum_ms: u64,
    last_plugin_ticks_ms: u64,
    clamp_wake_dt: bool,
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
        dj_session_release();
        set_analog_dpad_suppressed(false);
        hw_cpu_hold_dynamic(false);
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
    quiz_tracks: Option<Vec<TrackItem>>,
    cursor: usize,
    repeat_mode: u8,
    shuffle: bool,
    queue_context: Option<String>,
    status: PlaybackStatus,
    elapsed_ms: u32,
    mutated_by_preview: bool,
}

impl PrePluginQueueSnapshot {
    fn ensure_quiz_tracks(&mut self) -> &[TrackItem] {
        if self.quiz_tracks.is_none() {
            let lib_coord = with_runtime(|rt| std::sync::Arc::clone(&rt.lib_coord));
            let lib_snap = lib_coord.snapshot();
            let merged = ensure_merged_view_lock_free();

            let mut quiz = Vec::with_capacity(self.ordered_tracks.len());
            for trk in &self.ordered_tracks {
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
                    if let Some(m) = merged.lookup_by_path(&trk.uri) {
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
                    } else {
                        enrich_track_item_in_place(&mut enriched);
                    }
                }
                if enriched.title.trim().is_empty() {
                    enriched.title = stem;
                }
                quiz.push(enriched);
            }
            self.quiz_tracks = Some(quiz);
        }
        self.quiz_tracks.as_deref().unwrap_or(&[])
    }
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
    let snap = host.audio_engine().audible_state();
    let status = snap.status;
    let elapsed_ms = if status != PlaybackStatus::Stopped {
        snap.audible_elapsed_ms
    } else {
        crate::storage::load_resume_queue(host.paths())
            .map(|r| r.elapsed_ms)
            .unwrap_or(0)
    };

    let (ordered_tracks, cursor, repeat_mode, shuffle, queue_context) = with_runtime(|rt| {
        let ordered: Vec<TrackItem> = rt
            .order
            .iter()
            .filter_map(|&phys| rt.tracks.get(phys).cloned())
            .collect();
        let cur = if ordered.is_empty() {
            0
        } else {
            rt.cursor.min(ordered.len() - 1)
        };
        (
            ordered,
            cur,
            rt.repeat_mode,
            rt.shuffle,
            rt.queue_context.clone(),
        )
    });

    PrePluginQueueSnapshot {
        ordered_tracks,
        quiz_tracks: None,
        cursor,
        repeat_mode,
        shuffle,
        queue_context,
        status,
        elapsed_ms,
        mutated_by_preview: false,
    }
}

fn restore_pre_plugin_queue_snapshot(host: &SdlNativeHost, snap: PrePluginQueueSnapshot) {
    if !snap.mutated_by_preview {
        return;
    }
    let eng = host.audio_engine();
    eng.stop();
    let q_tracks = with_runtime(|rt| {
        rt.repeat_mode = snap.repeat_mode;
        rt.shuffle = snap.shuffle;
        rt.set_ordered_queue(
            snap.ordered_tracks.clone(),
            snap.cursor,
            snap.queue_context.clone(),
        );
        rt.build_engine_queue_tracks()
    });
    eng.set_queue(q_tracks, snap.shuffle, snap.repeat_mode);
    if !snap.ordered_tracks.is_empty() && snap.status != PlaybackStatus::Stopped {
        let clamped_idx = snap.cursor.min(snap.ordered_tracks.len() - 1);
        eng.play_index(clamped_idx, snap.elapsed_ms);
        if snap.status == PlaybackStatus::Paused {
            eng.pause();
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

pub fn with_frozen_plugin_queue_session<R>(
    host: &SdlNativeHost,
    f: impl FnOnce(&UIPodPluginApi) -> R,
) -> R {
    with_frozen_plugin_queue_session_for_plugin(host, None, f)
}

pub fn with_frozen_plugin_queue_session_for_plugin<R>(
    host: &SdlNativeHost,
    plugin_id: Option<&str>,
    f: impl FnOnce(&UIPodPluginApi) -> R,
) -> R {
    let _ = sync_audible_track_for_plugin();
    if let Some(pid) = plugin_id {
        ensure_intel_for_plugin(pid);
    }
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
    pub minimize_requested: bool,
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

    let _ = sync_audible_track_for_plugin();
    if let Some(pid) = plugin_id {
        ensure_intel_for_plugin(pid);
    }
    hw_cpu_hold_dynamic(true);
    let init_ticks = sdl_ticks_ms();
    sdl.drain_and_suppress_held_inputs(init_ticks, 50);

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
        minimize_requested: false,
        pending_panel_sleep: false,
        sleep_accum_ms: 0,
        last_plugin_ticks_ms: init_ticks,
        clamp_wake_dt: false,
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

    if ctx.pending_panel_sleep {
        ctx.pending_panel_sleep = false;
        sdl.enter_power_sleep();
    }
    sdl.drain_and_suppress_held_inputs(sdl_ticks_ms(), 150);

    rc?;
    Ok(PluginModalOutcome {
        volume_step: ctx.volume_step,
        brightness_pct: ctx.brightness_pct,
        quit_requested: ctx.quit_app_requested,
        poweroff_requested: ctx.poweroff_requested,
        minimize_requested: ctx.minimize_requested,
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
        open_text_viewer: api_open_text_viewer,
    }
}

#[inline]
fn core_mask_to_sdk(mask: u32) -> u32 {
    if (mask & core_btn::MENU) != 0 {
        (mask & !core_btn::MENU) | sdk_btn::MENU
    } else {
        mask
    }
}

fn current_play_mode() -> PlayMode {
    match active_engine().map(|e| e.audible_state().status) {
        Some(PlaybackStatus::Playing) => PlayMode::Play,
        Some(PlaybackStatus::Paused) => PlayMode::Pause,
        _ => PlayMode::Stop,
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
    if !sdl.screen_blanked && (ctx.held_core & core_btn::SELECT) != 0 {
        let step = if delta > 0 { 5 } else { -5 };
        ctx.brightness_pct = (ctx.brightness_pct as i32 + step).clamp(10, 100) as u8;
        host.set_brightness_pct(ctx.brightness_pct);
        if sdl.can_render_gl() {
            if let Some(ref mut ui) = sdl.ui {
                let lbl = if ctx.lang_uk {
                    format!("Яскравість: {}%", ctx.brightness_pct)
                } else {
                    format!("Brightness: {}%", ctx.brightness_pct)
                };
                ui.hud_toast("brightness", &lbl, 1200, now_ms);
            }
        }
    } else {
        ctx.volume_step = (ctx.volume_step + delta).clamp(0, 40);
        let ddb = (((ctx.volume_step - 40) as f32 * 1.5).round() as i32) * 10;
        host.set_volume_ddb(ddb);
        if sdl.can_render_gl() {
            if let Some(ref mut ui) = sdl.ui {
                ui.hud_volume(ctx.volume_step as f32 / 40.0, now_ms);
            }
        }
    }
}

/// Parks the modal plugin loop while the display is blanked:
/// - **Zero** OpenGL / `SDL_GL_SwapWindow` calls (prevents `sunxi-drm` / Mali VSync deadlock).
/// - **Zero** plugin gameplay ticks (`plugin_tick` frozen; elapsed time subtracted from `api_get_ticks_ms`).
/// - Keeps `AudioEngine` background playback, headphone unplug auto-pause, inline remote, volume rocker,
///   `POWER` short-press wake, and `POWER >= 1.5s` safe poweroff fully responsive.
unsafe fn park_while_screen_blanked(ctx: &mut ActivePluginCtx) {
    let sleep_start = sdl_ticks_ms();
    ctx.held_core = 0;
    ctx.b_hold_start_ms = None;
    ctx.repeat_btn = 0;

    loop {
        let sdl = unsafe { &mut *ctx.sdl };
        if !sdl.screen_blanked || ctx.force_exit {
            break;
        }
        let now_raw = sdl_ticks_ms();
        let host = unsafe { &mut *ctx.host };
        host.set_jack_plugged(sdl.jack_plugged());
        host.tick_maintenance();
        if take_sink_disconnected() {
            host.set_playing(false);
        }

        let batch = sdl.poll_input(now_raw, true);
        if batch.quit_requested {
            ctx.quit_app_requested = true;
            ctx.force_exit = true;
            break;
        }
        if batch.poweroff_requested {
            ctx.poweroff_requested = true;
            ctx.force_exit = true;
            break;
        }
        if batch.jack_unplugged_pause {
            if let Some(eng) = active_engine() {
                eng.pause();
            }
        }
        dispatch_plugin_remote_media(&batch);
        if !batch.hold_locked && batch.volume_delta_steps != 0 {
            ctx.volume_step = (ctx.volume_step + batch.volume_delta_steps).clamp(0, 40);
            let ddb = (((ctx.volume_step - 40) as f32 * 1.5).round() as i32) * 10;
            host.set_volume_ddb(ddb);
        }

        if !sdl.screen_blanked {
            break;
        }
        sdl_sleep_ms(20);
    }

    let sdl = unsafe { &mut *ctx.sdl };
    if !sdl.screen_blanked && !ctx.force_exit {
        let mut wait_slices = 0u32;
        while hw_is_panel_dark() && !hw_has_woke_flag() && wait_slices < 15 {
            sdl_sleep_ms(4);
            wait_slices += 1;
        }
    }
    let woke_raw = sdl_ticks_ms();
    ctx.sleep_accum_ms = ctx
        .sleep_accum_ms
        .saturating_add(woke_raw.saturating_sub(sleep_start));
    ctx.clamp_wake_dt = true;
    sdl.suppress_currently_held(woke_raw, 80);
}

#[inline]
unsafe fn consume_pending_sleep_and_park_if_needed(ctx: &mut ActivePluginCtx) {
    let sdl = unsafe { &mut *ctx.sdl };
    if ctx.pending_panel_sleep {
        ctx.pending_panel_sleep = false;
        sdl.enter_power_sleep();
    }
    if sdl.screen_blanked && !ctx.force_exit {
        unsafe { park_while_screen_blanked(ctx) };
    }
}

// ============================================================================
// 54 `extern "C"` Implementations (`ABI v12`)
// ============================================================================

extern "C" fn api_get_ticks_ms() -> u64 {
    let raw = sdl_ticks_ms();
    unsafe {
        with_active_ctx(|ctx| {
            let mut adj = raw.saturating_sub(ctx.sleep_accum_ms);
            if ctx.clamp_wake_dt {
                ctx.clamp_wake_dt = false;
                let max_next = ctx.last_plugin_ticks_ms.saturating_add(16);
                if adj > max_next {
                    ctx.sleep_accum_ms = ctx.sleep_accum_ms.saturating_add(adj - max_next);
                    adj = max_next;
                }
            }
            if adj < ctx.last_plugin_ticks_ms {
                adj = ctx.last_plugin_ticks_ms;
            }
            ctx.last_plugin_ticks_ms = adj;
            adj
        })
        .unwrap_or(raw)
    }
}

extern "C" fn api_sleep_ms(ms: u32) {
    unsafe {
        let _ = with_active_ctx(|ctx| consume_pending_sleep_and_park_if_needed(ctx));
    }
    tick_live_intel(sdl_ticks_ms());
    let mut rem = ms;
    while rem > 0 {
        let step = rem.min(4);
        sdl_sleep_ms(step);
        rem -= step;
        tick_live_intel(sdl_ticks_ms());
    }
}

extern "C" fn api_get_language() -> u32 {
    unsafe { with_active_ctx(|ctx| u32::from(ctx.lang_uk)).unwrap_or(0) }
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
            consume_pending_sleep_and_park_if_needed(ctx);
            let sdl = &mut *ctx.sdl;
            if !sdl.can_render_gl() {
                return;
            }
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
            consume_pending_sleep_and_park_if_needed(ctx);
            let sdl = &mut *ctx.sdl;
            let (win_w, win_h) = (sdl.drawable_w, sdl.drawable_h);
            let m = LogicalMetrics::from_physical(win_w, win_h);
            dims = (m.screen_w, m.screen_h);
            if !sdl.can_render_gl() {
                return;
            }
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
            let sdl = &mut *ctx.sdl;
            if sdl.can_render_gl() {
                if let Some(ref mut ui) = sdl.ui {
                    ui.plugin_fill_rect(x, y, w, h, radius, rgb);
                }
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
            let sdl = &mut *ctx.sdl;
            if sdl.can_render_gl() {
                if let Some(ref mut ui) = sdl.ui {
                    ui.plugin_stroke_rect(x, y, w, h, radius, stroke_w, rgb);
                }
            }
        });
    }
}

extern "C" fn api_canvas_fill_circle(cx: f32, cy: f32, r: f32, rgb: u32) {
    unsafe {
        with_active_ctx(|ctx| {
            let sdl = &mut *ctx.sdl;
            if sdl.can_render_gl() {
                if let Some(ref mut ui) = sdl.ui {
                    ui.plugin_fill_circle(cx, cy, r, rgb);
                }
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
            let sdl = &mut *ctx.sdl;
            if sdl.can_render_gl() {
                if let Some(ref mut ui) = sdl.ui {
                    ui.plugin_draw_line(x0, y0, x1, y1, stroke_w, rgb);
                }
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
            let sdl = &mut *ctx.sdl;
            if !sdl.can_render_gl() {
                return 0.0;
            }
            sdl.ui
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
            let sdl = &mut *ctx.sdl;
            if sdl.can_render_gl() {
                if let Some(ref mut ui) = sdl.ui {
                    ui.plugin_draw_progress_bar(theme, x, y, w, h, progress);
                }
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
            let sdl = &mut *ctx.sdl;
            if sdl.can_render_gl() {
                if let Some(ref mut ui) = sdl.ui {
                    ui.plugin_draw_scrollbar(theme, x, y, w, h, total, start, visible);
                }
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
            let sdl = &mut *ctx.sdl;
            if sdl.can_render_gl() {
                if let Some(ref mut ui) = sdl.ui {
                    ui.plugin_draw_rgba_image(
                        tex_key, src_w, src_h, slice, dst_x, dst_y, dst_w, dst_h, radius,
                    );
                }
            }
        });
    }
}

extern "C" fn api_canvas_present() {
    unsafe {
        with_active_ctx(|ctx| {
            consume_pending_sleep_and_park_if_needed(ctx);
            let now_ms = sdl_ticks_ms();
            let sdl = &mut *ctx.sdl;
            if sdl.can_render_gl() {
                let (win_w, win_h) = (sdl.drawable_w, sdl.drawable_h);
                if let Some(ref mut ui) = sdl.ui {
                    ui.hud_set_clock(now_ms);
                    ui.plugin_present_gpu_screen(win_w, win_h);
                }
                sdl.swap_buffers();
            }
            tick_live_intel(now_ms);
        });
    }
}

extern "C" fn api_fb_ptr() -> *mut u8 {
    unsafe {
        with_active_ctx(|ctx| {
            consume_pending_sleep_and_park_if_needed(ctx);
            if ctx.raw_bgr_fb.len() < RAW_FB_BYTES {
                ctx.raw_bgr_fb.resize(RAW_FB_BYTES, 0);
            }
            ctx.raw_bgr_fb.as_mut_ptr()
        })
        .unwrap_or(core::ptr::null_mut())
    }
}

extern "C" fn api_fb_present() {
    unsafe {
        with_active_ctx(|ctx| {
            consume_pending_sleep_and_park_if_needed(ctx);
            let now_ms = sdl_ticks_ms();
            let sdl = &mut *ctx.sdl;
            if sdl.can_render_gl() && ctx.raw_bgr_fb.len() >= RAW_FB_BYTES {
                sdl.present_raw_bgr(&ctx.raw_bgr_fb);
                let (win_w, win_h) = (sdl.drawable_w, sdl.drawable_h);
                if let Some(ref mut ui) = sdl.ui {
                    ui.hud_set_clock(now_ms);
                    let _ = ui.render_volume_popup_over_screen(win_w, win_h, ctx.theme, now_ms);
                }
                sdl.swap_buffers();
            }
            tick_live_intel(now_ms);
        });
    }
}

extern "C" fn api_poll_input(timeout_ms: u32) -> PluginInput {
    let start_ms = sdl_ticks_ms();
    loop {
        unsafe {
            let _ = with_active_ctx(|ctx| consume_pending_sleep_and_park_if_needed(ctx));
        }
        let now_ms = sdl_ticks_ms();
        tick_live_intel(now_ms);

        let out = unsafe {
            with_active_ctx(|ctx| {
                let sdl = &mut *ctx.sdl;
                sdl.tick_backlight_timeout(now_ms, 0, true);
                let batch = sdl.poll_input_ex(now_ms, is_analog_dpad_suppressed(), true);

                if batch.quit_requested {
                    ctx.quit_app_requested = true;
                    ctx.force_exit = true;
                }
                if batch.poweroff_requested {
                    ctx.poweroff_requested = true;
                    ctx.force_exit = true;
                }
                if batch.minimize_requested {
                    ctx.minimize_requested = true;
                    ctx.force_exit = true;
                }
                if batch.jack_unplugged_pause {
                    if let Some(eng) = active_engine() {
                        eng.pause();
                    }
                }
                dispatch_plugin_remote_media(&batch);

                // Short-press `POWER` inside an active plugin:
                // Dispatch 1 synchronous pre-sleep tick carrying `UIPOD_INPUT_SUSPEND_MENU` so the
                // plugin atomically flushes state to disk AND idempotently opens its context menu
                // BEFORE `consume_pending_sleep_and_park_if_needed` blanks the display!
                if batch.power_sleep_requested && !ctx.force_exit {
                    ctx.pending_panel_sleep = true;
                    ctx.held_core = 0;
                    ctx.b_hold_start_ms = None;
                    ctx.repeat_btn = 0;
                    return PluginInput {
                        pressed: uipod_plugin_sdk::UIPOD_INPUT_SUSPEND_MENU,
                        held: 0,
                        should_exit: false,
                        menu_requested: false,
                    };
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
                    (batch.released_mask & (core_btn::MENU | core_btn::START)) != 0
                        && (ctx.held_core & (core_btn::MENU | core_btn::START)) == 0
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

    let trigger_click_if = |on: bool| {
        if on {
            if let Some(eng) = active_engine() {
                eng.trigger_menu_click();
            }
        }
    };

    loop {
        unsafe {
            let _ = with_active_ctx(|ctx| consume_pending_sleep_and_park_if_needed(ctx));
        }
        let now_ms = sdl_ticks_ms();
        tick_live_intel(now_ms);

        let step_res = unsafe {
            with_active_ctx(|ctx| -> Option<i32> {
                if ctx.force_exit {
                    return Some(-2);
                }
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
                if batch.minimize_requested {
                    ctx.minimize_requested = true;
                    ctx.force_exit = true;
                    return Some(-2);
                }
                if batch.jack_unplugged_pause {
                    if let Some(eng) = active_engine() {
                        eng.pause();
                    }
                }
                dispatch_plugin_remote_media(&batch);
                if sdl.screen_blanked {
                    b_down_ms = None;
                    rep_dir = 0;
                    park_while_screen_blanked(ctx);
                    if ctx.force_exit {
                        return Some(-2);
                    }
                    return None;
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
                        trigger_click_if(ctx.menu_click);
                    } else if (nav & core_btn::DOWN) != 0 {
                        sel = (sel + 1) % count;
                        trigger_click_if(ctx.menu_click);
                    } else if (nav & core_btn::L1) != 0 {
                        sel = sel.saturating_sub(LIST_VISIBLE_ROWS);
                        trigger_click_if(ctx.menu_click);
                    } else if (nav & core_btn::R1) != 0 {
                        sel = (sel + LIST_VISIBLE_ROWS).min(count - 1);
                        trigger_click_if(ctx.menu_click);
                    } else if (nav & core_btn::A) != 0 {
                        trigger_click_if(ctx.menu_click);
                        return Some(sel as i32);
                    } else if (nav & core_btn::RIGHT) != 0 && rows_owned[sel].1.is_some() {
                        trigger_click_if(ctx.menu_click);
                        return Some(1000 + (sel as i32));
                    } else if (nav & core_btn::LEFT) != 0 && rows_owned[sel].1.is_some() {
                        trigger_click_if(ctx.menu_click);
                        return Some(-1000 - (sel as i32));
                    } else if (nav & (core_btn::MENU | core_btn::START)) != 0 {
                        trigger_click_if(ctx.menu_click);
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
                            trigger_click_if(ctx.menu_click);
                            return Some(-1);
                        }
                    }
                }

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

                if sdl.can_render_gl() {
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
                }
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
        unsafe {
            let _ = with_active_ctx(|ctx| consume_pending_sleep_and_park_if_needed(ctx));
        }
        let now_ms = sdl_ticks_ms();
        tick_live_intel(now_ms);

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
                if ctx.force_exit {
                    return Some(false);
                }
                let sdl = &mut *ctx.sdl;
                let batch = sdl.poll_input(now_ms, false);
                if batch.quit_requested {
                    ctx.quit_app_requested = true;
                    ctx.force_exit = true;
                    return Some(false);
                }
                if batch.poweroff_requested {
                    ctx.poweroff_requested = true;
                    ctx.force_exit = true;
                    return Some(false);
                }
                if batch.minimize_requested {
                    ctx.minimize_requested = true;
                    ctx.force_exit = true;
                    return Some(false);
                }
                if batch.jack_unplugged_pause {
                    if let Some(eng) = active_engine() {
                        eng.pause();
                    }
                }
                dispatch_plugin_remote_media(&batch);
                if sdl.screen_blanked {
                    park_while_screen_blanked(ctx);
                    if ctx.force_exit {
                        return Some(false);
                    }
                    return None;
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

                if sdl.can_render_gl() {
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
                                ui.plugin_draw_text(
                                    x + kw * 0.5,
                                    y + key_h * 0.5,
                                    &lbl,
                                    fs,
                                    2,
                                    1,
                                    ink,
                                );
                            }
                        }
                        ui.plugin_present_gpu_screen(win_w, win_h);
                    }
                    sdl.swap_buffers();
                }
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
    let hold = (duration_ms as u64).clamp(600, 3_500);
    unsafe {
        with_active_ctx(|ctx| {
            consume_pending_sleep_and_park_if_needed(ctx);
            let now_ms = sdl_ticks_ms();
            let sdl = &mut *ctx.sdl;
            if sdl.can_render_gl() {
                let (win_w, win_h) = (sdl.drawable_w, sdl.drawable_h);
                if let Some(ref mut ui) = sdl.ui {
                    ui.hud_set_clock(now_ms);
                    ui.hud_toast("plugin_splash", &msg, hold, now_ms);
                    ui.plugin_present_gpu_screen(win_w, win_h);
                }
                sdl.swap_buffers();
            }
        });
    }
    api_sleep_ms(duration_ms.min(450));
}

// ---- Audio & Library C Callbacks ----

extern "C" fn api_audio_status() -> u32 {
    match active_engine().map(|e| e.audible_state().status) {
        Some(PlaybackStatus::Playing) => 1,
        Some(PlaybackStatus::Paused) => 2,
        _ => 0,
    }
}

fn dispatch_plugin_remote_media(batch: &crate::sdl_sys::PolledInputBatch) {
    if batch.remote_pause {
        if let Some(eng) = active_engine() {
            if eng.audible_state().status == PlaybackStatus::Playing {
                eng.pause();
            }
        }
    } else if batch.remote_play {
        if let Some(eng) = active_engine() {
            match eng.audible_state().status {
                PlaybackStatus::Playing => {}
                PlaybackStatus::Paused => eng.resume(),
                PlaybackStatus::Stopped => api_audio_toggle_play_pause(),
            }
        }
    } else if batch.remote_play_pause {
        api_audio_toggle_play_pause();
    }
    if batch.remote_next {
        api_audio_next();
    }
    if batch.remote_prev {
        api_audio_prev();
    }
}

extern "C" fn api_audio_toggle_play_pause() {
    let Some(eng) = active_engine() else { return };
    match eng.audible_state().status {
        PlaybackStatus::Playing => eng.pause(),
        PlaybackStatus::Paused => eng.resume(),
        PlaybackStatus::Stopped => {
            let (q_tracks, shuf, rep, cur_ord) = with_runtime(|rt| {
                let ord = if rt.order.is_empty() {
                    None
                } else {
                    Some(rt.cursor.min(rt.order.len() - 1))
                };
                (rt.build_engine_queue_tracks(), rt.shuffle, rt.repeat_mode, ord)
            });
            if let Some(ord) = cur_ord {
                eng.set_queue(q_tracks, shuf, rep);
                eng.play_index(ord, 0);
            }
        }
    }
}

extern "C" fn api_audio_next() {
    let Some(eng) = active_engine() else { return };
    let _ = sync_audible_track_for_plugin();
    let next_ord = with_runtime(|rt| {
        let ord = rt.resolve_steps(1, true)?;
        rt.cursor = ord;
        Some(ord)
    });
    if let Some(ord) = next_ord {
        eng.play_index(ord, 0);
        let _ = sync_audible_track_for_plugin();
    } else {
        eng.stop();
        let _ = sync_audible_track_for_plugin();
    }
}

extern "C" fn api_audio_prev() {
    let Some(eng) = active_engine() else { return };
    let _ = sync_audible_track_for_plugin();
    let prev_ord = with_runtime(|rt| {
        if rt.order.is_empty() {
            None
        } else {
            let ord = rt.resolve_steps(-1, true).unwrap_or(0).min(rt.order.len() - 1);
            rt.cursor = ord;
            Some(ord)
        }
    });
    if let Some(ord) = prev_ord {
        eng.play_index(ord, 0);
        let _ = sync_audible_track_for_plugin();
    }
}

extern "C" fn api_audio_seek_ms(pos_ms: u32) {
    if let Some(eng) = active_engine() {
        eng.seek_ms(pos_ms);
    }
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
    let Some((trk, pos_ms, len_ms)) = sync_audible_track_for_plugin() else {
        return false;
    };
    unsafe {
        let _ = write_c_buf(path_out, path_cap, &trk.uri);
        let _ = write_c_buf(title_out, title_cap, &trk.title);
        let _ = write_c_buf(artist_out, artist_cap, &trk.artist);
        if !pos_ms_out.is_null() {
            *pos_ms_out = pos_ms;
        }
        if !len_ms_out.is_null() {
            *len_ms_out = len_ms;
        }
    }
    true
}

unsafe extern "C" fn api_audio_read_pcm(
    _ahead_ms: u32,
    out_stereo: *mut i16,
    max_frames: usize,
) -> usize {
    if out_stereo.is_null() || max_frames == 0 {
        return 0;
    }
    let Some(eng) = active_engine() else {
        return 0;
    };
    let slice = unsafe { std::slice::from_raw_parts_mut(out_stereo, max_frames * 2) };
    let (got, _) = eng.visualizer_tap().read_synced(slice, sdl_ticks_ms());
    got
}

unsafe extern "C" fn api_audio_play_track(path: *const c_char, start_ms: u32) -> bool {
    let uri = unsafe { cstr_to_string(path) };
    if uri.is_empty() {
        return false;
    }
    let Some(eng) = active_engine() else {
        return false;
    };
    if let Ok(mut slot) = frozen_queue_slot().lock() {
        if let Some(ref mut snap) = *slot {
            snap.mutated_by_preview = true;
        }
    }
    let item = build_minimal_track_item(&uri);
    let (q_tracks, shuf, rep, cur_ord) = with_runtime(|rt| {
        if let Some(pos) = rt.order.iter().position(|&phys| {
            rt.tracks
                .get(phys)
                .map(|t| t.uri == uri)
                .unwrap_or(false)
        }) {
            rt.cursor = pos;
        } else {
            rt.set_queue(vec![item], 0, 1);
        }
        (
            rt.build_engine_queue_tracks(),
            rt.shuffle,
            rt.repeat_mode,
            rt.cursor,
        )
    });
    eng.set_queue(q_tracks, shuf, rep);
    eng.play_index(cur_ord, start_ms);
    true
}

extern "C" fn api_audio_stop() {
    if let Ok(mut slot) = frozen_queue_slot().lock() {
        if let Some(ref mut snap) = *slot {
            snap.mutated_by_preview = true;
        }
    }
    if let Some(eng) = active_engine() {
        eng.stop();
    }
}

extern "C" fn api_library_track_count() -> usize {
    library_music_count()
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
        library_music_at(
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

unsafe extern "C" fn api_audio_get_apu_telemetry(out: *mut PluginApuTelemetry) -> bool {
    if out.is_null() || get_nsf_active_chip_flags().is_none() {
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
    unsafe { get_active_intel_analysis(out) }
}

unsafe extern "C" fn api_audio_get_live_telemetry(out: *mut PluginLiveTelemetry) -> bool {
    unsafe { get_live_intel_telemetry(out) }
}

// ---- Manual Dual-Deck DJ (`ABI v11+`) ----

extern "C" fn api_dj_session_acquire() -> bool {
    let ok = dj_session_acquire();
    if ok {
        set_analog_dpad_suppressed(true);
    }
    ok
}

extern "C" fn api_dj_session_release() {
    dj_session_release();
    set_analog_dpad_suppressed(false);
}

unsafe extern "C" fn api_dj_deck_load(deck: u8, path: *const c_char, start_paused: bool) -> bool {
    unsafe { dj_deck_load(deck, path, start_paused) }
}

extern "C" fn api_dj_deck_set_playing(deck: u8, playing: bool, quantize: bool) {
    dj_deck_set_playing(deck, playing, quantize);
}

extern "C" fn api_dj_deck_cue(deck: u8, cue_action: u8) {
    dj_deck_cue(deck, cue_action);
}

extern "C" fn api_dj_deck_seek_beats(deck: u8, delta_beats: i32) {
    dj_deck_seek_beats(deck, delta_beats);
}

extern "C" fn api_dj_set_crossfader(position: f32, bass_swap_enabled: bool) {
    dj_set_crossfader(position, bass_swap_enabled);
}

extern "C" fn api_dj_deck_set_tempo(
    deck: u8,
    target_bpm_ratio: f32,
    tempo_mode: u8,
    momentary_bend: f32,
) {
    dj_deck_set_tempo(deck, target_bpm_ratio, tempo_mode, momentary_bend);
}

extern "C" fn api_dj_deck_set_sync(deck: u8, enabled: bool) {
    dj_deck_set_sync(deck, enabled);
}

extern "C" fn api_dj_deck_set_loop(deck: u8, loop_beats: u8) {
    dj_deck_set_loop(deck, loop_beats);
}

extern "C" fn api_dj_deck_set_filter(deck: u8, filter_value: f32) {
    dj_deck_set_filter(deck, filter_value);
}

unsafe extern "C" fn api_dj_get_telemetry(out: *mut PluginDjTelemetry) -> bool {
    unsafe { dj_get_telemetry(out) }
}

extern "C" fn api_dj_source_track_count(source_kind: u8) -> usize {
    dj_source_track_count(source_kind)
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
        dj_source_track_at(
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
    if let Ok(mut slot) = frozen_queue_slot().lock() {
        if let Some(ref mut snap) = *slot {
            return snap.ensure_quiz_tracks().len();
        }
    }
    with_runtime(|rt| rt.order.len())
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
    let found = if let Ok(mut slot) = frozen_queue_slot().lock() {
        if let Some(ref mut snap) = *slot {
            snap.ensure_quiz_tracks().get(index).cloned()
        } else {
            None
        }
    } else {
        None
    }
    .or_else(|| {
        with_runtime(|rt| {
            rt.order
                .get(index)
                .and_then(|&phys| rt.tracks.get(phys))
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

struct HostBadgePainter<'a, 'b> {
    ctx: &'a uipod_plugin_sdk::HostContext<'b>,
}

impl uipod_ebook::KeyBadgeSurface for HostBadgePainter<'_, '_> {
    fn badge_fill_rect(&mut self, x: f32, y: f32, w: f32, h: f32, radius: f32, rgb: u32) {
        self.ctx.fill_rect(x, y, w, h, radius, rgb);
    }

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
        self.ctx.stroke_rect(x, y, w, h, radius, stroke_w, rgb);
    }

    fn badge_draw_line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, thickness: f32, rgb: u32) {
        self.ctx.draw_line(x0, y0, x1, y1, thickness, rgb);
    }

    fn badge_draw_centered_bold_label(
        &mut self,
        cx: f32,
        cy: f32,
        label: &str,
        font_size: f32,
        rgb: u32,
    ) {
        self.ctx.draw_text(
            cx,
            cy,
            label,
            font_size,
            uipod_plugin_sdk::FontWeight::Bold,
            uipod_plugin_sdk::TextAlign::Center,
            rgb,
        );
    }
}

fn draw_host_help_line(
    ctx: &uipod_plugin_sdk::HostContext<'_>,
    t: PluginTheme,
    col_x: f32,
    col_w: f32,
    top_y: f32,
    item_h: f32,
    kind: &uipod_ebook::VisualItemKind,
) {
    use uipod_ebook::{draw_inline_key_badge, InlineStyle, VisualItemKind, READER_SPEC};
    use uipod_plugin_sdk::TextAlign;

    if let VisualItemKind::TextLine {
        segments,
        is_quote,
        is_code,
        ..
    } = kind
    {
        if *is_code {
            ctx.fill_rect(
                col_x - READER_SPEC.code_pad_x,
                top_y + 1.0,
                col_w + READER_SPEC.code_pad_x * 2.0,
                (item_h - 2.0).max(4.0),
                4.0,
                t.fg1,
            );
        }
        if *is_quote {
            ctx.fill_rect(
                col_x + 4.0,
                top_y,
                READER_SPEC.quote_bar_w,
                item_h,
                2.0,
                t.fg2,
            );
        }
        let cy = top_y + item_h * 0.5;
        for seg in segments {
            let sx = col_x + seg.x_rel;
            if let Some(badge) = seg.key_badge {
                let mut painter = HostBadgePainter { ctx };
                draw_inline_key_badge(
                    &mut painter,
                    badge,
                    sx,
                    cy,
                    seg.font_size,
                    item_h,
                    t.fg1,
                    t.fg,
                );
            } else {
                if seg.style == InlineStyle::Code && !*is_code {
                    let bh = (seg.font_size + 6.0).min(item_h - 2.0);
                    ctx.fill_rect(sx - 2.0, cy - bh * 0.5, seg.width + 4.0, bh, 4.0, t.fg1);
                }
                let color = match seg.style {
                    InlineStyle::Italic if !*is_code => t.fg2,
                    _ if *is_quote => t.fg2,
                    _ => t.fg,
                };
                ctx.draw_text_styled(
                    sx,
                    cy,
                    &seg.text,
                    seg.font_size,
                    seg.weight,
                    TextAlign::Left,
                    color,
                );
            }
        }
    }
}

fn draw_host_help_progress_strip(
    ctx: &uipod_plugin_sdk::HostContext<'_>,
    metrics: &mut uipod_ebook::FontMetricsTable,
    t: PluginTheme,
    sw: f32,
    sh: f32,
    progress: f32,
    readout: &str,
) {
    use uipod_ebook::READER_SPEC;
    use uipod_plugin_sdk::{FontWeight, TextAlign};

    let strip_y = sh - READER_SPEC.bottom_strip_h;
    ctx.fill_rect(0.0, strip_y, sw, READER_SPEC.bottom_strip_h, 0.0, t.bg);

    let fsz = READER_SPEC.progress_label_font;
    let lbl_w = metrics.measure_text(readout, fsz, 2);
    let right_x = sw - READER_SPEC.screen_margin_x;
    let bar_x = READER_SPEC.screen_margin_x;
    let bar_w = (right_x - lbl_w - READER_SPEC.progress_label_gap - bar_x).max(80.0);
    let bar_h = READER_SPEC.progress_bar_h;
    let center_y = strip_y + READER_SPEC.bottom_strip_h * 0.5;
    let bar_y = (center_y - bar_h * 0.5).round();
    let r = READER_SPEC.progress_bar_radius;

    ctx.fill_rect(bar_x, bar_y, bar_w, bar_h, r, t.bg);
    ctx.stroke_rect(
        bar_x,
        bar_y,
        bar_w,
        bar_h,
        r,
        READER_SPEC.progress_bar_stroke,
        t.fg2,
    );

    let inset = READER_SPEC.progress_bar_inset;
    let inner_max_w = (bar_w - inset * 2.0).max(0.0);
    let fill_w = (inner_max_w * progress.clamp(0.0, 1.0)).round();
    if fill_w >= 2.0 {
        let inner_h = (bar_h - inset * 2.0).max(2.0);
        let inner_r = (inner_h * 0.5).min(fill_w * 0.5);
        ctx.fill_rect(bar_x + inset, bar_y + inset, fill_w, inner_h, inner_r, t.fg);
    }

    ctx.draw_text(
        right_x,
        center_y,
        readout,
        fsz,
        FontWeight::SemiBold,
        TextAlign::Right,
        t.fg2,
    );
}

fn open_in_memory_reader_options(
    ctx: &uipod_plugin_sdk::HostContext<'_>,
    session: &mut uipod_ebook::BookSession,
    prefs: &mut uipod_ebook::ReaderPrefs,
    sw: f32,
    sh: f32,
) -> bool {
    use uipod_ebook::{
        ProgressDisplay, ReaderFont, ReadingMode, READER_FONT_SIZES, READER_LINE_SPACINGS,
    };
    use uipod_plugin_sdk::{MenuDirOutcome, MenuItem};

    let mut sel = 0usize;
    loop {
        let mode_lbl = match prefs.mode {
            ReadingMode::Paginated => ctx.tr("Pages (↔)", "Сторінки (↔)"),
            ReadingMode::Scroll => ctx.tr("Scroll (↕)", "Прокрутка (↕)"),
        };
        let font_lbl = match prefs.font {
            ReaderFont::Sans => ctx.tr("Geologica (Sans)", "Geologica (Без засічок)"),
            ReaderFont::Serif => ctx.tr("Noto Serif", "Noto Serif (Із засічками)"),
        };
        let sz_lbl = match prefs.size_idx {
            0 => ctx.tr("Small", "Малий"),
            1 => ctx.tr("Medium", "Середній"),
            2 => ctx.tr("Large", "Великий"),
            _ => ctx.tr("Extra Large", "Дуже великий"),
        };
        let sp_lbl = match prefs.spacing_idx {
            0 => ctx.tr("Compact", "Щільний"),
            1 => ctx.tr("Normal", "Звичайний"),
            _ => ctx.tr("Relaxed", "Широкий"),
        };
        let prog_lbl = match prefs.progress_display {
            ProgressDisplay::Percent => ctx.tr("Percent", "Відсотки"),
            ProgressDisplay::Pages => ctx.tr("Pages", "Сторінки"),
        };
        let items = [
            MenuItem::option(ctx.tr("Reading Mode", "Режим читання"), mode_lbl),
            MenuItem::option(ctx.tr("Font", "Шрифт"), font_lbl),
            MenuItem::option(ctx.tr("Font Size", "Розмір шрифту"), sz_lbl),
            MenuItem::option(ctx.tr("Line Spacing", "Міжрядковий інтервал"), sp_lbl),
            MenuItem::option(ctx.tr("Progress Label", "Індикатор прогресу"), prog_lbl),
            MenuItem::action(ctx.tr("Go to Beginning", "На початок")),
            MenuItem::action(ctx.tr("Go to End", "У кінець")),
            MenuItem::action(ctx.tr("Close Help", "Закрити довідку")),
        ];
        match ctx.show_menu_dir(ctx.tr("Reader Options", "Опції читалки"), &items, sel) {
            MenuDirOutcome::Cancelled => return false,
            MenuDirOutcome::ForceExit => return true,
            MenuDirOutcome::Activated { index, dir } => {
                sel = index;
                match index {
                    0 => {
                        session.view.refresh_anchor_from_mode(prefs.mode);
                        let spot = session.view.anchor_offset;
                        prefs.mode = prefs.mode.toggle();
                        let _ = ctx.save_plugin_data(
                            "text_viewer",
                            "settings.txt",
                            prefs.serialize().as_bytes(),
                        );
                        session.view.sync_to_anchor(spot);
                    }
                    1 => {
                        session.view.refresh_anchor_from_mode(prefs.mode);
                        prefs.font = prefs.font.toggle();
                        let _ = ctx.save_plugin_data(
                            "text_viewer",
                            "settings.txt",
                            prefs.serialize().as_bytes(),
                        );
                        session.view.invalidate_layout();
                    }
                    2 => {
                        session.view.refresh_anchor_from_mode(prefs.mode);
                        let n = READER_FONT_SIZES.len();
                        prefs.size_idx = if dir < 0 {
                            (prefs.size_idx + n - 1) % n
                        } else {
                            (prefs.size_idx + 1) % n
                        };
                        let _ = ctx.save_plugin_data(
                            "text_viewer",
                            "settings.txt",
                            prefs.serialize().as_bytes(),
                        );
                        session.view.invalidate_layout();
                    }
                    3 => {
                        session.view.refresh_anchor_from_mode(prefs.mode);
                        let n = READER_LINE_SPACINGS.len();
                        prefs.spacing_idx = if dir < 0 {
                            (prefs.spacing_idx + n - 1) % n
                        } else {
                            (prefs.spacing_idx + 1) % n
                        };
                        let _ = ctx.save_plugin_data(
                            "text_viewer",
                            "settings.txt",
                            prefs.serialize().as_bytes(),
                        );
                        session.view.invalidate_layout();
                    }
                    4 => {
                        prefs.progress_display = prefs.progress_display.toggle();
                        let _ = ctx.save_plugin_data(
                            "text_viewer",
                            "settings.txt",
                            prefs.serialize().as_bytes(),
                        );
                    }
                    5 if dir >= 0 => {
                        session.jump_to_beginning(prefs, sw, sh);
                        return false;
                    }
                    6 if dir >= 0 => {
                        session.jump_to_end(prefs, sw, sh);
                        return false;
                    }
                    5 | 6 => {}
                    _ => return false,
                }
            }
        }
    }
}

unsafe extern "C" fn api_open_text_viewer(
    title_utf8: *const c_char,
    body_utf8: *const c_char,
) -> bool {
    use uipod_ebook::{
        BookSession, BookmarkHint, ReaderPrefs, ReadingMode, VisualItemKind, READER_FONT_SIZES,
        READER_LINE_SPACINGS, READER_SPEC,
    };

    let title = unsafe { cstr_to_string(title_utf8) };
    let body = unsafe { cstr_to_string(body_utf8) };
    if body.is_empty() {
        return false;
    }

    // Temporarily run in utility (`is_menu_driven = false`) mode so short `B` exits `Text Viewer`
    // cleanly back to the caller plugin while `Hold B` (>= 650 ms) still triggers system Home exit!
    let prev_state = unsafe {
        with_active_ctx(|ctx| {
            let prev_md = ctx.is_menu_driven;
            ctx.is_menu_driven = false;
            ctx.b_hold_start_ms = None;
            ctx.repeat_btn = 0;
            let sdl = &mut *ctx.sdl;
            sdl.drain_and_suppress_held_inputs(sdl_ticks_ms(), 60);
            prev_md
        })
    };
    let Some(saved_menu_driven) = prev_state else {
        return false;
    };

    let api = build_plugin_api_table();
    let hctx = unsafe { uipod_plugin_sdk::HostContext::from_raw(&api) };

    let mut prefs = hctx
        .load_plugin_data("text_viewer", "settings.txt")
        .and_then(|b| String::from_utf8(b).ok())
        .map(|s| ReaderPrefs::deserialize(&s))
        .unwrap_or_default();
    // Always show header inside Help so the plugin's Help title is clearly visible!
    prefs.hide_ui = false;

    let mut session = match BookSession::open_bytes(
        "help.md",
        body.into_bytes(),
        None,
        BookmarkHint::None,
    ) {
        Ok(mut s) => {
            if !title.trim().is_empty() {
                s.index.title = title.clone();
            }
            s
        }
        Err(_) => {
            unsafe {
                with_active_ctx(|ctx| {
                    ctx.is_menu_driven = saved_menu_driven;
                });
            }
            return false;
        }
    };

    let header_title = if title.trim().is_empty() {
        hctx.tr("Help", "Довідка").to_string()
    } else {
        title
    };
    let mut scroll_vel = 0.0f32;
    let mut last_frame_ms = hctx.ticks_ms();
    let mut force_exit_out = false;

    loop {
        let now_ms = hctx.ticks_ms();
        let dt_sec = ((now_ms.saturating_sub(last_frame_ms) as f32) / 1000.0).clamp(0.0, 0.05);
        last_frame_ms = now_ms;

        let t = hctx.theme();
        let (sw, sh) = hctx.begin_responsive_frame(t.bg, true, &header_title);
        session.ensure_layout(&prefs, sw, sh);

        let col_x = session.view.col_x;
        let col_w = session.view.col_w;

        match prefs.mode {
            ReadingMode::Paginated => {
                if let Some(ps) = session.view.pages.get(session.view.current_page).copied() {
                    let page_top = session
                        .view
                        .items
                        .get(ps.start_item)
                        .map_or(0.0, |it| it.y_scroll);
                    let vis_draw: Vec<(f32, f32, VisualItemKind)> = session.view.items
                        [ps.start_item..ps.end_item]
                        .iter()
                        .map(|it| {
                            (
                                session.view.viewport_top_y + (it.y_scroll - page_top),
                                it.height,
                                it.kind.clone(),
                            )
                        })
                        .collect();
                    for (sy, ih, kind) in &vis_draw {
                        draw_host_help_line(&hctx, t, col_x, col_w, *sy, *ih, kind);
                    }
                }
            }
            ReadingMode::Scroll => {
                let clip_top = session.view.viewport_top_y;
                let clip_bot = session.view.viewport_top_y + session.view.viewport_h;
                let scroll_px = session.view.scroll_px;
                let base_y = session.view.viewport_top_y;
                for it in &session.view.items {
                    let sy = base_y + it.y_scroll - scroll_px;
                    if sy > clip_bot {
                        break;
                    }
                    if sy + it.height < clip_top || sy < READER_SPEC.header_content_top_y - 8.0 {
                        continue;
                    }
                    draw_host_help_line(&hctx, t, col_x, col_w, sy, it.height, &it.kind);
                }
            }
        }

        let (prog, readout) = session.progress_metrics(&prefs);
        draw_host_help_progress_strip(&hctx, &mut session.metrics, t, sw, sh, prog, &readout);
        hctx.present();

        let inp = hctx.poll_input(if scroll_vel.abs() > 1.0 { 16 } else { 120 });
        if inp.should_exit {
            force_exit_out = true;
            break;
        }
        if inp.pressed(sdk_btn::B) {
            break;
        }
        if inp.pressed(sdk_btn::START) {
            hctx.audio_toggle_play_pause();
        }
        if inp.pressed(sdk_btn::L2) {
            hctx.audio_prev();
        } else if inp.pressed(sdk_btn::R2) {
            hctx.audio_next();
        }
        if inp.pressed(sdk_btn::SELECT) {
            session.view.refresh_anchor_from_mode(prefs.mode);
            let spot = session.view.anchor_offset;
            prefs.mode = prefs.mode.toggle();
            let _ = hctx.save_plugin_data(
                "text_viewer",
                "settings.txt",
                prefs.serialize().as_bytes(),
            );
            session.view.sync_to_anchor(spot);
            scroll_vel = 0.0;
            continue;
        }
        if inp.pressed(sdk_btn::X) {
            session.view.refresh_anchor_from_mode(prefs.mode);
            prefs.size_idx = (prefs.size_idx + 1) % READER_FONT_SIZES.len();
            let _ = hctx.save_plugin_data(
                "text_viewer",
                "settings.txt",
                prefs.serialize().as_bytes(),
            );
            session.view.invalidate_layout();
            continue;
        }
        if inp.suspend_to_menu() {
            scroll_vel = 0.0;
            continue;
        }
        if inp.menu_requested || inp.pressed(sdk_btn::MENU) {
            scroll_vel = 0.0;
            if open_in_memory_reader_options(&hctx, &mut session, &mut prefs, sw, sh) {
                force_exit_out = true;
                break;
            }
            last_frame_ms = hctx.ticks_ms();
            continue;
        }

        let click_t = hctx.ticks_ms();
        match prefs.mode {
            ReadingMode::Paginated => {
                if inp.pressed(sdk_btn::LEFT | sdk_btn::L | sdk_btn::UP) {
                    let _ = session.step_page(-1, &prefs, click_t, sw, sh);
                } else if inp.pressed(sdk_btn::RIGHT | sdk_btn::R | sdk_btn::DOWN) {
                    let _ = session.step_page(1, &prefs, click_t, sw, sh);
                }
            }
            ReadingMode::Scroll => {
                let line_step =
                    (READER_FONT_SIZES[prefs.size_idx] * READER_LINE_SPACINGS[prefs.spacing_idx])
                        .round();
                if inp.pressed(sdk_btn::LEFT | sdk_btn::L) {
                    scroll_vel = 0.0;
                    let step = -(session.view.viewport_h - line_step).max(line_step);
                    let _ = session.scroll_by_px(step, &prefs, click_t, sw, sh, true);
                } else if inp.pressed(sdk_btn::RIGHT | sdk_btn::R) {
                    scroll_vel = 0.0;
                    let step = (session.view.viewport_h - line_step).max(line_step);
                    let _ = session.scroll_by_px(step, &prefs, click_t, sw, sh, true);
                } else if inp.held(sdk_btn::UP) {
                    let target_v = -560.0;
                    scroll_vel =
                        (scroll_vel + (target_v - scroll_vel) * (dt_sec * 9.0).min(1.0)).min(-220.0);
                    let delta = if inp.pressed(sdk_btn::UP) && scroll_vel.abs() < 260.0 {
                        -line_step
                    } else {
                        scroll_vel * dt_sec
                    };
                    let _ = session.scroll_by_px(
                        delta,
                        &prefs,
                        click_t,
                        sw,
                        sh,
                        inp.pressed(sdk_btn::UP),
                    );
                } else if inp.held(sdk_btn::DOWN) {
                    let target_v = 560.0;
                    scroll_vel =
                        (scroll_vel + (target_v - scroll_vel) * (dt_sec * 9.0).min(1.0)).max(220.0);
                    let delta = if inp.pressed(sdk_btn::DOWN) && scroll_vel.abs() < 260.0 {
                        line_step
                    } else {
                        scroll_vel * dt_sec
                    };
                    let _ = session.scroll_by_px(
                        delta,
                        &prefs,
                        click_t,
                        sw,
                        sh,
                        inp.pressed(sdk_btn::DOWN),
                    );
                } else if scroll_vel.abs() > 1.0 {
                    scroll_vel *= (1.0 - dt_sec * 14.0).max(0.0);
                    if scroll_vel.abs() < 12.0 {
                        scroll_vel = 0.0;
                    } else {
                        let _ = session.scroll_by_px(
                            scroll_vel * dt_sec,
                            &prefs,
                            click_t,
                            sw,
                            sh,
                            false,
                        );
                    }
                }
            }
        }
    }

    unsafe {
        with_active_ctx(|ctx| {
            ctx.is_menu_driven = saved_menu_driven;
            ctx.b_hold_start_ms = None;
            ctx.repeat_btn = 0;
            let sdl = &mut *ctx.sdl;
            sdl.drain_and_suppress_held_inputs(sdl_ticks_ms(), 60);
        });
    }
    force_exit_out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_api_v13_table_populates_all_56_fields() {
        let api = build_plugin_api_table();
        assert_eq!(api.api_version, UIPOD_PLUGIN_API_VERSION);
        assert_eq!(api.api_version, 13);
        assert_eq!((api.get_language)(), 0);
        assert_eq!(
            core::mem::size_of::<UIPodPluginApi>(),
            56 * core::mem::size_of::<usize>()
        );
    }

    #[test]
    fn plugin_input_drains_preheld_buttons_suppresses_exit_150ms_and_ignores_usb() {
        let _guard = crate::runtime_state::TEST_HOST_SERIAL
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let tmp = std::env::temp_dir().join(format!(
            "uipod_plugin_input_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);
        let paths = HostPaths::for_root(&tmp);
        let mut host = SdlNativeHost::new(paths);
        let mut sdl = SdlDisplayContext::new_uninitialized(PathBuf::new());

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
            minimize_requested: false,
            pending_panel_sleep: false,
            sleep_accum_ms: 0,
            last_plugin_ticks_ms: 0,
            clamp_wake_dt: false,
        };
        let prev = ACTIVE_CTX.with(|c| {
            let old = c.get();
            c.set(&mut ctx as *mut ActivePluginCtx);
            old
        });
        let _guard = ActivePluginScopeGuard { prev };

        let inp0 = api_poll_input(0);
        assert!(!inp0.should_exit, "plugin must not exit immediately on frame 0");
        assert!(!inp0.menu_requested, "pre-held START must not trigger menu_requested");
        assert_eq!(inp0.pressed, 0, "pre-held A|START must be suppressed on entry");

        unsafe { (*ctx.sdl).set_test_joy_mask(0) };
        let _ = unsafe { (*ctx.sdl).poll_input(1_100, false) };
        unsafe { (*ctx.sdl).set_test_joy_mask(core_btn::B) };
        let b_down = unsafe { (*ctx.sdl).poll_input(1_120, false) };
        assert_eq!(b_down.pressed_mask, core_btn::B);

        unsafe {
            let s = &mut *ctx.sdl;
            s.set_test_joy_mask(core_btn::B);
            s.drain_and_suppress_held_inputs(2_000, 150);
            s.set_test_joy_mask(core_btn::A);
            let during_guard = s.poll_input(2_080, false);
            assert_eq!(during_guard.pressed_mask, 0);
            let still_held = s.poll_input(2_200, false);
            assert_eq!(still_held.pressed_mask, 0);
            s.set_test_joy_mask(0);
            let _ = s.poll_input(2_220, false);
            s.set_test_joy_mask(core_btn::A);
            let fresh = s.poll_input(2_240, false);
            assert_eq!(fresh.pressed_mask, core_btn::A);
        }

        assert_eq!(core_mask_to_sdk(core_btn::MENU), sdk_btn::MENU);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn power_sleep_wake_autosaves_before_blank_zero_dark_swaps_clamps_wake_dt_and_keeps_menu_open() {
        use crate::hw_bridge::{
            hw_backlight_on, hw_is_panel_dark, reset_stub_hw_counters, set_stub_async_wake_mode,
        };
        use crate::sdl_sys::{
            advance_test_virtual_clock_ms, set_test_sleep_hook, set_test_virtual_clock_ms,
            POWER_LONG_PRESS_MS,
        };
        use uipod_plugin_sdk::ui::PluginContextMenu;
        use uipod_plugin_sdk::{HostContext, MenuItem};

        let _guard = crate::runtime_state::TEST_HOST_SERIAL
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let tmp = std::env::temp_dir().join(format!(
            "uipod_plugin_power_sleep_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);
        let paths = HostPaths::for_root(&tmp);
        let mut host = SdlNativeHost::new(paths);
        let mut sdl = SdlDisplayContext::new_uninitialized(PathBuf::new());

        struct TestResetGuard;
        impl Drop for TestResetGuard {
            fn drop(&mut self) {
                set_test_sleep_hook(None);
                set_test_virtual_clock_ms(None);
                set_stub_async_wake_mode(false);
                reset_stub_hw_counters();
                hw_backlight_on();
            }
        }
        let _reset_guard = TestResetGuard;

        // Enable exact TrimUI Brick `backlight-target.c` 2-phase wake (`s_panel_dark == 1` stays
        // latched after `backlight_hw_on()` until `swap_buffers()` consumes `s_hw_woke`!).
        reset_stub_hw_counters();
        hw_backlight_on();
        set_stub_async_wake_mode(true);
        set_test_virtual_clock_ms(Some(10_000));

        let data_dir = tmp.join("plugin_data");
        fs::create_dir_all(&data_dir).unwrap();

        let mut ctx = ActivePluginCtx {
            sdl: &mut sdl as *mut SdlDisplayContext,
            host: &mut host as *mut SdlNativeHost,
            theme: ThemeColors::default(),
            lang_uk: false,
            menu_click: false,
            volume_step: 20,
            brightness_pct: 80,
            fx_active: false,
            plugin_data_dir: data_dir.clone(),
            is_menu_driven: true,
            raw_bgr_fb: Vec::new(),
            held_core: 0,
            b_hold_start_ms: None,
            repeat_btn: 0,
            repeat_next_ms: 0,
            force_exit: false,
            quit_app_requested: false,
            poweroff_requested: false,
            minimize_requested: false,
            pending_panel_sleep: false,
            sleep_accum_ms: 0,
            last_plugin_ticks_ms: 10_000,
            clamp_wake_dt: false,
        };
        let prev = ACTIVE_CTX.with(|c| {
            let old = c.get();
            c.set(&mut ctx as *mut ActivePluginCtx);
            old
        });
        let _ctx_guard = ActivePluginScopeGuard { prev };

        let api = build_plugin_api_table();
        let mut hctx = unsafe { HostContext::from_raw(&api) };
        let mut context_menu = PluginContextMenu::new();
        let state_file = data_dir.join("sudoku").join("sudoku_state.bin");

        // 1. Run 5 active gameplay frames (`16 ms` each) -> swaps increment normally, timer == 80 ms
        let mut prev_plugin_ms = hctx.ticks_ms();
        let mut in_game_timer_ms = 0u64;
        for _ in 0..5 {
            advance_test_virtual_clock_ms(16);
            let now = hctx.ticks_ms();
            in_game_timer_ms += now - prev_plugin_ms;
            prev_plugin_ms = now;
            let _ = hctx.poll_input(0);
            hctx.begin_frame(0xD8E2CE, true, "Sudoku");
            hctx.present();
        }
        assert_eq!(in_game_timer_ms, 80);
        assert_eq!(unsafe { (*ctx.sdl).swap_count() }, 5);
        assert!(!state_file.exists());

        // 2. Press `POWER` #1 inside active gameplay:
        unsafe { (*ctx.sdl).queue_test_power_short_press() };
        let pre_sleep_inp = hctx.poll_input(16);
        assert!(
            pre_sleep_inp.suspend_to_menu(),
            "POWER #1 must dispatch idempotent UIPOD_INPUT_SUSPEND_MENU pre-sleep signal"
        );
        context_menu.open_idempotent();
        assert!(context_menu.is_open(), "PluginContextMenu must open immediately");
        assert!(hctx.save_plugin_data("sudoku", "sudoku_state.bin", b"BOARD_MOVES_TIMER_80"));
        assert!(
            state_file.is_file(),
            "state file must be atomically persisted BEFORE display blanks"
        );
        assert!(!data_dir.join("sudoku").join("sudoku_state.bin.tmp").exists());

        // 3. Simulate `panel_dark == true` for `60_000 ms` (`60 seconds`), pressing gameplay buttons
        //    while dark and pressing `POWER` #2 to wake at `+60_000 ms`!
        let swaps_before_sleep = unsafe { (*ctx.sdl).swap_count() };
        let sleep_enter_raw_ms = sdl_ticks_ms();
        let sdl_ptr = ctx.sdl as usize;
        let woke_sent = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let woke_flag = woke_sent.clone();
        let swaps_seen_dark = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let swaps_dark_ref = swaps_seen_dark.clone();

        set_test_sleep_hook(Some(Box::new(move |_ms| {
            let s = unsafe { &mut *(sdl_ptr as *mut SdlDisplayContext) };
            let elapsed_dark = sdl_ticks_ms().saturating_sub(sleep_enter_raw_ms);
            if s.screen_blanked {
                swaps_dark_ref.store(
                    s.swap_count() - swaps_before_sleep,
                    std::sync::atomic::Ordering::SeqCst,
                );
            }
            // Mash face & D-pad & MENU+START buttons while panel is dark: must be 100% ignored!
            if (20_000..25_000).contains(&elapsed_dark) {
                s.set_test_joy_mask(
                    core_btn::A | core_btn::B | core_btn::UP | core_btn::START | core_btn::MENU,
                );
            } else {
                s.set_test_joy_mask(0);
            }
            if elapsed_dark >= 60_000 && !woke_flag.swap(true, std::sync::atomic::Ordering::SeqCst) {
                s.queue_test_power_short_press();
            }
        })));

        // Next render boundary consumes `pending_panel_sleep`, blanks panel (`hw_is_panel_dark() == true`),
        // parks for the full 60s with ZERO swaps, wakes on POWER #2, and swaps the resumed menu frame!
        hctx.begin_frame(0xD8E2CE, true, "Sudoku");
        hctx.present();
        set_test_sleep_hook(None);

        assert!(woke_sent.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(
            swaps_seen_dark.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "ZERO SDL_GL_SwapWindow calls may occur while panel is dark"
        );
        assert!(
            !hw_is_panel_dark(),
            "post-wake swap_buffers must consume s_hw_woke and clear s_panel_dark (zero freeze!)"
        );
        assert_eq!(
            unsafe { (*ctx.sdl).swap_count() },
            swaps_before_sleep + 1,
            "rendering must resume cleanly on wake"
        );

        let resumed_plugin_ms = hctx.ticks_ms();
        let resumed_dt_ms = resumed_plugin_ms.saturating_sub(prev_plugin_ms);
        assert!(
            resumed_dt_ms <= 33,
            "first resumed frame dt_ms must be clamped (got {resumed_dt_ms}ms after 60s sleep)"
        );
        // Because `context_menu.is_open()` is true, in-game timer increases by 0 ms while dark & paused!
        if !context_menu.is_open() {
            in_game_timer_ms += resumed_dt_ms;
        }
        assert_eq!(in_game_timer_ms, 80, "in-game timer must increase by 0 ms while dark");

        let post_wake_inp = hctx.poll_input(0);
        assert_eq!(post_wake_inp.pressed, 0, "wake POWER & dark buttons must not leak");

        // 4. Second `POWER` sleep/wake while `PluginContextMenu` (AND host `show_menu`) is ALREADY open:
        //    menu must stay open idempotently and saved file must remain intact!
        unsafe { (*ctx.sdl).queue_test_power_short_press() };
        let second_suspend = hctx.poll_input(0);
        assert!(second_suspend.suspend_to_menu());
        context_menu.open_idempotent();
        assert!(context_menu.is_open(), "second POWER press must keep menu open idempotently");

        // Enter modal `show_menu` while `pending_panel_sleep` is armed -> parks cleanly inside `api_show_menu`,
        // wakes on POWER #2, and then responds normally to `A` (`index 0 = Continue`) without button freeze!
        let wake2_at = sdl_ticks_ms() + 5_000;
        let phase = std::sync::Arc::new(std::sync::atomic::AtomicU8::new(0));
        let phase_ref = phase.clone();
        set_test_sleep_hook(Some(Box::new(move |_ms| {
            let s = unsafe { &mut *(sdl_ptr as *mut SdlDisplayContext) };
            let cur = sdl_ticks_ms();
            let ph = phase_ref.load(std::sync::atomic::Ordering::SeqCst);
            if ph == 0 && cur >= wake2_at {
                phase_ref.store(1, std::sync::atomic::Ordering::SeqCst);
                s.queue_test_power_short_press();
            } else if ph == 1 && !s.screen_blanked {
                // Wait past the 80ms post-wake debounce guard, then tap `A` to select row 0!
                phase_ref.store(2, std::sync::atomic::Ordering::SeqCst);
                advance_test_virtual_clock_ms(100);
                s.set_test_joy_mask(core_btn::A);
            } else if ph == 2 {
                phase_ref.store(3, std::sync::atomic::Ordering::SeqCst);
                s.set_test_joy_mask(0);
            }
        })));

        let items = [MenuItem::action("Continue"), MenuItem::action("Exit")];
        let menu_res = hctx.show_menu("Sudoku", &items, 0);
        set_test_sleep_hook(None);
        assert_eq!(
            menu_res,
            uipod_plugin_sdk::MenuOutcome::Selected(0),
            "host modal menu must wake cleanly from POWER sleep and accept input without freeze"
        );
        assert_eq!(
            fs::read(&state_file).unwrap(),
            b"BOARD_MOVES_TIMER_80",
            "saved state file must remain intact across multiple sleep/wake cycles"
        );

        // 4b. Open universal `Text Viewer` `Help` with `{KEY}` inline badges via `open_help_text`,
        //     sleep/wake via `POWER` while `Text Viewer` is open (0 dark swaps), then press `B`
        //     to return cleanly to the paused plugin with `state_file` untouched!
        let help_phase = std::sync::Arc::new(std::sync::atomic::AtomicU8::new(0));
        let help_phase_ref = help_phase.clone();
        let help_dark_swaps = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let help_dark_swaps_ref = help_dark_swaps.clone();
        let help_blank_base = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(u64::MAX));
        let help_blank_base_ref = help_blank_base.clone();
        set_test_sleep_hook(Some(Box::new(move |_ms| {
            let s = unsafe { &mut *(sdl_ptr as *mut SdlDisplayContext) };
            let ph = help_phase_ref.load(std::sync::atomic::Ordering::SeqCst);
            if s.screen_blanked {
                let cur_swaps = s.swap_count();
                let base = help_blank_base_ref.load(std::sync::atomic::Ordering::SeqCst);
                if base == u64::MAX {
                    help_blank_base_ref.store(cur_swaps, std::sync::atomic::Ordering::SeqCst);
                } else {
                    help_dark_swaps_ref.store(
                        cur_swaps.saturating_sub(base),
                        std::sync::atomic::Ordering::SeqCst,
                    );
                }
            }
            match ph {
                0 => {
                    // Frame 1 inside `Text Viewer`: press `POWER` to sleep!
                    help_phase_ref.store(1, std::sync::atomic::Ordering::SeqCst);
                    s.queue_test_power_short_press();
                }
                1 if s.screen_blanked => {
                    // Wait one dark poll tick, then press `POWER` again to wake!
                    help_phase_ref.store(2, std::sync::atomic::Ordering::SeqCst);
                    advance_test_virtual_clock_ms(1_000);
                }
                2 if s.screen_blanked => {
                    help_phase_ref.store(3, std::sync::atomic::Ordering::SeqCst);
                    advance_test_virtual_clock_ms(1_000);
                    s.queue_test_power_short_press();
                }
                3 if !s.screen_blanked => {
                    // Post-wake: advance past debounce guard and press `B` to close `Text Viewer` Help!
                    help_phase_ref.store(4, std::sync::atomic::Ordering::SeqCst);
                    advance_test_virtual_clock_ms(120);
                    s.set_test_joy_mask(core_btn::B);
                }
                4 => {
                    help_phase_ref.store(5, std::sync::atomic::Ordering::SeqCst);
                    s.set_test_joy_mask(0);
                }
                _ => {}
            }
        })));
        let should_exit_after_help = uipod_plugin_sdk::ui::open_help_text(
            &api,
            "Sudoku — Help",
            "## Controls\n\n- {A}  Place digit\n- {DPAD}  Move cursor\n- {B}  Back",
        );
        set_test_sleep_hook(None);
        assert!(
            !should_exit_after_help,
            "closing Text Viewer Help with B must return cleanly to paused plugin (should_exit=false)"
        );
        assert!(
            help_blank_base.load(std::sync::atomic::Ordering::SeqCst) != u64::MAX,
            "Text Viewer Help must enter panel_dark on short POWER press"
        );
        assert_eq!(
            help_dark_swaps.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "zero EGL swaps permitted while panel_dark during Text Viewer Help sleep"
        );
        assert!(!hw_is_panel_dark());
        assert_eq!(
            fs::read(&state_file).unwrap(),
            b"BOARD_MOVES_TIMER_80",
            "paused plugin state must remain untouched after returning from Text Viewer Help"
        );

        // 5. Verify long-press `POWER` (`>= 1.5s`) triggers `poweroff_requested` + `should_exit`
        unsafe { (*ctx.sdl).queue_test_power_key_event(true) };
        let _ = hctx.poll_input(0);
        advance_test_virtual_clock_ms(POWER_LONG_PRESS_MS + 50);
        let po_inp = hctx.poll_input(0);
        assert!(po_inp.should_exit, "long-press POWER must request clean plugin exit");
        assert!(ctx.poweroff_requested, "long-press POWER must latch safe poweroff");

        set_test_virtual_clock_ms(None);
        set_stub_async_wake_mode(false);
        reset_stub_hw_counters();
        let _ = fs::remove_dir_all(&tmp);
    }
}
