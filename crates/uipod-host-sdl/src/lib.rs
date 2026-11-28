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
use crate::daemon::{
    block_sigusr1_current_thread, boot_log, DaemonCmd, DaemonController, HeadlessChordAction,
    HeadlessChordPoller,
};
use crate::host::SdlNativeHost;
use crate::plugin_host::run_native_plugin_modal;
use crate::sdl_sys::{resolve_cjk_font_path, sdl_sleep_ms, sdl_ticks_ms, SdlDisplayContext};
use crate::storage::HostPaths;

const HEADLESS_IDLE_EXIT_MS: u64 = 15 * 60 * 1000;

unsafe fn parse_cli_flags(argc: c_int, argv: *mut *mut c_char) -> (bool, f32) {
    let mut smoke_audio_pump = false;
    let mut zoom = 1.0f32;
    if argc > 1 && !argv.is_null() {
        let mut i = 1;
        while i < argc {
            let p = *argv.add(i as usize);
            if !p.is_null() {
                let s = std::ffi::CStr::from_ptr(p).to_string_lossy();
                if s == "--smoke-audio-pump" {
                    smoke_audio_pump = true;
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
    (smoke_audio_pump, zoom)
}

/// Runs `uipod_legacy_audio_init` + `100` calls to `uipod_legacy_audio_pump(1000)` + clean
/// shutdown, returning `Ok(elapsed_ms)` if completed under `500 ms` without hanging.
pub unsafe fn run_legacy_audio_pump_smoke(
    argc: c_int,
    argv: *mut *mut c_char,
) -> Result<u128, String> {
    block_sigusr1_current_thread();
    set_headless_flag(true);
    let t0 = std::time::Instant::now();
    unsafe {
        c_audio_init(argc, argv);
    }
    for _ in 0..100 {
        c_audio_pump(1_000);
    }
    c_audio_shutdown();
    let elapsed_ms = t0.elapsed().as_millis();
    if elapsed_ms >= 500 {
        Err(format!(
            "uipod_legacy_audio_init + 100x pump(1000) took {elapsed_ms}ms (>= 500ms limit)"
        ))
    } else {
        Ok(elapsed_ms)
    }
}

/// Main pure-Rust application entry point invoked after `daemon::early_main_posix` (on Linux)
/// and `install_uipod_panic_hook()`.
pub unsafe fn run_native_app(argc: c_int, argv: *mut *mut c_char) -> c_int {
    // Mask `SIGUSR1` BEFORE spawning PowerVR GLES (`libIMGegl.so` / `pvrsrvkm`), SDL2, ALSA,
    // or Rust background threads so `thread-unix.c` coroutines can never deliver `SIGUSR1`
    // onto non-Rockbox threads!
    block_sigusr1_current_thread();

    let (smoke_audio_pump, zoom_scale) = unsafe { parse_cli_flags(argc, argv) };
    if smoke_audio_pump {
        return match unsafe { run_legacy_audio_pump_smoke(argc, argv) } {
            Ok(ms) => {
                eprintln!("[uipod-smoke] 100x uipod_legacy_audio_pump(1000) OK in {ms}ms");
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
        // Acknowledge `--client` ONLY after SDL Window + GLES context succeeded!
        daemon_ctrl.ack_attach_ui();
    }

    // 2. Boot surviving C audio / DSP / codec / hardware subsystem (timer-only SDL, IRQ unlocked)
    boot_log("[05] legacy_audio_init_begin");
    unsafe {
        c_audio_init(argc, argv);
    }
    boot_log("[06] legacy_audio_init_done");
    if headless {
        c_audio_set_background_mode(true);
    }

    // 3. Initialize `SdlNativeHost` + `UIPodApp` + persisted settings/DSP/queue
    //    (Do NOT poke `/sys/kernel/debug/dispdbg` brightness/backlight on cold startup:
    //     NextUI already enabled `lcd0` and system brightness before launching UIPod!)
    let mut host = SdlNativeHost::new(paths);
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
        c_hw_backlight_on(); // strict no-op unless panel was previously blanked
        let (win_w, win_h) = (sdl.drawable_w, sdl.drawable_h);
        if let (Some(ref mut ui), Some(ref mut viz)) = (&mut sdl.ui, &mut sdl.viz) {
            app.tick_and_render(
                1.0 / 60.0,
                &pcm_viz_buf[..0],
                44_100,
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
                        daemon_ctrl.ack_attach_ui();
                        sdl.reattach_guard_until_ms = attach_ms + 200;
                        headless = false;
                        headless_paused_since_ms = None;
                        prev_frame_ms = attach_ms;
                        last_user_input_ms = attach_ms;
                        // Sync UI screen directly to `Now Playing` if a track is active!
                        app.sync_queue_from_host(&mut host);
                        if app.last_telemetry.queue_len > 0
                            && matches!(app.stack.last(), Some(Screen::MainMenu { .. }))
                        {
                            app.stack.push(Screen::NowPlaying);
                        }
                        continue 'app_loop;
                    } else {
                        // Notify `--client` immediately and exit cleanly so NextUI never hangs!
                        daemon_ctrl.fail_attach_ui_and_exit();
                        break 'app_loop;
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
        let now_ms = sdl_ticks_ms();
        let dt = (((now_ms.saturating_sub(prev_frame_ms)).clamp(1, 100)) as f32) * 0.001;
        prev_frame_ms = now_ms;

        // Check daemon socket in foreground too (`QUIT` forwarding & late `ATTACH_UI` ACK)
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
        host.set_jack_plugged(sdl.jack_plugged());
        if boot_trace_iter == 0 {
            boot_log("[09] loop_iter_1_poll_ok");
        }

        c_audio_pump(2_500);
        c_intel_tick_live();
        if boot_trace_iter == 0 {
            boot_log("[10] loop_iter_1_pump_ok");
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

            // Frame-time floor: if `SDL_GL_SwapWindow` did not block on 60Hz VSync (e.g. fbdev
            // EGL swapinterval unsupported or panel dark), sleep the remaining slice so the main
            // loop NEVER busy-spins `pvrsrvkm` or the CPU!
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

        // Handle modal requests emitted by `UIPodApp` (`Plugin`, `Viewer`, `Minimize`, `QuitApp`)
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
    use std::sync::Mutex;
    use uipod_core::btn;

    static TEST_STUB_SERIAL: Mutex<()> = Mutex::new(());

    #[test]
    fn sdl_native_host_drives_uipod_app_headless_and_persists_state() {
        let _guard = TEST_STUB_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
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

    #[test]
    fn legacy_audio_init_and_100_pumps_complete_under_500ms() {
        let elapsed_ms = unsafe { run_legacy_audio_pump_smoke(0, core::ptr::null_mut()) }
            .expect("uipod_legacy_audio_init + 100x pump(1000) must complete < 500ms");
        assert!(elapsed_ms < 500, "took {elapsed_ms}ms");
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

        // Reset counters after cold-init snapshot
        c_bridge::reset_stub_hw_counters();

        // 1. Cold-boot `c_hw_backlight_on()` while panel is already awake MUST do zero writes!
        c_hw_backlight_on();
        c_hw_backlight_on();
        let (bl_writes_cold, _) = c_bridge::stub_hw_counters();
        assert_eq!(
            bl_writes_cold, 0,
            "c_hw_backlight_on must be a strict no-op when panel is not dark"
        );

        // Only after explicit `c_hw_backlight_off()` may `c_hw_backlight_on()` wake hardware once
        c_bridge::c_hw_backlight_off();
        assert!(c_bridge::c_hw_is_panel_dark());
        c_hw_backlight_on();
        assert!(!c_bridge::c_hw_is_panel_dark());
        c_hw_backlight_on(); // second call must again be a no-op
        let (bl_writes_after_wake, _) = c_bridge::stub_hw_counters();
        assert_eq!(bl_writes_after_wake, 1);

        // 2. 60 frames of `tick_maintenance()` + `battery_status()` + `usb_mtp_active()` + `step_headless()`
        //    within the 2.5s throttle window MUST perform ZERO sysfs / I2C / procfs polls!
        c_bridge::reset_stub_hw_counters();
        for _ in 0..60 {
            host.tick_maintenance();
            let _ = host.battery_status();
            let _ = host.usb_mtp_active();
            let _ = host.audio_sink_kind();
            let _ = host.charge_limit_pct();
            app.step_headless(1.0 / 60.0, &mut host);
        }
        let (_, hw_reads_60f) = c_bridge::stub_hw_counters();
        assert_eq!(host.maint_tick_count(), 60);
        assert_eq!(
            host.hw_poll_count(),
            0,
            "tick_maintenance must not re-poll hardware within < 2000ms window"
        );
        assert_eq!(
            hw_reads_60f, 0,
            "expected zero sysfs/I2C/procfs reads across 60 frames, got {hw_reads_60f}"
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn sigusr1_is_blocked_and_inherited_by_spawned_worker_threads() {
        block_sigusr1_current_thread();
        assert!(
            crate::daemon::is_sigusr1_blocked_current_thread(),
            "SIGUSR1 must be blocked on main thread"
        );

        let worker_blocked = std::thread::spawn(|| {
            crate::daemon::is_sigusr1_blocked_current_thread()
        })
        .join()
        .expect("worker thread panicked");
        assert!(
            worker_blocked,
            "spawned worker threads must inherit SIGUSR1 blocked mask"
        );
    }

    fn write_test_wav_pcm16(path: &std::path::Path, sample_rate: u32, duration_ms: u32) {
        let frames = ((sample_rate as u64 * duration_ms as u64) / 1000) as u32;
        let data_bytes = frames * 4; // stereo S16LE
        let riff_len = 36 + data_bytes;
        let mut buf = Vec::with_capacity((44 + data_bytes) as usize);
        buf.extend_from_slice(b"RIFF");
        buf.extend_from_slice(&riff_len.to_le_bytes());
        buf.extend_from_slice(b"WAVEfmt ");
        buf.extend_from_slice(&16u32.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes()); // PCM
        buf.extend_from_slice(&2u16.to_le_bytes()); // 2ch
        buf.extend_from_slice(&sample_rate.to_le_bytes());
        buf.extend_from_slice(&(sample_rate * 4).to_le_bytes());
        buf.extend_from_slice(&4u16.to_le_bytes());
        buf.extend_from_slice(&16u16.to_le_bytes());
        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&data_bytes.to_le_bytes());
        buf.resize((44 + data_bytes) as usize, 0u8);
        fs::write(path, buf).unwrap();
    }

    fn write_test_cover_png(path: &std::path::Path, w: u32, h: u32, rgb: [u8; 3]) {
        // Write a simple uncompressed 24-bit BMP with `.bmp` or `.png` bytes (supported by `decode_image_rgb24_256`!)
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
    fn four_track_auto_advance_no_2s_skip_loop_live_metadata_and_repeat_modes() {
        let _guard = TEST_STUB_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = std::env::temp_dir().join(format!(
            "uipod_multitrack_advance_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);
        let paths = HostPaths::for_root(&tmp);

        let colors: [[u8; 3]; 4] = [
            [220, 30, 40],
            [30, 190, 70],
            [40, 90, 230],
            [210, 170, 25],
        ];
        let titles = ["Track One", "Track Two", "Track Three", "Track Four"];
        let mut queue = Vec::new();
        for i in 0..4 {
            let dir = paths.sdcard_root.join(format!("Album{}", i + 1));
            fs::create_dir_all(&dir).unwrap();
            let wav = dir.join(format!("0{}_song.wav", i + 1));
            write_test_wav_pcm16(&wav, 8_000, 4_000);
            // Non-256 rectangular external cover (`320x200`) per album to test live cover switch too!
            write_test_cover_png(&dir.join("cover.bmp"), 320, 200, colors[i]);
            let mut ti = c_bridge::build_minimal_track_item(&wav.to_string_lossy());
            ti.title = titles[i].to_string();
            ti.artist = "Test Artist".to_string();
            ti.album = format!("Album {}", i + 1);
            ti.codec = "WAV".to_string();
            ti.duration_ms = 4_000;
            queue.push(ti);
        }

        let mut host = SdlNativeHost::new(paths);
        let mut app = UIPodApp::from_host(&mut host);
        assert!(host.handles_native_auto_advance());

        // Ensure `Repeat Off` (`0`)
        app.settings.repeat_mode = 0;
        host.apply_dsp(&app.settings);
        host.save_settings(&app.settings);

        host.play_queue(&queue, 0, 0);
        let tel0 = host.audio_telemetry();
        app.sync_from_telemetry(tel0);
        app.jump_to_screen("now_playing", &mut host, None, None);

        for expected_idx in 0..4 {
            // Step through each 4.0s track in 250ms increments (crossing the ~2.5s `pcmbuf`
            // lookahead prefill at 1.5s!), verifying ZERO premature 2-3s skips!
            for slice in 0..15 {
                let tel = host.audio_telemetry();
                app.sync_from_telemetry(tel);
                app.step_headless(0.25, &mut host);
                assert_eq!(
                    app.last_telemetry.queue_index,
                    expected_idx,
                    "premature skip at slice {slice} of track {expected_idx}!"
                );
                assert_eq!(app.last_telemetry.title, titles[expected_idx]);
                let art = app
                    .last_telemetry
                    .album_art_rgb
                    .as_ref()
                    .expect("256x256 cover art must be loaded");
                assert_eq!(art.len(), 256 * 256 * 3);
                assert_eq!(&art[0..3], &colors[expected_idx]);

                c_bridge::stub_advance_playback_ms(250);
            }
            // Final 250ms crosses the 4.0s speaker boundary!
            c_bridge::stub_advance_playback_ms(250);
            let tel_after = host.audio_telemetry();
            app.sync_from_telemetry(tel_after);
            app.step_headless(0.25, &mut host);

            if expected_idx + 1 < 4 {
                assert_eq!(app.last_telemetry.queue_index, expected_idx + 1);
                assert_eq!(app.last_telemetry.queue_len, 4);
                assert_eq!(app.last_telemetry.title, titles[expected_idx + 1]);
                let next_art = app.last_telemetry.album_art_rgb.as_ref().unwrap();
                assert_eq!(&next_art[0..3], &colors[expected_idx + 1]);
            } else {
                // Under `Repeat Off`, playback stops cleanly after Track 4!
                assert!(!app.audio_playing, "must stop cleanly at EOF under Repeat Off");
            }
        }

        // Now verify `Repeat All` (`1`) wraps Track 4 -> Track 1, and `Repeat One` (`2`) loops Track 1
        // on auto-advance while manual `Right` tap steps to Track 2!
        app.settings.repeat_mode = 1;
        host.save_settings(&app.settings);
        host.play_queue(&queue, 3, 0);
        c_bridge::stub_advance_playback_ms(4_000);
        let tel_wrap = host.audio_telemetry();
        app.sync_from_telemetry(tel_wrap);
        assert!(app.audio_playing);
        assert_eq!(app.last_telemetry.queue_index, 0);
        assert_eq!(app.last_telemetry.title, "Track One");

        app.settings.repeat_mode = 2; // Repeat One
        host.save_settings(&app.settings);
        c_bridge::stub_advance_playback_ms(4_000);
        let tel_rep1 = host.audio_telemetry();
        app.sync_from_telemetry(tel_rep1);
        assert_eq!(app.last_telemetry.queue_index, 0, "Repeat One auto-advance stays on Track 1");

        // Manual Right tap on NowPlaying in Repeat One advances to Track 2!
        app.button_down(btn::RIGHT, &host);
        app.button_up(btn::RIGHT, &mut host);
        app.step_headless(0.02, &mut host);
        let tel_manual = host.audio_telemetry();
        app.sync_from_telemetry(tel_manual);
        assert_eq!(app.last_telemetry.queue_index, 1);

        // Also verify native scrub-mute flag engages on Right hold even with Tape Mode OFF!
        app.settings.dsp.tape_enabled = false;
        app.button_down(btn::RIGHT, &host);
        for _ in 0..25 {
            app.step_headless(0.02, &mut host);
        }
        assert_eq!(c_bridge::stub_scrub_dir(), 1);
        app.button_up(btn::RIGHT, &mut host);
        assert_eq!(c_bridge::stub_scrub_dir(), 0);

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

        // Populate `sdcard/Music` with real audio files that MUST NOT be scanned unsolicited!
        let default_music = paths.sdcard_root.join("Music");
        fs::create_dir_all(&default_music).unwrap();
        write_test_wav_pcm16(&default_music.join("Unsolicited.wav"), 8_000, 2_000);

        // 1. Fresh install with missing `folders.txt` -> 0 roots, 0 files touched!
        let _ = fs::remove_file(paths.data_dir.join("folders.txt"));
        assert!(storage::load_library_folders(&paths, 0).is_empty());

        // 2. Migrate a legacy `rb_dir/folders.txt` once, then user deletes `data_dir/folders.txt`:
        fs::write(
            paths.rb_dir.join("folders.txt"),
            format!("{}\n", default_music.to_string_lossy()),
        )
        .unwrap();
        storage::migrate_legacy_userdata_files(&paths.rb_dir, &paths.data_dir);
        assert!(
            !paths.rb_dir.join("folders.txt").exists(),
            "legacy rb_dir/folders.txt must be moved/removed so it never resurrects"
        );
        assert_eq!(storage::load_library_folders(&paths, 0).len(), 1);

        // User deletes `data_dir/folders.txt` -> roots MUST be empty (`[]`) and stay empty on boot!
        fs::remove_file(paths.data_dir.join("folders.txt")).unwrap();
        assert!(storage::load_library_folders(&paths, 0).is_empty());

        c_bridge::with_bridge(|b| {
            b.merged_cache = None;
            b.lib_coord.clear_empty();
        });

        let t0 = std::time::Instant::now();
        let mut host = SdlNativeHost::new(paths.clone());
        let cold_new_ms = t0.elapsed().as_millis();
        assert!(
            cold_new_ms < 150,
            "SdlNativeHost::new took {cold_new_ms}ms (expected < 150ms)"
        );

        host.start_initial_library_scan();
        assert!(host.list_library_folders(0).is_empty());
        assert!(!paths.data_dir.join("folders.txt").exists());

        let prog = c_bridge::with_bridge(|b| b.lib_coord.progress());
        assert!(!prog.is_scanning);
        assert_eq!(prog.scanned_files, 0);
        assert_eq!(prog.total_files, 0);
        assert_eq!(prog.touched_rows, 0);
        assert!(
            host.library_songs(&uipod_core::LibrarySongFilter::default())
                .is_empty()
        );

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

        // Create `/sdcard/MyMusic/Campfire` with two real WAV tracks (uppercase `.WAV` too for FAT32!)
        let music_dir = paths.sdcard_root.join("MyMusic");
        let album_dir = music_dir.join("Campfire");
        fs::create_dir_all(&album_dir).unwrap();
        write_test_wav_pcm16(&album_dir.join("01 - Dayvan Cowboy.wav"), 8_000, 3_000);
        write_test_wav_pcm16(&album_dir.join("02 - Chromakey Dreamcoat.WAV"), 8_000, 3_500);

        c_bridge::with_bridge(|b| {
            b.merged_cache = None;
            b.lib_coord.clear_empty();
        });

        let mut host = SdlNativeHost::new(paths.clone());
        let mut app = UIPodApp::from_host(&mut host);

        // Navigate `Settings -> Library -> Music Folders`
        app.stack.push(uipod_core::Screen::SettingsMenu { sel: 5 });
        app.stack.push(uipod_core::Screen::LibraryMenu { sel: 0 });
        app.stack
            .push(uipod_core::Screen::LibraryFolderList { kind: 0, sel: 0 });

        // Press `A` on `+ Add Folder` (row 0 since list is empty) -> opens `Screen::FolderPicker`!
        app.button_down(btn::A, &host);
        app.button_up(btn::A, &mut host);
        app.step_headless(0.02, &mut host);
        match app.stack.last() {
            Some(uipod_core::Screen::FolderPicker { kind: 0, path, sel }) => {
                assert_eq!(*sel, 0);
                assert_eq!(path, &paths.sdcard_root.to_string_lossy());
            }
            other => panic!("expected Screen::FolderPicker, got {other:?}"),
        }

        // Assert ZERO synthetic top row: `dir_pos` directly indexes `subdirs` (`0`-based)!
        let subdirs: Vec<_> = host
            .list_dir(&paths.sdcard_root.to_string_lossy())
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == uipod_core::FsEntryKind::Dir && e.path != "@plugins_hub")
            .collect();
        assert!(
            subdirs
                .iter()
                .all(|e| !e.name.contains("Select Current") && !e.name.contains("Обрати поточну")),
            "FolderPicker must have zero synthetic top row"
        );
        let dir_pos = subdirs
            .iter()
            .position(|e| e.name == "MyMusic")
            .expect("MyMusic subdir listed");
        for _ in 0..dir_pos {
            app.button_down(btn::DOWN, &host);
            app.button_up(btn::DOWN, &mut host);
            app.step_headless(0.02, &mut host);
        }

        // 1. Short `A` tap (`< 650 ms`) -> descends into `MyMusic` (does NOT add folder yet!)
        app.button_down(btn::A, &host);
        app.step_headless(0.10, &mut host);
        app.button_up(btn::A, &mut host);
        app.step_headless(0.02, &mut host);
        match app.stack.last() {
            Some(uipod_core::Screen::FolderPicker { path, sel, .. }) => {
                assert_eq!(path, &music_dir.to_string_lossy());
                assert_eq!(*sel, 0);
            }
            other => panic!("expected short A to descend into MyMusic, got {other:?}"),
        }
        assert!(host.list_library_folders(0).is_empty());

        // 2. `B` tap -> goes back up to parent (`sdcard_root`) with `MyMusic` highlighted (`sel == dir_pos`)!
        app.button_down(btn::B, &host);
        app.step_headless(0.05, &mut host);
        app.button_up(btn::B, &mut host);
        app.step_headless(0.02, &mut host);
        match app.stack.last() {
            Some(uipod_core::Screen::FolderPicker { path, sel, .. }) => {
                assert_eq!(path, &paths.sdcard_root.to_string_lossy());
                assert_eq!(*sel, dir_pos);
            }
            other => panic!("expected B tap to return to parent FolderPicker, got {other:?}"),
        }

        // 3. Long `A` hold (`Hold A >= 650 ms`) on highlighted `MyMusic` -> adds `MyMusic`,
        //    persists `folders.txt`, pops back to `LibraryFolderList`, and consumes trailing `A` release!
        app.button_down(btn::A, &host);
        for _ in 0..35 {
            app.step_headless(0.02, &mut host); // 700 ms >= 650 ms
        }
        assert!(
            matches!(
                app.stack.last(),
                Some(uipod_core::Screen::LibraryFolderList { kind: 0, sel: 0 })
            ),
            "Hold A must pop back to LibraryFolderList with added folder selected"
        );
        // Trailing `A` release MUST be consumed cleanly without triggering Remove confirm modal!
        app.button_up(btn::A, &mut host);
        app.step_headless(0.02, &mut host);
        assert!(
            app.pending_confirms.is_empty(),
            "Trailing A release after Hold A must not open Remove confirm modal"
        );

        let persisted = fs::read_to_string(paths.data_dir.join("folders.txt")).unwrap();
        assert_eq!(persisted.trim(), music_dir.to_string_lossy());

        // Wait up to 2s for real background `LibraryCoordinator` scan to finish and poll into `app`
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

        let songs = host.library_songs(&uipod_core::LibrarySongFilter::default());
        assert_eq!(songs.len(), 2, "scanner must index both .wav and .WAV tracks");
        let artists = host.library_artists();
        assert!(!artists.is_empty(), "Artists view must not be empty");
        let albums = host.library_albums(None);
        assert!(
            albums.iter().any(|a| a == "Campfire"),
            "expected Campfire album in {albums:?}"
        );
        let genres = host.library_genres();
        assert!(!genres.is_empty(), "Genres view must not be empty");

        // 4. Verify empty leaf directory (`Campfire`, 0 subfolders) + Hold A adds current leaf folder (kind 1 = Podcasts)
        app.stack
            .push(uipod_core::Screen::FolderPicker {
                kind: 1,
                path: album_dir.to_string_lossy().into_owned(),
                sel: 0,
            });
        app.button_down(btn::A, &host);
        for _ in 0..35 {
            app.step_headless(0.02, &mut host);
        }
        app.button_up(btn::A, &mut host);
        app.step_headless(0.02, &mut host);
        assert_eq!(
            host.list_library_folders(1),
            vec![album_dir.to_string_lossy().into_owned()]
        );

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

        // 1. Create 5-track Album `Discovery` (`T1..T5`), 3-track Folder `SynthFolder` (`F1..F3` + `.gsflib`),
        //    and 1 extra Song (`S1`) on disk (`4_000 ms` each)
        let alb_dir = paths.sdcard_root.join("Discovery");
        let folder_dir = paths.sdcard_root.join("SynthFolder");
        let single_dir = paths.sdcard_root.join("Singles");
        fs::create_dir_all(&alb_dir).unwrap();
        fs::create_dir_all(&folder_dir).unwrap();
        fs::create_dir_all(&single_dir).unwrap();

        let mut album_tracks = Vec::new();
        for i in 1..=5 {
            let p = alb_dir.join(format!("T{i}.wav"));
            write_test_wav_pcm16(&p, 8_000, 4_000);
            let mut ti = c_bridge::build_minimal_track_item(&p.to_string_lossy());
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
            write_test_wav_pcm16(&p, 8_000, 4_000);
            f_uris.push(p.to_string_lossy().into_owned());
        }
        // Companion `.gsflib` and `.sf2` inside `SynthFolder` must be excluded automatically!
        fs::write(folder_dir.join("rom.gsflib"), b"GSF_BANK").unwrap();
        fs::write(folder_dir.join("synth.sf2"), b"RIFF_SF2").unwrap();

        let s1_path = single_dir.join("S1.wav");
        write_test_wav_pcm16(&s1_path, 8_000, 4_000);
        let mut s1_item = c_bridge::build_minimal_track_item(&s1_path.to_string_lossy());
        s1_item.title = "S1".to_string();
        s1_item.artist = "Justice".to_string();
        s1_item.album = "Cross".to_string();
        s1_item.codec = "WAV".to_string();
        s1_item.duration_ms = 4_000;

        let mut host = SdlNativeHost::new(paths.clone());
        let mut app = UIPodApp::from_host(&mut host);
        app.settings.repeat_mode = 0;
        host.apply_dsp(&app.settings);
        host.save_settings(&app.settings);

        // Start playback on Album (`5` tracks) at Track 2 (`index 1` = `T2`)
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
        let tel0 = host.audio_telemetry();
        app.sync_from_telemetry(tel0);
        assert_eq!(app.last_telemetry.title, "T2");

        // Advance `2_000 ms` -> Track 2 is now `2s` before EOF (`<= 2_500ms` lookahead window, so
        // `T3` has ALREADY been prefetched by `uipod_rs_host_queue_peek(1)`!)
        c_bridge::stub_advance_playback_ms(2_000);

        // Navigate to `Files` (`/sdcard_root`), focus `SynthFolder`, `Hold A` -> `Play Next` (row 2)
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

        // Also `Add to Queue` on `S1` (`Browse` inside `Singles` -> `Hold A` -> row 2 `Add to Queue`)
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

        // Verify exact 9-track queue: `[T1, T2 (active), F1, F2, F3, T3, T4, T5, S1]`
        let expected_uris = vec![
            album_tracks[0].uri.clone(),
            album_tracks[1].uri.clone(),
            f_uris[0].clone(),
            f_uris[1].clone(),
            f_uris[2].clone(),
            album_tracks[2].uri.clone(),
            album_tracks[3].uri.clone(),
            album_tracks[4].uri.clone(),
            s1_item.uri.clone(),
        ];
        assert_eq!(
            app.queue
                .entries()
                .iter()
                .map(|e| e.uri.clone())
                .collect::<Vec<_>>(),
            expected_uris
        );
        assert_eq!(app.queue.current_index(), 1);
        assert_eq!(app.queue.context(), &uipod_core::QueueContext::Custom);

        // Advance the remaining `2_000 ms` (`2s`) across Track 2 EOF -> `F1` MUST play next instead of stale `T3`!
        c_bridge::stub_advance_playback_ms(2_000);
        let tel_next = host.audio_telemetry();
        app.sync_from_telemetry(tel_next);
        assert_eq!(
            app.last_telemetry.current_uri, f_uris[0],
            "stale lookahead must be invalidated so F1 plays next instead of T3"
        );
        assert_eq!(app.queue.current_index(), 2);

        // Verify `.resume.cfg` persistence across a fresh cold boot!
        host.persist_resume_queue();
        c_bridge::c_audio_stop();
        c_bridge::with_bridge(|b| b.set_ordered_queue(Vec::new(), 0, None));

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
        assert_eq!(cold_app.queue.context(), &uipod_core::QueueContext::Custom);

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
            write_test_wav_pcm16(&p, 8_000, 4_000);
            let mut ti = c_bridge::build_minimal_track_item(&p.to_string_lossy());
            ti.title = format!("Song {i:02}");
            ti.artist = format!("Artist {:02}", (i % 6) + 1);
            ti.album = "Quiz Album".to_string();
            ti.codec = "WAV".to_string();
            ti.duration_ms = 4_000;
            all_tracks.push(ti);
        }

        let mut host = SdlNativeHost::new(paths);
        let mut app = UIPodApp::from_host(&mut host);

        // Case 1: `0` tracks in queue -> `queue_music_count() == 0`
        c_bridge::c_audio_stop();
        host.sync_queue_state(&[], 0, None, false);
        plugin_host::with_frozen_plugin_queue_session(&host, |api| {
            let ctx = unsafe { uipod_plugin_sdk::HostContext::from_raw(api) };
            assert_eq!(ctx.queue_music_count(), 0);
            assert!(ctx.queue_music_at(0).is_none());
        });

        // Case 2: `2` tracks in queue (paused at index `1`, `1_250 ms`) -> frozen during preview, 100% restored!
        let two_q = all_tracks[0..2].to_vec();
        host.play_queue(&two_q, 1, 1_250);
        host.sync_queue_state(&two_q, 1, Some("@custom"), false);
        host.set_playing(false); // paused at 1_250 ms!
        plugin_host::with_frozen_plugin_queue_session(&host, |api| {
            let ctx = unsafe { uipod_plugin_sdk::HostContext::from_raw(api) };
            assert_eq!(ctx.queue_music_count(), 2);
            // Play a completely different library track snippet mid-quiz:
            assert!(ctx.audio_play_track(&all_tracks[11].uri, 800));
            // Frozen user queue MUST NOT be overwritten by quiz snippet playback!
            assert_eq!(ctx.queue_music_count(), 2);
            assert_eq!(ctx.queue_music_at(0).unwrap().path, two_q[0].uri);
            assert_eq!(ctx.queue_music_at(1).unwrap().path, two_q[1].uri);
            ctx.audio_stop();
        });
        app.sync_queue_from_host(&mut host);
        assert_eq!(app.queue.len(), 2);
        assert_eq!(app.queue.current_index(), 1);
        assert_eq!(app.last_telemetry.pos_ms, 1_250);
        assert!(app.last_telemetry.paused, "paused state must be restored");

        // Case 3: `10` tracks in queue (playing at index `4`, `2_100 ms`) -> frozen during multiple
        // preview snippets, 100% restored in exact order + position + playing state on exit!
        let ten_q = all_tracks[0..10].to_vec();
        host.play_queue(&ten_q, 4, 2_100);
        host.sync_queue_state(&ten_q, 4, Some("@custom"), false);
        plugin_host::with_frozen_plugin_queue_session(&host, |api| {
            let ctx = unsafe { uipod_plugin_sdk::HostContext::from_raw(api) };
            assert_eq!(ctx.queue_music_count(), 10);
            for preview_idx in [0usize, 7, 11] {
                assert!(ctx.audio_play_track(&all_tracks[preview_idx].uri, 500));
                assert_eq!(ctx.queue_music_count(), 10);
            }
            for (i, expected) in ten_q.iter().enumerate() {
                let got = ctx.queue_music_at(i).unwrap();
                assert_eq!(got.path, expected.uri);
                assert_eq!(got.title, expected.title);
                assert_eq!(got.artist, expected.artist);
            }
            ctx.audio_stop();
        });
        app.sync_queue_from_host(&mut host);
        assert_eq!(app.queue.len(), 10);
        assert_eq!(app.queue.current_index(), 4);
        assert_eq!(
            app.queue
                .entries()
                .iter()
                .map(|e| e.uri.clone())
                .collect::<Vec<_>>(),
            ten_q.iter().map(|t| t.uri.clone()).collect::<Vec<_>>()
        );
        assert!(app.audio_playing, "playing state must be restored");
        assert_eq!(app.last_telemetry.pos_ms, 2_100);
        assert_eq!(app.queue.context(), &uipod_core::QueueContext::Custom);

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
        write_test_wav_pcm16(&p1, 8_000, 1_000);
        write_test_wav_pcm16(&p2, 8_000, 1_000);

        let t1 = uipod_core::TrackItem {
            id: p1.to_string_lossy().into_owned(),
            uri: p1.to_string_lossy().into_owned(),
            title: "Track One".to_string(),
            artist: "Artist A".to_string(),
            album: "Deck A EP".to_string(),
            codec: "WAV".to_string(),
            duration_ms: 180_000,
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
            duration_ms: 200_000,
            track_num: 1,
            is_cached: true,
            ..Default::default()
        };

        let mut host = SdlNativeHost::new(paths);
        let mut app = UIPodApp::from_host(&mut host);
        app.settings.dsp.dj_mode = 3; // DJ Master Tempo
        app.settings.dsp.dj_length = 0; // 4 Bars (8_000 ms @ 120 BPM)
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
        host.play_queue(&queue, 0, 0);
        host.sync_queue_state(&queue, 0, Some("DJSet"), false);
        app.jump_to_screen("now_playing", &mut host, None, None);

        // Synthesize 15s of 120 BPM Track 1 tail and 14s of 124 BPM Track 2 intro at 44.1 kHz
        let sr = 44_100u32;
        let make_beats = |sec: usize, bpm: f32, tone: f32| -> Vec<i16> {
            let frames = (sr as usize) * sec;
            let beat_p = (sr as f32) * 60.0 / bpm;
            let mut out = vec![0i16; frames * 2];
            for i in 0..frames {
                let t = i as f32 / sr as f32;
                let carrier = 0.30 * (2.0 * std::f32::consts::PI * tone * t).sin();
                let in_b = (i as f32) % beat_p;
                let kick = if in_b < (sr as f32) * 0.05 {
                    let kt = in_b / sr as f32;
                    0.50 * (-kt * 45.0).exp() * (2.0 * std::f32::consts::PI * 65.0 * kt).sin()
                } else {
                    0.0
                };
                let s = ((carrier + kick).clamp(-0.95, 0.95) * 24_000.0) as i16;
                out[i * 2] = s;
                out[i * 2 + 1] = s;
            }
            out
        };
        let pcm_a = make_beats(16, 120.0, 330.0);
        let pcm_b = make_beats(14, 124.0, 440.0);
        let delay_3s_frames = (sr as u64) * 3; // 3_000 ms downstream pcmbuf delay

        // Arm Deck A capture at 164_000 ms + open Deck B (with 3_000 ms downstream pcmbuf delay)
        let dj_total_rendered = c_bridge::stub_with_hw_audio(|s| {
            s.dj.deck_a_track = Some(t1.clone());
            s.dj.deck_b_track = Some(t2.clone());
            s.dj.mixer.begin_deck_a_capture(sr, &t1.album, 1, false, false);
            s.dj.mixer.set_track_timing(164_000, 180_000, 0);
            s.dj.mixer
                .set_deck_intel_hints(Some((120.0, 0.95, Some(0))), Some((124.0, 0.95, Some(0))));
            s.dj.mixer.push_deck_a_frames(&pcm_a);
            s.dj.mixer.set_track_timing(0, 0, 200_000);
            s.dj.mixer.finish_deck_a_and_begin_deck_b(&t2.album, 1, false);
            s.dj.downstream_frames = delay_3s_frames as usize;
            0u64
        });
        let _ = dj_total_rendered;

        // Moment Deck B begins decoding: `SdlNativeHost::audio_telemetry()` MUST stay on Track 1 (~161_000..176_000 ms)!
        let tel_b_open = host.audio_telemetry();
        app.sync_from_telemetry(tel_b_open.clone());
        assert_eq!(tel_b_open.title, "Track One");
        assert_eq!(tel_b_open.queue_index, 0);
        assert_eq!(tel_b_open.dur_ms, 180_000);
        assert!(
            (160_500..=176_000).contains(&tel_b_open.pos_ms),
            "pos_ms dropped to {} ms when Deck B opened!",
            tel_b_open.pos_ms
        );

        // Drain full transition into simulated pcmbuf (so `DualDeckMixer` reaches `Idle` while pcmbuf drains!)
        let rendered_frames = c_bridge::stub_with_hw_audio(|s| {
            assert!(s.dj.mixer.push_deck_b_frames(&pcm_b, false));
            let mut chunk = [0i16; 1024 * 2];
            let mut total = 0u64;
            while s.dj.mixer.phase() != uipod_dj::MixerPhase::Idle {
                let (n, _, _) = s.dj.mixer.render_s16_timed(&mut chunk);
                total += n as u64;
            }
            s.dj.speaker_pcmbuf_frame = 0;
            s.dj.dj_last_pcmbuf_frame = delay_3s_frames + total;
            total
        });

        // Step speaker across entire crossfade timeline with 3s downstream delay:
        let step_f = (sr as u64) / 25; // 40 ms
        let mut prev_t1_pos = 0u32;
        let mut prev_t2_pos = 0u32;
        let mut switched = false;
        let mut cur_f = 0u64;
        while cur_f < delay_3s_frames + rendered_frames {
            c_bridge::stub_with_hw_audio(|s| {
                s.dj.speaker_pcmbuf_frame = cur_f;
            });
            let tel = host.audio_telemetry();
            app.sync_from_telemetry(tel.clone());

            if !switched {
                if tel.title == "Track One" {
                    assert_eq!(tel.queue_index, 0);
                    assert_eq!(tel.dur_ms, 180_000);
                    assert!(tel.pos_ms >= 160_500, "Track 1 pos_ms hit {}", tel.pos_ms);
                    assert!(tel.pos_ms + 5 >= prev_t1_pos);
                    if tel.dj_status_pill.is_some() {
                        assert!(tel.pos_ms >= 170_000);
                    }
                    prev_t1_pos = tel.pos_ms;
                } else {
                    assert!(
                        prev_t1_pos >= 172_000,
                        "Track 1 pre-midpoint pos_ms must reach >= 172_000 ms, got {prev_t1_pos}"
                    );
                    switched = true;
                    assert_eq!(tel.title, "Track Two");
                    assert_eq!(tel.queue_index, 1);
                    assert_eq!(app.queue.current_index(), 1);
                    assert_eq!(tel.dur_ms, 200_000);
                    assert!(
                        (3_500..=4_600).contains(&tel.pos_ms),
                        "Expected midpoint Track 2 pos ~4_000 ms, got {} ms",
                        tel.pos_ms
                    );
                    prev_t2_pos = tel.pos_ms;
                }
            } else {
                assert_eq!(tel.title, "Track Two");
                assert_eq!(tel.queue_index, 1);
                assert_eq!(tel.dur_ms, 200_000);
                assert!(tel.pos_ms + 25 >= prev_t2_pos);
                prev_t2_pos = tel.pos_ms;
            }
            cur_f += step_f;
        }
        assert!(switched, "Expected atomic midpoint switch to Track Two");
        assert!(prev_t2_pos >= 11_500);

        // Verify Pre-Midpoint Seek cancels premature Deck B advance & `scrub_commit_guard` blocks stale polls!
        host.play_queue(&queue, 0, 10_000);
        c_bridge::stub_with_hw_audio(|s| {
            // Simulate premature DMA advance to Track 2 BEFORE speaker crossed midpoint!
            s.audible_track = Some(t2.clone());
            s.dj.deck_a_track = Some(t1.clone());
            s.dj.deck_b_track = Some(t2.clone());
            s.dj.mixer.begin_deck_a_capture(sr, &t1.album, 1, false, false);
            s.dj.mixer.set_track_timing(165_000, 180_000, 200_000);
            s.dj.mixer.push_deck_a_frames(&pcm_a);
            s.dj.mixer.finish_deck_a_and_begin_deck_b(&t2.album, 1, false);
            s.dj.downstream_frames = delay_3s_frames as usize;
        });
        let _ = c_bridge::uipod_rs_host_queue_advance(1); // premature cursor advance to Track 2

        let pre_seek_tel = host.audio_telemetry();
        app.sync_from_telemetry(pre_seek_tel.clone());
        assert_eq!(pre_seek_tel.title, "Track One");

        // Commit rewind scrub from ~162_000 ms back into Track 1 (~80_000 ms) while Track 1 is still audible:
        let old_seek_gen = app.last_telemetry.seek_gen;
        app.button_down(btn::LEFT, &host);
        while app.pos_ms > 80_000 {
            app.step_headless(0.02, &mut host);
        }
        let committed_target = app.pos_ms;
        assert!((78_000..=80_000).contains(&committed_target));
        app.button_up(btn::LEFT, &mut host);

        // Inject one stale pre-seek telemetry frame (`pos_ms = 50_000`, `old_seek_gen`) within 250ms guard:
        let mut stale_tel = host.audio_telemetry();
        stale_tel.pos_ms = 50_000;
        stale_tel.seek_gen = old_seek_gen;
        app.sync_from_telemetry(stale_tel);
        assert_eq!(
            app.pos_ms, committed_target,
            "scrub_commit_guard must block stale pre-seek 50_000 ms poll"
        );

        // Fresh post-seek telemetry acknowledged on Track 1 at `committed_target`:
        let fresh_tel = host.audio_telemetry();
        app.sync_from_telemetry(fresh_tel.clone());
        assert_eq!(fresh_tel.title, "Track One");
        assert_eq!(fresh_tel.queue_index, 0);
        assert_eq!(fresh_tel.pos_ms, committed_target);
        assert_eq!(app.pos_ms, committed_target);

        let _ = fs::remove_dir_all(&tmp);
    }
}
