//! iPod-style `Stopwatch & Timer` utility plugin for UIPod.

use std::path::Path;

use uipod_plugin_sdk::ui::{
    show_context_menu_step, HelpControl, MenuDirOutcome, NativeConfirmPopup, PluginHelpContent,
    PopupAction,
};
use uipod_plugin_sdk::{
    btn, uipod_declare_plugin, FontWeight, HostContext, MenuItem, PluginCategory, PluginKind,
    TextAlign, CONTENT_TOP_Y, SCREEN_WIDTH,
};

struct LayoutSpec {
    margin_x: f32,
    tab_top_off: f32,
    tab_w: f32,
    tab_h: f32,
    tab_gap_half: f32,
    sw_card_off_y: f32,
    sw_card_h: f32,
    sw_laps_off_y: f32,
    lap_row_h: f32,
    lap_row_gap: f32,
    tm_card_off_y: f32,
    tm_card_h: f32,
    tm_bar_off_y: f32,
    tm_bar_h: f32,
    font_tab: f32,
    font_sw_digits: f32,
    font_tm_digits: f32,
    font_lap_title: f32,
    font_lap_val: f32,
}

const SPEC: LayoutSpec = LayoutSpec {
    margin_x: 32.0,
    tab_top_off: 6.0,
    tab_w: 224.0,
    tab_h: 48.0,
    tab_gap_half: 8.0,
    sw_card_off_y: 68.0,
    sw_card_h: 164.0,
    sw_laps_off_y: 252.0,
    lap_row_h: 58.0,
    lap_row_gap: 8.0,
    tm_card_off_y: 88.0,
    tm_card_h: 220.0,
    tm_bar_off_y: 336.0,
    tm_bar_h: 26.0,
    font_tab: 26.0,
    font_sw_digits: 92.0,
    font_tm_digits: 96.0,
    font_lap_title: 30.0,
    font_lap_val: 28.0,
};

const STOPWATCH_HELP: PluginHelpContent = PluginHelpContent {
    title_en: "Stopwatch — Help",
    title_uk: "Секундомір — Довідка",
    controls: &[
        HelpControl {
            key_en: "A",
            key_uk: "A",
            action_en: "Start / Pause clock",
            action_uk: "Старт / Пауза відліку",
        },
        HelpControl {
            key_en: "X / Y",
            key_uk: "X / Y",
            action_en: "Record Lap or Reset",
            action_uk: "Записати коло або скинути",
        },
        HelpControl {
            key_en: "L1 / R1 / Select",
            key_uk: "L1 / R1 / Select",
            action_en: "Switch Stopwatch / Timer",
            action_uk: "Секундомір / Таймер",
        },
        HelpControl {
            key_en: "Up / Down",
            key_uk: "Вгору / Вниз",
            action_en: "Scroll laps / ±1 min Timer",
            action_uk: "Прокрутка кіл / ±1 хв",
        },
        HelpControl {
            key_en: "Start / Menu",
            key_uk: "Start / Menu",
            action_en: "Open menu & Help",
            action_uk: "Відкрити меню та довідку",
        },
        HelpControl {
            key_en: "B",
            key_uk: "B",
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

fn open_stopwatch_menu(
    ctx: &mut HostContext,
    timer_mode: &mut bool,
    sw_running: &mut bool,
    sw_accum_ms: &mut u64,
    laps: &mut Vec<(u64, u64)>,
    lap_scroll: &mut usize,
    tm_running: &mut bool,
    tm_preset_sec: u64,
    tm_rem_ms: &mut u64,
    tm_finished: &mut bool,
    done_popup: &mut NativeConfirmPopup,
) -> bool {
    let mut sel = 0usize;
    loop {
        let mode_lbl = if *timer_mode {
            ctx.tr("Timer", "Таймер")
        } else {
            ctx.tr("Stopwatch", "Секундомір")
        };
        let title = if *timer_mode {
            ctx.tr("Timer", "Таймер")
        } else {
            ctx.tr("Stopwatch", "Секундомір")
        };
        let items = [
            MenuItem::action(ctx.tr("Continue", "Продовжити")),
            MenuItem::option(ctx.tr("Mode", "Режим"), mode_lbl),
            MenuItem::action(ctx.tr("Reset", "Скинути")),
            MenuItem::submenu(ctx.tr("Help", "Довідка")),
            MenuItem::action(ctx.tr("Exit", "Вихід")),
        ];
        let Some(outcome) =
            show_context_menu_step(ctx, title, &items, &mut sel, 3, &STOPWATCH_HELP)
        else {
            continue;
        };
        match outcome {
            MenuDirOutcome::Activated { index: 0, .. } | MenuDirOutcome::Cancelled => {
                return false;
            }
            MenuDirOutcome::Activated { index: 1, .. } => {
                *timer_mode = !*timer_mode;
            }
            MenuDirOutcome::Activated { index: 2, dir } if dir >= 0 => {
                if *timer_mode {
                    *tm_running = false;
                    *tm_finished = false;
                    *tm_rem_ms = tm_preset_sec * 1000;
                    done_popup.close();
                } else {
                    *sw_running = false;
                    *sw_accum_ms = 0;
                    laps.clear();
                    *lap_scroll = 0;
                }
                return false;
            }
            MenuDirOutcome::Activated { index: 2, .. } => {}
            _ => return true,
        }
    }
}

fn run_stopwatch(ctx: &mut HostContext, _file: Option<&Path>) -> i32 {
    // mode 0 = Stopwatch, mode 1 = Timer
    let mut timer_mode = false;
    let mut sw_running = false;
    let mut sw_accum_ms: u64 = 0;
    let mut sw_start_tick: u64 = 0;
    let mut laps: Vec<(u64, u64)> = Vec::new(); // (lap_split_ms, total_ms)
    let mut lap_scroll: usize = 0;

    let mut tm_running = false;
    let mut tm_preset_sec: u64 = 5 * 60;
    let mut tm_rem_ms: u64 = tm_preset_sec * 1000;
    let mut tm_last_tick: u64 = 0;
    let mut tm_finished = false;
    let mut done_popup = NativeConfirmPopup::default();

    loop {
        let active = sw_running || tm_running;
        let inp = ctx.poll_input(if active { 25 } else { 200 });
        if inp.should_exit {
            return 0;
        }
        if !done_popup.open && inp.pressed(btn::B) {
            return 0;
        }

        let tick_now = ctx.ticks_ms();
        if tm_running {
            let dt = tick_now.saturating_sub(tm_last_tick);
            tm_last_tick = tick_now;
            if dt >= tm_rem_ms {
                tm_rem_ms = 0;
                tm_running = false;
                tm_finished = true;
                let preset_str = format_clock_ms(tm_preset_sec * 1000, false);
                done_popup.open_result(
                    ctx.tr("Time's Up!", "Час вийшов!"),
                    &preset_str,
                    [ctx.tr("Restart", "Ще раз"), ctx.tr("Reset", "Скинути")],
                );
            } else {
                tm_rem_ms -= dt;
            }
        }

        if inp.suspend_to_menu() && done_popup.open {
            if tm_running {
                tm_last_tick = ctx.ticks_ms();
            }
            continue;
        }
        if inp.menu_requested || inp.pressed(btn::START | btn::MENU) || inp.suspend_to_menu() {
            let pause_at = ctx.ticks_ms();
            if open_stopwatch_menu(
                ctx,
                &mut timer_mode,
                &mut sw_running,
                &mut sw_accum_ms,
                &mut laps,
                &mut lap_scroll,
                &mut tm_running,
                tm_preset_sec,
                &mut tm_rem_ms,
                &mut tm_finished,
                &mut done_popup,
            ) {
                return 0;
            }
            let paused_dt = ctx.ticks_ms().saturating_sub(pause_at);
            if sw_running {
                sw_start_tick = sw_start_tick.saturating_add(paused_dt);
            }
            if tm_running {
                tm_last_tick = ctx.ticks_ms();
            }
            continue;
        }

        if done_popup.open {
            match done_popup.handle_input(inp.pressed) {
                PopupAction::Selected(0) => {
                    done_popup.close();
                    tm_finished = false;
                    tm_rem_ms = tm_preset_sec * 1000;
                    tm_last_tick = ctx.ticks_ms();
                    tm_running = true;
                }
                PopupAction::Selected(_) | PopupAction::Cancelled => {
                    done_popup.close();
                    tm_finished = false;
                    tm_rem_ms = tm_preset_sec * 1000;
                }
                PopupAction::None | PopupAction::Moved => {}
            }
        } else {
            if inp.pressed(btn::L | btn::R | btn::SELECT) {
                timer_mode = !timer_mode;
            }

            if !timer_mode {
                let cur_total = if sw_running {
                    sw_accum_ms + tick_now.saturating_sub(sw_start_tick)
                } else {
                    sw_accum_ms
                };

                if inp.pressed(btn::A) {
                    if sw_running {
                        sw_accum_ms = cur_total;
                        sw_running = false;
                    } else {
                        sw_start_tick = tick_now;
                        sw_running = true;
                    }
                } else if inp.pressed(btn::X | btn::Y) {
                    if sw_running {
                        let prev_total = laps.first().map(|&(_, tot)| tot).unwrap_or(0);
                        let split = cur_total.saturating_sub(prev_total);
                        laps.insert(0, (split, cur_total));
                        lap_scroll = 0;
                    } else {
                        sw_accum_ms = 0;
                        laps.clear();
                        lap_scroll = 0;
                    }
                } else if inp.pressed(btn::UP) && lap_scroll > 0 {
                    lap_scroll -= 1;
                } else if inp.pressed(btn::DOWN) && lap_scroll + 5 < laps.len() {
                    lap_scroll += 1;
                }
            } else if inp.pressed(btn::A) {
                if tm_finished {
                    tm_finished = false;
                    tm_rem_ms = tm_preset_sec * 1000;
                } else if tm_running {
                    tm_running = false;
                } else if tm_rem_ms > 0 {
                    tm_last_tick = tick_now;
                    tm_running = true;
                }
            } else if inp.pressed(btn::X | btn::Y) {
                tm_running = false;
                tm_finished = false;
                tm_rem_ms = tm_preset_sec * 1000;
            } else if !tm_running {
                if inp.pressed(btn::UP | btn::RIGHT) {
                    tm_preset_sec = (tm_preset_sec + 60).min(180 * 60);
                    tm_rem_ms = tm_preset_sec * 1000;
                    tm_finished = false;
                } else if inp.pressed(btn::DOWN | btn::LEFT) {
                    tm_preset_sec = tm_preset_sec.saturating_sub(60).max(60);
                    tm_rem_ms = tm_preset_sec * 1000;
                    tm_finished = false;
                }
            }
        }

        // Draw frame
        let t = ctx.theme();
        let hdr_title = if timer_mode {
            ctx.tr("Timer", "Таймер")
        } else {
            ctx.tr("Stopwatch", "Секундомір")
        };
        let (w, h) = ctx.begin_responsive_frame(t.bg, true, hdr_title);
        let _ = SCREEN_WIDTH;

        // Mode tabs pill at top (Stopwatch | Timer)
        let tab_y = CONTENT_TOP_Y + SPEC.tab_top_off;
        let tab_w = SPEC.tab_w;
        let tab_h = SPEC.tab_h;
        let tab0_x = w * 0.5 - tab_w - SPEC.tab_gap_half;
        let tab1_x = w * 0.5 + SPEC.tab_gap_half;

        if !timer_mode {
            ctx.fill_rect(tab0_x, tab_y, tab_w, tab_h, 8.0, t.fg);
            ctx.stroke_rect(tab1_x, tab_y, tab_w, tab_h, 8.0, 3.0, t.fg1);
        } else {
            ctx.stroke_rect(tab0_x, tab_y, tab_w, tab_h, 8.0, 3.0, t.fg1);
            ctx.fill_rect(tab1_x, tab_y, tab_w, tab_h, 8.0, t.fg);
        }
        ctx.draw_text(
            tab0_x + tab_w * 0.5,
            tab_y + tab_h * 0.5,
            ctx.tr("Stopwatch", "Секундомір"),
            SPEC.font_tab,
            FontWeight::SemiBold,
            TextAlign::Center,
            if !timer_mode { t.bg } else { t.fg2 },
        );
        ctx.draw_text(
            tab1_x + tab_w * 0.5,
            tab_y + tab_h * 0.5,
            ctx.tr("Timer", "Таймер"),
            SPEC.font_tab,
            FontWeight::SemiBold,
            TextAlign::Center,
            if timer_mode { t.bg } else { t.fg2 },
        );

        if !timer_mode {
            let total_ms = if sw_running {
                sw_accum_ms + ctx.ticks_ms().saturating_sub(sw_start_tick)
            } else {
                sw_accum_ms
            };
            let main_str = format_clock_ms(total_ms, true);

            // Big digital readout card (centered, zero inline control hints)
            let card_y = tab_y + SPEC.sw_card_off_y;
            ctx.stroke_rect(
                SPEC.margin_x,
                card_y,
                w - SPEC.margin_x * 2.0,
                SPEC.sw_card_h,
                12.0,
                4.0,
                t.fg1,
            );
            ctx.draw_text(
                w * 0.5,
                card_y + SPEC.sw_card_h * 0.5,
                &main_str,
                SPEC.font_sw_digits,
                FontWeight::Bold,
                TextAlign::Center,
                t.fg,
            );

            // Laps table
            let list_top = tab_y + SPEC.sw_laps_off_y;
            let row_h = SPEC.lap_row_h;
            let vis = 5usize;
            if laps.is_empty() {
                ctx.draw_text(
                    w * 0.5,
                    list_top + 110.0,
                    ctx.tr("No laps recorded", "Кіл ще немає"),
                    SPEC.font_lap_title,
                    FontWeight::Regular,
                    TextAlign::Center,
                    t.fg1,
                );
            } else {
                let list_w = if laps.len() > vis {
                    w - SPEC.margin_x * 2.0 - 28.0
                } else {
                    w - SPEC.margin_x * 2.0
                };
                for i in 0..vis {
                    let idx = lap_scroll + i;
                    if idx >= laps.len() {
                        break;
                    }
                    let lap_num = laps.len() - idx;
                    let (split_ms, tot_ms) = laps[idx];
                    let ry = list_top + (i as f32) * (row_h + SPEC.lap_row_gap);
                    ctx.stroke_rect(SPEC.margin_x, ry, list_w, row_h, 8.0, 3.0, t.fg1);

                    let left_txt = format!("{} #{lap_num}", ctx.tr("Lap", "Коло"));
                    let right_txt = format!(
                        "+{}   ({})",
                        format_clock_ms(split_ms, true),
                        format_clock_ms(tot_ms, true)
                    );
                    ctx.draw_text(
                        SPEC.margin_x + 20.0,
                        ry + row_h * 0.5,
                        &left_txt,
                        SPEC.font_lap_title,
                        FontWeight::SemiBold,
                        TextAlign::Left,
                        t.fg,
                    );
                    ctx.draw_text(
                        SPEC.margin_x + list_w - 20.0,
                        ry + row_h * 0.5,
                        &right_txt,
                        SPEC.font_lap_val,
                        FontWeight::Medium,
                        TextAlign::Right,
                        t.fg2,
                    );
                }
                if laps.len() > vis {
                    ctx.draw_scrollbar(
                        w - 48.0,
                        list_top,
                        16.0,
                        vis as f32 * row_h + (vis - 1) as f32 * SPEC.lap_row_gap,
                        laps.len(),
                        lap_scroll,
                        vis,
                    );
                }
            }
        } else {
            let main_str = format_clock_ms(tm_rem_ms, tm_running);
            let card_y = tab_y + SPEC.tm_card_off_y;
            ctx.stroke_rect(
                SPEC.margin_x,
                card_y,
                w - SPEC.margin_x * 2.0,
                SPEC.tm_card_h,
                12.0,
                4.0,
                t.fg1,
            );
            ctx.draw_text(
                w * 0.5,
                card_y + SPEC.tm_card_h * 0.5,
                &main_str,
                SPEC.font_tm_digits,
                FontWeight::Bold,
                TextAlign::Center,
                t.fg,
            );

            let frac = if tm_preset_sec > 0 {
                (tm_rem_ms as f32) / ((tm_preset_sec * 1000) as f32)
            } else {
                0.0
            };
            ctx.draw_progress_bar(
                SPEC.margin_x,
                tab_y + SPEC.tm_bar_off_y,
                w - SPEC.margin_x * 2.0,
                SPEC.tm_bar_h,
                frac,
            );
        }

        if done_popup.open {
            done_popup.draw_w(ctx, t, w, h);
        }

        ctx.present();
    }
}

uipod_declare_plugin! {
    id: "stopwatch",
    name: "Stopwatch",
    name_uk: "Секундомір",
    author: "UIPod",
    version: "0.1.0",
    category: PluginCategory::App,
    kind: PluginKind::Utility,
    extensions: "",
    entry: run_stopwatch,
}
