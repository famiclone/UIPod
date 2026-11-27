//! `uipod-host-sdl`: Pure-Rust Native Host Runtime for TrimUI Brick (`aarch64` Linux)
//! and Android (`arm64-v8a`), owning the main SDL2 + OpenGL ES 3.0 event/render loop,
//! POSIX fork-before-threads background daemon (`--client` / `--daemon`), all 30
//! `uipod_rs_host_*` C audio/DSP callbacks, and the 53-field `UIPodPluginApi` v11 host.

pub mod autoeq;
pub mod c_bridge;
pub mod daemon;
pub mod host;
pub mod plugin_host;
pub mod sdl_sys;
pub mod services;
pub mod storage;
pub mod video;

use std::ffi::{c_char, c_int};

use uipod_core::app::Screen;
use uipod_core::host::{HostModalRequest, PlatformHost};
use uipod_core::UIPodApp;
use uipod_ui::VIZ_PRESETS;

use crate::c_bridge::{
    c_audio_adjust_bg_trim_ddb, c_audio_init, c_audio_next, c_audio_pause, c_audio_play_current,
    c_audio_prev, c_audio_pump, c_audio_read_viz_pcm, c_audio_resume, c_audio_set_background_mode,
    c_audio_shutdown, c_audio_status, c_hw_backlight_on, c_hw_safe_poweroff, c_intel_tick_live,
    set_headless_flag, take_android_volume_ddb, take_sink_disconnected,
};
use crate::daemon::{DaemonCmd, DaemonController, HeadlessChordAction, HeadlessChordPoller};
use crate::host::SdlNativeHost;
use crate::plugin_host::run_native_plugin_modal;
use crate::sdl_sys::{resolve_cjk_font_path, sdl_sleep_ms, sdl_ticks_ms, SdlDisplayContext};
use crate::storage::HostPaths;

const HEADLESS_IDLE_EXIT_MS: u64 = 15 * 60 * 1000;

/// Main pure-Rust application entry point invoked after `daemon::early_main_posix` (on Linux)
/// and `install_uipod_panic_hook()`.
pub unsafe fn run_native_app(argc: c_int, argv: *mut *mut c_char) -> c_int {
    let mut daemon_ctrl = DaemonController::take_from_early_boot();
    let start_headless = daemon_ctrl.should_start_headless();
    set_headless_flag(start_headless);

    // 1. Boot surviving C audio / DSP / codec / hardware subsystem (no SDL window or event thread)
    unsafe {
        c_audio_init(argc, argv);
    }

    // 2. Initialize `SdlNativeHost` + `UIPodApp` + persisted settings/DSP/queue
    let paths = HostPaths::detect();
    let cjk_font = resolve_cjk_font_path(&paths.rb_dir);
    let mut host = SdlNativeHost::new(paths);
    let mut app = UIPodApp::from_host(&mut host);
    host.apply_dsp(&app.settings);
    host.set_brightness_pct(app.brightness_pct);
    host.set_volume_ddb(app.settings.volume_ddb);

    if host.restore_resume_queue_if_present().is_some() {
        app.has_resumable = true;
    }

    // 3. Create SDL2 + GLES 3.0 display context (opened immediately unless `--daemon` headless)
    let mut sdl = SdlDisplayContext::new_uninitialized(cjk_font);
    let mut headless = start_headless;
    if headless {
        c_audio_set_background_mode(true);
    } else if let Err(err) = sdl.open_window_and_gl(sdl_ticks_ms()) {
        eprintln!("[uipod-host-sdl] {err}");
        c_audio_shutdown();
        daemon_ctrl.on_exit();
        return 1;
    }

    let mut chord_poller = HeadlessChordPoller::default();
    let mut pcm_viz_buf = vec![0i16; 1024 * 2];
    let mut prev_frame_ms = sdl_ticks_ms();
    let mut last_user_input_ms = prev_frame_ms;
    let mut viz_auto_accum_sec = 0.0f32;
    let mut viz_cycle_accum_sec = 0.0f32;
    let mut headless_paused_since_ms: Option<u64> = None;
    let mut poweroff_on_exit = false;

    'app_loop: loop {
        if headless {
            // ---- Headless Background Playback Mode (`< 0.5%` CPU, zero GL context) ----
            c_audio_pump(4_000);
            host.tick_maintenance();

            let now_ms = sdl_ticks_ms();
            if take_sink_disconnected() {
                c_audio_pause();
            }

            // Poll `/dev/input/event*` non-exclusive media chords (`MENU + START/Y/R2/L2/Up/Down`)
            for act in chord_poller.poll_actions(now_ms) {
                match act {
                    HeadlessChordAction::TogglePlayPause => {
                        let raw = c_audio_status();
                        if (raw & 1) != 0 && (raw & 2) == 0 {
                            c_audio_pause();
                        } else if (raw & 1) != 0 {
                            c_audio_resume();
                        } else {
                            let _ = c_audio_play_current(0);
                        }
                    }
                    HeadlessChordAction::NextTrack => c_audio_next(false),
                    HeadlessChordAction::PrevTrack => c_audio_prev(),
                    HeadlessChordAction::AdjustBgTrimDdb(ddb) => c_audio_adjust_bg_trim_ddb(ddb),
                }
            }

            // Poll `/tmp/uipod.sock` IPC commands (`ATTACH_UI`, `QUIT`, `PING`)
            match daemon_ctrl.poll_ipc() {
                DaemonCmd::AttachUi => {
                    chord_poller.close_all();
                    set_headless_flag(false);
                    c_audio_set_background_mode(false);
                    let attach_ms = sdl_ticks_ms();
                    if sdl.open_window_and_gl(attach_ms).is_ok() {
                        sdl.reattach_guard_until_ms = attach_ms + 200;
                        headless = false;
                        headless_paused_since_ms = None;
                        prev_frame_ms = attach_ms;
                        last_user_input_ms = attach_ms;
                        // Sync UI screen directly to `Now Playing` if a track is active!
                        let tel = host.audio_telemetry();
                        app.sync_from_telemetry(tel);
                        if app.last_telemetry.queue_len > 0
                            && matches!(app.stack.last(), Some(Screen::MainMenu { .. }))
                        {
                            app.stack.push(Screen::NowPlaying);
                        }
                        continue 'app_loop;
                    } else {
                        set_headless_flag(true);
                        c_audio_set_background_mode(true);
                    }
                }
                DaemonCmd::Quit => break 'app_loop,
                DaemonCmd::None => {}
            }

            // 15-minute paused/stopped idle auto-exit in headless daemon mode
            let raw_st = c_audio_status();
            let actively_playing = (raw_st & 1) != 0 && (raw_st & 2) == 0;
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
        c_audio_pump(2_500);
        c_intel_tick_live();
        host.tick_maintenance();

        // Check daemon socket in foreground too (`QUIT` signal forwarding from `--client`)
        if daemon_ctrl.poll_ipc() == DaemonCmd::Quit {
            break 'app_loop;
        }

        let now_ms = sdl_ticks_ms();
        let dt = (((now_ms.saturating_sub(prev_frame_ms)).clamp(1, 100)) as f32) * 0.001;
        prev_frame_ms = now_ms;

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
        host.set_jack_plugged(sdl.jack_plugged());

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
        if batch.remote_play_pause {
            let raw = c_audio_status();
            host.set_playing(!((raw & 1) != 0 && (raw & 2) == 0));
        }
        if batch.remote_next {
            host.next_track(false);
        }
        if batch.remote_prev {
            host.prev_track();
        }

        let had_input = batch.pressed_mask != 0
            || batch.released_mask != 0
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

        // Visualizer auto-start (`settings.viz_start_delay_sec`) & auto-cycle (`settings.viz_transition_sec`)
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

        // Idle auto-poweroff (`settings.idle_poweroff_sec`) when stopped/paused and not charging
        if app.settings.idle_poweroff_sec > 0 && !app.audio_playing && !host.video_poll_state(0.0).active {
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

        // Render frame (skipped while Android backgrounded or display blanked to save battery)
        let should_render = !sdl.app_in_background && !sdl.screen_blanked;
        if should_render {
            let needs_pcm = matches!(app.stack.last(), Some(Screen::VisualizerActive));
            let got_frames = if needs_pcm {
                c_audio_read_viz_pcm(0, &mut pcm_viz_buf)
            } else {
                0
            };
            let sr = app.last_telemetry.sample_rate_hz.max(44_100);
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
        } else {
            app.step_headless(dt, &mut host);
            sdl_sleep_ms(16);
        }

        // Handle modal requests emitted by `UIPodApp` (`Plugin`, `Viewer`, `Minimize`, `QuitApp`)
        match app.take_modal_request() {
            HostModalRequest::None => {}
            HostModalRequest::LaunchNativePlugin {
                plugin_id,
                open_path,
            } => {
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
                    }
                    Err(err) => {
                        if let Some(ref mut ui) = sdl.ui {
                            ui.hud_toast("plg_err", &err, 2200, app.clock_ms);
                        }
                    }
                }
                prev_frame_ms = sdl_ticks_ms();
                last_user_input_ms = prev_frame_ms;
            }
            HostModalRequest::OpenFileWithViewer { file_path } => {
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
                    }
                    Err(err) => {
                        if let Some(ref mut ui) = sdl.ui {
                            ui.hud_toast("view_err", &err, 2200, app.clock_ms);
                        }
                    }
                }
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

    // 4. Clean Shutdown: save `.resume.cfg` & `config.cfg`, close GL/SDL, stop audio, clean `/tmp/uipod.sock`
    host.video_stop();
    host.persist_resume_queue();
    host.save_settings(&app.settings);
    chord_poller.close_all();
    sdl.destroy_for_headless();
    c_hw_backlight_on();
    c_audio_shutdown();
    daemon_ctrl.on_exit();

    if poweroff_on_exit {
        c_hw_safe_poweroff();
    }
    0
}

fn enter_headless_mode(
    headless: &mut bool,
    headless_paused_since_ms: &mut Option<u64>,
    sdl: &mut SdlDisplayContext,
    daemon_ctrl: &mut DaemonController,
    host: &SdlNativeHost,
) {
    host.persist_resume_queue();
    sdl.drain_release_before_minimize(250);
    c_hw_backlight_on();
    sdl.destroy_for_headless();
    set_headless_flag(true);
    c_audio_set_background_mode(true);
    daemon_ctrl.detach_client();
    *headless = true;
    *headless_paused_since_ms = None;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use uipod_core::btn;

    #[test]
    fn sdl_native_host_drives_uipod_app_headless_and_persists_state() {
        let tmp = std::env::temp_dir().join(format!("uipod_host_sdl_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let paths = HostPaths::for_root(&tmp);
        let music_dir = paths.sdcard_root.join("Music");
        fs::create_dir_all(&music_dir).unwrap();

        let mut host = SdlNativeHost::new(paths.clone());
        let mut app = UIPodApp::from_host(&mut host);

        // Navigate Main Menu down and toggle language + theme persistence
        app.button_down(btn::DOWN, &host);
        app.button_up(btn::DOWN, &mut host);
        app.step_headless(1.0 / 60.0, &mut host);

        app.set_language(true, &mut host);
        assert!(app.is_uk());
        assert!(paths.config_cfg_path().exists());

        // Queue playback & `.resume.cfg` persistence round-trip
        let tracks = vec![
            c_bridge::build_minimal_track_item("/mnt/SDCARD/Music/Track01.flac"),
            c_bridge::build_minimal_track_item("/mnt/SDCARD/Music/Track02.flac"),
        ];
        host.play_queue(&tracks, 0, 12_500);
        let tel = host.audio_telemetry();
        assert!(tel.playing);
        assert_eq!(tel.queue_len, 2);
        assert_eq!(tel.pos_ms, 12_500);

        host.next_track(true);
        let tel2 = host.audio_telemetry();
        assert_eq!(tel2.queue_index, 1);
        assert!(paths.resume_cfg_path().exists());

        let _ = fs::remove_dir_all(&tmp);
    }
}
