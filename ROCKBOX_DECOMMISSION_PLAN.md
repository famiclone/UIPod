# UIPod Legacy Rockbox Audit & Incremental Rust Decommission Plan

> **Status:** Read-Only Architectural Audit & Strangler-Fig Execution Roadmap  
> **Scope:** 100% elimination of inherited Rockbox C (`apps/`, `firmware/`, `lib/rbcodec/`, `lib/skin_parser/`, `tools/`) in favor of modular, preemptive Rust workspace crates shared across **TrimUI Brick / Linux (`aarch64-unknown-linux-gnu`)**, **Android (`aarch64-linux-android`)**, and **Web (`wasm32-unknown-unknown`)**.

---

## 1. Current Architecture Snapshot

### 1.1 Repository Code Volume: Compiled C vs. Dead C vs. Rust

All counts below are verified directly from the workspace source tree and preprocessor-expanded Make graphs (`tools/configure --target=210` for TrimUI Brick Linux GCC and `tools/configure --target=215` for Android NDK Clang), excluding generated build outputs (`target/`, `build-*`, `dist/`, `node_modules/`, `web/src/wasm-pkg/`).

| Tree / Target Layer | Files | Source LOC | Compiled into UIPod? | Role Today |
| :--- | ---: | ---: | :--- | :--- |
| **`apps/` (C/ASM)** | 89 | 73,300 | **100% Compiled** (89/89) | `main.c`, playback/pcmbuf/buffering, legacy Rockbox menus/WPS/skin engine, and 25 `uipod_*.c` feature controllers |
| **`apps/` (Headers `.h`)** | 90 | 9,346 | Reachable (90/90) | Rockbox app headers + `uipod_rs_*.h` C FFI declarations |
| **`apps/lang/` + `bitmaps/`** | 16 | 25,139 | Build-time (`genlang`/`bmp2rb`) | `english.lang` (20,824 LOC), `ukrainian.lang` (3,728 LOC), 3 legacy `.bmp` logos/icons |
| **`firmware/` (C/ASM)** | 100 | 37,930 | **100% Compiled** (98 Brick / 97 Android) | Cooperative `sigaltstack` kernel, `buflib`, SDL2 window/GL/input, ALSA/Android PCM sinks, `tape_deck_fx.c`, HTTP/HTTPS sockets, sysfs/power |
| **`firmware/` (Headers `.h`)** | 139 | 12,802 | Reachable (139/139) | Kernel, SDL, audiohw, and `config/retro-handheld.h` headers |
| **`lib/rbcodec/` (Compiled C)** | 357 | 147,151 | **Compiled** (357 Brick / 347 Android) | `dsp/` (17 files, 4,961 LOC), `metadata/` (40 files, 10,714 LOC), `codecs/` (300 files, 131,476 LOC; 38 `.codec` `.so` plugins on Brick, 37 on Android) |
| **`lib/sqlite/` (`sqlite3.c`)** | 1 | 269,613 | **Compiled** | Amalgamated SQLite3 linked into core solely for `apps/uipod_library.c` (`269.6k` LOC = **49.9%** of all compiled Rockbox C!) |
| **`lib/{utf8proc,skin_parser,tlsf,fixedpoint}`** | 8 | 21,456 | **Compiled** | Unicode tables (17,985 LOC), `.wps` skin parser (1,863 LOC), TLSF codec allocator (1,117 LOC), Q-math (491 LOC) |
| **`lib/` (Headers `.h` — Reachable)** | 395 | 105,883 | Reachable | `sqlite3.h`, `rbcodec`, `tlsf`, `skin_parser`, `umtprd` headers |
| **`lib/rbcodec/` (Strictly Uncompiled Dead C/H)** | **24** | **5,621** | **0% Compiled (DEAD)** | Orphaned `codecs/nsf.c` (141 LOC) + 11 `libgme/{nes_*,nsf_*,nsfe_info}.c` (3,205 LOC) + 12 unreachable `libgme/{nes_*,nsf_*}.h` headers (2,275 LOC) |
| **`lib/{umtprd,tplayer_plugins}` (Out-of-Tree C)** | 42 | 10,445 | Standalone Brick binaries | `umtprd` MTP responder (39 files, 9,897 LOC) + Allwinner CedarX video shims (3 files, 548 LOC) — **zero Rockbox dependencies** |
| **`tools/` (Host C + Build Scripts)** | 45 | 31,522 | 5 C files built (`19,377` LOC); `convttf.c` (`1,522` LOC) **DEAD** | `configure` (4,555 LOC), `bmp2rb.c`, `convbdf.c`, `codepages.c`, `rdf2binary.c`, plus committed macOS Mach-O binaries & `.dSYM` bundles |
| **`android/` (Java + Manifest)** | 4 | 1,189 | **100% Compiled** (Android APK) | `UIPodActivity.java` (998 LOC), `UIPodPlaybackService.java` (123 LOC), `AndroidManifest.xml` (64 LOC) |
| **`crates/*` (13 Shared Rust Crates)** | 88 | **76,041** | **100% Compiled** (`libuipod_ffi.a` + WASM) | `uipod-ui`, `uipod-ebook`, `uipod-codecs`, `uipod-dj`, `uipod-nsf`, `uipod-navidrome`, `uipod-jellyfin`, `uipod-track-intel`, `uipod-listenbrainz`, `uipod-lastfm`, `uipod-plugin-sdk`, `uipod-plugins`, `uipod-ffi` |
| **`plugins/*` (12 Native Rust Plugins)** | 16 | **18,262** | **100% Compiled** (`.uipod` / `.so`) | `sound-racer`, `beat-stack`, `pulsar-vanguard`, `dj-mixer`, `text-viewer`, `tetris`, `music-quiz`, `snake`, `brick-breaker`, `uipod-2048`, `stopwatch`, `lcd-plasma` |
| **`web/uipod-wasm` + `web/src` (Rust + TS)** | 11 | **23,418** | **100% Compiled** (Web) | `uipod-wasm` (`17,718` LOC Rust) + `audio.ts` (`1,598` LOC), `main.ts` (`1,413` LOC), `i18n.ts` (`183` LOC), `styles.css`/`index.html` (`2,468` LOC) |

#### Compiled C Surface Grouped by Subsystem (`apps/` + `firmware/` + `lib/`)

Across the union of TrimUI Brick (`Target 210`: **552 C/ASM files, 547,992 LOC**) and Android (`Target 215`: **541 C/ASM files, 544,937 LOC**), the **554 compiled Rockbox C/ASM files (549,240 LOC)** plus **42 out-of-tree companion C files (10,445 LOC)** divide into 8 exact subsystems:

| # | Subsystem | C/ASM Files | LOC | Key Files & Notes |
| :- | :--- | ---: | ---: | :--- |
| 1 | **`kernel/threading/alloc`** | 20 | 5,910 | `firmware/kernel/{thread.c,queue.c,mrsw_lock.c,mutex.c,semaphore.c,thread-common.c,tick.c}`, `firmware/asm/{thread.c,thread-unix.c}`, `kernel-sdl.c`, `buflib_mempool.c` (1,098), `chunk_alloc.c` (318) |
| 2 | **`sdl-host/input/video/sysfs`** | 34 | 16,440 | `apps/{main.c,action.c,uipod_daemon.c,uipod_video.c}`, `firmware/target/hosted/sdl/{system-sdl.c,window-sdl.c,button-sdl.c}`, `retro-handheld/{power-target.c,backlight-target.c,video-target.c,uipod-http-target.c,uipod-https-target.c}`, `powermgmt.c` |
| 3 | **`playback/pcmbuf/dsp/audio`** | 41 | 24,802 | `apps/{playback.c [3,739],pcmbuf.c [1,821],buffering.c [1,672],uipod_autoeq.c [1,330],uipod_dj.c [1,194],codec_thread.c [783],uipod_track_intel.c [589],uipod_midi.c [397],audio_thread.c [147]}`, `pcm-alsa.c` (1,999, Brick-only), `pcm-sdl-android.c` (1,038, Android-only), `trimpod-alsa.c` (595, Brick-only), `audiohw-android.c` (210, Android-only), `tape_deck_fx.c` (1,967), `lib/rbcodec/dsp/*` (17 files, 4,961) |
| 4 | **`codecs/metadata`** | 341 | 142,553 | `apps/codecs.c` (363), `lib/rbcodec/metadata/*` (40 files, 10,714), `lib/rbcodec/codecs/*` (300 files, 131,476; note `sid.c` + `cRSID/*` [10 files, 1,556 LOC] compile on Brick GCC only due to `#ifndef __clang__` at `lib/rbcodec/codecs/SOURCES:44`) |
| 5a | **`playlists/vfs/settings/common`** | 40 | 18,960 | `apps/{playlist.c [3,840],misc.c [1,755],settings_list.c [1,311],settings.c [1,264],playlist_viewer.c [1,148],tree.c [598],cuesheet.c [465],filetypes.c [433],filetree.c [408]}`, `filesystem-app.c` (513), `filesystem-unix.c` (234), `firmware/common/*` (26 files, 6,219) |
| 5b | **`uipod-c-controllers`** | 20 | 24,959 | `uipod_jellyfin.c` (3,259), `uipod_folders.c` (2,519), `uipod_library.c` (2,191), `uipod_navidrome.c` (2,149), `uipod_playlists.c` (1,873), `uipod_nowplaying.c` (1,835), `uipod_plugins.c` (1,540), `uipod_rs_ui_glue.c` (1,293), `uipod_nsf_ui.c` (1,170), `uipod_downloads.c` (1,134), `uipod_lastfm.c` (1,053), `uipod_visualizer.c` (982), `uipod_listenbrainz.c` (911), `uipod_m4b.c` (618), `uipod_library_browse.c` (590), `uipod_transition.c` (516), `uipod_keyboard.c` (462), `uipod_ui.c` (451), `uipod_page.c` (251), `uipod_mainmenu.c` (162) |
| 6 | **`legacy-ui/wps/menus/fonts`** | **54** | **26,620** | **Runtime-superseded Rockbox UI:** `apps/gui/skin_engine/*` (6 files, 5,723), `lib/skin_parser/*` (4 files, 1,863), `apps/recorder/{jpeg_load,bmp,resize,icons}.c` (3,979), `firmware/drivers/lcd-*` (4 files, 2,413), `firmware/{font,font_cache,arabjoin,bidi,hangul,screendump}.c` (2,047), `apps/gui/{wps,list,option_select,statusbar,splash,yesno,...}.c` (6,489), `apps/{menu,root_menu,menus/*}.c` (3,250) |
| 7 | **`embedded-c-support-libs`** | 5 | 289,206 | `lib/sqlite/sqlite3.c` (269,613), `lib/utf8proc/{utf8proc.c,utf8proc_data.c}` (17,985), `lib/tlsf/src/tlsf.c` (1,117), `lib/fixedpoint/fixedpoint.c` (491) |
| 8 | **`out-of-tree-brick-companions`** | 42 | 10,445 | `lib/umtprd/*` (39 files, 9,897 LOC -> `uipod/umtprd`) + `lib/tplayer_plugins/*` (3 files, 548 LOC -> `uipod/video/*.so`) — independent Makefiles invoked by `build.sh:94-97` |

---

### 1.2 Runtime Ownership Across Targets

```mermaid
flowchart TB
    subgraph BRICK["TrimUI Brick / Linux (Target 210: uipod ELF)"]
        BM["C main() — apps/main.c:136"] --> BK["Rockbox Cooperative Kernel\nfirmware/kernel/thread.c + asm/thread-unix.c\n(SIGUSR1 sigaltstack + setjmp/longjmp on 1 pthread)"]
        BK --> BUI["C Menu/Page Loops (apps/root_menu.c, uipod_*.c)\ncalling libuipod_ffi.a -> uipod-ui (GLES 3.0)"]
        BK --> BAUD["C Audio/Codec/Buffer Coroutines\napps/{playback,pcmbuf,buffering,codec_thread}.c"]
        BAUD --> BCOD["38 dlopen .codec plugins (lib/rbcodec)\n+ 3 Rust codecs (uipod-nsf, gsf, midi)"]
        BAUD --> BALSA["OS Writer Thread — pcm-alsa.c + trimpod-alsa.c\n+ tape_deck_fx.c -> ALSA hw:0,0 / dmix / BlueALSA pipe"]
    end

    subgraph ANDROID["Android arm64-v8a (Target 215: libmain.so)"]
        AM["Java UIPodActivity -> SDLActivity\n-> C SDL_main() (apps/main.c:131)"] --> AK["Same Rockbox Cooperative Kernel\n(SIGUSR1 sigaltstack + setjmp/longjmp)"]
        AK --> AUI["Same C Menu/Page Loops\n-> libuipod_ffi.a -> uipod-ui (GLES 3.0)"]
        AK --> AAUD["Same C Audio/Codec/Buffer Coroutines"]
        AAUD --> ACOD["37 dlopen libcodec_*.so (sid excluded under Clang)\n+ 3 Rust codecs (uipod-nsf, gsf, midi)"]
        AAUD --> ASDL["OS Writer Thread + Lock-Free SPSC Ring (32768 frms)\npcm-sdl-android.c -> SDL2 Audio (AAudio)"]
    end

    subgraph WEB["Web Simulator (web/uipod-wasm — ZERO Rockbox C)"]
        WM["TypeScript RAF + Event Loop (web/src/main.ts)"] --> WAPP["Pure-Rust UIPodApp State Machine\nweb/uipod-wasm/src/app.rs (6,663 LOC)"]
        WAPP --> WUI["uipod-ui + VizEngine (WebGL2)"]
        WAPP --> WPLUG["12 Pure-Rust Plugins + uipod-ebook"]
        WAPP --> WAUD["WebAudio Graph (web/src/audio.ts)\n+ Rust uipod-dj + uipod-nsf/gsf/midi + uipod-track-intel"]
    end
```

| Architectural Layer | TrimUI Brick (`Target 210`) | Android (`Target 215`) | Web (`web/uipod-wasm`) |
| :--- | :--- | :--- | :--- |
| **Entry Point** | C `main()` (`apps/main.c:136`) + `uipod_daemon_early_main()` | Java `UIPodActivity` -> `SDL_main()` (`apps/main.c:131`) | Rust `UIPodWasm::new()` (`web/uipod-wasm/src/lib.rs:77`) |
| **Frame & Input Loop** | Split: `sdl_event_thread` (`system-sdl.c:85`) pushes to Rockbox `button_queue`; `main` coroutine blocks in `get_action()` (`action.c`) | Same Rockbox `get_action()` loop, pumping `sdl_android_pump_events()` inside `wait_for_interrupt()` (`kernel-sdl.c:210`) | Single-thread non-blocking `UIPodWasm::render(dt_sec, ...)` at 60–120 Hz |
| **Navigation & Screen State** | Nested blocking C stacks (`root_menu` -> `do_menu` -> `uipod_page_run` -> `gui_synclist`) | Identical blocking C call stacks | Pure-Rust `Vec<Screen>` enum stack (`50` variants in `web/uipod-wasm/src/app.rs:102-172`) |
| **UI & Visualizer Rendering** | **100% Rust** `crates/uipod-ui` (`UiEngine` + `VizEngine`, OpenGL ES 3.0) via `uipod_rs_ui_glue.c`; legacy `lcd-24bit.c` kept only as dead fallback | **100% Rust** `crates/uipod-ui` (OpenGL ES 3.0) | **100% Rust** `crates/uipod-ui` (WebGL2) |
| **Settings & Playlists** | C `global_settings` (`config.cfg` via `settings.c`) + C `playlist.c` (`.m3u8` + `.control` binary journal) | Identical C `settings.c` + `playlist.c` | Pure-Rust `DspConfig` + `UIPodApp` structs (`app.rs:189`) + JSON state |
| **Library Index** | C `apps/uipod_library.c` querying 269.6k-LOC C `sqlite3.c` on tmpfs + SD writeback | Identical C `uipod_library.c` + `sqlite3.c` | In-memory Rust `Vec<Track>` (`web/uipod-wasm/src/library.rs`) + `TrackIntelDb` |
| **Network Clients** | Rust `uipod-{navidrome,jellyfin,lastfm,listenbrainz}` calling C socket/OpenSSL shims (`uipod-http-target.c`, `uipod-https-target.c`) | Identical Rust crates + static OpenSSL 3.0.15 (`libssl.a`/`libcrypto.a`) | Simulated / offline in browser |
| **Audio Engine & Mixing** | Hybrid: Rockbox `playback.c`/`pcmbuf.c`/`dsp/` for normal tracks; Rust `uipod-dj` (`DualDeckMixer` + `ManualDjCore`) for Crossfade & DJ Mixer; C `tape_deck_fx.c` + `pcm-alsa.c` at output | Identical hybrid engine feeding `pcm-sdl-android.c` SPSC ring -> SDL2/AAudio | WebAudio `BiquadFilterNode`/FX graph (`audio.ts`) + Rust `DualDeckMixer` & `ManualDjCore` |
| **Audio Decoders** | 38 C `.codec` plugins (`lib/rbcodec`) + 3 Rust built-ins (`nsf`, `gsf`, `midi` via `uipod-codecs`); **plus** `symphonia` inside `uipod-dj` for Manual DJ decks! | 37 C `libcodec_*.so` plugins (missing `.sid`) + 3 Rust built-ins + `symphonia` in `uipod-dj` | Browser `decodeAudioData` (MP3/FLAC/WAV/OGG/M4A) + Rust `uipod-nsf`, `gsf`, `midi` |

---

### 1.3 Cross-Target Parity Gap & Reusable Rust Assets Already in Repo

Inspecting `crates/*` and `web/uipod-wasm` reveals that **most of Rockbox `apps/*` has already been re-engineered in pure Rust**, but half of it is trapped inside `web/uipod-wasm` or `uipod-dj` instead of shared workspace crates:

1. **Complete Screen & Menu Router (`web/uipod-wasm/src/app.rs`, 6,663 LOC):** Already models all 12 toggleable Main Menu rows (`MainMenuId`), all 50 UIPod screens (`Screen` enum), `DspConfig` (EQ, AutoEQ, Tape Mode, Reverb, Delay, Chorus, Flanger, ReplayGain, DJ Crossfade, Direct DAC), `KbdTarget` virtual keyboard editing, and screen transition choreography — with **zero** Rockbox dependencies. Promoting this state machine into a shared `crates/uipod-core` crate immediately replaces `apps/root_menu.c`, `apps/menu.c`, `apps/menus/*.c`, `apps/gui/*.c`, `apps/settings.c`, `apps/settings_list.c`, and 15+ `apps/uipod_*.c` UI glue files (~38,000 LOC of C).
2. **Preemptive Streaming Multi-Format Decoder & Dual-Deck Engine (`crates/uipod-dj/src/{manual.rs,decoder.rs}`, 7,874 LOC):** `ManualDjCore` + `DeckRefillWorker` + `DeckFileDecoder` already decode `MP3`, `FLAC`, `OGG Vorbis`, `WAV`, `AIFF`, `M4A/AAC/ALAC` (via `symphonia`), `Opus` (via `OpusHostFns`), `.nsf`/`.nsfe` (`uipod-nsf`), and `.gsf`/`.minigsf`/`.mid`/`.midi` (`uipod-codecs`) on a background `std::thread`, feeding a real-time audio callback (`uipod_rs_manual_dj_render_s16`) with WSOLA pitch-locked time-stretch, Vinyl resampling, Butterworth Bass-Swap, and lock-free `SeqLock` telemetry — **completely bypassing `apps/playback.c`, `apps/codec_thread.c`, and `apps/pcmbuf.c` whenever the DJ Mixer plugin is active**.
3. **E-Book Reader & Text Layout (`crates/uipod-ebook`, 15,122 LOC):** Already shared between `plugins/text-viewer` (Brick/Android) and `web/uipod-wasm` (`.epub`, `.fb2`, `.fb2.zip`, `.mobi`, `.md`, `.txt`).
4. **Album Art Image Decoding (`crates/uipod-ui/src/ffi.rs:1951`, `uipod_rs_image_decode_rgb`):** Already decodes JPEG/PNG/WebP cover art in pure Rust (`image` crate) for `apps/uipod_nowplaying.c`, making Rockbox's 3,979-LOC `apps/recorder/{jpeg_load,bmp,resize}.c` completely redundant.
5. **Remaining Platform Gaps:**
   - **`.sid` parity bug:** `lib/rbcodec/codecs/SOURCES:44` wraps `sid.c` in `#ifndef __clang__`, so `.sid` compiles on TrimUI Brick (GCC) but is **silently missing on Android** (NDK Clang) and Web.
   - **Plugin execution model:** Native Brick/Android loads 12 `.uipod`/`.so` `cdylib` plugins via `dlopen` (`crates/uipod-plugins`), whereas `web/uipod-wasm/src/plugins.rs` (9,321 LOC) maintains a separate compiled-in Rust copy of the plugins instead of linking the `plugins/*` crates directly via a static plugin registry feature flag.

---

### 1.4 Threading & Real-Time Audio Hazards Caused by Rockbox

Rockbox's hosted threading model (`#define HAVE_SIGALTSTACK_THREADS` in `autoconf.h`) is the single largest source of fragility, latency workarounds, and subtle bugs in UIPod:

1. **Fake Cooperative Coroutines Multiplexed via `SIGUSR1` + `longjmp` (`firmware/asm/thread-unix.c:98-328`):**
   - `main` (UI), `audio` (`apps/audio_thread.c`), `codec` (`apps/codec_thread.c`), and `buffering` (`apps/buffering.c`) are **not OS threads**. `make_context()` raises `SIGUSR1` on `SA_ONSTACK` to capture a `jmp_buf` on a static C byte array (`audio_stack` = `DEFAULT_STACK_SIZE + 256 KB` at `audio_thread.c:51`; `codec_stack` = `DEFAULT_STACK_SIZE + 512 KB` at `codec_thread.c:93`), and `load_context()` switches stacks with `setjmp`/`longjmp` — forcing `#undef _FORTIFY_SOURCE` (`firmware/kernel/thread.c:27`) because glibc's `__longjmp_chk` aborts on cross-stack jumps.
   - **OS TLS & `libstd` Hazard:** All 4 Rockbox coroutines execute on the **exact same OS `pthread_t`** (`main_thread`), sharing a single POSIX/Rust thread-local storage block (`errno`, `std::thread::current()`, panic hook state, allocator thread caches). Calling any Rust `Mutex::lock()` across a path that can transitively invoke Rockbox `yield()` or `queue_send()` risks single-pthread self-deadlock (no OS thread exists to unlock the `Mutex`).
   - **Uncapped Stack Overflow Corruption:** Static coroutine arrays have no MMU guard pages. As documented in `firmware/drivers/audio/trimpod-alsa.c:231-235`, calling `snd_mixer_*` (11,920 B stack frame) on `audio_thread` previously overflowed the coroutine stack and wedged the device, forcing UIPod to spawn child `amixer` processes via `popen()` just to read USB DAC mixer dB ranges.
2. **60 FPS VSync Starvation of `codec_thread` (`apps/uipod_plugins.c:92-105`):**
   - Because `main` and `codec` share one OS thread cooperatively, any 60 FPS OpenGL loop paced by `SDL_GL_SwapWindow` (~16.67 ms hardware VSync block) blocks the entire OS pthread without entering Rockbox `sleep()`, starving `codec_thread` until `pcmbuf` drains and audio cuts out. `apps/uipod_plugins.c:100-105` has to manually call `yield(); yield(); yield();` (`pump_background_threads()`) every frame as a band-aid.
3. **100 Hz Polling Wakeup Tax & Simulated IRQ Global Lock (`firmware/target/hosted/sdl/kernel-sdl.c:45-218`):**
   - `kernel-sdl.c` emulates bare-metal CPU interrupts using `SDL_AddTimer` (`tick_timer` at `HZ=100`, every 10 ms) and a global `sim_irq_mtx` mutex. Idle waiting (`wait_for_interrupt()` at `kernel-sdl.c:206-218`) cannot block indefinitely because of a lost-wakeup race between `enable_irq()` and `SDL_CondWait()`, so it spins on `SDL_CondWaitTimeout(wfi_cond, wfi_mutex, 10)` **100 times per second even when paused and idle**, burning handheld battery.
   - On Android (`kernel-sdl.c:208-212` and `window-sdl.c:150-153`), `sdl_android_pump_events()` had to be injected into both `wait_for_interrupt()` and `sdl_gl_make_current()` because SDL events must be pumped on `SDL_main`'s thread while Rockbox coroutines block inside `sim_irq_mtx`.
4. **Multi-Second `pcmbuf` FIFO Latency vs. Live Controls (`apps/pcmbuf.c:78-80`, `apps/codecs.c:198-227`):**
   - `pcmbuf.c` buffers `2–3+ seconds` (`MIN_BUFFER_SIZE = BYTERATE * 3`) of post-DSP PCM ahead of the hardware sink. Consequently:
     - Rockbox's C `eq.c` / `dsp_core.c` lives *upstream* of `pcmbuf` (`codec_thread.c:277`), meaning EQ slider tweaks in Rockbox lag behind audible sound by up to 2–3 seconds unless buffered audio is flushed, whereas `tape_deck_fx.c` had to be bolted *downstream* inside `pcm-alsa.c` / `pcm-sdl-android.c` for instant response.
     - Interactive `.nsf` channel muting and `.mid` SoundFont hot-swaps forced a special `pcmbuf_set_low_latency(true)` hack (`apps/codecs.c:201-227`) that dynamically toggles buffer watermarks 3 seconds before EOF so `DualDeckMixer` doesn't underrun.
     - `uipod_dj.c:128-190` must manually back-calculate `current_speaker_pcmbuf_frame()` across `pcmbuf_total_played_frames()`, `pcm_alsa_output_delay_us()`, and `tape_deck_fx_delay_us()` to keep Now Playing playheads aligned with audible crossfades.
5. **Synchronous UI Stalls During SQLite Scans (`apps/uipod_library.c:16-20`):**
   - Because Rockbox VFS (`open`/`readdir`) and `get_metadata()` are not thread-safe across OS pthreads, `uipod_library.c` must scan the SD card synchronously on `main` and call `yield()` per file rather than indexing on a background low-priority OS thread.

---

### 1.5 Complete Rust <-> C FFI Seam Inventory

> **Critical Architectural Finding:** `crates/*` contain **ZERO** `extern "C"` calls to Rockbox functions (`rb_*`, `audio_*`, `pcm_*`, `global_settings`, `yield()`, or Rockbox VFS). All 247 cross-language symbols are **exported by Rust (`C -> Rust`)**, while reverse calls use **65 explicit function-pointer callbacks** injected at init/run time plus **6 POSIX `libc`/`libdl` calls**.

#### Direction A: Rust -> C (`extern "C"` Declarations & Injected Callback Vtables)

| Mechanism | Count | Exact Source File & Lines | Symbols / Slots & Replacement Target |
| :--- | ---: | :--- | :--- |
| **Direct `extern "C"` (Production)** | 5 | `crates/uipod-plugins/src/lib.rs:29-32`<br>`crates/uipod-track-intel/src/worker.rs:50` | POSIX `dlopen`, `dlsym`, `dlclose`, `dlerror`, and `nice` (standard OS `libc`, **zero Rockbox symbols**) |
| **Direct `extern "C"` (Tests / Dev Examples Only)** | 18 | `crates/uipod-codecs/tests/phase2_nsf_integration.rs:32-61` (12)<br>`crates/uipod-ui/examples/render_preview.rs:22-38` (6) | Test-only `sqlite3_*` FFI (verifying C schema compatibility) and macOS `CGL*` headless preview |
| **`UIPodPluginApi` Host Vtable** | 47 | `crates/uipod-plugin-sdk/src/lib.rs:744-895` (implemented in `apps/uipod_plugins.c:122-1210`) | Clock/sleep (`2`), i18n/data-dir/theme (`3`), GPU canvas (`14`), input/menus/kbd/toast (`4`), audio transport & telemetry (`11`), library (`2`), Manual DJ (`11`) -> moves to pure-Rust host in Phase 1/2 |
| **HTTP Transport Vtables** | 11 | `uipod-navidrome/src/lib.rs:33-46` (`3`)<br>`uipod-jellyfin/src/lib.rs:28-46` (`3`)<br>`uipod-lastfm/src/lib.rs:32-48` (`2`)<br>`uipod-listenbrainz/src/lib.rs:29-46` (`2`) + cancel fns | `http_get` / `http_request` / `http_download_file` / `http_free` backed by `uipod-http-target.c` + `uipod-https-target.c` -> replaced by pure-Rust `ureq` + `rustls` in Phase 1 |
| **Catalog Sync Row Callbacks** | 7 | `uipod-navidrome/src/lib.rs:223-232` (`3`)<br>`uipod-jellyfin/src/lib.rs:300-311` (`4`) | `TpNavOnSongFn`, `TpJfOnViewFn`, `TpJfOnVideoFn`, `TpJfOnSongFn`, progress/path iterators -> eliminated when SQLite library moves to Rust in Phase 1 |
| **`OpusHostFns` Callback Struct** | 3 | `crates/uipod-dj/src/decoder.rs:41-52` (wired in `apps/uipod_dj.c`) | `opus_decoder_get_size`, `opus_decoder_init`, `opus_decode` dynamically resolved from `opus.codec` -> replaced by direct Rust Opus decoder in Phase 2/3 |
| **`CIntelPcmFallbackFn` & `UIPodRsGlGetProc`** | 2 | `crates/uipod-ffi/src/lib.rs:555`<br>`crates/uipod-ui/src/ffi.rs:32` | Track-intel C PCM fallback (`uipod_track_intel.c`) & `SDL_GL_GetProcAddress` loader |

#### Direction B: C / JNI -> Rust (`247` `#[no_mangle] pub extern "C" fn` Exports)

Every `#[no_mangle] extern "C" fn` in the workspace (`247` total; **220 called from C**, **5 called from Android Java JNI**, **1 plugin SDK entry macro**, and **21 unreferenced dead FFI exports**):

<details>
<summary><strong>1. <code>crates/uipod-codecs</code> — Built-in Rust Codecs, Metadata & NSF/MIDI Controls (30 symbols; 5 JNI, 1 unused)</strong></summary>

| Symbol | Defined At | C / Java Callers |
| :--- | :--- | :--- |
| `uipod_rs_codec_is_builtin` | `crates/uipod-codecs/src/lib.rs:212` | `apps/codecs.c` |
| `uipod_rs_codec_open` | `crates/uipod-codecs/src/lib.rs:222` | `apps/codecs.c` |
| `uipod_rs_codec_sample_rate` | `crates/uipod-codecs/src/lib.rs:270` | `apps/codecs.c` |
| `uipod_rs_codec_duration_ms` | `crates/uipod-codecs/src/lib.rs:280` | `apps/codecs.c`, `apps/uipod_dj.c`, `apps/uipod_track_intel.c` |
| `uipod_rs_codec_elapsed_ms` | `crates/uipod-codecs/src/lib.rs:290` | `apps/codecs.c`, `apps/uipod_dj.c`, `apps/uipod_track_intel.c` |
| `uipod_rs_codec_seek_ms` | `crates/uipod-codecs/src/lib.rs:300` | **0 callers (DEAD FFI)** — superseded by `seek_step_ms` |
| `uipod_rs_codec_seek_step_ms` | `crates/uipod-codecs/src/lib.rs:314` | `apps/codecs.c` |
| `uipod_rs_codec_render_s16` | `crates/uipod-codecs/src/lib.rs:331` | `apps/codecs.c` |
| `uipod_rs_codec_close` | `crates/uipod-codecs/src/lib.rs:353` | `apps/codecs.c` |
| `uipod_rs_gsf_parse_metadata` | `crates/uipod-codecs/src/lib.rs:360` | `lib/rbcodec/metadata/gsf.c` |
| `uipod_rs_midi_parse_metadata` | `crates/uipod-codecs/src/lib.rs:428` | `lib/rbcodec/metadata/midi.c` |
| `uipod_rs_midi_set_soundfont` | `crates/uipod-codecs/src/lib.rs:471` | `apps/uipod_midi.c` |
| `uipod_rs_midi_get_soundfont` | `crates/uipod-codecs/src/lib.rs:485` | `apps/uipod_midi.c` |
| `uipod_rs_nsf_get_channel_mute_mask` | `crates/uipod-codecs/src/nsf_bridge.rs:507` | `apps/uipod_nowplaying.c`, `apps/uipod_nsf_ui.c` |
| `uipod_rs_nsf_set_channel_mute_mask` | `crates/uipod-codecs/src/nsf_bridge.rs:512` | `apps/uipod_nsf_ui.c` |
| `uipod_rs_nsf_get_active_chip_flags` | `crates/uipod-codecs/src/nsf_bridge.rs:519` | `apps/uipod_nowplaying.c`, `apps/uipod_nsf_ui.c`, `apps/uipod_plugins.c`, `apps/gui/wps.c` |
| `uipod_rs_nsf_get_endless_loop` | `crates/uipod-codecs/src/nsf_bridge.rs:527` | `apps/codecs.c`, `apps/uipod_dj.c`, `apps/uipod_nowplaying.c`, `apps/gui/wps.c` |
| `uipod_rs_nsf_set_endless_loop` | `crates/uipod-codecs/src/nsf_bridge.rs:532` | `apps/gui/wps.c` |
| `uipod_rs_nsf_reset_session` | `crates/uipod-codecs/src/nsf_bridge.rs:537` | `apps/codecs.c`, `apps/playback.c` |
| `uipod_rs_nsf_get_telemetry` | `crates/uipod-codecs/src/nsf_bridge.rs:544` | `apps/uipod_nowplaying.c`, `apps/uipod_nsf_ui.c`, `apps/uipod_plugins.c` |
| `uipod_rs_nsf_get_channel_descriptors` | `crates/uipod-codecs/src/nsf_bridge.rs:558` | `apps/uipod_nowplaying.c`, `apps/uipod_nsf_ui.c` |
| `uipod_rs_nsf_parse_metadata` | `crates/uipod-codecs/src/nsf_bridge.rs:582` | `lib/rbcodec/metadata/nsf.c` |
| `uipod_rs_nsf_inspect_header_fast` | `crates/uipod-codecs/src/nsf_bridge.rs:727` | `apps/uipod_library.c` |
| `uipod_rs_nsf_scan_container` | `crates/uipod-codecs/src/nsf_bridge.rs:769` | `apps/uipod_library.c` |
| `uipod_rs_nsf_parse_uri` | `crates/uipod-codecs/src/nsf_bridge.rs:807` | `apps/{uipod_dj,uipod_library,uipod_nowplaying,uipod_nsf_ui,playback}.c` |
| `Java_dev_famiclone_uipod_UIPodActivity_nativeGetNsfChannelMuteMask` | `crates/uipod-codecs/src/nsf_bridge.rs:854` | `android/.../UIPodActivity.java:87` (JNI) |
| `Java_dev_famiclone_uipod_UIPodActivity_nativeSetNsfChannelMuteMask` | `crates/uipod-codecs/src/nsf_bridge.rs:862` | `android/.../UIPodActivity.java:88` (JNI) |
| `Java_dev_famiclone_uipod_UIPodActivity_nativeGetNsfActiveChipFlags` | `crates/uipod-codecs/src/nsf_bridge.rs:871` | `android/.../UIPodActivity.java:89` (JNI) |
| `Java_dev_famiclone_uipod_UIPodActivity_nativeGetNsfEndlessLoop` | `crates/uipod-codecs/src/nsf_bridge.rs:882` | `android/.../UIPodActivity.java:90` (JNI) |
| `Java_dev_famiclone_uipod_UIPodActivity_nativeSetNsfEndlessLoop` | `crates/uipod-codecs/src/nsf_bridge.rs:890` | `android/.../UIPodActivity.java:91` (JNI) |

</details>

<details>
<summary><strong>2. <code>crates/uipod-ffi</code> — Auto-DJ Crossfade, Track Intelligence & Manual Dual-Deck DJ (51 symbols; 5 unused)</strong></summary>

| Symbol | Defined At | C Callers |
| :--- | :--- | :--- |
| `uipod_rs_dj_set_config` | `crates/uipod-ffi/src/lib.rs:190` | `apps/uipod_dj.c` |
| `uipod_rs_dj_get_phase` | `crates/uipod-ffi/src/lib.rs:219` | `apps/codecs.c`, `apps/uipod_dj.c` |
| `uipod_rs_dj_reset` | `crates/uipod-ffi/src/lib.rs:224` | `apps/uipod_dj.c` |
| `uipod_rs_dj_flush_to_gapless_drain` | `crates/uipod-ffi/src/lib.rs:231` | `apps/uipod_dj.c` |
| `uipod_rs_dj_set_track_timing` | `crates/uipod-ffi/src/lib.rs:238` | `apps/uipod_dj.c` |
| `uipod_rs_dj_should_gapless_album` | `crates/uipod-ffi/src/lib.rs:250` | `apps/uipod_dj.c` |
| `uipod_rs_dj_begin_deck_a` | `crates/uipod-ffi/src/lib.rs:271` | `apps/uipod_dj.c` |
| `uipod_rs_dj_push_deck_a_frames` | `crates/uipod-ffi/src/lib.rs:296` | `apps/uipod_dj.c` |
| `uipod_rs_dj_pop_spill_s16` | `crates/uipod-ffi/src/lib.rs:308` | `apps/uipod_dj.c` |
| `uipod_rs_dj_pop_safe_premix_a_s16` | `crates/uipod-ffi/src/lib.rs:327` | `apps/uipod_dj.c` |
| `uipod_rs_dj_push_deck_a` | `crates/uipod-ffi/src/lib.rs:346` | **0 callers (DEAD FFI)** |
| `uipod_rs_dj_finish_deck_a_begin_deck_b` | `crates/uipod-ffi/src/lib.rs:366` | `apps/uipod_dj.c` |
| `uipod_rs_dj_push_deck_b` | `crates/uipod-ffi/src/lib.rs:379` | `apps/uipod_dj.c` |
| `uipod_rs_dj_render_s16` | `crates/uipod-ffi/src/lib.rs:393` | **0 callers (DEAD FFI)** |
| `uipod_rs_dj_render_s16_timed` | `crates/uipod-ffi/src/lib.rs:409` | `apps/uipod_dj.c` |
| `uipod_rs_dj_get_telemetry` | `crates/uipod-ffi/src/lib.rs:450` | `apps/gui/wps.c` |
| `uipod_rs_dj_get_telemetry_synced` | `crates/uipod-ffi/src/lib.rs:462` | **0 callers (DEAD FFI)** |
| `uipod_rs_dj_get_playhead_synced` | `crates/uipod-ffi/src/lib.rs:478` | `apps/uipod_dj.c` |
| `uipod_rs_dj_set_bpm_hints` | `crates/uipod-ffi/src/lib.rs:510` | **0 callers (DEAD FFI)** |
| `uipod_rs_dj_set_intel_hints` | `crates/uipod-ffi/src/lib.rs:520` | `apps/uipod_dj.c` |
| `uipod_rs_intel_init` | `crates/uipod-ffi/src/lib.rs:625` | `apps/uipod_track_intel.c` |
| `uipod_rs_intel_compute_key` | `crates/uipod-ffi/src/lib.rs:642` | `apps/uipod_track_intel.c` |
| `uipod_rs_intel_on_track_change` | `crates/uipod-ffi/src/lib.rs:673` | `apps/uipod_track_intel.c` |
| `uipod_rs_intel_prefetch_track` | `crates/uipod-ffi/src/lib.rs:704` | `apps/uipod_track_intel.c` |
| `uipod_rs_intel_is_ready` | `crates/uipod-ffi/src/lib.rs:735` | `apps/uipod_track_intel.c` |
| `uipod_rs_intel_ensure_current` | `crates/uipod-ffi/src/lib.rs:740` | `apps/uipod_track_intel.c` |
| `uipod_rs_intel_clear_active` | `crates/uipod-ffi/src/lib.rs:776` | `apps/uipod_track_intel.c` |
| `uipod_rs_intel_lookup_bpm` | `crates/uipod-ffi/src/lib.rs:782` | **0 callers (DEAD FFI)** — internal delegate |
| `uipod_rs_intel_lookup_tempo` | `crates/uipod-ffi/src/lib.rs:791` | `apps/uipod_dj.c` |
| `uipod_rs_intel_audio_tap_push` | `crates/uipod-ffi/src/lib.rs:816` | `pcm-alsa.c`, `pcm-sdl-android.c` |
| `uipod_rs_intel_step_live` | `crates/uipod-ffi/src/lib.rs:837` | `apps/uipod_track_intel.c` |
| `uipod_rs_intel_get_active_analysis` | `crates/uipod-ffi/src/lib.rs:888` | `apps/uipod_track_intel.c` |
| `uipod_rs_intel_get_live_telemetry` | `crates/uipod-ffi/src/lib.rs:905` | `apps/uipod_track_intel.c` |
| `uipod_rs_manual_dj_is_active` | `crates/uipod-ffi/src/lib.rs:1003` | `pcm-alsa.c`, `pcm-sdl-android.c`, `apps/uipod_dj.c` |
| `uipod_rs_manual_dj_sample_rate` | `crates/uipod-ffi/src/lib.rs:1008` | `pcm-alsa.c`, `pcm-sdl-android.c` |
| `uipod_rs_manual_dj_register_opus` | `crates/uipod-ffi/src/lib.rs:1013` | `apps/uipod_dj.c` |
| `uipod_rs_manual_dj_session_begin` | `crates/uipod-ffi/src/lib.rs:1030` | `apps/uipod_dj.c` |
| `uipod_rs_manual_dj_sync_playhead_ms` | `crates/uipod-ffi/src/lib.rs:1051` | `apps/uipod_dj.c` |
| `uipod_rs_manual_dj_session_activate` | `crates/uipod-ffi/src/lib.rs:1062` | `apps/uipod_dj.c` |
| `uipod_rs_manual_dj_session_end` | `crates/uipod-ffi/src/lib.rs:1077` | `apps/uipod_dj.c` |
| `uipod_rs_manual_dj_load_deck` | `crates/uipod-ffi/src/lib.rs:1133` | `apps/uipod_dj.c` |
| `uipod_rs_manual_dj_set_playing` | `crates/uipod-ffi/src/lib.rs:1245` | `apps/uipod_dj.c` |
| `uipod_rs_manual_dj_cue` | `crates/uipod-ffi/src/lib.rs:1257` | `apps/uipod_dj.c` |
| `uipod_rs_manual_dj_seek_beats` | `crates/uipod-ffi/src/lib.rs:1272` | `apps/uipod_dj.c` |
| `uipod_rs_manual_dj_set_crossfader` | `crates/uipod-ffi/src/lib.rs:1285` | `apps/uipod_dj.c` |
| `uipod_rs_manual_dj_set_tempo` | `crates/uipod-ffi/src/lib.rs:1298` | `apps/uipod_dj.c` |
| `uipod_rs_manual_dj_set_sync` | `crates/uipod-ffi/src/lib.rs:1317` | `apps/uipod_dj.c` |
| `uipod_rs_manual_dj_set_loop` | `crates/uipod-ffi/src/lib.rs:1332` | `apps/uipod_dj.c` |
| `uipod_rs_manual_dj_set_filter` | `crates/uipod-ffi/src/lib.rs:1342` | `apps/uipod_dj.c` |
| `uipod_rs_manual_dj_render_s16` | `crates/uipod-ffi/src/lib.rs:1353` | `pcm-alsa.c`, `pcm-sdl-android.c` |
| `uipod_rs_manual_dj_get_telemetry` | `crates/uipod-ffi/src/lib.rs:1391` | `apps/uipod_dj.c` |

</details>

<details>
<summary><strong>3. <code>crates/uipod-{jellyfin,navidrome,lastfm,listenbrainz}</code> — Network Services (93 symbols; 3 unused)</strong></summary>

| Crate | Symbol Count | Defined At | C Callers | Zero-Caller Symbols |
| :--- | ---: | :--- | :--- | :--- |
| **`uipod-jellyfin`** | 24 | `crates/uipod-jellyfin/src/lib.rs:599-1291` (`tp_jellyfin_init`, `shutdown`, `load_config_text`, `format_config_text`, `get_config`, `set_config`, `get_roots`, `is_busy`, `is_configured`, `sync_catalog`, `plan_video_stream`, `resolve_downloaded_video`, `delete_downloaded_video`, `download_video`, `stop_encoding`, `report_session`, `is_audio_track_path`, `ensure_audio_cached`, `prefetch_audio`, `clear_prefetches`, `take_prefetch_done`, `cover_path_for`, `cache_usage_bytes`, `clear_cache`) | `apps/uipod_jellyfin.c`, `apps/uipod_downloads.c`, `apps/uipod_rs_ui_glue.c`, `apps/playback.c` | None (24/24 active) |
| **`uipod-navidrome`** | 33 | `crates/uipod-navidrome/src/lib.rs:470-1519` (`tp_navidrome_init`, `shutdown`, `load_config_text`, `format_config_text`, `get_config`, `set_config`, `get_cache_root`, `is_busy`, `is_configured`, `ping`, `sync_catalog`, `sync_starred`, `track_path_for`, `disambiguate_track_path`, `cover_path_for`, `is_track_path`, `pin_track`, `is_track_pinned`, `ensure_track_cached`, `ensure_cover_cached`, `enqueue_prefetch`, `enqueue_prefetch3`, `take_prefetch_done`, `notify_track_start`, `notify_track_played`, `cache_usage_bytes`, `clear_cache`, `tree_{clear,insert,finalize,list_count,list_get,collect_tracks}`) | `apps/uipod_navidrome.c`, `apps/uipod_downloads.c`, `apps/uipod_rs_ui_glue.c`, `apps/playback.c` | `tp_navidrome_ping` (`:639`), `tp_navidrome_is_track_pinned` (`:1237`), `tp_navidrome_enqueue_prefetch` (`:1356`) |
| **`uipod-lastfm`** | 19 | `crates/uipod-lastfm/src/lib.rs:247-825` (`tp_lastfm_{init,load_config_text,format_config_text,get_config,set_config,is_authenticated,has_api_credentials,cached_count,has_active_track,clear_cache,logout,request_auth_token,poll_auth_session,login_password,encode_qr,on_track_start,on_playback_tick,on_track_finish,sync_now}`) | `apps/uipod_lastfm.c` | None (19/19 active) |
| **`uipod-listenbrainz`** | 17 | `crates/uipod-listenbrainz/src/lib.rs:639-983` (`tp_listenbrainz_{init,load_config_text,format_config_text,get_config,set_config,is_authenticated,has_token,is_token_invalid,cached_count,has_active_track,clear_cache,logout,validate_token,on_track_start,on_playback_tick,on_track_finish,sync_now}`) | `apps/uipod_listenbrainz.c` | None (17/17 active) |

</details>

<details>
<summary><strong>4. <code>crates/uipod-{plugins,plugin-sdk,ui}</code> — Plugins, GPU UI, HUD & Visualizers (73 symbols; 12 unused)</strong></summary>

| Symbol | Defined At | C Callers |
| :--- | :--- | :--- |
| `uipod_plugin_descriptor` | `crates/uipod-plugin-sdk/src/lib.rs:1686` | `export_plugin!` macro inside all 12 `plugins/*` (`dlopen`/`dlsym`) |
| `uipod_rs_plugins_{init,rescan,count_category,list_category,is_menu_driven,run_by_id,is_plugin_file,has_viewer,open_viewer}` (9) | `crates/uipod-plugins/src/lib.rs:406-580` | `apps/uipod_plugins.c` (9/9 active) |
| `uipod_rs_ui_{drop_gl_context,init,is_ready,render_header,visible_rows_for_window,render_header_gpu,render_list_gpu,render_now_playing_gpu,render_keyboard_gpu,render_graphic_eq_gpu,render_nsf_channels_gpu,snapshot_transition,present_transition_gpu,present_fade_rgb_gpu,present_video_overlay_gpu}` (15) | `crates/uipod-ui/src/ffi.rs:217-1503` | `apps/{uipod_rs_ui_glue,uipod_nowplaying,uipod_transition,uipod_visualizer,uipod_plugins,uipod_ui}.c` |
| `uipod_rs_ui_{shutdown,render_list,render_now_playing,render_keyboard,render_graphic_eq,render_nsf_channels}` (6) | `crates/uipod-ui/src/ffi.rs:270,330,412,519,1215,1317` | **0 callers (DEAD CPU-buffer FFI)** — superseded by `*_gpu` entry points |
| `uipod_rs_ui_plugin_{begin,begin_ex,fill_rect,stroke_rect,fill_circle,draw_line,draw_text,measure_text,draw_progress_bar,draw_scrollbar,draw_rgba_image,present,present_gpu,flush_fbo,sync_fb}` (15) | `crates/uipod-ui/src/ffi.rs:583-1521` | `apps/{uipod_plugins,uipod_rs_ui_glue,uipod_lastfm,uipod_transition}.c` |
| `uipod_rs_hud_{volume,toast,progress_begin,progress_update,progress_end,confirm_push,confirm_resolve,has_confirm,set_clock,needs_tick}` (10) | `crates/uipod-ui/src/ffi.rs:1585-1721` | `apps/uipod_rs_ui_glue.c` |
| `uipod_rs_hud_{is_visible,render_over_screen}` + `uipod_rs_ui_{trigger_volume_popup,trigger_hud_toast,is_volume_popup_animating}` + `uipod_rs_viz_toggle_grain` (6) | `crates/uipod-ui/src/ffi.rs:1731-1887` | **0 callers (DEAD FFI)** — legacy pre-HUD symbols |
| `uipod_rs_ui_{set_volume_popup_clock,render_volume_popup_over_screen}` (2) | `crates/uipod-ui/src/ffi.rs:1781-1791` | `apps/{uipod_plugins,uipod_transition,uipod_visualizer}.c` |
| `uipod_rs_viz_{preset_count,preset_id,preset_name,init,set_preset,set_invert,render_frame}` (7) | `crates/uipod-ui/src/ffi.rs:1817-1901` | `apps/uipod_visualizer.c` |
| `uipod_rs_image_{decode_rgb,free_rgb}` (2) | `crates/uipod-ui/src/ffi.rs:1951-1980` | `apps/uipod_nowplaying.c` |

</details>

---

### 1.6 Codec & Chiptune Format Matrix (Current vs. Migration Path)

Every audio format registered in `apps/filetypes.c:49-57` (72 extensions) and `lib/rbcodec/metadata/metadata.c:59-247` (`41` `AFMT_*` entries):

| Format Family | Extensions | Brick (`210`) Today | Android (`215`) Today | Web (`wasm`) Today | Phase 3 Rust Target |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **NES / Famicom** | `.nsf`, `.nsfe` (`#<subtrack>`) | **Pure Rust** (`uipod-nsf`) | **Pure Rust** (`uipod-nsf`) | **Pure Rust** (`uipod-nsf`) | **Done** (`crates/uipod-nsf`) |
| **Game Boy Advance** | `.gsf`, `.minigsf` + `.gsflib` | **Pure Rust** (`uipod-codecs::gsf`) | **Pure Rust** (`uipod-codecs::gsf`) | **Pure Rust** (`uipod-codecs::gsf`) | **Done** (`crates/uipod-codecs`) |
| **Standard MIDI + SF2** | `.mid`, `.midi`, `.kar`, `.rmi` + `.sf2` | **Pure Rust** (`uipod-codecs::midi`) | **Pure Rust** (`uipod-codecs::midi`) | **Pure Rust** (`uipod-codecs::midi`) | **Done** (`crates/uipod-codecs`) |
| **MPEG Audio** | `.mp1`, `.mp2`, `.mp3`, `.mpa`, `.mpga` | `mpa.codec` (`libmad`) + `symphonia` in DJ | `libcodec_mpa.so` + `symphonia` in DJ | WebAudio + `uipod-dj` | **Pure Rust `symphonia`** (`mp3`) |
| **FLAC** | `.flac` | `flac.codec` (`libffmpegFLAC`) + `symphonia` | `libcodec_flac.so` + `symphonia` | WebAudio | **Pure Rust `symphonia`** (`flac`) |
| **WAV / AIFF / PCM** | `.wav`, `.aif`, `.aiff`, `.au`, `.snd`, `.w64` | `{wav,aiff,au,wav64}.codec` (`libpcm`) | `libcodec_{wav,aiff,au,wav64}.so` | WebAudio | **Pure Rust `symphonia`** (`wav`, `aiff`, `pcm`) + tiny `.au`/`.w64` header reader |
| **Ogg Vorbis** | `.ogg`, `.oga` | `vorbis.codec` (`libtremor`) + `symphonia` | `libcodec_vorbis.so` + `symphonia` | WebAudio | **Pure Rust `symphonia`** (`ogg`, `vorbis`) |
| **MP4 / M4A / M4B** | `.m4a`, `.m4b`, `.mp4`, `.aac` | `{aac,alac,aac_bsf}.codec` (`libfaad`, `libalac`, `libm4a`) + `symphonia` | `libcodec_{aac,alac,aac_bsf}.so` + `symphonia` | WebAudio | **Pure Rust `symphonia`** (`isomp4`, `alac`, `aac`) + optional `fdk-aac` / `libfaad` staticlib for HE-AAC v2 (`SBR+PS`) |
| **Ogg Opus** | `.opus` | `opus.codec` (`libopus` C) | `libcodec_opus.so` (`libopus` C) | Browser WebAudio | **`symphonia` Ogg demux + static `libopus` / `opusic-c`** (already implemented in `uipod-dj/src/decoder.rs:148`!) |
| **Lossless Audiophile** | `.wv` (WavPack), `.ape`/`.mac`, `.tta`, `.shn`, `.mpc` | `{wavpack,ape,tta,shorten,mpc}.codec` | `libcodec_{wavpack,ape,tta,shorten,mpc}.so` | Unsupported | Isolated `cc` staticlib wrappers behind `AudioDecoder` trait (or `symphonia` MKV/WavPack) |
| **SNES SPC700** | `.spc` | `spc.codec` (`libspc`) | `libcodec_spc.so` (`libspc`) | Unsupported | Pure-Rust `snes-apu` port or `cc` staticlib `libspc` in `uipod-codecs` (unlocks Web `.spc` too!) |
| **Game Boy / Sega / MSX / PC-Engine** | `.gbs`, `.vgm`, `.vgz`, `.hes`, `.sgc`, `.kss`, `.ay`, `.vtx` | `{gbs,vgm,hes,sgc,kss,ay,vtx}.codec` (`libgme` + `libayumi`) | `libcodec_*.so` | Unsupported | `cc`-compiled `libgme` + `libayumi` static archive wrapped behind `AudioDecoder` (or pure-Rust chip cores; unlocks Web/WASM via `cc` -> `wasm32-unknown-unknown`!) |
| **Commodore 64 SID** | `.sid` | `sid.codec` (`cRSID`) | **BROKEN / MISSING** (`#ifndef __clang__` at `codecs/SOURCES:44`) | Unsupported | Pure-Rust `resid-rs` / Clang-clean `cRSID` in `uipod-codecs` (restores Android + Web parity!) |
| **Tracker Modules** | `.mod` (currently `.mod` only!) | `mod.codec` (`codecs/mod.c`) | `libcodec_mod.so` | Unsupported | Pure-Rust **`xmrs` / `oxmod`** supporting `.mod`, `.xm`, `.s3m`, `.it` across Brick, Android & Web |
| **Atari 8-bit SAP** | `.sap`, `.cmc`, `.cm3`, `.cmr`, `.cms`, `.dmc`, `.dlt`, `.mpt`, `.mpd`, `.rmt`, `.tmc`, `.tm8`, `.tm2` | `asap.codec` (`libasap`) | `libcodec_asap.so` | Unsupported | `cc` staticlib `libasap` (3 files, 4,163 LOC) behind `AudioDecoder` |
| **AC-3 / Dolby Digital** | `.ac3`, `.a52` | `a52.codec` (`liba52`) | `libcodec_a52.so` | Unsupported | `cc` staticlib `liba52` (5 files, 2,495 LOC) behind `AudioDecoder` |
| **Legacy / Obsolete Containers** | `.wma`/`.asf`, `.rm`/`.ra`, `.oma`/`.aa3`/`.at3`, `.spx`, `.adx`, `.mmf`, `.vox` | `wma`, `wmapro`, `cook`, `raac`, `atrac3_*`, `speex`, `adx`, `smaf`, `vox` `.codec` | `libcodec_*.so` | Unsupported | Keep `.adx` (`symphonia-format-adx` / 405-LOC Rust port) + `.wma` (`symphonia` / `ffmpeg-wma`); drop dead 1990s RealAudio/OMA/SMAF/VOX after telemetry check |
| **Network Streams** | Navidrome Subsonic & Jellyfin Audio | Cached to tmpfs/SD via `uipod-navidrome` / `uipod-jellyfin`, then played as local files | Same | Demo tracks | Progressive streaming reader (`Read + Seek` ring cache) directly feeding `AudioDecoder` |

---

## 2. Phase 0 — Immediate Dead-Code Purge ("Zero-Risk Diet")

### 2.1 Tier 0A: Zero-Symbol File & Build-Script Purge (100% Identical Binary Codegen)

Every file below is **completely unreferenced** by both `Target 210` (Brick) and `Target 215` (Android). Deleting them changes **zero symbols** in `uipod`, `libmain.so`, or any `.codec` / `.uipod` plugin:

| Target Path(s) to Delete | Files | LOC | Verification Proof |
| :--- | ---: | ---: | :--- |
| `lib/rbcodec/codecs/nsf.c` | 1 | 141 | Removed from `lib/rbcodec/codecs/SOURCES` when `crates/uipod-nsf` shipped; `apps/codecs.c:300` intercepts `"nsf"` in Rust |
| `lib/rbcodec/codecs/libgme/{NSFSOURCES,libnsf.make}` | 2 | 27 | Not included by `lib/rbcodec/codecs/codecs.make` |
| `lib/rbcodec/codecs/libgme/{nes_apu.c,nes_cpu.c,nes_fds_apu.c,nes_fme7_apu.c,nes_namco_apu.c,nes_oscs.c,nes_vrc6_apu.c,nes_vrc7_apu.c,nsf_cpu.c,nsf_emu.c,nsfe_info.c}` | 11 | 3,205 | Only listed in dead `NSFSOURCES`; zero references in `AY/GBS/HES/KSS/SGC/VGM` builds |
| `lib/rbcodec/codecs/libgme/{nes_apu.h,nes_cpu.h,nes_cpu_run.h,nes_fds_apu.h,nes_fme7_apu.h,nes_mmc5_apu.h,nes_namco_apu.h,nes_oscs.h,nes_vrc6_apu.h,nes_vrc7_apu.h,nsf_emu.h,nsfe_info.h}` | 12 | 2,275 | Verified via `#include` BFS across entire repo (**keep `vrc7tone.h`**, which is `#include`d by `libgme/emu2413.c`!) |
| `tools/convttf.c` | 1 | 1,522 | Never referenced in `TOOLS` (`tools/root.make:20-22`) |
| `firmware/rom.lds` | 1 | 206 | Bare-metal ROM linker script (`!APP_TYPE` only) |
| `tools/{updatelang,langstatus,langv1tov2,thumb-cc.py,xml2h.py}` | 5 | 996 | Standalone upstream Rockbox maintenance scripts never invoked by `configure`, `Makefile`, `build.sh`, or `build-android.sh` |
| `tools/{bmp2rb,codepages,convbdf,rdf2binary}` + `tools/*.dSYM/` | 16 | 1,465 | Host macOS Mach-O binaries + DWARF bundles sitting in `tools/` (`build.sh:78-80` and `build-android.sh:198-205` currently delete them on every cross-OS build; add to `.gitignore`) |
| **Tier 0A File Deletion Subtotal** | **49** | **9,837** | **0 symbol diff in `nm -g uipod` / `nm -g libmain.so`** |

In the same zero-risk pass:
- **Trim `firmware/SOURCES` (~1,420 dead lines -> ~180 lines)** and **`tools/configure` (~3,600 dead bare-metal target lines)**: Remove `#ifdef` blocks for ~90 already-deleted bare-metal targets (`IPOD_*`, `SANSA_*`, `IRIVER_*`, `COWON_*`, `SAMSUNG_*`, `CREATIVE_*`, `SONY_NWZ`, `MPIO_*`, `RK27XX`, `STM32H743`, `PLATFORM_CTRU`, `PLATFORM_ANDROID` non-SDL), leaving only `PLATFORM_HOSTED | PLATFORM_SDL` (`210|retro-handheld` and `215|android-handheld`).
- **Delete the 21 zero-caller `#[no_mangle]` Rust FFI functions** documented in Section 1.5 (`uipod_rs_codec_seek_ms`, 4 dead `uipod_rs_dj_*` shims, `uipod_rs_intel_lookup_bpm`, 3 dead `tp_navidrome_*` shims, and 12 dead CPU-framebuffer/legacy-popup `uipod_rs_ui_*` / `uipod_rs_hud_*` shims — ~480 LOC of Rust FFI boilerplate).

### 2.2 Tier 0B: Packaging & Build-Graph Diet (Eliminating Stripped Legacy Assets)

Currently `make fullzip` runs `convbdf`, `bmp2rb`, and `buildzip.pl` to compile bitmap fonts (`.fnt`), `.wps`/`.sbs` skins, and `.bmp` icons — **only for `package.sh:29-30` and `build-android.sh:237-240` to immediately `rm -rf` them!**
- Replace `make fullzip` in `build.sh:88` and `build-android.sh:225` with direct staging of `uipod` / `libmain.so`, `lib/rbcodec/codecs/*.codec`, and `lang/*.lng` (until `lang` moves to Rust in Phase 1).
- Removes the `zip` container dependency (`Dockerfile.uipod:10`), `tools/buildzip.pl` (542 LOC), `tools/builds.pm` (965 LOC), and ~4–6 seconds of Perl/font packaging overhead per clean build.

---

## 3. Phase 1 — Control Inversion (`Rust Owns main()`, SDL Host, Input, Settings & VFS)

**Goal:** Flip process ownership so Rust owns `main()` (Linux) / `SDL_main()` (Android), the single-thread 60/120 Hz non-blocking SDL2 + OpenGL ES 3.0 event/render loop, settings, playlists, SQLite library, and HTTPS networking — **deleting 100% of Rockbox UI, menus, skin engine, VFS, and C feature controllers (~95,000 LOC of C + `269,613` LOC `lib/sqlite/sqlite3.c`)** while keeping Rockbox audio/codecs temporarily behind a narrow `LegacyAudioBridge` trait until Phase 2.

### 3.1 Target Workspace Crate Additions

| New Crate | Promoted / Migrated From | Responsibilities |
| :--- | :--- | :--- |
| **`crates/uipod-core`** | Promoted from `web/uipod-wasm/src/{app.rs,themes.rs}` + `apps/settings_list.c` + `apps/uipod_playlists.c` + `apps/cuesheet.c` + `apps/uipod_m4b.c` | Platform-agnostic `UIPodApp` `Screen` router, `Settings` (`config.toml` + backward-compatible `config.cfg` parser), `.m3u8` + shuffle queue manager, `.cue` / `.m4b` chapter state, bilingual `en`/`uk` string catalog (`crates/uipod-i18n`, replacing `genlang` + `english.lang`/`ukrainian.lang`) |
| **`crates/uipod-library`** | Replaces `apps/uipod_library.c` (2,191 LOC) + `apps/uipod_library_browse.c` (590 LOC) + `lib/sqlite/sqlite3.c` (269,613 LOC) | Background-thread incremental media scanner + `rusqlite` (`bundled` or lightweight custom binary table like `TrackIntelDb`) preserving `SCHEMA_VERSION 5` compatibility on `/mnt/SDCARD` |
| **`crates/uipod-net`** | Replaces `uipod-http-target.c` (2,048 LOC) + `uipod-https-target.c` (1,756 LOC) + `uipod_autoeq.c` HTTP + Android OpenSSL build (`build-android.sh:139-157`) | Pure-Rust `ureq` + `rustls` (`webpki-roots`) HTTP/HTTPS client wired directly into `uipod-navidrome`, `uipod-jellyfin`, `uipod-lastfm`, `uipod-listenbrainz`, and AutoEQ fetcher (**cuts Android toolchain bootstrap time by ~60% by deleting OpenSSL 3.0.15 compilation!**) |
| **`crates/uipod-host-sdl`** | Replaces `apps/{main,action,uipod_daemon,uipod_video,uipod_hold,uipod_plugins}.c` + `firmware/target/hosted/sdl/{system-sdl,window-sdl,button-sdl}.c` + `retro-handheld/{backlight,power,video}-target.c` | Rust `main()` / `SDL_main()`, single-thread SDL2 window + EGL/GLES3 context, gamepad/evdev/hold/power state machine, NextUI `/tmp/uipod.sock` background daemon IPC, Linux `/sys/class/{backlight,power_supply}` + cpufreq governor, CedarX/Android `MediaPlayer` video overlay coordinator, and pure-Rust `UIPodPluginApi` host |

### 3.2 Incremental PR Sequence Within Phase 1 (Every PR Ships Green on All 3 Targets)

1. **PR 1.1 — Entry-Point Inversion (`Rust Owns main()` / `SDL_main()`):**
   - Rename `main` in `apps/main.c:136` to `int uipod_legacy_rb_main(int argc, char **argv)`.
   - Export `#[no_mangle] pub extern "C" fn main(argc: c_int, argv: *mut *mut c_char) -> c_int` (Linux) and `SDL_main` (Android) from `crates/uipod-host-sdl` (or `uipod-ffi` initially), delegating to `uipod_legacy_rb_main` after Rust panic/logging/daemon-CLI pre-init.
   - Switch final link driver on Linux from Rockbox Makefile `$(CC)` to Cargo `bin` target (`crates/uipod-bin`) linking `libfirmware.a` + `librbapps.a` + `librbcodec.a` (and `cdylib` `libmain.so` on Android).
2. **PR 1.2 — Pure-Rust TLS/HTTP (`crates/uipod-net`):**
   - Replace `TpNavHttpApi`, `TpJfHttpApi`, `TpLfmHttpApi`, and `TpLbzHttpApi` C function pointers with `crates/uipod-net` (`ureq` + `rustls`).
   - Delete `firmware/target/hosted/sdl/retro-handheld/{uipod-http-target.c,uipod-https-target.c}` (`3,804` LOC) and remove `-lssl -lcrypto` + OpenSSL 3.0.15 from `build.sh` and `build-android.sh`.
3. **PR 1.3 — Pure-Rust Library, Settings, i18n & Playlists (`crates/uipod-core` + `crates/uipod-library`):**
   - Promote `UIPodApp` + `DspConfig` from `web/uipod-wasm/src/app.rs` into `crates/uipod-core` so `web/uipod-wasm` and native builds share **one** `UIPodApp` state machine.
   - Migrate `config.cfg` reader/writer, `.m3u8` playlists (`uipod_playlists.c` + `playlist.c`), `.m4b`/`.cue` chapters (`uipod_m4b.c`, `cuesheet.c`), and `library.db` (`uipod_library.c`) into Rust.
   - Delete `lib/sqlite/sqlite3.c` (`269,613` LOC) and `tools/genlang` + `apps/lang/*.lang` (`24,552` LOC).
4. **PR 1.4 — Single-Thread SDL2 + GLES3 Host & Complete Removal of Legacy Rockbox UI:**
   - Run `UIPodApp::tick_and_render()` directly on the main SDL2/GLES3 thread in `crates/uipod-host-sdl` (identical to `UIPodWasm::render()`), eliminating nested blocking C `do_menu()` / `uipod_page_run()` call stacks and `sdl_event_thread`.
   - Implement `UIPodPluginApi` (all 47 vtable slots) directly in Rust (`crates/uipod-host-sdl`), unified with `web/uipod-wasm` via a shared `PluginHostBackend` trait.
   - **Delete 74 C files (~51,500 LOC):** all of `apps/menus/*`, `apps/gui/*` (`wps.c`, `skin_engine/*`, `statusbar*`, `list*`, `splash.c`), `lib/skin_parser/*`, `apps/recorder/*`, `apps/action.c`, `apps/root_menu.c`, `apps/menu.c`, `firmware/{font*,arabjoin,bidi,hangul,screendump,backlight*}.c`, `firmware/drivers/lcd-*`, `tools/{bmp2rb,convbdf,codepages}.c`, and all 20 UI `apps/uipod_*.c` files.

---

## 4. Phase 2 — Native Preemptive Rust Audio Engine (`crates/uipod-audio`) & Killing `rb->yield()`

**Goal:** Replace Rockbox's cooperative `sigaltstack` kernel (`firmware/kernel/*`, `firmware/asm/thread-unix.c`) and `apps/{playback,pcmbuf,buffering,audio_thread,codec_thread}.c` + `lib/rbcodec/dsp/*` with a **100% preemptive, OS-threaded Rust audio engine (`crates/uipod-audio`)** built directly on top of the existing `crates/uipod-dj` Dual-Deck engine.

### 4.1 Unified Preemptive Architecture (`crates/uipod-audio`)

```mermaid
flowchart LR
    UI["Main Thread (60/120 Hz)\nuipod-core + uipod-ui\nLock-free Atomic Cmds & SeqLock Read"] -- "AudioCmd (crossbeam/mpsc)" --> COORD["Coordinator + Decode Worker\n(std::thread, normal prio)\nDeck A + Deck B Streaming Prefetch\n+ Gapless Queue Handoff"]
    COORD -- "SPSC Ring A & SPSC Ring B\n(Lock-Free f32 Stereo)" --> RT["Real-Time Mixer & DSP Thread\n(ALSA Writer / AAudio Callback / AudioWorklet)"]
    subgraph RT_DSP["Zero-Alloc Real-Time DSP Graph (< 10 ms Quantum)"]
        D1["Dual-Deck Engine (uipod-dj)\nGapless Splice | Classic Fade |\nBeatmatch WSOLA | Vinyl Sync |\nButterworth Bass-Swap | DJ Filter"]
        D2["Master EQ & Dynamics\n10-Band Parametric Biquad + AutoEQ\n+ ReplayGain + Soft-Clip Limiter\n+ Channel/Crossfeed"]
        D3["Tape Mode & Studio FX\n(Ported from tape_deck_fx.c)\nMotor Spin-Up/Down | Wow/Flutter |\nCrinkle/Hiss/Sat | Chorus/Flanger/Delay/Reverb"]
        D4["Output Stage\nClick-Wheel Impulse Synth\n+ Wait-Free Visualizer/Intel Tap\n+ Sample-Accurate Clock SeqLock"]
        D1 --> D2 --> D3 --> D4
    end
    RT --> D1
    D4 --> SINK["Platform Sink Backend\n1. Linux ALSA (hw:0,0 48kHz / dmix / BlueALSA pipe)\n2. Android Oboe / SDL2 AAudio\n3. Web AudioWorklet"]
```

### 4.2 Core Subsystems & Hardware Invariants Preserved

1. **Unified Dual-Deck Streaming Pipeline (Merging Normal Playback + Auto-DJ + Manual DJ):**
   - Instead of two separate engines (`playback.c`/`pcmbuf.c` for normal tracks vs. `ManualDjCore` for the DJ Mixer plugin), **every track plays through `crates/uipod-audio`'s Deck A / Deck B state machine**:
     - When `Crossfade = Off` (or `should_respect_album_gapless()` triggers on consecutive album tracks), Deck B starts sample-accurately on the exact frame Deck A hits EOF (**sample-exact 0-sample gapless playback** without a 3-second `pcmbuf` delay!).
     - When `Crossfade = Classic / DJ Vinyl / DJ Master Tempo`, Deck B prefetches `15s` before Deck A's cue-out and runs `DualDeckMixer` (`WsolaStretcher`, `VinylResampler`, `BassSwapFilter`) in real time.
     - When the user opens the `DJ Mixer` plugin, `ManualDjCore` takes interactive fader/jog/cue/loop control of the exact same live Deck A & Deck B instances with zero audio interruption.
2. **Instant-Response Master DSP (< 20 ms Latency vs. Rockbox's 2–3s `pcmbuf` Lag):**
   - Because `10-band Parametric EQ + AutoEQ`, `ReplayGain`, `Crossfeed`, and `TapeDeckFx` (ported 1:1 from `firmware/target/hosted/sdl/tape_deck_fx.c`'s causal zero-`libm` algorithm) execute inside the real-time output callback (`512`–`1024` frame periods = `10.6`–`21.3 ms` at `48 kHz`), moving an EQ slider, toggling AutoEQ, or engaging Tape Mode responds **instantly** in the user's headphones.
3. **Sample-Accurate Playhead & Visualizer Clock:**
   - Hardware output delay is queried continuously (`snd_pcm_delay()` on ALSA, ring fill + AAudio timestamp on Android, `AudioContext.outputLatency` on Web) and published via lock-free `SeqLock` alongside `uipod_track_intel::audio_tap_push_s16`, giving 60/120 Hz visualizers, `Sound Racer`, `Beat Stack`, and Now Playing scrubbers sub-millisecond audio-visual sync.
4. **Preserving All 6 TrimUI Brick ALSA Hardware Invariants (`crates/uipod-audio/src/sink_alsa.rs`):**
   - Directly port the hard-won device rules documented in `pcm-alsa.c:26-53` and `trimpod-alsa.c:19-349` into safe Rust:
     1. **Direct DAC (`hw:0,0` at true `48,000 Hz`, `512`-frame period x 4)** when active, bypassing `dmix` resampling; automatic fallback to shared `"Playback"` (`dmix`, `>= 1024` period x 4) when backgrounded for NextUI `minarch.elf`.
     2. **Coarse-hardware + fine-software split volume** (`hw:audiocodec` `'digital volume'` `0..63` at `1.16 dB/step` + `'DAC volume'` `160` + `/sys/class/speaker/mute` + 24-bit/f32 dithered software remainder so quiet passages never quantize to zero).
     3. **NextUI `/dev/shm/SharedSettings` byte-offset `112` sink monitor** (`500 ms` poll).
     4. **Out-of-process BlueALSA child pipe (`aplay -D default ...` + `amixer` A2DP volume)** so `libasound_module_ctl_bluealsa.so` D-Bus disconnects can never segfault the `uipod` process.
     5. **Auto-pause on private route loss** (Bluetooth power-off or USB-C headphone unplug never blasts the internal speaker).
     6. **USB-C DAC card discovery** (`/proc/asound/cards` first non-`audiocodec` card + `amixer -c N` dB range parsing).
5. **Killing `rb->yield()` & Deleting the Rockbox Kernel:**
   - During Phase 2 (before Phase 3 finishes replacing every `.codec`), any remaining legacy `.codec` `.so` runs exclusively inside the dedicated `DecodeWorker` `std::thread` with a no-op `ci.yield = || {}` stub (since it is now a real OS thread preempted by the Linux/Android kernel!).
   - **Deletes 61 C files (~30,700 LOC):** `apps/{playback,pcmbuf,buffering,audio_thread,codec_thread,beep,uipod_dj,uipod_autoeq,uipod_track_intel,uipod_midi}.c`, `lib/rbcodec/dsp/*` (17 files), `firmware/{pcm*,sound,buflib_mempool,core_alloc,chunk_alloc,events}.c`, `firmware/drivers/audio/*`, `firmware/target/hosted/sdl/{pcm-alsa,pcm-sdl-android,tape_deck_fx,kernel-sdl,timer-sdl}.c`, `firmware/kernel/*` (7 files), and `firmware/asm/thread*` (3 files).

---

## 5. Phase 3 — `AudioDecoder` Trait Migration & Final Deletion of `firmware/` + `apps/`

**Goal:** Migrate all remaining audio decoders and tag parsers behind `crates/uipod-codecs::AudioDecoder` + `MetadataProber`, delete `lib/rbcodec/`, `firmware/`, `apps/`, and `tools/` completely, and leave **100% pure Cargo builds** across TrimUI Brick, Android, and Web.

### 5.1 Unified `AudioDecoder` Trait (`crates/uipod-codecs`)

Upgrade `RustAudioDecoder` (`crates/uipod-codecs/src/lib.rs:37`) to stream directly into `f32` interleaved buffers with gapless encoder-delay/padding metadata:

```rust
pub trait AudioDecoder: Send {
    fn spec(&self) -> AudioStreamSpec; // sample_rate, channels, duration_ms, gapless lead_in/trim
    fn elapsed_ms(&self) -> u32;
    fn seek_ms(&mut self, target_ms: u32) -> Result<(), CodecError>;
    fn decode_f32(&mut self, out_interleaved_stereo: &mut [f32]) -> Result<usize, CodecError>;
}
```

### 5.2 Tiered Codec & Metadata Replacement Roadmap

1. **PR 3.1 — Metadata & Mainstream Formats via `symphonia` + `lofty` (Kills 70% of `.codec` Usage Immediately):**
   - Promote `DeckFileDecoder`'s `symphonia` integration (`crates/uipod-dj/src/decoder.rs`) into `crates/uipod-codecs` for **MP1/MP2/MP3**, **FLAC**, **WAV (PCM/Float/ADPCM)**, **AIFF**, **Ogg Vorbis**, **MP4/M4A/M4B (ALAC + AAC-LC)**, and **Raw ADTS AAC**, honoring LAME `Info`/`Xing` encoder delay + padding and iTunes `iTunSMPB` for sample-exact gapless transitions.
   - Replace `lib/rbcodec/metadata/*` (40 C files, 10,714 LOC) with **`lofty`** (ID3v1/v2.2/v2.3/v2.4, Vorbis comments, FLAC pictures, MP4 ilst + `chpl`/`nero` chapters for `.m4b`, APEv2, ReplayGain tags) + existing `uipod-codecs` PSF/NSF/MIDI tag parsers.
2. **PR 3.2 — Ogg Opus & Audiophile Lossless (`opus`, `wv`, `ape`, `mpc`, `tta`):**
   - **Opus (`.opus`):** Compile `libopus` cleanly via `cc` build script (or `audiopus_sys` / pure-Rust `opusic`) linked statically into `uipod-codecs`, feeding `symphonia`'s Ogg demuxer (reusing the exact framing/pre-skip logic already proven in `crates/uipod-dj/src/decoder.rs:148-159`).
   - **WavPack / Monkey's Audio / Musepack / TTA:** Either pure-Rust decoders or thin `cc::Build` static wrappers around isolated codec math (`libwavpack`, `demac`, `libmusepack`, `libtta`) with **zero** `codec_api` / `tlsf` / `dlopen` `.codec` scaffolding.
3. **PR 3.3 — Chiptunes & Tracker Expansion (`.spc`, `.gbs`, `.vgm`, `.vgz`, `.hes`, `.sgc`, `.kss`, `.ay`, `.vtx`, `.sid`, `.sap`, `.mod/.xm/.s3m/.it`):**
   - **Trackers:** Integrate pure-Rust **`xmrs`** (or `oxmod`), upgrading tracker support from Rockbox's legacy `.mod`-only decoder to full `.mod`, `.xm`, `.s3m`, and `.it` across Brick, Android, **and Web**!
   - **SID (`.sid`):** Integrate pure-Rust `resid` / Clang-clean `cRSID`, fixing the broken Android `.sid` build (`#ifndef __clang__`) and bringing `.sid` to WebAssembly.
   - **Console Chiptunes (`.spc`, `.gbs`, `.vgm`/`.vgz`, `.hes`, `.sgc`, `.kss`, `.ay`, `.vtx`, `.sap`):** Wrap `libspc`, `libgme` (`ay/gbs/hes/kss/sgc/vgm`), `libayumi`, and `libasap` via `crates/uipod-gme-sys` (`cc::Build` with zero Rockbox headers — compiles cleanly to `aarch64-linux-gnu`, `aarch64-linux-android`, **and** `wasm32-unknown-unknown`!), or progressively swap individual cores to pure Rust (`snes-apu`, `gb-apu`).
4. **PR 3.4 — Final Funeral PR (`git rm -rf firmware/ apps/ lib/rbcodec/ lib/skin_parser/ lib/tlsf/ lib/fixedpoint/ lib/utf8proc/ lib/sqlite/ tools/`):**
   - Move standalone Brick companions `lib/umtprd/` and `lib/tplayer_plugins/` to `companion/umtprd/` and `companion/tplayer_plugins/`.
   - Simplify `build.sh` to a single `cargo build --locked --release --workspace --target aarch64-unknown-linux-gnu` (+ `umtprd` & `tplayer_plugins` make calls) and `build-android.sh` to `cargo build --target aarch64-linux-android` + `aapt2`/`d8`/`apksigner` (**zero `tools/configure`, zero Perl, zero `.codec` stripping loops**).
   - **Total Legacy Code Eliminated:** **554 C/ASM files (`549,240` LOC) + 624 `.h` headers (`128,031` LOC) + `tools/` (`31,522` LOC) = `708,793` LOC deleted from the repository.**

---

## 6. Ready-to-Execute Spec: PR #1 (Phase 0A Dead-Code Purge + Phase 1 Step 1 `main()` Inversion)

This scoped PR #1 specification can be executed in **< 1 day**, carries **zero audio/UI regression risk**, deletes **~14,500+ lines** of dead Rockbox weight, and establishes Rust as the top-level entry point on both TrimUI Brick and Android.

### PR #1 Scope & Exact File Operations

1. **Delete Uncompiled Dead C/H/Make/Script Files (`49` files):**
   - Delete `lib/rbcodec/codecs/nsf.c` and `lib/rbcodec/codecs/libgme/{NSFSOURCES,libnsf.make,nes_apu.c,nes_apu.h,nes_cpu.c,nes_cpu.h,nes_cpu_run.h,nes_fds_apu.c,nes_fds_apu.h,nes_fme7_apu.c,nes_fme7_apu.h,nes_mmc5_apu.h,nes_namco_apu.c,nes_namco_apu.h,nes_oscs.c,nes_oscs.h,nes_vrc6_apu.c,nes_vrc6_apu.h,nes_vrc7_apu.c,nes_vrc7_apu.h,nsf_cpu.c,nsf_emu.c,nsf_emu.h,nsfe_info.c,nsfe_info.h}`. *(Do **not** delete `lib/rbcodec/codecs/libgme/vrc7tone.h` or `lib/rbcodec/metadata/nsf.c` yet.)*
   - Remove dead `$(NSFLIB)` lines (`106`, `133`) from `lib/rbcodec/codecs/codecs.make`.
   - Delete `tools/convttf.c`, `firmware/rom.lds`, and `tools/{updatelang,langstatus,langv1tov2,thumb-cc.py,xml2h.py}`.
   - Remove prebuilt host binaries & debug bundles `tools/{bmp2rb,codepages,convbdf,rdf2binary}` and `tools/*.dSYM/`, and add `/tools/bmp2rb`, `/tools/codepages`, `/tools/convbdf`, `/tools/rdf2binary`, `/tools/*.dSYM/` to `.gitignore`.
2. **Prune Dead Bare-Metal Target Branches in `firmware/SOURCES`:**
   - Strip dead `#if (CONFIG_PLATFORM & PLATFORM_NATIVE)` and deleted hardware target `#ifdef` blocks (`IPOD_*`, `SANSA_*`, `IRIVER_*`, `COWON_*`, `SAMSUNG_*`, `CREATIVE_*`, `MPIO_*`, `RK27XX`, `STM32H743`, `PLATFORM_CTRU`, `PLATFORM_ANDROID` non-SDL) from `firmware/SOURCES`, preserving the exact 98 Brick / 97 Android `PLATFORM_HOSTED | PLATFORM_SDL` source list.
3. **Remove the 21 Zero-Caller `#[no_mangle]` Rust FFI Functions:**
   - Remove `uipod_rs_codec_seek_ms` (`crates/uipod-codecs/src/lib.rs:300`), `uipod_rs_dj_{push_deck_a,render_s16,get_telemetry_synced,set_bpm_hints}` & `uipod_rs_intel_lookup_bpm` (`crates/uipod-ffi/src/lib.rs` — inline `lookup_bpm` if needed internally), `tp_navidrome_{ping,is_track_pinned,enqueue_prefetch}` (`crates/uipod-navidrome/src/lib.rs`), and the 12 unreferenced `uipod_rs_ui_*` / `uipod_rs_hud_*` / `uipod_rs_viz_toggle_grain` C-ABI wrappers in `crates/uipod-ui/src/ffi.rs` (plus any matching unused prototypes in `apps/uipod_rs_*.h`).
4. **Invert `main()` / `SDL_main()` Ownership into Rust (`crates/uipod-ffi` -> `apps/main.c`):**
   - In `apps/main.c:130-140`: rename `main(int argc, char *argv[])` (and Android `SDL_main`) to `int uipod_rb_legacy_main(int argc, char *argv[])` (removing `#define main SDL_main`).
   - In `crates/uipod-ffi/src/lib.rs`:
     - Export `#[no_mangle] pub unsafe extern "C" fn main(argc: c_int, argv: *mut *mut c_char) -> c_int` on `#[cfg(all(target_os = "linux", not(target_os = "android")))]` and `#[no_mangle] pub unsafe extern "C" fn SDL_main(argc: c_int, argv: *mut *mut c_char) -> c_int` on `#[cfg(target_os = "android")]`.
     - Install a clean Rust panic hook logging to `stderr` (`trimpod.log` / `logcat`) and invoke `uipod_rb_legacy_main(argc, argv)`.
   - In `tools/configure` (`rhhconf` line 883 & `androidhhconf` line 900): wrap `$rsffi` with `-Wl,--whole-archive $rsffi -Wl,--no-whole-archive` (or explicit `-Wl,-u,main` on Linux and `-Wl,-u,SDL_main` on Android) so the linker pulls the entry point from `libuipod_ffi.a` cleanly.

### PR #1 Verification Checklist
- `cargo test --workspace` — 100% pass.
- `./web/build.sh` — `uipod-wasm` (`wasm32-unknown-unknown`) + Vite bundle build cleanly with zero warnings.
- `./build.sh && ./package.sh` — Cross-compiles `build-uipod/uipod` and `dist/UIPod.pak`; verify `nm -D build-uipod/uipod | grep ' T main$'` resolves to the Rust entry point.
- `./build-android.sh` (or CI workflow) — Produces `dist/UIPod-*-android-arm64.apk`; verify `llvm-nm -D build-android/libmain.so | grep SDL_main` resolves `SDL_main` + all 5 `Java_dev_famiclone_uipod_UIPodActivity_native*` JNI symbols.
