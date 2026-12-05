//! `uipod-host-sdl`: Pure-Rust Native Host Runtime for TrimUI Brick (`aarch64` Linux)
//! and Android (`arm64-v8a`), owning the main SDL2 + OpenGL ES 3.0 event/render loop,
//! POSIX fork-before-threads background daemon (`--client` / `--daemon`), preemptive
//! `uipod-audio::AudioEngine` integration, and the 55-field `UIPodPluginApi` v12 host.

pub mod autoeq;
pub mod daemon;
pub mod host;
pub mod hw_bridge;
pub mod plugin_host;
pub mod runtime_state;
pub mod sdl_sys;
pub mod services;
pub mod storage;
pub mod video;

use std::ffi::{c_char, c_int};

use uipod_audio::seqlock::PlaybackStatus;
use uipod_core::app::Screen;
use uipod_core::host::{HostModalRequest, PlatformHost};
use uipod_core::UIPodApp;
use uipod_ui::VIZ_PRESETS;

use crate::daemon::{
    boot_log, DaemonCmd, DaemonController, HeadlessChordAction, HeadlessChordPoller,
};
use crate::host::SdlNativeHost;
use crate::hw_bridge::{hw_backlight_on, hw_init, hw_safe_poweroff, set_headless_flag};
use crate::plugin_host::run_native_plugin_modal;
use crate::runtime_state::{
    create_platform_audio_engine, shutdown_active_engine, take_android_volume_ddb,
    take_sink_disconnected, tick_live_intel,
};
use crate::sdl_sys::{resolve_cjk_font_path, sdl_sleep_ms, sdl_ticks_ms, SdlDisplayContext};
use crate::storage::HostPaths;

const HEADLESS_IDLE_EXIT_MS: u64 = 15 * 60 * 1000;

unsafe fn parse_cli_flags(argc: c_int, argv: *mut *mut c_char) -> (bool, f32) {
    let mut smoke_audio_engine = false;
    let mut zoom = 1.0f32;
    if argc > 1 && !argv.is_null() {
        let mut i = 1;
        while i < argc {
            let p = *argv.add(i as usize);
            if !p.is_null() {
                let s = std::ffi::CStr::from_ptr(p).to_string_lossy();
                if s == "--smoke-audio-engine" || s == "--smoke-audio-pump" {
                    smoke_audio_engine = true;
                } else if s == "--zoom" && (i + 1) < argc {
                    let vp = *argv.add((i + 1) as usize);
                    if !vp.is_null() {
                        if let Ok(z) = std::ffi::CStr::from_ptr(vp).to_string_lossy().parse::<f32>()
                        {
                            if z.is_finite() && z > 0.1 {
                                zoom = z;
                            }
                        }
                    }
                    i += 1;
                }
            }
            i += 1;
        }
    }
    (smoke_audio_engine, zoom)
}

/// Boots headless `AudioEngine`, runs `100` status + live telemetry ticks, and shuts down cleanly,
/// returning `Ok(elapsed_ms)` if completed under `300 ms`.
pub fn run_audio_engine_smoke() -> Result<u128, String> {
    set_headless_flag(true);
    let t0 = std::time::Instant::now();
    let paths = HostPaths::detect();
    let (engine, _) = create_platform_audio_engine(&paths, true);
    for i in 0..100u64 {
        let _ = engine.audible_state();
        tick_live_intel(i * 10);
    }
    drop(engine);
    shutdown_active_engine();
    let elapsed_ms = t0.elapsed().as_millis();
    if elapsed_ms >= 300 {
        Err(format!(
            "AudioEngine headless smoke + 100x telemetry took {elapsed_ms}ms (>= 300ms limit)"
        ))
    } else {
        Ok(elapsed_ms)
    }
}

/// Main pure-Rust application entry point invoked after `daemon::early_main_posix` (on Linux)
/// and `install_uipod_panic_hook()`.
pub unsafe fn run_native_app(argc: c_int, argv: *mut *mut c_char) -> c_int {
    let (smoke_audio_engine, zoom_scale) = unsafe { parse_cli_flags(argc, argv) };
    if smoke_audio_engine {
        return match run_audio_engine_smoke() {
            Ok(ms) => {
                eprintln!("[uipod-smoke] AudioEngine headless 100x telemetry OK in {ms}ms");
                0
            }
            Err(err) => {
                eprintln!("[uipod-smoke] FAIL: {err}");
                2
            }
        };
    }

    let mut daemon_ctrl = DaemonController::take_from_early_boot();
    let start_headless = daemon_ctrl.should_start_headless();
    set_headless_flag(start_headless);

    let paths = HostPaths::detect();
    let cjk_font = resolve_cjk_font_path(&paths.rb_dir);

    // 1. On foreground cold launch, create SDL2 Window + GLES context + `UiEngine` FIRST
    //    so any display/EGL error fails fast (`< 50 ms`) and unblocks `--client` cleanly!
    let mut sdl = SdlDisplayContext::new_uninitialized_with_zoom(cjk_font, zoom_scale);
    let mut headless = start_headless;
    if !headless {
        if let Err(err) = sdl.open_window_and_gl(sdl_ticks_ms()) {
            eprintln!("[uipod-host-sdl] {err}");
            daemon_ctrl.fail_attach_ui_and_exit();
            return 1;
        }
        daemon_ctrl.ack_attach_ui();
    }

    // 2. Initialize board hardware helpers + preemptive OS-threaded `AudioEngine`
    boot_log("[05] audio_engine_init_begin");
    hw_init();
    let (audio, _) = create_platform_audio_engine(&paths, headless);
    boot_log("[06] audio_engine_init_done");

    // 3. Initialize `SdlNativeHost` + `UIPodApp` + persisted settings/DSP/queue
    let mut host = SdlNativeHost::new_with_engine(paths, audio);
    let mut app = UIPodApp::from_host(&mut host);
    host.apply_dsp(&app.settings);
    host.set_volume_ddb(app.settings.volume_ddb);

    if host.restore_resume_queue_if_present().is_some() {
        app.sync_queue_from_host(&mut host);
        app.has_resumable = true;
    }

    let mut pcm_viz_buf = vec![0i16; 1024 * 2];
    let mut first_frame_logged = false;

    // 4. Present Frame 1 BEFORE starting background SD library scanning!
    if !headless {
        hw_backlight_on();
        let (win_w, win_h) = (sdl.drawable_w, sdl.drawable_h);
        if let (Some(ref mut ui), Some(ref mut viz)) = (&mut sdl.ui, &mut sdl.viz) {
            app.tick_and_render(
                1.0 / 60.0,
                &pcm_viz_buf[..0],
                48_000,
                win_w,
                win_h,
                &mut host,
                ui,
                viz,
            );
        }
        sdl.swap_buffers();
        boot_log("[07] first_frame_swapped");
        first_frame_logged = true;
    }

    host.start_initial_library_scan();
    boot_log("[08] library_scan_started");

    let mut chord_poller = HeadlessChordPoller::default();
    let mut prev_frame_ms = sdl_ticks_ms();
    let mut last_user_input_ms = prev_frame_ms;
    let mut viz_auto_accum_sec = 0.0f32;
    let mut viz_cycle_accum_sec = 0.0f32;
    let mut headless_paused_since_ms: Option<u64> = None;
    let mut poweroff_on_exit = false;
    let mut boot_trace_iter: u32 = 0;

    'app_loop: loop {
        if headless {
            // ---- Headless Background Playback Mode (`< 0.5%` CPU, zero GL context) ----
            host.tick_maintenance();

            let now_ms = sdl_ticks_ms();
            if take_sink_disconnected() {
                host.set_playing(false);
            }

            // Poll `/dev/input/event*` non-exclusive media chords (`MENU + START/Y/R2/L2/Up/Down`) & USB HID media keys
            for act in chord_poller.poll_actions(now_ms) {
                match act {
                    HeadlessChordAction::TogglePlayPause => {
                        let playing =
                            host.audio_engine().audible_state().status == PlaybackStatus::Playing;
                        host.set_playing(!playing);
                    }
                    HeadlessChordAction::Play => host.set_playing(true),
                    HeadlessChordAction::Pause => host.set_playing(false),
                    HeadlessChordAction::NextTrack => host.next_track(false),
                    HeadlessChordAction::PrevTrack => host.prev_track(),
                    HeadlessChordAction::AdjustBgTrimDdb(ddb) => {
                        let delta_steps = if ddb > 0 { 1 } else if ddb < 0 { -1 } else { 0 };
                        host.audio_engine().adjust_background_volume_steps(delta_steps);
                    }
                }
            }

            // Poll `/tmp/uipod.sock` IPC commands (`ATTACH_UI`, `QUIT`, `PING`)
            match daemon_ctrl.poll_ipc() {
                DaemonCmd::AttachUi => {
                    chord_poller.close_all();
                    set_headless_flag(false);
                    host.audio_engine().begin_background_handoff(false);
                    let attach_ms = sdl_ticks_ms();
                    if sdl.open_window_and_gl(attach_ms).is_ok() {
                        daemon_ctrl.ack_attach_ui();
                        sdl.reattach_guard_until_ms = attach_ms + 200;
                        headless = false;
                        headless_paused_since_ms = None;
                        prev_frame_ms = attach_ms;
                        last_user_input_ms = attach_ms;
                        app.sync_queue_from_host(&mut host);
                        if app.last_telemetry.queue_len > 0
                            && matches!(app.stack.last(), Some(Screen::MainMenu { .. }))
                        {
                            app.stack.push(Screen::NowPlaying);
                        }
                        continue 'app_loop;
                    } else {
                        daemon_ctrl.fail_attach_ui_and_exit();
                        break 'app_loop;
                    }
                }
                DaemonCmd::Quit => break 'app_loop,
                DaemonCmd::None => {}
            }

            // 15-minute paused/stopped idle auto-exit in headless daemon mode
            let actively_playing =
                host.audio_engine().audible_state().status == PlaybackStatus::Playing;
            if actively_playing {
                headless_paused_since_ms = None;
            } else {
                let since = *headless_paused_since_ms.get_or_insert(now_ms);
                if now_ms.saturating_sub(since) >= HEADLESS_IDLE_EXIT_MS {
                    break 'app_loop;
                }
            }

            sdl_sleep_ms(15);
            continue 'app_loop;
        }

        // ---- Foreground 60 FPS Interactive UI Loop ----
        let now_ms = sdl_ticks_ms();
        let dt = (((now_ms.saturating_sub(prev_frame_ms)).clamp(1, 100)) as f32) * 0.001;
        prev_frame_ms = now_ms;

        match daemon_ctrl.poll_ipc() {
            DaemonCmd::Quit => break 'app_loop,
            DaemonCmd::AttachUi => daemon_ctrl.ack_attach_ui(),
            DaemonCmd::None => {}
        }

        let top_inhibits_blank = matches!(
            app.stack.last(),
            Some(Screen::VisualizerActive | Screen::VideoPlayer { .. } | Screen::PluginActive)
        );
        sdl.tick_backlight_timeout(
            now_ms,
            app.settings.backlight_timeout_sec,
            top_inhibits_blank,
        );

        let batch = sdl.poll_input(now_ms, false);
        if batch.power_wake_occurred {
            prev_frame_ms = now_ms;
            last_user_input_ms = now_ms;
        }
        host.set_jack_plugged(sdl.jack_plugged());
        if boot_trace_iter == 0 {
            boot_log("[09] loop_iter_1_poll_ok");
        }

        tick_live_intel(now_ms);
        if boot_trace_iter == 0 {
            boot_log("[10] loop_iter_1_intel_ok");
        }

        host.tick_maintenance();
        if boot_trace_iter == 0 {
            boot_log("[11] loop_iter_1_maint_ok");
        }

        if take_sink_disconnected() {
            app.set_hold(app.hold_locked, &mut host);
            host.set_playing(false);
        }
        if let Some(android_ddb) = take_android_volume_ddb() {
            app.settings.volume_ddb = android_ddb;
            app.volume_step = (((android_ddb as f32 / 15.0) + 40.0).round() as i32).clamp(0, 40);
            if let Some(ref mut ui) = sdl.ui {
                ui.hud_volume(app.volume_step as f32 / 40.0, app.clock_ms);
            }
        }

        if batch.poweroff_requested {
            poweroff_on_exit = true;
            break 'app_loop;
        }
        if batch.quit_requested {
            break 'app_loop;
        }

        if batch.hold_locked != app.hold_locked {
            app.set_hold(batch.hold_locked, &mut host);
        }
        if batch.jack_unplugged_pause {
            host.set_playing(false);
        }
        dispatch_remote_media_batch(&batch, &mut host);

        let had_input = batch.pressed_mask != 0
            || batch.released_mask != 0
            || batch.held_mask != 0
            || batch.volume_delta_steps != 0
            || batch.minimize_requested;
        if had_input {
            last_user_input_ms = now_ms;
            viz_auto_accum_sec = 0.0;
        }

        if batch.volume_delta_steps != 0 {
            app.adjust_volume(batch.volume_delta_steps, &mut host, sdl.ui.as_mut());
        }
        if batch.pressed_mask != 0 {
            app.button_down(batch.pressed_mask, &host);
        }
        if batch.released_mask != 0 {
            app.button_up(batch.released_mask, &mut host);
        }
        app.sync_held_buttons(batch.held_mask, &mut host);
        if batch.minimize_requested && host.is_linux_brick() {
            app.button_up(0xFFFF, &mut host);
            enter_headless_mode(
                &mut headless,
                &mut headless_paused_since_ms,
                &mut sdl,
                &mut daemon_ctrl,
                &host,
            );
            continue 'app_loop;
        }

        let on_now_playing = matches!(app.stack.last(), Some(Screen::NowPlaying));
        let on_viz = matches!(app.stack.last(), Some(Screen::VisualizerActive));
        if on_now_playing && app.audio_playing && app.settings.viz_start_delay_sec > 0 {
            viz_auto_accum_sec += dt;
            if viz_auto_accum_sec >= app.settings.viz_start_delay_sec as f32 {
                viz_auto_accum_sec = 0.0;
                viz_cycle_accum_sec = 0.0;
                if let Some(ref mut v) = sdl.viz {
                    v.set_preset(app.viz_preset);
                }
                app.viz_fade = 0.0;
                app.stack.push(Screen::VisualizerActive);
            }
        } else {
            viz_auto_accum_sec = 0.0;
        }

        if on_viz && app.settings.viz_transition_sec > 0 && !app.viz_custom {
            viz_cycle_accum_sec += dt;
            if viz_cycle_accum_sec >= app.settings.viz_transition_sec as f32 {
                viz_cycle_accum_sec = 0.0;
                let next_p = (app.viz_preset + 1) % VIZ_PRESETS.len();
                app.viz_preset = next_p;
                if let Some(ref mut v) = sdl.viz {
                    v.set_preset(next_p);
                }
            }
        } else {
            viz_cycle_accum_sec = 0.0;
        }

        if app.settings.idle_poweroff_sec > 0
            && !app.audio_playing
            && !host.video_poll_state(0.0).active
        {
            let (_, charging) = host.battery_status();
            if !charging {
                let idle_limit_ms = (app.settings.idle_poweroff_sec as u64) * 1000;
                if now_ms.saturating_sub(last_user_input_ms) >= idle_limit_ms {
                    poweroff_on_exit = true;
                    break 'app_loop;
                }
            } else {
                last_user_input_ms = now_ms;
            }
        } else {
            last_user_input_ms = now_ms;
        }

        let should_render = sdl.can_render_gl();
        if should_render {
            let needs_pcm = matches!(app.stack.last(), Some(Screen::VisualizerActive));
            let (got_frames, tap_sr) = if needs_pcm {
                host.audio_engine()
                    .visualizer_tap()
                    .read_synced(&mut pcm_viz_buf, now_ms)
            } else {
                (0, 48_000)
            };
            let sr = if got_frames > 0 {
                tap_sr.max(44_100)
            } else {
                app.last_telemetry.sample_rate_hz.max(44_100)
            };
            let (win_w, win_h) = (sdl.drawable_w, sdl.drawable_h);
            if let (Some(ref mut ui), Some(ref mut viz)) = (&mut sdl.ui, &mut sdl.viz) {
                app.tick_and_render(
                    dt,
                    &pcm_viz_buf[..got_frames * 2],
                    sr,
                    win_w,
                    win_h,
                    &mut host,
                    ui,
                    viz,
                );
            }
            sdl.swap_buffers();
            if !first_frame_logged {
                boot_log("[07] first_frame_swapped");
                first_frame_logged = true;
            } else if boot_trace_iter == 0 {
                boot_log("[12] frame_2_swapped");
            } else if boot_trace_iter == 1 {
                boot_log("[13] frame_3_swapped");
            }
            if boot_trace_iter < 3 {
                boot_trace_iter += 1;
            }

            let frame_elapsed_ms = sdl_ticks_ms().saturating_sub(now_ms);
            if frame_elapsed_ms < 16 {
                sdl_sleep_ms((16 - frame_elapsed_ms) as u32);
            }
        } else {
            if boot_trace_iter < 3 {
                boot_trace_iter += 1;
            }
            app.step_headless(dt, &mut host);
            sdl_sleep_ms(16);
        }

        match app.take_modal_request() {
            HostModalRequest::None => {}
            HostModalRequest::LaunchNativePlugin {
                plugin_id,
                open_path,
            } => {
                app.clear_transient_inputs(&mut host);
                let resolved_open = if plugin_id == "text_viewer" && open_path.is_none() {
                    Some(host.paths().about_txt_path().to_string_lossy().into_owned())
                } else {
                    open_path
                };
                match run_native_plugin_modal(
                    &mut sdl,
                    &mut host,
                    Some(&plugin_id),
                    resolved_open.as_deref(),
                    app.theme,
                    app.is_uk(),
                    app.settings.dsp.menu_click,
                    app.volume_step,
                    app.brightness_pct,
                    app.is_fx_active(),
                ) {
                    Ok(out) => {
                        app.volume_step = out.volume_step;
                        app.brightness_pct = out.brightness_pct;
                        app.settings.brightness = out.brightness_pct;
                        app.settings.volume_ddb = app.volume_db() * 10;
                        host.save_settings(&app.settings);
                        if out.poweroff_requested {
                            poweroff_on_exit = true;
                            break 'app_loop;
                        }
                        if out.quit_requested {
                            break 'app_loop;
                        }
                        if out.minimize_requested && host.is_linux_brick() {
                            app.clear_transient_inputs(&mut host);
                            app.sync_queue_from_host(&mut host);
                            enter_headless_mode(
                                &mut headless,
                                &mut headless_paused_since_ms,
                                &mut sdl,
                                &mut daemon_ctrl,
                                &host,
                            );
                            continue 'app_loop;
                        }
                    }
                    Err(err) => {
                        if let Some(ref mut ui) = sdl.ui {
                            ui.hud_toast("plg_err", &err, 2200, app.clock_ms);
                        }
                    }
                }
                app.clear_transient_inputs(&mut host);
                app.sync_queue_from_host(&mut host);
                prev_frame_ms = sdl_ticks_ms();
                last_user_input_ms = prev_frame_ms;
            }
            HostModalRequest::OpenFileWithViewer { file_path } => {
                app.clear_transient_inputs(&mut host);
                match run_native_plugin_modal(
                    &mut sdl,
                    &mut host,
                    None,
                    Some(&file_path),
                    app.theme,
                    app.is_uk(),
                    app.settings.dsp.menu_click,
                    app.volume_step,
                    app.brightness_pct,
                    app.is_fx_active(),
                ) {
                    Ok(out) => {
                        app.volume_step = out.volume_step;
                        app.brightness_pct = out.brightness_pct;
                        app.settings.brightness = out.brightness_pct;
                        app.settings.volume_ddb = app.volume_db() * 10;
                        host.save_settings(&app.settings);
                        if out.poweroff_requested {
                            poweroff_on_exit = true;
                            break 'app_loop;
                        }
                        if out.quit_requested {
                            break 'app_loop;
                        }
                        if out.minimize_requested && host.is_linux_brick() {
                            app.clear_transient_inputs(&mut host);
                            app.sync_queue_from_host(&mut host);
                            enter_headless_mode(
                                &mut headless,
                                &mut headless_paused_since_ms,
                                &mut sdl,
                                &mut daemon_ctrl,
                                &host,
                            );
                            continue 'app_loop;
                        }
                    }
                    Err(err) => {
                        if let Some(ref mut ui) = sdl.ui {
                            ui.hud_toast("view_err", &err, 2200, app.clock_ms);
                        }
                    }
                }
                app.clear_transient_inputs(&mut host);
                prev_frame_ms = sdl_ticks_ms();
                last_user_input_ms = prev_frame_ms;
            }
            HostModalRequest::MinimizeToBackground => {
                if host.is_linux_brick() {
                    enter_headless_mode(
                        &mut headless,
                        &mut headless_paused_since_ms,
                        &mut sdl,
                        &mut daemon_ctrl,
                        &host,
                    );
                }
            }
            HostModalRequest::QuitApp { poweroff } => {
                poweroff_on_exit = poweroff;
                break 'app_loop;
            }
        }
    }

    // 5. Clean Shutdown: save `.resume.cfg` & `config.cfg`, close GL/SDL, stop `AudioEngine`, clean `/tmp/uipod.sock`
    host.video_stop();
    host.persist_resume_queue();
    host.save_settings(&app.settings);
    chord_poller.close_all();
    sdl.destroy_for_headless();
    hw_backlight_on();
    drop(host);
    shutdown_active_engine();
    daemon_ctrl.on_exit();

    if poweroff_on_exit {
        hw_safe_poweroff();
    }
    0
}

pub(crate) fn dispatch_remote_media_batch(
    batch: &crate::sdl_sys::PolledInputBatch,
    host: &mut SdlNativeHost,
) {
    if batch.remote_pause {
        host.set_playing(false);
    } else if batch.remote_play {
        host.set_playing(true);
    } else if batch.remote_play_pause {
        let playing = host.audio_engine().audible_state().status == PlaybackStatus::Playing;
        host.set_playing(!playing);
    }
    if batch.remote_next {
        host.next_track(false);
    }
    if batch.remote_prev {
        host.prev_track();
    }
}

fn enter_headless_mode(
    headless: &mut bool,
    headless_paused_since_ms: &mut Option<u64>,
    sdl: &mut SdlDisplayContext,
    daemon_ctrl: &mut DaemonController,
    host: &SdlNativeHost,
) {
    // Step 1: Synchronously fade out & close `hw:0,0`, restore `hw:audiocodec` while silent,
    // and reopen `"Playback"` (`dmix`) at `gain = 0.0` BEFORE SDL teardown or `DETACHED` IPC
    // so NextUI / `launch.sh` cannot raise hardware codec gain while foreground PCM is in flight.
    set_headless_flag(true);
    host.audio_engine().begin_background_handoff(true);
    host.persist_resume_queue();
    sdl.drain_release_before_minimize(250);
    hw_backlight_on();
    sdl.destroy_for_headless();
    daemon_ctrl.detach_client();
    *headless = true;
    *headless_paused_since_ms = None;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::Path;
    use uipod_core::btn;

    use crate::runtime_state::TEST_HOST_SERIAL as TEST_STUB_SERIAL;

    fn write_test_wav_pcm16_tone(path: &Path, sample_rate: u32, duration_ms: u32, freq_hz: f32) {
        let frames = ((sample_rate as u64 * duration_ms as u64) / 1000) as usize;
        let data_bytes = (frames * 4) as u32;
        let riff_len = 36 + data_bytes;
        let mut buf = Vec::with_capacity(44 + data_bytes as usize);
        buf.extend_from_slice(b"RIFF");
        buf.extend_from_slice(&riff_len.to_le_bytes());
        buf.extend_from_slice(b"WAVEfmt ");
        buf.extend_from_slice(&16u32.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&2u16.to_le_bytes());
        buf.extend_from_slice(&sample_rate.to_le_bytes());
        buf.extend_from_slice(&(sample_rate * 4).to_le_bytes());
        buf.extend_from_slice(&4u16.to_le_bytes());
        buf.extend_from_slice(&16u16.to_le_bytes());
        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&data_bytes.to_le_bytes());
        for i in 0..frames {
            let t = i as f32 / sample_rate as f32;
            let s = ((2.0 * std::f32::consts::PI * freq_hz * t).sin() * 14_000.0) as i16;
            buf.extend_from_slice(&s.to_le_bytes());
            buf.extend_from_slice(&s.to_le_bytes());
        }
        fs::write(path, buf).unwrap();
    }

    fn write_test_wav_beats(path: &Path, sample_rate: u32, duration_ms: u32, bpm: f32, tone_hz: f32) {
        let frames = ((sample_rate as u64 * duration_ms as u64) / 1000) as usize;
        let data_bytes = (frames * 4) as u32;
        let riff_len = 36 + data_bytes;
        let beat_p = (sample_rate as f32) * 60.0 / bpm;
        let mut buf = Vec::with_capacity(44 + data_bytes as usize);
        buf.extend_from_slice(b"RIFF");
        buf.extend_from_slice(&riff_len.to_le_bytes());
        buf.extend_from_slice(b"WAVEfmt ");
        buf.extend_from_slice(&16u32.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&2u16.to_le_bytes());
        buf.extend_from_slice(&sample_rate.to_le_bytes());
        buf.extend_from_slice(&(sample_rate * 4).to_le_bytes());
        buf.extend_from_slice(&4u16.to_le_bytes());
        buf.extend_from_slice(&16u16.to_le_bytes());
        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&data_bytes.to_le_bytes());
        for i in 0..frames {
            let t = i as f32 / sample_rate as f32;
            let carrier = 0.25 * (2.0 * std::f32::consts::PI * tone_hz * t).sin();
            let in_b = (i as f32) % beat_p;
            let kick = if in_b < (sample_rate as f32) * 0.05 {
                let kt = in_b / sample_rate as f32;
                0.55 * (-kt * 45.0).exp() * (2.0 * std::f32::consts::PI * 65.0 * kt).sin()
            } else {
                0.0
            };
            let s = ((carrier + kick).clamp(-0.95, 0.95) * 24_000.0) as i16;
            buf.extend_from_slice(&s.to_le_bytes());
            buf.extend_from_slice(&s.to_le_bytes());
        }
        fs::write(path, buf).unwrap();
    }

    fn write_test_cover_bmp(path: &Path, w: u32, h: u32, rgb: [u8; 3]) {
        let row_stride = ((w as usize * 3) + 3) & !3;
        let pixel_bytes = row_stride * (h as usize);
        let total = 54 + pixel_bytes;
        let mut bmp = vec![0u8; total];
        bmp[0..2].copy_from_slice(b"BM");
        bmp[2..6].copy_from_slice(&(total as u32).to_le_bytes());
        bmp[10..14].copy_from_slice(&54u32.to_le_bytes());
        bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
        bmp[18..22].copy_from_slice(&(w as i32).to_le_bytes());
        bmp[22..26].copy_from_slice(&(h as i32).to_le_bytes());
        bmp[26..28].copy_from_slice(&1u16.to_le_bytes());
        bmp[28..30].copy_from_slice(&24u16.to_le_bytes());
        for y in 0..h as usize {
            let row = &mut bmp[54 + y * row_stride..54 + (y + 1) * row_stride];
            for x in 0..w as usize {
                row[x * 3] = rgb[2];
                row[x * 3 + 1] = rgb[1];
                row[x * 3 + 2] = rgb[0];
            }
        }
        fs::write(path, bmp).unwrap();
    }

    #[test]
    fn sdl_native_host_drives_uipod_app_headless_and_persists_state() {
        let _guard = TEST_STUB_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = std::env::temp_dir().join(format!("uipod_host_sdl_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let paths = HostPaths::for_root(&tmp);
        let music_dir = paths.sdcard_root.join("Music");
        fs::create_dir_all(&music_dir).unwrap();

        let p1 = music_dir.join("Track01.wav");
        let p2 = music_dir.join("Track02.wav");
        write_test_wav_pcm16_tone(&p1, 16_000, 20_000, 440.0);
        write_test_wav_pcm16_tone(&p2, 16_000, 20_000, 550.0);

        let mut host = SdlNativeHost::new(paths.clone());
        let mut app = UIPodApp::from_host(&mut host);

        app.button_down(btn::DOWN, &host);
        app.button_up(btn::DOWN, &mut host);
        app.step_headless(1.0 / 60.0, &mut host);

        app.set_language(true, &mut host);
        assert!(app.is_uk());
        assert!(paths.config_cfg_path().exists());

        let tracks = vec![
            runtime_state::build_minimal_track_item(&p1.to_string_lossy()),
            runtime_state::build_minimal_track_item(&p2.to_string_lossy()),
        ];
        host.play_queue(&tracks, 0, 12_500);
        let _ = runtime_state::test_step_audio_ms(40);
        let tel = host.audio_telemetry();
        assert!(tel.playing);
        assert_eq!(tel.queue_len, 2);
        assert!(
            (12_480..=12_600).contains(&tel.pos_ms),
            "expected ~12_500ms, got {}",
            tel.pos_ms
        );

        host.next_track(true);
        let _ = runtime_state::test_step_audio_ms(40);
        let tel2 = host.audio_telemetry();
        assert_eq!(tel2.queue_index, 1);
        assert!(paths.resume_cfg_path().exists());

        drop(host);
        shutdown_active_engine();
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn audio_engine_headless_smoke_completes_under_300ms() {
        let _guard = TEST_STUB_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let elapsed_ms = run_audio_engine_smoke()
            .expect("AudioEngine headless smoke + 100x telemetry must complete < 300ms");
        assert!(elapsed_ms < 300, "took {elapsed_ms}ms");
    }

    #[test]
    fn tick_maintenance_and_cold_backlight_on_perform_zero_per_frame_hw_io() {
        let _guard = TEST_STUB_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = std::env::temp_dir().join(format!(
            "uipod_host_sdl_throttle_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);
        let paths = HostPaths::for_root(&tmp);
        fs::create_dir_all(&paths.sdcard_root).unwrap();

        let mut host = SdlNativeHost::new(paths);
        let mut app = UIPodApp::from_host(&mut host);

        hw_bridge::reset_stub_hw_counters();

        hw_backlight_on();
        hw_backlight_on();
        let (bl_writes_cold, _) = hw_bridge::stub_hw_counters();
        assert_eq!(
            bl_writes_cold, 0,
            "hw_backlight_on must be a strict no-op when panel is not dark"
        );

        hw_bridge::hw_backlight_off();
        assert!(hw_bridge::hw_is_panel_dark());
        hw_backlight_on();
        assert!(!hw_bridge::hw_is_panel_dark());
        hw_backlight_on();
        let (bl_writes_after_wake, _) = hw_bridge::stub_hw_counters();
        assert_eq!(bl_writes_after_wake, 1);

        hw_bridge::reset_stub_hw_counters();
        for _ in 0..60 {
            host.tick_maintenance();
            let _ = host.battery_status();
            let _ = host.usb_mtp_active();
            let _ = host.audio_sink_kind();
            let _ = host.charge_limit_pct();
            app.step_headless(1.0 / 60.0, &mut host);
        }
        let (_, hw_reads_60f) = hw_bridge::stub_hw_counters();
        assert_eq!(host.maint_tick_count(), 60);
        assert_eq!(host.hw_poll_count(), 0);
        assert_eq!(hw_reads_60f, 0);

        drop(host);
        shutdown_active_engine();
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn four_track_auto_advance_no_2s_skip_loop_live_metadata_and_repeat_modes() {
        let _guard = TEST_STUB_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = std::env::temp_dir().join(format!(
            "uipod_multitrack_advance_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);
        let paths = HostPaths::for_root(&tmp);

        let colors: [[u8; 3]; 3] = [[220, 30, 40], [30, 190, 70], [40, 90, 230]];
        let titles = ["Track One", "Track Two", "Track Three"];
        let freqs = [330.0f32, 440.0, 550.0];
        let mut queue = Vec::new();
        for i in 0..3 {
            let dir = paths.sdcard_root.join(format!("Album{}", i + 1));
            fs::create_dir_all(&dir).unwrap();
            let wav = dir.join(format!("0{}_song.wav", i + 1));
            write_test_wav_pcm16_tone(&wav, 48_000, 1_500, freqs[i]);
            write_test_cover_bmp(&dir.join("cover.bmp"), 320, 200, colors[i]);
            let mut ti = runtime_state::build_minimal_track_item(&wav.to_string_lossy());
            ti.title = titles[i].to_string();
            ti.artist = "Test Artist".to_string();
            ti.album = format!("Album {}", i + 1);
            ti.codec = "WAV".to_string();
            ti.duration_ms = 1_500;
            queue.push(ti);
        }

        let mut host = SdlNativeHost::new(paths);
        let mut app = UIPodApp::from_host(&mut host);
        assert!(host.handles_native_auto_advance());

        app.settings.repeat_mode = 0; // Repeat Off
        app.settings.dsp.dj_mode = 0; // 0-sample gapless
        host.save_settings(&app.settings);

        host.play_queue(&queue, 0, 0);
        let samples0 = runtime_state::test_step_audio_ms(100);
        let rms0: f32 =
            (samples0.iter().map(|s| s * s).sum::<f32>() / (samples0.len().max(1) as f32)).sqrt();
        assert!(rms0 > 0.05, "Track 1 must render non-silent audio (rms={rms0})");

        let tel0 = host.audio_telemetry();
        app.sync_from_telemetry(tel0);
        app.jump_to_screen("now_playing", &mut host, None, None);

        // Step across all 3 tracks through REAL `AudioEngine` + `NullTestSink`!
        let mut seen_idx = vec![app.last_telemetry.queue_index];
        for _ in 0..48 {
            let _ = runtime_state::test_step_audio_ms(100);
            let tel = host.audio_telemetry();
            app.sync_from_telemetry(tel.clone());
            app.step_headless(0.10, &mut host);
            if tel.playing {
                if seen_idx.last().copied() != Some(tel.queue_index) {
                    seen_idx.push(tel.queue_index);
                }
                assert_eq!(tel.title, titles[tel.queue_index]);
                let art = tel.album_art_rgb.as_ref().expect("256x256 cover art loaded");
                assert_eq!(art.len(), 256 * 256 * 3);
                assert_eq!(&art[0..3], &colors[tel.queue_index]);
            } else {
                break;
            }
        }
        assert_eq!(seen_idx, vec![0, 1, 2], "must transition gaplessly 0 -> 1 -> 2");
        assert!(!app.audio_playing, "must stop cleanly at EOF under Repeat Off");

        // Verify Repeat All (`1`) wraps Track 3 -> Track 1, and Repeat One (`2`) loops Track 1!
        app.settings.repeat_mode = 1;
        host.save_settings(&app.settings);
        host.play_queue(&queue, 2, 0);
        let _ = runtime_state::test_step_audio_ms(1_700);
        let tel_wrap = host.audio_telemetry();
        app.sync_from_telemetry(tel_wrap);
        assert!(app.audio_playing);
        assert_eq!(app.last_telemetry.queue_index, 0);
        assert_eq!(app.last_telemetry.title, "Track One");

        app.settings.repeat_mode = 2;
        host.save_settings(&app.settings);
        let _ = runtime_state::test_step_audio_ms(1_600);
        let tel_rep1 = host.audio_telemetry();
        app.sync_from_telemetry(tel_rep1);
        assert_eq!(app.last_telemetry.queue_index, 0, "Repeat One auto-advance stays on Track 1");

        // Manual Right tap in Repeat One advances to Track 2!
        app.button_down(btn::RIGHT, &host);
        app.button_up(btn::RIGHT, &mut host);
        app.step_headless(0.02, &mut host);
        let _ = runtime_state::test_step_audio_ms(60);
        let tel_manual = host.audio_telemetry();
        app.sync_from_telemetry(tel_manual);
        assert_eq!(app.last_telemetry.queue_index, 1);

        // Scrub-mute flag engages on Right hold via `AudioEngine::scrubbing_dir()`!
        app.settings.dsp.tape_enabled = false;
        app.button_down(btn::RIGHT, &host);
        for _ in 0..25 {
            app.step_headless(0.02, &mut host);
        }
        assert_eq!(host.audio_engine().scrubbing_dir(), 1);
        app.button_up(btn::RIGHT, &mut host);
        assert_eq!(host.audio_engine().scrubbing_dir(), 0);

        drop(host);
        shutdown_active_engine();
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn deleted_or_empty_folders_txt_yields_zero_roots_and_zero_scan_on_boot() {
        let _guard = TEST_STUB_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = std::env::temp_dir().join(format!(
            "uipod_empty_folders_boot_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);
        let paths = HostPaths::for_root(&tmp);

        let default_music = paths.sdcard_root.join("Music");
        fs::create_dir_all(&default_music).unwrap();
        write_test_wav_pcm16_tone(&default_music.join("Unsolicited.wav"), 8_000, 2_000, 440.0);

        let _ = fs::remove_file(paths.data_dir.join("folders.txt"));
        assert!(storage::load_library_folders(&paths, 0).is_empty());

        fs::write(
            paths.rb_dir.join("folders.txt"),
            format!("{}\n", default_music.to_string_lossy()),
        )
        .unwrap();
        storage::migrate_legacy_userdata_files(&paths.rb_dir, &paths.data_dir);
        assert!(!paths.rb_dir.join("folders.txt").exists());
        assert_eq!(storage::load_library_folders(&paths, 0).len(), 1);

        fs::remove_file(paths.data_dir.join("folders.txt")).unwrap();
        assert!(storage::load_library_folders(&paths, 0).is_empty());

        runtime_state::with_runtime(|rt| {
            rt.merged_cache = None;
            rt.lib_coord.clear_empty();
        });

        let t0 = std::time::Instant::now();
        let mut host = SdlNativeHost::new(paths.clone());
        let cold_new_ms = t0.elapsed().as_millis();
        assert!(cold_new_ms < 150, "SdlNativeHost::new took {cold_new_ms}ms");

        host.start_initial_library_scan();
        assert!(host.list_library_folders(0).is_empty());
        assert!(!paths.data_dir.join("folders.txt").exists());

        let prog = runtime_state::with_runtime(|rt| rt.lib_coord.progress());
        assert!(!prog.is_scanning);
        assert_eq!(prog.scanned_files, 0);
        assert!(
            host.library_songs(&uipod_core::LibrarySongFilter::default())
                .is_empty()
        );

        drop(host);
        shutdown_active_engine();
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn folder_picker_hold_a_ux_zero_synthetic_row_persists_and_scans() {
        let _guard = TEST_STUB_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = std::env::temp_dir().join(format!(
            "uipod_folder_picker_scan_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);
        let paths = HostPaths::for_root(&tmp);

        let music_dir = paths.sdcard_root.join("MyMusic");
        let album_dir = music_dir.join("Campfire");
        fs::create_dir_all(&album_dir).unwrap();
        write_test_wav_pcm16_tone(&album_dir.join("01 - Dayvan Cowboy.wav"), 8_000, 3_000, 330.0);
        write_test_wav_pcm16_tone(&album_dir.join("02 - Chromakey Dreamcoat.WAV"), 8_000, 3_500, 440.0);

        runtime_state::with_runtime(|rt| {
            rt.merged_cache = None;
            rt.lib_coord.clear_empty();
        });

        let mut host = SdlNativeHost::new(paths.clone());
        let mut app = UIPodApp::from_host(&mut host);

        app.stack.push(uipod_core::Screen::SettingsMenu { sel: 4 });
        app.stack.push(uipod_core::Screen::LibraryMenu { sel: 0 });
        app.stack
            .push(uipod_core::Screen::LibraryFolderList { kind: 0, sel: 0 });

        app.button_down(btn::A, &host);
        app.button_up(btn::A, &mut host);
        app.step_headless(0.02, &mut host);

        let subdirs: Vec<_> = host
            .list_dir(&paths.sdcard_root.to_string_lossy())
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == uipod_core::FsEntryKind::Dir && e.path != "@plugins_hub")
            .collect();
        let dir_pos = subdirs
            .iter()
            .position(|e| e.name == "MyMusic")
            .expect("MyMusic subdir listed");
        for _ in 0..dir_pos {
            app.button_down(btn::DOWN, &host);
            app.button_up(btn::DOWN, &mut host);
            app.step_headless(0.02, &mut host);
        }

        // Hold A >= 650 ms adds `MyMusic`
        app.button_down(btn::A, &host);
        for _ in 0..35 {
            app.step_headless(0.02, &mut host);
        }
        app.button_up(btn::A, &mut host);
        app.step_headless(0.02, &mut host);

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while std::time::Instant::now() < deadline {
            app.step_headless(0.02, &mut host);
            if host
                .library_songs(&uipod_core::LibrarySongFilter::default())
                .len()
                == 2
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }

        assert_eq!(
            host.library_songs(&uipod_core::LibrarySongFilter::default())
                .len(),
            2
        );

        drop(host);
        shutdown_active_engine();
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn play_next_2s_before_eof_invalidates_lookahead_and_persists_custom_queue() {
        let _guard = TEST_STUB_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = std::env::temp_dir().join(format!(
            "uipod_lookahead_play_next_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);
        let paths = HostPaths::for_root(&tmp);

        let alb_dir = paths.sdcard_root.join("Discovery");
        let folder_dir = paths.sdcard_root.join("SynthFolder");
        let single_dir = paths.sdcard_root.join("Singles");
        fs::create_dir_all(&alb_dir).unwrap();
        fs::create_dir_all(&folder_dir).unwrap();
        fs::create_dir_all(&single_dir).unwrap();

        let mut album_tracks = Vec::new();
        for i in 1..=5 {
            let p = alb_dir.join(format!("T{i}.wav"));
            write_test_wav_pcm16_tone(&p, 24_000, 4_000, 300.0 + (i as f32) * 40.0);
            let mut ti = runtime_state::build_minimal_track_item(&p.to_string_lossy());
            ti.title = format!("T{i}");
            ti.artist = "Daft Punk".to_string();
            ti.album = "Discovery".to_string();
            ti.codec = "WAV".to_string();
            ti.duration_ms = 4_000;
            album_tracks.push(ti);
        }
        let mut f_uris = Vec::new();
        for i in 1..=3 {
            let p = folder_dir.join(format!("F{i}.wav"));
            write_test_wav_pcm16_tone(&p, 24_000, 4_000, 520.0 + (i as f32) * 30.0);
            f_uris.push(p.to_string_lossy().into_owned());
        }
        fs::write(folder_dir.join("rom.gsflib"), b"GSF_BANK").unwrap();
        fs::write(folder_dir.join("synth.sf2"), b"RIFF_SF2").unwrap();

        let s1_path = single_dir.join("S1.wav");
        write_test_wav_pcm16_tone(&s1_path, 24_000, 4_000, 660.0);

        let mut host = SdlNativeHost::new(paths.clone());
        let mut app = UIPodApp::from_host(&mut host);
        app.settings.repeat_mode = 0;
        app.settings.dsp.dj_mode = 0;
        host.save_settings(&app.settings);

        let entries: Vec<uipod_core::QueueEntry> = album_tracks
            .iter()
            .cloned()
            .map(uipod_core::QueueEntry::from_track)
            .collect();
        app.queue
            .set_from_source_seeded(entries, 1, false, 42, Some("Discovery".to_string()));
        let initial_items = app.queue.to_track_items();
        host.play_queue(&initial_items, 1, 0);
        host.sync_queue_state(&initial_items, 1, Some("Discovery"), false);

        // Advance `2_500 ms` into `T2` so real `AudioEngine` `DecodeWorker` has ALREADY prefilled `T3` into `Deck B`!
        let _ = runtime_state::test_step_audio_ms(2_500);
        assert_ne!(
            host.audio_engine().deck_b_prefilled_track_id(),
            0,
            "Deck B must have prefilled T3 before Play Next swap"
        );
        let tel0 = host.audio_telemetry();
        app.sync_from_telemetry(tel0);
        assert_eq!(app.last_telemetry.title, "T2");

        // Trigger `Hold A -> Play Next` on `SynthFolder` (`F1..F3`) and `Add to Queue` on `S1`!
        let root_entries = host
            .list_dir(&paths.sdcard_root.to_string_lossy())
            .unwrap();
        let synth_sel = root_entries
            .iter()
            .position(|e| e.name == "SynthFolder")
            .expect("SynthFolder visible");
        app.stack.push(uipod_core::Screen::Browse {
            path: paths.sdcard_root.to_string_lossy().into_owned(),
            sel: synth_sel,
        });
        app.button_long_press(btn::A, &mut host, None);
        for _ in 0..2 {
            app.button_down(btn::DOWN, &host);
            app.button_up(btn::DOWN, &mut host);
            app.step_headless(0.016, &mut host);
        }
        app.button_down(btn::A, &host);
        app.button_up(btn::A, &mut host);
        app.step_headless(0.016, &mut host);

        app.stack.push(uipod_core::Screen::Browse {
            path: single_dir.to_string_lossy().into_owned(),
            sel: 0,
        });
        app.button_long_press(btn::A, &mut host, None);
        for _ in 0..2 {
            app.button_down(btn::DOWN, &host);
            app.button_up(btn::DOWN, &mut host);
            app.step_headless(0.016, &mut host);
        }
        app.button_down(btn::A, &host);
        app.button_up(btn::A, &mut host);
        app.step_headless(0.016, &mut host);

        let expected_uris = vec![
            album_tracks[0].uri.clone(),
            album_tracks[1].uri.clone(),
            f_uris[0].clone(),
            f_uris[1].clone(),
            f_uris[2].clone(),
            album_tracks[2].uri.clone(),
            album_tracks[3].uri.clone(),
            album_tracks[4].uri.clone(),
            s1_path.to_string_lossy().into_owned(),
        ];
        assert_eq!(
            app.queue
                .entries()
                .iter()
                .map(|e| e.uri.clone())
                .collect::<Vec<_>>(),
            expected_uris
        );

        // Advance remaining `1_800 ms` across `T2` EOF -> `F1` MUST play next instead of stale `T3`!
        let _ = runtime_state::test_step_audio_ms(1_800);
        let tel_next = host.audio_telemetry();
        app.sync_from_telemetry(tel_next);
        assert_eq!(
            app.last_telemetry.current_uri, f_uris[0],
            "UpdateUpcomingQueue must hot-swap Deck B so F1 plays next instead of T3"
        );
        assert_eq!(app.queue.current_index(), 2);

        // Verify `.resume.cfg` persistence across a fresh cold boot!
        host.persist_resume_queue();
        drop(host);
        shutdown_active_engine();
        runtime_state::with_runtime(|rt| rt.set_ordered_queue(Vec::new(), 0, None));

        let mut cold_host = SdlNativeHost::new(paths);
        let mut cold_app = UIPodApp::from_host(&mut cold_host);
        assert!(cold_host.restore_resume_queue_if_present().is_some());
        cold_app.sync_queue_from_host(&mut cold_host);
        assert_eq!(
            cold_app
                .queue
                .entries()
                .iter()
                .map(|e| e.uri.clone())
                .collect::<Vec<_>>(),
            expected_uris
        );
        assert_eq!(cold_app.queue.current_index(), 2);

        drop(cold_host);
        shutdown_active_engine();
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn music_quiz_frozen_queue_snapshot_0_2_10_tracks_and_100pct_exit_restoration() {
        let _guard = TEST_STUB_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = std::env::temp_dir().join(format!(
            "uipod_quiz_queue_restore_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);
        let paths = HostPaths::for_root(&tmp);
        let music_dir = paths.sdcard_root.join("QuizTracks");
        fs::create_dir_all(&music_dir).unwrap();

        let mut all_tracks = Vec::new();
        for i in 1..=12 {
            let p = music_dir.join(format!("Song_{i:02}.wav"));
            write_test_wav_pcm16_tone(&p, 16_000, 4_000, 300.0 + (i as f32) * 20.0);
            let mut ti = runtime_state::build_minimal_track_item(&p.to_string_lossy());
            ti.title = format!("Song {i:02}");
            ti.artist = format!("Artist {:02}", (i % 6) + 1);
            ti.album = "Quiz Album".to_string();
            ti.codec = "WAV".to_string();
            ti.duration_ms = 4_000;
            all_tracks.push(ti);
        }

        let mut host = SdlNativeHost::new(paths);
        let mut app = UIPodApp::from_host(&mut host);

        host.stop();
        host.sync_queue_state(&[], 0, None, false);
        plugin_host::with_frozen_plugin_queue_session(&host, |api| {
            let ctx = unsafe { uipod_plugin_sdk::HostContext::from_raw(api) };
            assert_eq!(ctx.queue_music_count(), 0);
        });

        let two_q = all_tracks[0..2].to_vec();
        host.play_queue(&two_q, 1, 1_250);
        host.sync_queue_state(&two_q, 1, Some("@custom"), false);
        let _ = runtime_state::test_step_audio_ms(20);
        host.set_playing(false);
        let paused_pos = host.audio_telemetry().pos_ms;
        plugin_host::with_frozen_plugin_queue_session(&host, |api| {
            let ctx = unsafe { uipod_plugin_sdk::HostContext::from_raw(api) };
            assert_eq!(ctx.queue_music_count(), 2);
            assert!(ctx.audio_play_track(&all_tracks[11].uri, 800));
            assert_eq!(ctx.queue_music_count(), 2);
            ctx.audio_stop();
        });
        host.audio_engine().sync_commands();
        app.sync_queue_from_host(&mut host);
        assert_eq!(app.queue.len(), 2);
        assert_eq!(app.queue.current_index(), 1);
        assert!((paused_pos.saturating_sub(30)..=paused_pos + 30).contains(&app.last_telemetry.pos_ms));
        assert!(app.last_telemetry.paused);

        let ten_q = all_tracks[0..10].to_vec();
        host.play_queue(&ten_q, 4, 2_100);
        host.sync_queue_state(&ten_q, 4, Some("@custom"), false);
        let _ = runtime_state::test_step_audio_ms(20);
        let play_pos = host.audio_telemetry().pos_ms;
        plugin_host::with_frozen_plugin_queue_session(&host, |api| {
            let ctx = unsafe { uipod_plugin_sdk::HostContext::from_raw(api) };
            assert_eq!(ctx.queue_music_count(), 10);
            for preview_idx in [0usize, 7, 11] {
                assert!(ctx.audio_play_track(&all_tracks[preview_idx].uri, 500));
                assert_eq!(ctx.queue_music_count(), 10);
            }
            ctx.audio_stop();
        });
        let _ = runtime_state::test_step_audio_ms(20);
        app.sync_queue_from_host(&mut host);
        assert_eq!(app.queue.len(), 10);
        assert_eq!(app.queue.current_index(), 4);
        assert!(app.audio_playing);
        assert!((play_pos.saturating_sub(30)..=play_pos + 60).contains(&app.last_telemetry.pos_ms));

        drop(host);
        shutdown_active_engine();
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn dj_4bar_master_tempo_host_timeline_midpoint_switch_and_seek_reanchor() {
        let _guard = TEST_STUB_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = std::env::temp_dir().join(format!(
            "uipod_dj_crossfade_seek_host_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);
        let paths = HostPaths::for_root(&tmp);
        let dir = paths.sdcard_root.join("DJSet");
        fs::create_dir_all(&dir).unwrap();

        let p1 = dir.join("Track1.wav");
        let p2 = dir.join("Track2.wav");
        // Real 36s @ 120 BPM & 24s @ 124 BPM beat tracks decoded through `AudioEngine` + `DualDeckMixer`!
        write_test_wav_beats(&p1, 48_000, 36_000, 120.0, 330.0);
        write_test_wav_beats(&p2, 48_000, 24_000, 124.0, 440.0);

        let t1 = uipod_core::TrackItem {
            id: p1.to_string_lossy().into_owned(),
            uri: p1.to_string_lossy().into_owned(),
            title: "Track One".to_string(),
            artist: "Artist A".to_string(),
            album: "Deck A EP".to_string(),
            codec: "WAV".to_string(),
            duration_ms: 36_000,
            track_num: 1,
            is_cached: true,
            ..Default::default()
        };
        let t2 = uipod_core::TrackItem {
            id: p2.to_string_lossy().into_owned(),
            uri: p2.to_string_lossy().into_owned(),
            title: "Track Two".to_string(),
            artist: "Artist B".to_string(),
            album: "Deck B EP".to_string(),
            codec: "WAV".to_string(),
            duration_ms: 24_000,
            track_num: 1,
            is_cached: true,
            ..Default::default()
        };

        let mut host = SdlNativeHost::new(paths);
        let mut app = UIPodApp::from_host(&mut host);
        app.settings.dsp.dj_mode = 3; // DJ Master Tempo
        app.settings.dsp.dj_length = 0; // 4 Bars (~8_000 ms @ 120 BPM)
        app.settings.dsp.dj_max_stretch = 1; // 10%
        app.settings.repeat_mode = 0;
        host.save_settings(&app.settings);

        let queue = vec![t1.clone(), t2.clone()];
        let entries: Vec<uipod_core::QueueEntry> = queue
            .iter()
            .cloned()
            .map(uipod_core::QueueEntry::from_track)
            .collect();
        app.queue
            .set_from_source_seeded(entries, 0, false, 1, Some("DJSet".to_string()));
        host.play_queue(&queue, 0, 2_000);
        host.sync_queue_state(&queue, 0, Some("DJSet"), false);
        app.jump_to_screen("now_playing", &mut host, None, None);

        let _ = runtime_state::test_step_audio_ms(120);
        let tel_2s = host.audio_telemetry();
        assert!((2_000..=2_250).contains(&tel_2s.pos_ms));

        // 1. Seek forward (`2s -> 20s`) with ZERO backward snap:
        host.seek_ms(20_000);
        let tel_imm = host.audio_telemetry();
        assert_eq!(tel_imm.pos_ms, 20_000, "seek must anchor immediately at 20_000 ms with zero backward snap");

        // 2. Render across the entire DJ Master Tempo 4-bar crossfade (`20s .. 36s` -> Track 2):
        let mut prev_t1_pos = 20_000u32;
        let mut saw_dj_pill = false;
        let mut switched = false;
        for _ in 0..220 {
            let _ = runtime_state::test_step_audio_ms(100);
            let tel = host.audio_telemetry();
            app.sync_from_telemetry(tel.clone());
            if !switched {
                if tel.title == "Track One" {
                    assert!(
                        tel.pos_ms >= 19_950,
                        "Now Playing pos_ms dropped to {} when Deck B opened!",
                        tel.pos_ms
                    );
                    assert!(tel.pos_ms + 25 >= prev_t1_pos);
                    if tel.dj_status_pill.is_some() {
                        saw_dj_pill = true;
                    }
                    prev_t1_pos = tel.pos_ms;
                } else {
                    switched = true;
                    let switch_t2_pos = tel.pos_ms;
                    assert_eq!(tel.title, "Track Two");
                    assert_eq!(tel.queue_index, 1);
                    assert_eq!(app.queue.current_index(), 1);
                    assert!(
                        (2_000..=6_500).contains(&switch_t2_pos),
                        "Expected midpoint Track 2 pos ~4_000ms, got {switch_t2_pos}ms"
                    );
                    break;
                }
            }
        }
        assert!(saw_dj_pill, "Expected DJ status pill during active Master Tempo crossfade");
        assert!(switched, "Expected atomic midpoint metadata switch to Track Two");

        drop(host);
        shutdown_active_engine();
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn visualizer_and_plugin_live_pcm_tap_track_intel_and_dj_mixer_attach_detach() {
        let _guard = TEST_STUB_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = std::env::temp_dir().join(format!(
            "uipod_viz_intel_dj_plugin_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);
        let paths = HostPaths::for_root(&tmp);
        let dir = paths.sdcard_root.join("Rhythm");
        fs::create_dir_all(&dir).unwrap();

        let p1 = dir.join("Pulse128.wav");
        let p2 = dir.join("DeckB128.wav");
        write_test_wav_beats(&p1, 48_000, 8_000, 128.0, 220.0);
        write_test_wav_beats(&p2, 48_000, 8_000, 128.0, 440.0);

        let mut t1 = runtime_state::build_minimal_track_item(&p1.to_string_lossy());
        t1.title = "Pulse 128".to_string();
        t1.duration_ms = 8_000;

        let mut host = SdlNativeHost::new(paths);
        host.play_queue(&[t1], 0, 0);

        // Render 400 ms of real audio + step `tick_live_intel`
        for step in 1..=10u64 {
            let _ = runtime_state::test_step_audio_ms(40);
            let _ = host.audio_telemetry();
            tick_live_intel(step * 40);
        }

        // 1. Verify `UIPodPluginApi::audio_read_pcm` & `audio_get_live_telemetry` receive live non-zero PCM & beat/spectrum!
        let api = plugin_host::build_plugin_api_table();
        let ctx = unsafe { uipod_plugin_sdk::HostContext::from_raw(&api) };
        let mut pcm_s16 = [0i16; 512 * 2];
        let got_pcm = ctx.audio_read_pcm(0, &mut pcm_s16);
        assert!(got_pcm >= 256, "expected >= 256 live PCM frames, got {got_pcm}");
        let pcm_rms: f64 = (pcm_s16[..got_pcm * 2]
            .iter()
            .map(|&s| (s as f64) * (s as f64))
            .sum::<f64>()
            / ((got_pcm * 2) as f64))
            .sqrt();
        assert!(pcm_rms > 500.0, "expected non-zero live PCM tap RMS, got {pcm_rms}");

        let live = ctx.audio_live_telemetry().expect("live telemetry available");
        assert_eq!(live.status, 1);
        assert!(live.vu_l > 0.01, "expected non-zero live vu_l, got {}", live.vu_l);

        // 2. Verify `DJ Mixer` (`ManualDjCore`) attaches, renders live Dual-Deck audio, reports telemetry, and detaches cleanly!
        assert!(ctx.dj_session_acquire());
        let c_p2 = std::ffi::CString::new(p2.to_string_lossy().as_bytes()).unwrap();
        assert!(unsafe { (api.dj_deck_load)(1, c_p2.as_ptr(), false) });
        (api.dj_deck_set_playing)(0, true, false);
        (api.dj_deck_set_playing)(1, true, false);
        (api.dj_set_crossfader)(0.5, true);

        let dj_samples = runtime_state::test_step_audio_ms(120);
        let dj_rms: f32 =
            (dj_samples.iter().map(|s| s * s).sum::<f32>() / (dj_samples.len().max(1) as f32)).sqrt();
        assert!(dj_rms > 0.01, "attached ManualDjCore must render non-silent mixed f32 audio (rms={dj_rms})");

        let mut dj_tel = uipod_plugin_sdk::PluginDjTelemetry::default();
        assert!(unsafe { (api.dj_get_telemetry)(&mut dj_tel) });
        assert_eq!(dj_tel.session_active, 1);
        assert_eq!(dj_tel.decks[1].loaded, 1);

        ctx.dj_session_release();
        // Resume normal playback after DJ Mixer detach -> zero glitch!
        host.set_playing(true);
        let post_samples = runtime_state::test_step_audio_ms(80);
        let post_rms: f32 = (post_samples.iter().map(|s| s * s).sum::<f32>()
            / (post_samples.len().max(1) as f32))
        .sqrt();
        assert!(post_rms > 0.01, "normal AudioEngine playback must resume cleanly after DJ detach");

        drop(host);
        shutdown_active_engine();
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn real_c_adx_codec_plugin_dlopen_decodes_nonsilent_f32_through_host_audio_engine() {
        let _guard = TEST_STUB_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = std::env::temp_dir().join(format!(
            "uipod_real_adx_codec_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);
        let paths = HostPaths::for_root(&tmp);
        let codecs_dir = paths.rb_dir.join("codecs");
        fs::create_dir_all(&codecs_dir).unwrap();

        // 1. Compile the REAL `lib/rbcodec/codecs/adx.c` + `codec_crt0.c` + `codeclib.c` + `fixedpoint.c`
        //    against our decoupled headers (`rbcodecconfig.h` & `codecs.h`, zero `dsp/` or `kernel/`)!
        let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        let autoconf_dir = tmp.join("inc");
        fs::create_dir_all(&autoconf_dir).unwrap();
        fs::write(
            autoconf_dir.join("autoconf.h"),
            "#ifndef AUTOCONF_H\n#define AUTOCONF_H\n#define RETRO_HANDHELD 1\n#define ROCKBOX_LITTLE_ENDIAN 1\n#define APPLICATION 1\n#include \"config/retro-handheld.h\"\n#endif\n",
        )
        .unwrap();
        // Provide portable `<endian.h>` shim in `autoconf_dir` for macOS host `cc`
        fs::write(autoconf_dir.join("endian.h"), "/* host test endian.h shim */\n").unwrap();

        let out_codec = codecs_dir.join("adx.codec");
        let status = std::process::Command::new("cc")
            .args([
                "-shared",
                "-fPIC",
                "-O2",
                "-DROCKBOX",
                "-DMEMORYSIZE=64",
                "-DTARGET_ID=122",
                "-DCODEC",
                "-Wno-unused-parameter",
                "-Wno-sign-compare",
            ])
            .arg(format!("-I{}", autoconf_dir.display()))
            .arg(format!("-I{}", repo_root.join("firmware/export").display()))
            .arg(format!("-I{}", repo_root.join("firmware/include").display()))
            .arg(format!("-I{}", repo_root.join("firmware/target/hosted").display()))
            .arg(format!("-I{}", repo_root.join("firmware/target/hosted/sdl").display()))
            .arg(format!("-I{}", repo_root.join("apps").display()))
            .arg(format!("-I{}", repo_root.join("lib/rbcodec").display()))
            .arg(format!("-I{}", repo_root.join("lib/rbcodec/metadata").display()))
            .arg(format!("-I{}", repo_root.join("lib/rbcodec/codecs").display()))
            .arg(format!("-I{}", repo_root.join("lib/rbcodec/codecs/lib").display()))
            .arg(format!("-I{}", repo_root.join("lib/fixedpoint").display()))
            .arg(repo_root.join("lib/rbcodec/codecs/codec_crt0.c"))
            .arg(repo_root.join("lib/rbcodec/codecs/lib/codeclib.c"))
            .arg(repo_root.join("lib/fixedpoint/fixedpoint.c"))
            .arg(repo_root.join("lib/rbcodec/codecs/adx.c"))
            .arg("-o")
            .arg(&out_codec)
            .status()
            .expect("host C compiler `cc` must run");
        assert!(status.success(), "compiling real adx.codec failed");
        assert!(out_codec.is_file());

        // 2. Synthesize a valid CRI ADX type-04 mono 44.1 kHz ADPCM file (`0x38`-byte header + 400 blocks)
        let adx_path = paths.sdcard_root.join("sonic_stage.adx");
        let num_blocks = 400usize; // 400 * 32 = 12_800 samples (~290 ms @ 44.1 kHz)
        let total_samples = (num_blocks * 32) as u32;
        let mut adx = vec![0u8; 0x38 + num_blocks * 18];
        adx[0] = 0x80;
        adx[1] = 0x00;
        adx[2] = 0x00;
        adx[3] = 0x34; // chanstart = 0x34 + 4 = 0x38 (>= 0x38 so `request_buffer(0x38)` succeeds)
        adx[4] = 0x03; // standard ADX ADPCM
        adx[5] = 18;   // 18-byte frame
        adx[6] = 4;    // 4-bit ADPCM
        adx[7] = 1;    // 1 channel (mono -> expanded to stereo)
        adx[8..12].copy_from_slice(&44_100u32.to_be_bytes());
        adx[12..16].copy_from_slice(&total_samples.to_be_bytes());
        adx[0x10..0x14].copy_from_slice(&[0x01, 0xF4, 0x04, 0x00]); // cutoff=500, version=04, unencrypted
        adx[0x32..0x38].copy_from_slice(b"(c)CRI"); // chanstart - 6 = 0x38 - 6 = 0x32
        for b in 0..num_blocks {
            let off = 0x38 + b * 18;
            // Scale = 512 (`0x0200`), alternating `+5` / `-5` 4-bit signed nibbles (`0x5B`) -> strong audible square/tone!
            adx[off] = 0x02;
            adx[off + 1] = 0x00;
            for k in 0..16 {
                adx[off + 2 + k] = if (k & 2) == 0 { 0x55 } else { 0xBB };
            }
        }
        fs::write(&adx_path, adx).unwrap();

        // 3. Play `sonic_stage.adx` through `SdlNativeHost` + `AudioEngine` (`LegacyCodecRunner` `dlopen`)!
        let mut host = SdlNativeHost::new(paths);
        let mut trk = runtime_state::build_minimal_track_item(&adx_path.to_string_lossy());
        trk.title = "Sonic Stage".to_string();
        trk.duration_ms = 290;
        host.play_queue(&[trk], 0, 0);

        let decoded_f32 = runtime_state::test_step_audio_ms(180);
        let rms: f32 = (decoded_f32.iter().map(|s| s * s).sum::<f32>()
            / (decoded_f32.len().max(1) as f32))
        .sqrt();
        assert!(
            rms > 0.01,
            "real dlopen adx.codec must decode non-silent f32 audio through LegacyCodecRunner (rms={rms})"
        );
        let tel = host.audio_telemetry();
        assert_eq!(tel.title, "Sonic Stage");
        assert!(tel.pos_ms >= 100, "expected pos_ms >= 100ms, got {}", tel.pos_ms);

        drop(host);
        shutdown_active_engine();
        let _ = fs::remove_dir_all(&tmp);
    }

    fn push_riff_info_subchunk(dst: &mut Vec<u8>, id: &[u8; 4], value: &str) {
        let mut bytes = value.as_bytes().to_vec();
        bytes.push(0); // NUL-terminated ASCII/UTF-8 string per RIFF INFO spec
        let len = bytes.len() as u32;
        dst.extend_from_slice(id);
        dst.extend_from_slice(&len.to_le_bytes());
        dst.extend_from_slice(&bytes);
        if bytes.len() % 2 != 0 {
            dst.push(0); // RIFF word alignment pad byte
        }
    }

    fn write_test_wav_with_riff_tags(
        path: &Path,
        sample_rate: u32,
        duration_ms: u32,
        freq_hz: f32,
        title: &str,
        artist: &str,
        album: &str,
    ) {
        let frames = ((sample_rate as u64 * duration_ms as u64) / 1000) as usize;
        let data_bytes = (frames * 4) as u32;
        let mut info_payload = Vec::from(&b"INFO"[..]);
        push_riff_info_subchunk(&mut info_payload, b"INAM", title);
        push_riff_info_subchunk(&mut info_payload, b"IART", artist);
        push_riff_info_subchunk(&mut info_payload, b"IPRD", album);

        let list_chunk_total = 8 + info_payload.len() as u32;
        let riff_len = 36 + data_bytes + list_chunk_total;
        let mut buf = Vec::with_capacity((8 + riff_len) as usize);
        buf.extend_from_slice(b"RIFF");
        buf.extend_from_slice(&riff_len.to_le_bytes());
        buf.extend_from_slice(b"WAVEfmt ");
        buf.extend_from_slice(&16u32.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&2u16.to_le_bytes());
        buf.extend_from_slice(&sample_rate.to_le_bytes());
        buf.extend_from_slice(&(sample_rate * 4).to_le_bytes());
        buf.extend_from_slice(&4u16.to_le_bytes());
        buf.extend_from_slice(&16u16.to_le_bytes());
        buf.extend_from_slice(b"LIST");
        buf.extend_from_slice(&(info_payload.len() as u32).to_le_bytes());
        buf.extend_from_slice(&info_payload);
        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&data_bytes.to_le_bytes());
        for i in 0..frames {
            let t = i as f32 / sample_rate as f32;
            let s = ((2.0 * std::f32::consts::PI * freq_hz * t).sin() * 14_000.0) as i16;
            buf.extend_from_slice(&s.to_le_bytes());
            buf.extend_from_slice(&s.to_le_bytes());
        }
        fs::write(path, buf).unwrap();
    }

    #[test]
    fn playlist_m3u8_tag_metadata_and_live_sound_racer_plugin_updates() {
        let _guard = TEST_STUB_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = std::env::temp_dir().join(format!(
            "uipod_playlist_plugin_meta_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);
        let paths = HostPaths::for_root(&tmp);

        // Place tagged audio files OUTSIDE indexed `Media/Music` so `Playlists` must probe tags via `lofty`
        // (and normalize `../ExternalCrate/...` relative `.m3u8` paths).
        let ext_dir = paths.sdcard_root.join("ExternalCrate");
        fs::create_dir_all(&ext_dir).unwrap();
        let raw1 = ext_dir.join("raw_track_file_01.wav");
        let raw2 = ext_dir.join("raw_track_file_02.wav");
        write_test_wav_with_riff_tags(
            &raw1,
            16_000,
            180,
            440.0,
            "Xtal",
            "Aphex Twin",
            "Selected Ambient Works 85-92",
        );
        write_test_wav_with_riff_tags(
            &raw2,
            16_000,
            400,
            554.37,
            "Glue",
            "Bicep",
            "Bicep",
        );

        let pl_dir = paths.playlists_dir.clone();
        fs::create_dir_all(&pl_dir).unwrap();
        let m3u8_body = format!(
            "#EXTM3U\n#EXTINF:0,Fallback Artist - Fallback Title\n{}\n#EXTINF:0,Bicep - Glue\n{}\n",
            raw1.to_string_lossy(),
            raw2.to_string_lossy()
        );
        fs::write(pl_dir.join("LateNightMix.m3u8"), m3u8_body).unwrap();

        runtime_state::with_runtime(|rt| {
            rt.merged_cache = None;
            rt.lib_coord.clear_empty();
        });

        let mut host = SdlNativeHost::new(paths);
        let mut app = UIPodApp::from_host(&mut host);

        // Open `Main -> Playlists -> LateNightMix -> Track 0`
        let pls = host.list_playlists();
        let pl_pos = pls
            .iter()
            .position(|p| p.name == "LateNightMix")
            .expect("LateNightMix playlist listed");
        let mix_pl = &pls[pl_pos];
        let pl_tracks = host.playlist_tracks(&mix_pl.id);
        assert_eq!(pl_tracks.len(), 2);
        assert_eq!(pl_tracks[0].title, "Xtal");
        assert_eq!(pl_tracks[0].artist, "Aphex Twin");
        assert_eq!(pl_tracks[0].album, "Selected Ambient Works 85-92");
        assert_eq!(pl_tracks[1].title, "Glue");
        assert_eq!(pl_tracks[1].artist, "Bicep");
        assert_eq!(pl_tracks[1].album, "Bicep");

        // Row `2 + pl_pos` in `Playlists` (`Queue`, `+ Add Playlist`, then playlists)
        app.stack
            .push(uipod_core::Screen::Playlists { sel: 2 + pl_pos });
        app.button_down(btn::A, &host);
        app.button_up(btn::A, &mut host);
        app.step_headless(0.016, &mut host);
        app.button_down(btn::A, &host);
        app.button_up(btn::A, &mut host);
        app.step_headless(0.016, &mut host);
        let _ = runtime_state::test_step_audio_ms(40);
        let tel1 = host.audio_telemetry();
        app.sync_from_telemetry(tel1.clone());
        assert_eq!(tel1.title, "Xtal");
        assert_eq!(tel1.artist, "Aphex Twin");
        assert_eq!(tel1.album, "Selected Ambient Works 85-92");
        assert_ne!(tel1.title, "raw_track_file_01");

        // Enter `sound_racer` plugin session and verify frame-1 metadata AND live auto-advance update!
        tick_live_intel(40);
        plugin_host::with_frozen_plugin_queue_session_for_plugin(
            &host,
            Some("sound_racer"),
            |api| {
                let ctx = unsafe { uipod_plugin_sdk::HostContext::from_raw(api) };
                let p_tr = ctx
                    .audio_track_info()
                    .expect("frame-1 audio_track_info present");
                assert_eq!(p_tr.title, "Xtal");
                assert_eq!(p_tr.artist, "Aphex Twin");
                assert_ne!(p_tr.path, "");
                let key1 = ctx
                    .audio_live_telemetry()
                    .map(|r| r.track_key_hash)
                    .unwrap_or(0);
                assert_ne!(key1, 0, "live telemetry track_key_hash must be seeded for Track 1");

                // Step `AudioEngine` past Track 1's 180ms EOF so gapless auto-advance promotes Track 2!
                let _ = runtime_state::test_step_audio_ms(260);
                tick_live_intel(300);

                let p_tr2 = ctx
                    .audio_track_info()
                    .expect("post-advance audio_track_info present");
                assert_eq!(p_tr2.title, "Glue");
                assert_eq!(p_tr2.artist, "Bicep");
                assert_ne!(p_tr2.path, p_tr.path);
                let key2 = ctx
                    .audio_live_telemetry()
                    .map(|r| r.track_key_hash)
                    .unwrap_or(0);
                assert_ne!(
                    key2, key1,
                    "live telemetry track_key_hash must update live when AudioEngine advances tracks"
                );
            },
        );

        drop(host);
        shutdown_active_engine();
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn plugin_launch_setup_completes_under_20ms_without_blocking_track_intel() {
        let _guard = TEST_STUB_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = std::env::temp_dir().join(format!(
            "uipod_plugin_latency_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);
        let paths = HostPaths::for_root(&tmp);
        let music_dir = paths.sdcard_root.join("Music");
        fs::create_dir_all(&music_dir).unwrap();

        // 15-second unanalyzed stereo WAV (would take hundreds of ms if synchronously decoded on launch)
        let long_wav = music_dir.join("UnanalyzedMarathon.wav");
        write_test_wav_beats(&long_wav, 44_100, 15_000, 128.0, 220.0);

        let mut host = SdlNativeHost::new(paths);
        let trk = runtime_state::build_minimal_track_item(&long_wav.to_string_lossy());
        host.play_queue(&[trk], 0, 0);
        let _ = runtime_state::test_step_audio_ms(30);

        // 1. Non-rhythm plugin (`tetris`): must launch in < 20 ms with zero blocking decode
        let t0 = std::time::Instant::now();
        plugin_host::with_frozen_plugin_queue_session_for_plugin(&host, Some("tetris"), |_api| {});
        let elapsed_tetris = t0.elapsed();
        assert!(
            elapsed_tetris < std::time::Duration::from_millis(20),
            "tetris launch setup must be < 20ms, took {:?}",
            elapsed_tetris
        );

        // 2. Rhythm plugin (`sound_racer`): must ALSO launch in < 20 ms (async background analysis only!)
        let t1 = std::time::Instant::now();
        plugin_host::with_frozen_plugin_queue_session_for_plugin(
            &host,
            Some("sound_racer"),
            |api| {
                let ctx = unsafe { uipod_plugin_sdk::HostContext::from_raw(api) };
                assert!(ctx.audio_track_info().is_some());
            },
        );
        let elapsed_racer = t1.elapsed();
        assert!(
            elapsed_racer < std::time::Duration::from_millis(20),
            "sound_racer launch setup must be < 20ms, took {:?}",
            elapsed_racer
        );

        drop(host);
        shutdown_active_engine();
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn remote_stream_buffering_flag_instant_mid_buffer_skip_and_lockfree_batch_progress() {
        let _guard = TEST_STUB_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = std::env::temp_dir().join(format!(
            "uipod_remote_buffering_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);
        let paths = HostPaths::for_root(&tmp);
        let cache_dir = paths.sdcard_root.join("SimRemoteCache");
        fs::create_dir_all(&cache_dir).unwrap();
        let cached_wav_1 = cache_dir.join("song1.wav");
        let cached_wav_2 = cache_dir.join("song2.wav");
        write_test_wav_pcm16_tone(&cached_wav_1, 16_000, 1_500, 440.0);
        write_test_wav_pcm16_tone(&cached_wav_2, 16_000, 1_500, 660.0);

        let mut host = SdlNativeHost::new(paths.clone());

        // Install a simulated 220ms network fetch `stream_prepare_hook` on the active `AudioEngine`
        let wav1_str = cached_wav_1.to_string_lossy().to_string();
        let wav2_str = cached_wav_2.to_string_lossy().to_string();
        {
            let eng = host.audio_engine();
            let epoch_eng = std::sync::Arc::clone(&eng);
            eng.set_stream_prepare_hook(Some(std::sync::Arc::new(
                move |trk: &uipod_audio::QueueTrack, _fg: bool| {
                    let start_ep = epoch_eng.current_flush_epoch();
                    let target = if trk.uri.contains("song1") {
                        wav1_str.clone()
                    } else {
                        wav2_str.clone()
                    };
                    for _ in 0..22 {
                        if epoch_eng.current_flush_epoch() != start_ep {
                            return Err("aborted by track skip".to_string());
                        }
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                    Ok(target)
                },
            )));
        }

        let remote_tracks = vec![
            uipod_core::TrackItem {
                id: "nd:song1".into(),
                uri: "navidrome://song1.wav".into(),
                title: "Remote Horizon".into(),
                artist: "Carbon Based Lifeforms".into(),
                album: "World of Sleepers".into(),
                codec: "WAV".into(),
                duration_ms: 1_500,
                is_remote: true,
                is_cached: false,
                ..Default::default()
            },
            uipod_core::TrackItem {
                id: "nd:song2".into(),
                uri: "navidrome://song2.wav".into(),
                title: "Photosynthesis".into(),
                artist: "Carbon Based Lifeforms".into(),
                album: "World of Sleepers".into(),
                codec: "WAV".into(),
                duration_ms: 1_500,
                is_remote: true,
                is_cached: false,
                ..Default::default()
            },
        ];

        // 1. Start playing uncached remote Track 0 -> `is_buffering` becomes `true` immediately!
        host.play_queue(&remote_tracks, 0, 0);
        host.audio_engine().sync_commands();
        let tel_buf = host.audio_telemetry();
        assert!(
            tel_buf.is_buffering,
            "AudioTelemetry.is_buffering must be true while 220ms stream_prepare_hook is fetching"
        );
        assert_eq!(tel_buf.title, "Remote Horizon");

        // 2. Skip (`next_track`) MID-BUFFER -> must return & switch to Track 1 in < 30 ms without waiting 220 ms!
        let skip_t0 = std::time::Instant::now();
        host.next_track(true);
        host.audio_engine().sync_commands();
        let skip_elapsed = skip_t0.elapsed();
        assert!(
            skip_elapsed < std::time::Duration::from_millis(30),
            "mid-buffer track skip must be non-blocking (< 30ms), took {:?}",
            skip_elapsed
        );
        let tel_skip = host.audio_telemetry();
        assert_eq!(tel_skip.queue_index, 1);
        assert_eq!(tel_skip.title, "Photosynthesis");
        assert!(tel_skip.is_buffering);

        // 3. Wait for Track 1's 220ms fetch to complete and step PCM -> `is_buffering` flips to `false`!
        let wait_deadline = std::time::Instant::now() + std::time::Duration::from_millis(600);
        while host.audio_telemetry().is_buffering && std::time::Instant::now() < wait_deadline {
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        let _ = runtime_state::test_step_audio_ms(120);
        let tel_live = host.audio_telemetry();
        assert!(
            !tel_live.is_buffering,
            "is_buffering must clear to false as soon as decoded PCM flows"
        );
        assert!(tel_live.playing);
        assert!(tel_live.pos_ms >= 30, "expected pos_ms >= 30, got {}", tel_live.pos_ms);

        // 4. Verify `MergedCatalogView::artist_albums_detailed` chronological year order
        let nd_cat = uipod_library::NavidromeCatalog::from_inputs(vec![
            uipod_library::RemoteTrackInput {
                song_id: "s1".into(),
                path: "/nd/2006_t1.flac".into(),
                title: "Abiogenesis".into(),
                artist: "CBL".into(),
                album: "World of Sleepers".into(),
                genre: "Ambient".into(),
                year: 2006,
                track_num: 1,
                disc_num: 1,
                duration_ms: 180_000,
                suffix: "flac".into(),
                ..Default::default()
            },
            uipod_library::RemoteTrackInput {
                song_id: "s2".into(),
                path: "/nd/2003_t1.flac".into(),
                title: "MOS 6581".into(),
                artist: "CBL".into(),
                album: "Hydroponic Garden".into(),
                genre: "Ambient".into(),
                year: 2003,
                track_num: 1,
                disc_num: 1,
                duration_ms: 190_000,
                suffix: "flac".into(),
                ..Default::default()
            },
            uipod_library::RemoteTrackInput {
                song_id: "s3".into(),
                path: "/nd/2003_t2.flac".into(),
                title: "Tensor".into(),
                artist: "CBL".into(),
                album: "Hydroponic Garden".into(),
                genre: "Ambient".into(),
                year: 2003,
                track_num: 2,
                disc_num: 1,
                duration_ms: 200_000,
                suffix: "flac".into(),
                ..Default::default()
            },
        ]);
        let local_empty = uipod_library::LibraryIndex::empty();
        let jf_empty = uipod_library::JellyfinCatalog::empty();
        let merged =
            uipod_library::MergedCatalogView::build(&local_empty, &nd_cat, &jf_empty, false, 0, 0);
        let detailed = merged.artist_albums_detailed(uipod_library::CAT_MUSIC, "CBL");
        assert_eq!(
            detailed,
            vec![("Hydroponic Garden", 2003, 2), ("World of Sleepers", 2006, 1)]
        );

        drop(host);
        shutdown_active_engine();
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn usb_dac_hid_playpause_hold_repeat_and_cross_source_dedup_never_auto_unpauses() {
        use crate::sdl_sys::{
            KEY_PAUSE_CODE, KEY_PLAYPAUSE_CODE, KEY_PLAY_CODE, SDL_SCANCODE_AUDIOPLAY_MEDIA,
            SDL_SCANCODE_PAUSE_MEDIA,
        };
        use uipod_core::TrackItem;

        let _guard = TEST_STUB_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = std::env::temp_dir().join(format!(
            "uipod_host_sdl_usbdac_media_key_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);
        let paths = HostPaths::for_root(&tmp);
        let music_dir = paths.sdcard_root.join("Music");
        fs::create_dir_all(&music_dir).unwrap();

        let wav_path = music_dir.join("DacHoldTest.wav");
        write_test_wav_pcm16_tone(&wav_path, 48_000, 10_000, 440.0);

        let mut sdl = SdlDisplayContext::new_uninitialized(paths.rb_dir.join("fonts/none.ttf"));
        let mut host = SdlNativeHost::new(paths);
        let mut app = UIPodApp::from_host(&mut host);

        let tracks = vec![TrackItem {
            id: wav_path.to_string_lossy().into_owned(),
            uri: wav_path.to_string_lossy().into_owned(),
            title: "DacHoldTest".to_string(),
            duration_ms: 10_000,
            ..Default::default()
        }];
        host.play_queue(&tracks, 0, 0);
        host.audio_engine().sync_commands();
        let _ = runtime_state::test_step_audio_ms(40);
        assert_eq!(
            host.audio_engine().audible_state().status,
            PlaybackStatus::Playing,
            "precondition: track must be actively Playing before DAC Play/Pause press"
        );

        // Base monotonic test clock (non-zero)
        let t0_ms: u64 = 10_000;

        // 1. t = 0 ms: Simulate USB-C DAC physical `KEY_PLAYPAUSE` press (`evdev` value=1)
        //    simultaneously observed by SDL2 (`SDL_SCANCODE_AUDIOPLAY`, repeat=false).
        sdl.queue_test_evdev_media_key(2, KEY_PLAYPAUSE_CODE, 1);
        sdl.queue_test_sdl_media_key(SDL_SCANCODE_AUDIOPLAY_MEDIA, true, false);

        let batch0 = sdl.poll_input(t0_ms, false);
        assert!(
            batch0.remote_play_pause,
            "t=0ms rising edge must fire remote_play_pause immediately"
        );
        assert_eq!(
            batch0.pressed_mask, 0,
            "media keys must never enter UI held/pressed button masks"
        );
        assert_eq!(batch0.held_mask, 0);
        dispatch_remote_media_batch(&batch0, &mut host);
        app.sync_held_buttons(batch0.held_mask, &mut host);
        app.step_headless(0.016, &mut host);
        let _ = runtime_state::test_step_audio_ms(16);

        assert_eq!(
            host.audio_engine().audible_state().status,
            PlaybackStatus::Paused,
            "transport must transition Playing -> Paused immediately at t=0ms"
        );

        // 2. Hold `KEY_PLAYPAUSE` down across t = 16 ..= 1500 ms:
        //    - Kernel `EV_REP` (`value = 2`) & SDL2 `repeat = true` fire from 400 ms ..= 1200 ms
        //    - Duplicate cross-source SDL2 press within 250 ms (`t = 48 ms`) is also suppressed
        //    - Physical key release (`value = 0` + `SDL_KEYUP`) arrives at `t = 1200 ms`
        //    - Idle USB DAC zero-fill streaming & `tick_maintenance()` continue through `t = 1500 ms`
        let mut rel_ms: u64 = 16;
        let mut released_sent = false;
        while rel_ms <= 1_500 {
            let now_ms = t0_ms + rel_ms;
            if rel_ms == 48 {
                // Delayed cross-source SDL2 delivery (< 250 ms) from the same physical press
                sdl.queue_test_sdl_media_key(SDL_SCANCODE_AUDIOPLAY_MEDIA, true, false);
            }
            if (400..1_200).contains(&rel_ms) && (rel_ms % 80 == 0) {
                sdl.queue_test_evdev_media_key(2, KEY_PLAYPAUSE_CODE, 2);
                sdl.queue_test_sdl_media_key(SDL_SCANCODE_AUDIOPLAY_MEDIA, true, true);
                // Even if a buggy USB HID descriptor re-sends value=1 while held without release:
                sdl.queue_test_evdev_media_key(2, KEY_PLAYPAUSE_CODE, 1);
            }
            if rel_ms >= 1_200 && !released_sent {
                released_sent = true;
                sdl.queue_test_evdev_media_key(2, KEY_PLAYPAUSE_CODE, 0);
                sdl.queue_test_sdl_media_key(SDL_SCANCODE_AUDIOPLAY_MEDIA, false, false);
            }

            let batch = sdl.poll_input(now_ms, false);
            assert!(
                !batch.remote_play_pause && !batch.remote_play && !batch.remote_pause,
                "spurious media transport trigger at t=+{rel_ms}ms: {batch:?}"
            );
            dispatch_remote_media_batch(&batch, &mut host);
            host.tick_maintenance();
            if batch.pressed_mask != 0 {
                app.button_down(batch.pressed_mask, &host);
            }
            if batch.released_mask != 0 {
                app.button_up(batch.released_mask, &mut host);
            }
            app.sync_held_buttons(batch.held_mask, &mut host);
            app.step_headless(0.016, &mut host);
            let _ = runtime_state::test_step_audio_ms(16);

            assert_eq!(
                host.audio_engine().audible_state().status,
                PlaybackStatus::Paused,
                "playback spontaneously unpaused at t=+{rel_ms}ms!"
            );
            rel_ms += 16;
        }

        // 3. Discrete `KEY_PAUSE` while already Paused must be idempotent (stay Paused)
        let t_pause_ms = t0_ms + 2_000;
        sdl.queue_test_evdev_media_key(2, KEY_PAUSE_CODE, 1);
        sdl.queue_test_sdl_media_key(SDL_SCANCODE_PAUSE_MEDIA, true, false);
        let b_pause = sdl.poll_input(t_pause_ms, false);
        assert!(b_pause.remote_pause && !b_pause.remote_play_pause);
        dispatch_remote_media_batch(&b_pause, &mut host);
        sdl.queue_test_evdev_media_key(2, KEY_PAUSE_CODE, 0);
        sdl.queue_test_sdl_media_key(SDL_SCANCODE_PAUSE_MEDIA, false, false);
        let _ = sdl.poll_input(t_pause_ms + 40, false);
        assert_eq!(
            host.audio_engine().audible_state().status,
            PlaybackStatus::Paused
        );

        // 4. Discrete `KEY_PLAY` resumes (`Paused -> Playing`) even if SDL2 maps it to `AUDIOPLAY`,
        //    and a second discrete `KEY_PLAY` while already Playing is idempotent (stays Playing)!
        let t_play_ms = t0_ms + 2_500;
        sdl.queue_test_evdev_media_key(2, KEY_PLAY_CODE, 1);
        sdl.queue_test_sdl_media_key(SDL_SCANCODE_AUDIOPLAY_MEDIA, true, false);
        let b_play = sdl.poll_input(t_play_ms, false);
        assert!(b_play.remote_play && !b_play.remote_play_pause);
        dispatch_remote_media_batch(&b_play, &mut host);
        let _ = runtime_state::test_step_audio_ms(20);
        assert_eq!(
            host.audio_engine().audible_state().status,
            PlaybackStatus::Playing
        );
        sdl.queue_test_evdev_media_key(2, KEY_PLAY_CODE, 0);
        sdl.queue_test_sdl_media_key(SDL_SCANCODE_AUDIOPLAY_MEDIA, false, false);
        let _ = sdl.poll_input(t_play_ms + 40, false);

        let t_play2_ms = t0_ms + 3_000;
        sdl.queue_test_evdev_media_key(2, KEY_PLAY_CODE, 1);
        let b_play2 = sdl.poll_input(t_play2_ms, false);
        dispatch_remote_media_batch(&b_play2, &mut host);
        let _ = runtime_state::test_step_audio_ms(20);
        assert_eq!(
            host.audio_engine().audible_state().status,
            PlaybackStatus::Playing,
            "discrete KEY_PLAY while Playing must never pause"
        );

        drop(host);
        shutdown_active_engine();
        let _ = fs::remove_dir_all(&tmp);
    }
}
