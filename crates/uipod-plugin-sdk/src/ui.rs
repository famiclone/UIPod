//! Canonical UIPod Plugin Design System (`sdk::ui`).
//!
//! Provides 1:1 visual, geometric, and typographic parity with `crates/uipod-ui`
//! across native `.uipod` plugins (`HostContext`) and WebAssembly (`uipod-wasm`):
//! - [`draw_header`] / [`begin_screen`]: exact `1024x768` UIPod `Header` bar (`48px` SemiBold title,
//!   left Play/Pause glyph, right SD/source + Battery icons, `(32, 112, 960, 4)` `fg1` divider).
//! - [`draw_status_strip`]: single-row status strip directly below the header divider at main-app scale (`28px`).
//! - [`PluginContextMenu`] & [`PluginHelpModal`]: native UIPod context menu (`START` / `MENU`) with
//!   standardized `Continue`, `< inline cycle >` options, `New Game`, localized **`Help` (`Довідка`)**, and `Exit`.
//! - [`NativeToastPopup`] & [`NativeConfirmPopup`] ([`NativePopup`]): exact visual twins of UIPod's
//!   `VolumeBarPopup` / `HudStack` cards (`r = 16`, `4px` `fg2` inside border, crisp main-app typography,
//!   and inverted `fg`/`bg` action pills).

use crate::puzzle_kit::{NativeMenuDesc, NativeMenuRow, PluginCanvas};
pub use crate::MenuDirOutcome;
use crate::{
    btn, FontWeight, HostContext, MenuItem, PluginTheme, TextAlign, CONTENT_TOP_Y, SCREEN_HEIGHT,
    SCREEN_WIDTH,
};

/// Declarative layout and main-app typography tokens for all UIPod plugins (`1024x768`).
pub struct PluginUiLayoutSpec {
    pub screen_w: f32,
    pub screen_h: f32,
    // System Header (`ui.figcraft` `Header` #3105)
    pub header_x: f32,
    pub header_y: f32,
    pub header_w: f32,
    pub header_inner_h: f32,
    pub header_divider_y: f32,
    pub header_divider_h: f32,
    pub header_band_h: f32,
    pub header_title_fsz: f32,
    // Single-line Status Strip directly below Header divider
    pub status_top_y: f32,
    pub status_h: f32,
    pub status_center_y: f32,
    pub status_pad_x: f32,
    pub status_fsz: f32,
    // Usable playfield vertical bounds below Status Strip (zero footer)
    pub playfield_top_y: f32,
    pub playfield_bottom_y: f32,
    // Main-App Card & List Typography (Zero micro-fonts)
    pub menu_row_fsz: f32,
    pub menu_val_fsz: f32,
    pub card_label_fsz: f32,
    pub card_value_fsz: f32,
    pub body_fsz: f32,
    // Native Popup (`VolumeBarPopup` #3214 / `HudStack` parity)
    pub popup_min_w: f32,
    pub popup_max_w: f32,
    pub popup_radius: f32,
    pub popup_stroke_w: f32,
    pub popup_shadow_off: f32,
    pub popup_pad_x: f32,
    pub popup_pad_y: f32,
    pub toast_one_line_h: f32,
    pub toast_two_line_h: f32,
    pub toast_title_fsz: f32,
    pub toast_sub_fsz: f32,
    pub popup_title_fsz: f32,
    pub popup_sub_fsz: f32,
    pub popup_detail_fsz: f32,
    pub popup_btn_h: f32,
    pub popup_btn_min_w: f32,
    pub popup_btn_gap_x: f32,
    pub popup_btn_pad_x: f32,
    pub popup_btn_radius: f32,
    pub popup_btn_stroke_w: f32,
    pub popup_btn_fsz: f32,
    // Context-Menu `Help` Modal (`PluginHelpModal`)
    pub help_card_x: f32,
    pub help_card_y: f32,
    pub help_card_w: f32,
    pub help_card_h: f32,
    pub help_pad_x: f32,
    pub help_pad_y: f32,
    pub help_row_h: f32,
    pub help_visible_rows: usize,
    pub help_section_fsz: f32,
    pub help_key_fsz: f32,
    pub help_text_fsz: f32,
}

pub const UI_SPEC: PluginUiLayoutSpec = PluginUiLayoutSpec {
    screen_w: SCREEN_WIDTH as f32,
    screen_h: SCREEN_HEIGHT as f32,
    header_x: 32.0,
    header_y: 32.0,
    header_w: 960.0,
    header_inner_h: 64.0,
    header_divider_y: 112.0,
    header_divider_h: 4.0,
    header_band_h: 120.0,
    header_title_fsz: 48.0,
    status_top_y: 122.0,
    status_h: 44.0,
    status_center_y: 144.0,
    status_pad_x: 32.0,
    status_fsz: 28.0,
    playfield_top_y: 172.0,
    playfield_bottom_y: 752.0,
    menu_row_fsz: 48.0,
    menu_val_fsz: 36.0,
    card_label_fsz: 26.0,
    card_value_fsz: 44.0,
    body_fsz: 28.0,
    popup_min_w: 527.0,
    popup_max_w: 896.0,
    popup_radius: 16.0,
    popup_stroke_w: 4.0,
    popup_shadow_off: 6.0,
    popup_pad_x: 28.0,
    popup_pad_y: 24.0,
    toast_one_line_h: 72.0,
    toast_two_line_h: 108.0,
    toast_title_fsz: 34.0,
    toast_sub_fsz: 26.0,
    popup_title_fsz: 36.0,
    popup_sub_fsz: 28.0,
    popup_detail_fsz: 26.0,
    popup_btn_h: 50.0,
    popup_btn_min_w: 168.0,
    popup_btn_gap_x: 16.0,
    popup_btn_pad_x: 24.0,
    popup_btn_radius: 12.0,
    popup_btn_stroke_w: 2.5,
    popup_btn_fsz: 28.0,
    help_card_x: 32.0,
    help_card_y: 132.0,
    help_card_w: 960.0,
    help_card_h: 608.0,
    help_pad_x: 28.0,
    help_pad_y: 20.0,
    help_row_h: 72.0,
    help_visible_rows: 7,
    help_section_fsz: 30.0,
    help_key_fsz: 26.0,
    help_text_fsz: 28.0,
};

#[inline]
pub const fn label_continue(uk: bool) -> &'static str {
    if uk {
        "Продовжити"
    } else {
        "Continue"
    }
}

#[inline]
pub const fn label_new_game(uk: bool) -> &'static str {
    if uk {
        "Нова гра"
    } else {
        "New Game"
    }
}

#[inline]
pub const fn label_help(uk: bool) -> &'static str {
    if uk {
        "Довідка"
    } else {
        "Help"
    }
}

#[inline]
pub const fn label_exit(uk: bool) -> &'static str {
    if uk {
        "Вихід"
    } else {
        "Exit"
    }
}

/// Starts a canonical `1024x768` plugin frame with UIPod's live hardware `Header` enabled.
#[inline]
pub fn begin_screen(ctx: &HostContext<'_>, title: &str) -> PluginTheme {
    let t = ctx.theme();
    ctx.begin_frame(t.bg, true, title);
    t
}

/// Starts a responsive plugin frame with UIPod's live hardware `Header` enabled.
#[inline]
pub fn begin_responsive_screen(ctx: &HostContext<'_>, title: &str) -> (PluginTheme, f32, f32) {
    let t = ctx.theme();
    let (w, h) = ctx.begin_responsive_frame(t.bg, true, title);
    (t, w, h)
}

/// Renders the exact system `Header` bar (`(32, 32, 960, 80)` + `(32, 112, 960, 4)` `fg1` divider,
/// left Play/Pause glyph when `audio_status != 0`, centered `48px` SemiBold title, and right
/// MicroSD + Battery icons).
///
/// When `c.has_host_header()` is `true` (native `HostContext::begin_frame(..., true, ...)` or
/// `uipod-wasm` `UiEngine::plugin_begin(..., Some(hdr))`), the host GPU engine has already drawn
/// the live hardware header above the `y = 120` scissor, so this is a zero-cost no-op.
/// On standalone `PluginCanvas` targets (offscreen/snapshot tests), it renders the exact vector twin.
pub fn draw_header(
    c: &mut dyn PluginCanvas,
    t: PluginTheme,
    title: &str,
    audio_status: u32,
) {
    if c.has_host_header() {
        return;
    }
    draw_system_header_vector(c, t, title, audio_status, 85);
}

/// Explicit vector renderer for the UIPod system `Header` bar (used by [`draw_header`] on
/// non-host canvases and by pixel-buffer snapshot tests).
pub fn draw_system_header_vector(
    c: &mut dyn PluginCanvas,
    t: PluginTheme,
    title: &str,
    audio_status: u32,
    battery_percent: u8,
) {
    let s = &UI_SPEC;
    let cy = s.header_y + s.header_inner_h * 0.5;

    // Header background band
    c.fill_rect(0.0, 0.0, s.screen_w, s.header_band_h, 0.0, t.bg);

    // Left transport indicator (`1 = Play`, `2 = Pause`)
    if audio_status == 1 {
        // Play triangle glyph (`32x36` inside `48x48` left slot)
        let lx = s.header_x + 6.0;
        for step in 0..9 {
            let frac = (step as f32) / 8.0;
            let h = (34.0 * (1.0 - frac)).max(4.0);
            let x = lx + (step as f32) * 3.4;
            c.fill_rect(x, cy - h * 0.5, 3.6, h, 1.0, t.fg2);
        }
    } else if audio_status == 2 {
        // Pause double-bar glyph
        let lx = s.header_x + 8.0;
        c.fill_rect(lx, cy - 17.0, 10.0, 34.0, 2.0, t.fg2);
        c.fill_rect(lx + 18.0, cy - 17.0, 10.0, 34.0, 2.0, t.fg2);
    }

    // Centered main-app header title (`Geologica SemiBold 48px`)
    let shown_title = if title.trim().is_empty() {
        "UIPod"
    } else {
        title
    };
    c.draw_text(
        s.screen_w * 0.5,
        cy,
        shown_title,
        s.header_title_fsz,
        FontWeight::SemiBold,
        TextAlign::Center,
        t.fg,
    );

    // Right slot: MicroSD card icon + Battery icon (`ui.figcraft` Group 3 + Battery #1564)
    let batt_w = 56.0;
    let batt_h = 30.0;
    let batt_x = s.header_x + s.header_w - batt_w - 6.0;
    let batt_y = cy - batt_h * 0.5;
    c.stroke_rect(batt_x, batt_y, batt_w, batt_h, 6.0, 3.5, t.fg2);
    // Battery positive terminal nub
    c.fill_rect(batt_x + batt_w, cy - 7.0, 5.0, 14.0, 2.0, t.fg2);
    // Battery interior fill bar (`fg1`)
    let pct = (battery_percent.min(100) as f32) / 100.0;
    let max_bar_w = batt_w - 12.0;
    let bar_w = (max_bar_w * pct).round().max(4.0);
    c.fill_rect(batt_x + 6.0, batt_y + 6.0, bar_w, batt_h - 12.0, 2.5, t.fg1);

    // Source MicroSD badge (`34x40` to the left of Battery)
    let sd_w = 30.0;
    let sd_h = 36.0;
    let sd_x = batt_x - 24.0 - sd_w;
    let sd_y = cy - sd_h * 0.5;
    c.stroke_rect(sd_x, sd_y, sd_w, sd_h, 5.0, 3.0, t.fg2);
    for pin in 0..3 {
        let px = sd_x + 6.0 + (pin as f32) * 6.5;
        c.fill_rect(px, sd_y + 5.0, 3.5, 8.0, 1.0, t.fg2);
    }

    // Horizontal divider (`(32, 112, 960, 4)` in `fg1`)
    c.fill_rect(
        s.header_x,
        s.header_divider_y,
        s.header_w,
        s.header_divider_h,
        0.0,
        t.fg1,
    );
}

/// Renders a clean single-row status strip directly below the system header divider
/// in full main-app body font scale (`28px SemiBold`).
pub fn draw_status_strip(
    c: &mut dyn PluginCanvas,
    t: PluginTheme,
    left_text: &str,
    right_text: &str,
) {
    draw_status_strip_w(c, t, UI_SPEC.screen_w, left_text, right_text);
}

/// Responsive-width variant of [`draw_status_strip`].
pub fn draw_status_strip_w(
    c: &mut dyn PluginCanvas,
    t: PluginTheme,
    screen_w: f32,
    left_text: &str,
    right_text: &str,
) {
    let s = &UI_SPEC;
    if !left_text.trim().is_empty() {
        c.draw_text(
            s.status_pad_x,
            s.status_center_y,
            left_text,
            s.status_fsz,
            FontWeight::SemiBold,
            TextAlign::Left,
            t.fg,
        );
    }
    if !right_text.trim().is_empty() {
        c.draw_text(
            screen_w - s.status_pad_x,
            s.status_center_y,
            right_text,
            s.status_fsz,
            FontWeight::SemiBold,
            TextAlign::Right,
            t.fg2,
        );
    }
}

/// Draws the canonical UIPod OSD/Popup card frame (`VolumeBarPopup` #3214 / `HudStack` twin):
/// crisp separation moat + subtle `fg1` drop shadow + `bg` interior + `4px` `fg2` inside border (`r = 16`).
pub fn draw_popup_card_frame(
    c: &mut dyn PluginCanvas,
    t: PluginTheme,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
) {
    let s = &UI_SPEC;
    // Outer bg halo ensures crisp contrast even over solid-`fg` game tiles
    c.fill_rect(
        x - 3.0,
        y - 3.0,
        w + 6.0 + s.popup_shadow_off,
        h + 6.0 + s.popup_shadow_off,
        s.popup_radius + 3.0,
        t.bg,
    );
    // Subtle 4-shade offset shadow
    c.fill_rect(
        x + s.popup_shadow_off,
        y + s.popup_shadow_off,
        w,
        h,
        s.popup_radius,
        t.fg1,
    );
    // Card interior + `4px` `fg2` inside stroke
    c.fill_rect(x, y, w, h, s.popup_radius, t.bg);
    c.stroke_rect(x, y, w, h, s.popup_radius, s.popup_stroke_w, t.fg2);
}

/* ========================================================================== */
/*  Passive HUD Toast / OSD Popup (`NativeToastPopup`)                        */
/* ========================================================================== */

/// Vertical anchor for [`NativeToastPopup`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToastPosition {
    /// Floating near the top of the playfield (`y = 178`), keeping center tiles visible.
    TopPlayfield,
    /// Vertically centered inside the playfield (`Press A to Launch`, `Press A to Start`).
    CenterPlayfield,
}

/// Passive non-blocking HUD Toast / OSD popup matching UIPod's native `VolumeBarPopup` / `HudStack` toast.
#[derive(Clone, Debug, Default)]
pub struct NativeToastPopup {
    pub title: String,
    pub subtitle: String,
    pub until_ms: u64,
    pub persistent: bool,
    pub position: Option<ToastPosition>,
}

impl NativeToastPopup {
    pub fn new() -> Self {
        Self::default()
    }

    /// Triggers a timed toast visible until `now_ms + duration_ms`.
    pub fn show(
        &mut self,
        title: impl Into<String>,
        subtitle: impl Into<String>,
        now_ms: u64,
        duration_ms: u64,
    ) {
        self.title = title.into();
        self.subtitle = subtitle.into();
        self.until_ms = now_ms.saturating_add(duration_ms);
        self.persistent = false;
    }

    /// Shows a persistent passive OSD prompt (e.g. `"Press A to Launch"`) until [`Self::clear`] is called.
    pub fn show_persistent(
        &mut self,
        title: impl Into<String>,
        subtitle: impl Into<String>,
        pos: ToastPosition,
    ) {
        self.title = title.into();
        self.subtitle = subtitle.into();
        self.persistent = true;
        self.position = Some(pos);
    }

    pub fn clear(&mut self) {
        self.title.clear();
        self.subtitle.clear();
        self.until_ms = 0;
        self.persistent = false;
    }

    #[inline]
    pub fn is_visible(&self, now_ms: u64) -> bool {
        !self.title.is_empty() && (self.persistent || now_ms < self.until_ms)
    }

    pub fn draw(&self, c: &mut dyn PluginCanvas, t: PluginTheme, now_ms: u64) {
        self.draw_w(c, t, UI_SPEC.screen_w, UI_SPEC.screen_h, now_ms);
    }

    pub fn draw_w(
        &self,
        c: &mut dyn PluginCanvas,
        t: PluginTheme,
        screen_w: f32,
        screen_h: f32,
        now_ms: u64,
    ) {
        if !self.is_visible(now_ms) {
            return;
        }
        let pos = self.position.unwrap_or(ToastPosition::TopPlayfield);
        draw_toast_popup_w(c, t, screen_w, screen_h, &self.title, &self.subtitle, pos);
    }
}

/// Immediate-mode renderer for a passive native UIPod OSD toast card.
pub fn draw_toast_popup(
    c: &mut dyn PluginCanvas,
    t: PluginTheme,
    title: &str,
    subtitle: &str,
    pos: ToastPosition,
) {
    draw_toast_popup_w(
        c,
        t,
        UI_SPEC.screen_w,
        UI_SPEC.screen_h,
        title,
        subtitle,
        pos,
    );
}

/// Responsive-size variant of [`draw_toast_popup`].
pub fn draw_toast_popup_w(
    c: &mut dyn PluginCanvas,
    t: PluginTheme,
    screen_w: f32,
    screen_h: f32,
    title: &str,
    subtitle: &str,
    pos: ToastPosition,
) {
    if title.trim().is_empty() {
        return;
    }
    let s = &UI_SPEC;
    let has_sub = !subtitle.trim().is_empty();
    let box_h = if has_sub {
        s.toast_two_line_h
    } else {
        s.toast_one_line_h
    };
    let tw = c.measure_text(title, s.toast_title_fsz, FontWeight::SemiBold);
    let sw = if has_sub {
        c.measure_text(subtitle, s.toast_sub_fsz, FontWeight::Medium)
    } else {
        0.0
    };
    let content_w = tw.max(sw);
    let max_w = (screen_w - 64.0).max(280.0);
    let box_w = (content_w + (s.popup_stroke_w + s.popup_pad_x) * 2.0)
        .ceil()
        .clamp(320.0, max_w);
    let bx = ((screen_w - box_w) * 0.5).round();
    let by = match pos {
        ToastPosition::TopPlayfield => (s.playfield_top_y + 10.0).round(),
        ToastPosition::CenterPlayfield => {
            (CONTENT_TOP_Y + ((screen_h - CONTENT_TOP_Y) - box_h) * 0.5).round()
        }
    };

    draw_popup_card_frame(c, t, bx, by, box_w, box_h);

    if has_sub {
        c.draw_text(
            bx + box_w * 0.5,
            by + 36.0,
            title,
            s.toast_title_fsz,
            FontWeight::SemiBold,
            TextAlign::Center,
            t.fg,
        );
        c.draw_text(
            bx + box_w * 0.5,
            by + 74.0,
            subtitle,
            s.toast_sub_fsz,
            FontWeight::Medium,
            TextAlign::Center,
            t.fg2,
        );
    } else {
        c.draw_text(
            bx + box_w * 0.5,
            by + box_h * 0.5,
            title,
            s.toast_title_fsz,
            FontWeight::SemiBold,
            TextAlign::Center,
            t.fg,
        );
    }
}

/* ========================================================================== */
/*  Interactive Confirm / Action / Game-Over Popup (`NativeConfirmPopup`)     */
/* ========================================================================== */

/// Input outcome returned by [`NativeConfirmPopup::handle_input`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PopupAction {
    None,
    Moved,
    Selected(usize),
    Cancelled,
}

/// Interactive modal card matching UIPod's native `HudStack` confirmation popup:
/// displays `Game Over` / `Victory!` / `Checkmate!` / `Puzzle Solved!` / confirmation prompts
/// with large `Score / Time / Best` stats and inverted `fg`/`bg` action pills.
#[derive(Clone, Debug, Default)]
pub struct NativeConfirmPopup {
    pub open: bool,
    pub title: String,
    pub subtitle: String,
    pub detail: String,
    pub buttons: Vec<String>,
    pub selected: usize,
}

/// Alias matching `TASK_SPEC` `sdk::ui::NativePopup`.
pub type NativePopup = NativeConfirmPopup;

impl NativeConfirmPopup {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn open_dialog<I, S>(
        &mut self,
        title: impl Into<String>,
        subtitle: impl Into<String>,
        detail: impl Into<String>,
        buttons: I,
        default_sel: usize,
    ) where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let btns: Vec<String> = buttons.into_iter().map(|s| s.as_ref().to_string()).collect();
        self.title = title.into();
        self.subtitle = subtitle.into();
        self.detail = detail.into();
        self.selected = if btns.is_empty() {
            0
        } else {
            default_sel.min(btns.len() - 1)
        };
        self.buttons = btns;
        self.open = true;
    }

    /// Convenience builder for `Game Over` / `Victory!` / `Puzzle Solved!` modals.
    pub fn open_result<I, S>(
        &mut self,
        title: impl Into<String>,
        stats_line: impl Into<String>,
        buttons: I,
    ) where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.open_dialog(title, stats_line, String::new(), buttons, 0);
    }

    pub fn close(&mut self) {
        self.open = false;
    }

    /// Processes directional selection (`Left`/`Right`/`Up`/`Down`), confirm (`A`), and cancel (`B`).
    pub fn handle_input(&mut self, pressed: u32) -> PopupAction {
        if !self.open {
            return PopupAction::None;
        }
        let n = self.buttons.len();
        if n > 0 && (pressed & (btn::LEFT | btn::UP)) != 0 {
            self.selected = (self.selected + n - 1) % n;
            return PopupAction::Moved;
        }
        if n > 0 && (pressed & (btn::RIGHT | btn::DOWN)) != 0 {
            self.selected = (self.selected + 1) % n;
            return PopupAction::Moved;
        }
        if (pressed & btn::A) != 0 {
            return PopupAction::Selected(self.selected);
        }
        if (pressed & btn::B) != 0 {
            return PopupAction::Cancelled;
        }
        PopupAction::None
    }

    pub fn draw(&self, c: &mut dyn PluginCanvas, t: PluginTheme) {
        self.draw_w(c, t, UI_SPEC.screen_w, UI_SPEC.screen_h);
    }

    pub fn draw_w(&self, c: &mut dyn PluginCanvas, t: PluginTheme, screen_w: f32, screen_h: f32) {
        if !self.open {
            return;
        }
        let s = &UI_SPEC;
        let has_sub = !self.subtitle.trim().is_empty();
        let has_det = !self.detail.trim().is_empty();
        let has_btns = !self.buttons.is_empty();

        // Measure required width across title, subtitle, detail, and horizontal pill buttons
        let title_w = c.measure_text(&self.title, s.popup_title_fsz, FontWeight::Bold);
        let sub_w = if has_sub {
            c.measure_text(&self.subtitle, s.popup_sub_fsz, FontWeight::SemiBold)
        } else {
            0.0
        };
        let det_w = if has_det {
            c.measure_text(&self.detail, s.popup_detail_fsz, FontWeight::Medium)
        } else {
            0.0
        };

        let mut btn_widths: Vec<f32> = Vec::with_capacity(self.buttons.len());
        let mut total_btns_w = 0.0f32;
        for (i, lbl) in self.buttons.iter().enumerate() {
            let lw = c.measure_text(lbl, s.popup_btn_fsz, FontWeight::SemiBold);
            let bw = (lw + s.popup_btn_pad_x * 2.0)
                .ceil()
                .max(s.popup_btn_min_w);
            if i > 0 {
                total_btns_w += s.popup_btn_gap_x;
            }
            total_btns_w += bw;
            btn_widths.push(bw);
        }

        let inner_req_w = title_w.max(sub_w).max(det_w).max(total_btns_w);
        let max_w = (screen_w - 64.0).clamp(s.popup_min_w, s.popup_max_w);
        let box_w = (inner_req_w + (s.popup_stroke_w + s.popup_pad_x) * 2.0)
            .ceil()
            .clamp(s.popup_min_w, max_w);

        // Compute dynamic card height
        let mut cur_h = s.popup_pad_y + 38.0; // Title row
        if has_sub {
            cur_h += 40.0;
        }
        if has_det {
            cur_h += 34.0;
        }
        if has_btns {
            cur_h += 22.0 + s.popup_btn_h;
        }
        cur_h += s.popup_pad_y;

        let bx = ((screen_w - box_w) * 0.5).round();
        let usable_top = CONTENT_TOP_Y;
        let by = (usable_top + ((screen_h - usable_top) - cur_h) * 0.5)
            .round()
            .max(usable_top + 8.0);

        draw_popup_card_frame(c, t, bx, by, box_w, cur_h);

        let cx = bx + box_w * 0.5;
        let mut ty = by + s.popup_pad_y + 18.0;
        c.draw_text(
            cx,
            ty,
            &self.title,
            s.popup_title_fsz,
            FontWeight::Bold,
            TextAlign::Center,
            t.fg,
        );

        if has_sub {
            ty += 42.0;
            c.draw_text(
                cx,
                ty,
                &self.subtitle,
                s.popup_sub_fsz,
                FontWeight::SemiBold,
                TextAlign::Center,
                t.fg,
            );
        }
        if has_det {
            ty += 34.0;
            c.draw_text(
                cx,
                ty,
                &self.detail,
                s.popup_detail_fsz,
                FontWeight::Medium,
                TextAlign::Center,
                t.fg2,
            );
        }

        if has_btns {
            let btn_y = by + cur_h - s.popup_pad_y - s.popup_btn_h;
            // Fit buttons cleanly inside `box_w` if 3+ buttons are wide
            let avail_inner = (box_w - (s.popup_stroke_w + 18.0) * 2.0).max(200.0);
            if total_btns_w > avail_inner && !btn_widths.is_empty() {
                let gaps = ((btn_widths.len() - 1) as f32) * s.popup_btn_gap_x;
                let scale = ((avail_inner - gaps) / (total_btns_w - gaps).max(1.0)).clamp(0.65, 1.0);
                total_btns_w = gaps;
                for bw in &mut btn_widths {
                    *bw = (*bw * scale).floor().max(108.0);
                    total_btns_w += *bw;
                }
            }
            let mut cur_x = (cx - total_btns_w * 0.5).round();
            for (i, (lbl, &bw)) in self.buttons.iter().zip(btn_widths.iter()).enumerate() {
                let is_sel = i == self.selected;
                draw_popup_pill_button(c, t, cur_x, btn_y, bw, s.popup_btn_h, lbl, is_sel);
                cur_x += bw + s.popup_btn_gap_x;
            }
        }
    }
}

/// Draws a single native pill button (`selected = true`: solid `fg` fill + `bg` text;
/// `selected = false`: `bg` fill + `2.5px` `fg2` inside border + `fg` text).
#[allow(clippy::too_many_arguments)]
pub fn draw_popup_pill_button(
    c: &mut dyn PluginCanvas,
    t: PluginTheme,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    label: &str,
    selected: bool,
) {
    let s = &UI_SPEC;
    if selected {
        c.fill_rect(x, y, w, h, s.popup_btn_radius, t.fg);
        c.draw_text(
            x + w * 0.5,
            y + h * 0.5,
            label,
            s.popup_btn_fsz,
            FontWeight::SemiBold,
            TextAlign::Center,
            t.bg,
        );
    } else {
        c.fill_rect(x, y, w, h, s.popup_btn_radius, t.bg);
        c.stroke_rect(
            x,
            y,
            w,
            h,
            s.popup_btn_radius,
            s.popup_btn_stroke_w,
            t.fg2,
        );
        c.draw_text(
            x + w * 0.5,
            y + h * 0.5,
            label,
            s.popup_btn_fsz,
            FontWeight::SemiBold,
            TextAlign::Center,
            t.fg,
        );
    }
}

/* ========================================================================== */
/*  Built-In Context-Menu `Help` Screen / Modal (`PluginHelpModal`)           */
/* ========================================================================== */

/// Single localized button mapping row in [`PluginHelpContent`].
#[derive(Clone, Copy, Debug)]
pub struct HelpControl {
    pub key_en: &'static str,
    pub key_uk: &'static str,
    pub action_en: &'static str,
    pub action_uk: &'static str,
}

impl HelpControl {
    pub const fn new(
        key_en: &'static str,
        key_uk: &'static str,
        action_en: &'static str,
        action_uk: &'static str,
    ) -> Self {
        Self {
            key_en,
            key_uk,
            action_en,
            action_uk,
        }
    }

    pub const fn same_key(
        key: &'static str,
        action_en: &'static str,
        action_uk: &'static str,
    ) -> Self {
        Self {
            key_en: key,
            key_uk: key,
            action_en,
            action_uk,
        }
    }
}

/// Static localized `Controls` + `Rules` specification for a plugin's `Help` (`Довідка`) view.
#[derive(Clone, Copy, Debug)]
pub struct PluginHelpContent {
    pub title_en: &'static str,
    pub title_uk: &'static str,
    pub controls: &'static [HelpControl],
    pub rules_en: &'static [&'static str],
    pub rules_uk: &'static [&'static str],
}

impl PluginHelpContent {
    pub fn header_title(&self, uk: bool) -> String {
        if uk {
            if self.title_uk.contains('—') {
                self.title_uk.to_string()
            } else {
                format!("{} — Довідка", self.title_uk)
            }
        } else if self.title_en.contains('—') {
            self.title_en.to_string()
        } else {
            format!("{} — Help", self.title_en)
        }
    }
}

#[derive(Clone, Copy)]
enum HelpDisplayLine<'a> {
    Section(&'a str),
    Control { key: &'a str, action: &'a str },
    Rule(&'a str),
}

fn collect_help_lines<'a>(content: &'a PluginHelpContent, uk: bool) -> Vec<HelpDisplayLine<'a>> {
    let mut out = Vec::with_capacity(content.controls.len() + content.rules_en.len() + 2);
    if !content.controls.is_empty() {
        out.push(HelpDisplayLine::Section(if uk {
            "Керування"
        } else {
            "Controls"
        }));
        for ctrl in content.controls {
            out.push(HelpDisplayLine::Control {
                key: if uk { ctrl.key_uk } else { ctrl.key_en },
                action: if uk { ctrl.action_uk } else { ctrl.action_en },
            });
        }
    }
    let rules = if uk {
        content.rules_uk
    } else {
        content.rules_en
    };
    if !rules.is_empty() {
        out.push(HelpDisplayLine::Section(if uk {
            "Правила"
        } else {
            "Rules"
        }));
        for &r in rules {
            out.push(HelpDisplayLine::Rule(r));
        }
    }
    out
}

/// Scrollable native-styled `Help` (`Довідка`) screen/modal rendered in full main-app font size (`28px–30px`),
/// dismissible with `B` or `A`.
#[derive(Clone, Debug, Default)]
pub struct PluginHelpModal {
    pub open: bool,
    pub scroll: usize,
}

/// Alias matching `TASK_SPEC` Section 2 `PluginHelpView`.
pub type PluginHelpView = PluginHelpModal;

impl PluginHelpModal {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn open(&mut self) {
        self.open = true;
        self.scroll = 0;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.scroll = 0;
    }

    /// Processes `Up`/`Down` (`L`/`R` page) scroll and dismisses cleanly on `B`, `A`, `START`, or `MENU`.
    /// Returns `true` if the help modal consumed the input event.
    pub fn handle_input(
        &mut self,
        pressed: u32,
        content: &PluginHelpContent,
        uk: bool,
    ) -> bool {
        if !self.open {
            return false;
        }
        if (pressed & (btn::B | btn::A | btn::START | btn::MENU | 0x4000)) != 0 {
            self.close();
            return true;
        }
        let total = collect_help_lines(content, uk).len();
        let max_scroll = total.saturating_sub(UI_SPEC.help_visible_rows);
        if (pressed & btn::UP) != 0 {
            self.scroll = self.scroll.saturating_sub(1);
            return true;
        }
        if (pressed & btn::DOWN) != 0 {
            self.scroll = (self.scroll + 1).min(max_scroll);
            return true;
        }
        if (pressed & btn::L) != 0 {
            self.scroll = self.scroll.saturating_sub(UI_SPEC.help_visible_rows);
            return true;
        }
        if (pressed & btn::R) != 0 {
            self.scroll = (self.scroll + UI_SPEC.help_visible_rows).min(max_scroll);
            return true;
        }
        false
    }

    pub fn draw(
        &self,
        c: &mut dyn PluginCanvas,
        t: PluginTheme,
        content: &PluginHelpContent,
        uk: bool,
        audio_status: u32,
    ) {
        self.draw_w(
            c,
            t,
            UI_SPEC.screen_w,
            UI_SPEC.screen_h,
            content,
            uk,
            audio_status,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_w(
        &self,
        c: &mut dyn PluginCanvas,
        t: PluginTheme,
        screen_w: f32,
        screen_h: f32,
        content: &PluginHelpContent,
        uk: bool,
        audio_status: u32,
    ) {
        if !self.open {
            return;
        }
        let s = &UI_SPEC;
        let hdr_title = content.header_title(uk);
        draw_header(c, t, &hdr_title, audio_status);

        let card_x = s.help_card_x;
        let card_y = s.help_card_y;
        let card_w = (screen_w - s.help_card_x * 2.0).max(400.0);
        let card_h = (screen_h - card_y - 24.0).max(320.0);

        // Full-content native card below the system header
        c.fill_rect(0.0, s.header_band_h, screen_w, screen_h - s.header_band_h, 0.0, t.bg);
        c.fill_rect(card_x, card_y, card_w, card_h, s.popup_radius, t.bg);
        c.stroke_rect(
            card_x,
            card_y,
            card_w,
            card_h,
            s.popup_radius,
            s.popup_stroke_w,
            t.fg2,
        );

        let lines = collect_help_lines(content, uk);
        let visible = ((card_h - s.help_pad_y * 2.0) / s.help_row_h)
            .floor()
            .max(4.0) as usize;
        let max_scroll = lines.len().saturating_sub(visible);
        let start = self.scroll.min(max_scroll);
        let end = (start + visible).min(lines.len());

        let has_scroll = lines.len() > visible;
        let inner_left = card_x + s.help_pad_x;
        let inner_right = if has_scroll {
            card_x + card_w - s.help_pad_x - 22.0
        } else {
            card_x + card_w - s.help_pad_x
        };

        for (slot, line) in lines[start..end].iter().enumerate() {
            let row_top = card_y + s.help_pad_y + (slot as f32) * s.help_row_h;
            let cy = row_top + s.help_row_h * 0.5;

            match *line {
                HelpDisplayLine::Section(heading) => {
                    c.draw_text(
                        inner_left,
                        cy,
                        heading,
                        s.help_section_fsz,
                        FontWeight::Bold,
                        TextAlign::Left,
                        t.fg,
                    );
                    let hw = c.measure_text(heading, s.help_section_fsz, FontWeight::Bold);
                    let rule_x = inner_left + hw + 18.0;
                    if inner_right > rule_x + 24.0 {
                        c.fill_rect(rule_x, cy - 1.5, inner_right - rule_x, 3.0, 1.5, t.fg1);
                    }
                }
                HelpDisplayLine::Control { key, action } => {
                    // Key badge pill on the left (`fg2` pill with `bg` text) + crisp `28px` action label
                    let kw = c.measure_text(key, s.help_key_fsz, FontWeight::Bold);
                    let pill_w = (kw + 26.0).ceil().max(64.0);
                    let pill_h = 44.0;
                    let pill_y = cy - pill_h * 0.5;
                    c.fill_rect(inner_left, pill_y, pill_w, pill_h, 10.0, t.fg2);
                    c.draw_text(
                        inner_left + pill_w * 0.5,
                        cy,
                        key,
                        s.help_key_fsz,
                        FontWeight::Bold,
                        TextAlign::Center,
                        t.bg,
                    );
                    c.draw_text(
                        inner_left + pill_w + 20.0,
                        cy,
                        action,
                        s.help_text_fsz,
                        FontWeight::Medium,
                        TextAlign::Left,
                        t.fg,
                    );
                }
                HelpDisplayLine::Rule(rule_text) => {
                    c.fill_circle(inner_left + 8.0, cy, 5.0, t.fg2);
                    c.draw_text(
                        inner_left + 26.0,
                        cy,
                        rule_text,
                        s.help_text_fsz,
                        FontWeight::Medium,
                        TextAlign::Left,
                        t.fg,
                    );
                }
            }
        }

        // Native 4-shade scrollbar when rows exceed 1 page
        if has_scroll {
            let sb_w = 10.0;
            let sb_x = card_x + card_w - 22.0;
            let sb_y = card_y + s.help_pad_y + 4.0;
            let sb_h = (card_h - s.help_pad_y * 2.0 - 8.0).max(48.0);
            c.fill_rect(sb_x, sb_y, sb_w, sb_h, 5.0, t.fg1);

            let thumb_h = ((visible as f32 / lines.len() as f32) * sb_h)
                .round()
                .clamp(32.0, sb_h);
            let travel = (sb_h - thumb_h).max(0.0);
            let frac = if max_scroll > 0 {
                (start as f32) / (max_scroll as f32)
            } else {
                0.0
            };
            c.fill_rect(sb_x, sb_y + travel * frac, sb_w, thumb_h, 5.0, t.fg);
        }
    }
}

/// Runs the blocking `PluginHelpModal` loop on native `HostContext` plugins (`Tetris`, `Snake`, etc.).
/// Returns `true` ONLY if a system `should_exit` interrupt occurred (Hold-`B` Home / USB / poweroff).
pub fn run_help_modal(ctx: &mut HostContext<'_>, content: &PluginHelpContent) -> bool {
    let mut modal = PluginHelpModal::new();
    modal.open();
    let mut repeat = crate::puzzle_kit::KeyRepeat::default();
    while modal.open {
        let uk = ctx.is_ukrainian();
        let hdr_title = content.header_title(uk);
        let (t, sw, sh) = begin_responsive_screen(ctx, &hdr_title);
        let audio_st = ctx.audio_status();
        modal.draw_w(ctx, t, sw, sh, content, uk, audio_st);
        ctx.present();

        let inp = ctx.poll_input(33);
        if inp.should_exit {
            return true;
        }
        let now_ms = ctx.ticks_ms();
        let pressed = repeat.filter(inp.pressed, inp.held, now_ms, false);
        modal.handle_input(pressed, content, uk);
    }
    false
}

/* ========================================================================== */
/*  Unified Plugin Context Menu (`PluginContextMenu`)                         */
/* ========================================================================== */

/// Outcome of a single input step on [`PluginContextMenu`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContextMenuEvent {
    None,
    /// Selection moved or `Help` modal opened/scrolled/closed internally.
    Handled,
    /// Non-`Help` row `index` activated (`dir = 0` for `A`, `1` for `Right`, `-1` for `Left`).
    Activated { index: usize, dir: i32 },
    /// Menu closed via `B`, `START`, or `MENU` (`Continue`).
    Closed,
}

/// Stateful unified context menu (`START` / `MENU`) with built-in [`PluginHelpModal`] integration
/// for shared state-machine plugins (`Sudoku`, `Chess`, `Solitaire`, `Nonograms`, `Mahjong`) and `uipod-wasm`.
#[derive(Clone, Debug, Default)]
pub struct PluginContextMenu {
    pub open: bool,
    pub sel: usize,
    pub help_modal: PluginHelpModal,
}

impl PluginContextMenu {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn open(&mut self) {
        self.open = true;
        self.sel = 0;
        self.help_modal.close();
    }

    /// Opens the context menu idempotently, preserving selection and any open `Help` modal if already open.
    #[inline]
    pub fn open_idempotent(&mut self) {
        if !self.open {
            self.open();
        }
    }

    pub fn close(&mut self) {
        self.open = false;
        self.help_modal.close();
    }

    #[inline]
    pub const fn is_open(&self) -> bool {
        self.open
    }

    #[inline]
    pub fn is_help_open(&self) -> bool {
        self.open && self.help_modal.open
    }

    /// Exports a [`NativeMenuDesc`] when the context menu list itself is active (`None` when closed
    /// or while `PluginHelpModal` is covering the screen).
    pub fn active_menu_desc(&self, title: impl Into<String>, rows: Vec<NativeMenuRow>) -> Option<NativeMenuDesc> {
        if !self.open || self.help_modal.open {
            return None;
        }
        let sel = if rows.is_empty() {
            0
        } else {
            self.sel.min(rows.len() - 1)
        };
        Some(NativeMenuDesc {
            title: title.into(),
            rows,
            sel,
        })
    }

    /// Processes input for both the context menu list AND its built-in `Help` (`Довідка`) modal.
    /// `help_row_index` identifies the `Help` item in `rows` so pressing `A` opens `PluginHelpModal`
    /// and pressing `B` inside `Help` returns cleanly to the menu (or closes it cleanly).
    pub fn handle_input(
        &mut self,
        pressed: u32,
        row_count: usize,
        help_row_index: usize,
        help_content: &PluginHelpContent,
        uk: bool,
    ) -> ContextMenuEvent {
        if !self.open {
            return ContextMenuEvent::None;
        }
        if self.help_modal.open {
            if self.help_modal.handle_input(pressed, help_content, uk) {
                return ContextMenuEvent::Handled;
            }
            return ContextMenuEvent::None;
        }

        if (pressed & (btn::B | btn::START | btn::MENU)) != 0 {
            self.close();
            return ContextMenuEvent::Closed;
        }
        if row_count == 0 {
            return ContextMenuEvent::None;
        }
        self.sel = self.sel.min(row_count - 1);

        if (pressed & btn::UP) != 0 {
            self.sel = (self.sel + row_count - 1) % row_count;
            return ContextMenuEvent::Handled;
        }
        if (pressed & btn::DOWN) != 0 {
            self.sel = (self.sel + 1) % row_count;
            return ContextMenuEvent::Handled;
        }
        if (pressed & btn::LEFT) != 0 {
            return ContextMenuEvent::Activated {
                index: self.sel,
                dir: -1,
            };
        }
        if (pressed & btn::RIGHT) != 0 {
            if self.sel == help_row_index {
                self.help_modal.open();
                return ContextMenuEvent::Handled;
            }
            return ContextMenuEvent::Activated {
                index: self.sel,
                dir: 1,
            };
        }
        if (pressed & btn::A) != 0 {
            if self.sel == help_row_index {
                self.help_modal.open();
                return ContextMenuEvent::Handled;
            }
            return ContextMenuEvent::Activated {
                index: self.sel,
                dir: 0,
            };
        }
        ContextMenuEvent::None
    }

    /// Renders `PluginContextMenu` onto a standalone `PluginCanvas` (used by unit/snapshot tests
    /// or fallback software canvases; native & WASM hosts render `NativeMenuDesc` via `UiEngine::render_list_to_fbo`
    /// and call `self.help_modal.draw(...)` when `self.is_help_open()`).
    pub fn draw_canvas(
        &self,
        c: &mut dyn PluginCanvas,
        t: PluginTheme,
        title: &str,
        rows: &[NativeMenuRow],
        help_content: &PluginHelpContent,
        uk: bool,
        audio_status: u32,
    ) {
        if !self.open {
            return;
        }
        if self.help_modal.open {
            self.help_modal.draw(c, t, help_content, uk, audio_status);
            return;
        }
        let s = &UI_SPEC;
        draw_header(c, t, title, audio_status);
        c.fill_rect(
            0.0,
            s.header_band_h,
            s.screen_w,
            s.screen_h - s.header_band_h,
            0.0,
            t.bg,
        );

        let visible = 8usize;
        let sel = if rows.is_empty() {
            0
        } else {
            self.sel.min(rows.len() - 1)
        };
        let start = if rows.len() <= visible || sel < visible / 2 {
            0
        } else {
            (sel - visible / 2).min(rows.len() - visible)
        };
        let end = (start + visible).min(rows.len());
        let row_x = 32.0;
        let row_w = if rows.len() > visible { 936.0 } else { 960.0 };
        let row_h = 60.0;
        let row_gap = 16.0;

        for (slot, (idx, row)) in rows.iter().enumerate().skip(start).take(end - start).enumerate() {
            let ry = CONTENT_TOP_Y + (slot as f32) * (row_h + row_gap);
            let cy = ry + row_h * 0.5;
            let is_sel = idx == sel;
            let ink = if is_sel {
                c.fill_rect(row_x, ry, row_w, row_h, 8.0, t.fg);
                t.bg
            } else {
                t.fg
            };
            c.draw_text(
                row_x + 16.0,
                cy,
                &row.label,
                s.menu_row_fsz,
                FontWeight::SemiBold,
                TextAlign::Left,
                ink,
            );
            if let Some(val) = &row.value {
                let shown = if is_sel {
                    format!("< {val} >")
                } else {
                    val.clone()
                };
                c.draw_text(
                    row_x + row_w - 16.0,
                    cy,
                    &shown,
                    s.menu_val_fsz,
                    FontWeight::Medium,
                    TextAlign::Right,
                    ink,
                );
            } else if row.has_chevron {
                c.draw_text(
                    row_x + row_w - 16.0,
                    cy,
                    "›",
                    s.menu_val_fsz,
                    FontWeight::Bold,
                    TextAlign::Right,
                    if is_sel { t.bg } else { t.fg2 },
                );
            }
        }
    }
}

/// Runs a single `HostContext::show_menu_dir` step for native `HostContext` plugins (`Tetris`, `Snake`, etc.),
/// automatically opening [`run_help_modal`] when `help_row_index` is selected and returning `None` so the
/// caller's menu loop immediately re-presents the context menu cleanly!
pub fn show_context_menu_step(
    ctx: &mut HostContext<'_>,
    title: &str,
    items: &[MenuItem<'_>],
    sel: &mut usize,
    help_row_index: usize,
    help_content: &PluginHelpContent,
) -> Option<MenuDirOutcome> {
    let outcome = ctx.show_menu_dir(title, items, *sel);
    match outcome {
        MenuDirOutcome::Activated { index, dir } => {
            *sel = index;
            if index == help_row_index && dir >= 0 {
                if run_help_modal(ctx, help_content) {
                    return Some(MenuDirOutcome::ForceExit);
                }
                return None;
            }
            Some(MenuDirOutcome::Activated { index, dir })
        }
        other => Some(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_THEME: PluginTheme = PluginTheme {
        bg: 0xD8E2CE,
        fg: 0x162014,
        fg1: 0xA6B59B,
        fg2: 0x4E6147,
    };

    #[derive(Clone, Debug)]
    struct TextCall {
        x: f32,
        y: f32,
        text: String,
        font_size: f32,
        weight: FontWeight,
        align: TextAlign,
        rgb: u32,
    }

    struct SoftwareCanvas {
        pixels: Vec<u32>,
        texts: Vec<TextCall>,
    }

    impl SoftwareCanvas {
        fn new(bg: u32) -> Self {
            Self {
                pixels: vec![bg; SCREEN_WIDTH * SCREEN_HEIGHT],
                texts: Vec::new(),
            }
        }

        fn clear(&mut self, bg: u32) {
            self.pixels.fill(bg);
            self.texts.clear();
        }

        fn pixel(&self, x: usize, y: usize) -> u32 {
            self.pixels[y * SCREEN_WIDTH + x]
        }

        fn fnv1a_hash(&self) -> u64 {
            let mut h = 0xCBF2_9CE4_8422_2325u64;
            for &px in &self.pixels {
                h = (h ^ (px as u64)).wrapping_mul(0x0100_0000_01B3);
            }
            h
        }

        fn count_color_in_rect(&self, x0: usize, y0: usize, w: usize, h: usize, rgb: u32) -> usize {
            let mut count = 0usize;
            for y in y0..(y0 + h).min(SCREEN_HEIGHT) {
                for x in x0..(x0 + w).min(SCREEN_WIDTH) {
                    if self.pixel(x, y) == rgb {
                        count += 1;
                    }
                }
            }
            count
        }
    }

    impl PluginCanvas for SoftwareCanvas {
        fn fill_rect(&mut self, x: f32, y: f32, w: f32, h: f32, _radius: f32, rgb: u32) {
            let x0 = x.round().max(0.0) as usize;
            let y0 = y.round().max(0.0) as usize;
            let x1 = (x + w).round().clamp(0.0, SCREEN_WIDTH as f32) as usize;
            let y1 = (y + h).round().clamp(0.0, SCREEN_HEIGHT as f32) as usize;
            for py in y0..y1 {
                let row = py * SCREEN_WIDTH;
                for px in x0..x1 {
                    self.pixels[row + px] = rgb;
                }
            }
        }

        fn stroke_rect(
            &mut self,
            x: f32,
            y: f32,
            w: f32,
            h: f32,
            _radius: f32,
            stroke_w: f32,
            rgb: u32,
        ) {
            let sw = stroke_w.round().max(1.0);
            self.fill_rect(x, y, w, sw, 0.0, rgb);
            self.fill_rect(x, y + h - sw, w, sw, 0.0, rgb);
            self.fill_rect(x, y, sw, h, 0.0, rgb);
            self.fill_rect(x + w - sw, y, sw, h, 0.0, rgb);
        }

        fn fill_circle(&mut self, cx: f32, cy: f32, r: f32, rgb: u32) {
            let x0 = (cx - r).floor().max(0.0) as usize;
            let y0 = (cy - r).floor().max(0.0) as usize;
            let x1 = (cx + r).ceil().clamp(0.0, SCREEN_WIDTH as f32) as usize;
            let y1 = (cy + r).ceil().clamp(0.0, SCREEN_HEIGHT as f32) as usize;
            let r2 = r * r;
            for py in y0..y1 {
                for px in x0..x1 {
                    let dx = (px as f32 + 0.5) - cx;
                    let dy = (py as f32 + 0.5) - cy;
                    if dx * dx + dy * dy <= r2 {
                        self.pixels[py * SCREEN_WIDTH + px] = rgb;
                    }
                }
            }
        }

        fn draw_line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, stroke_w: f32, rgb: u32) {
            let steps = ((x1 - x0).abs().max((y1 - y0).abs()).ceil() as usize).max(1);
            let half = (stroke_w * 0.5).max(0.5);
            for i in 0..=steps {
                let t = (i as f32) / (steps as f32);
                let x = x0 + (x1 - x0) * t;
                let y = y0 + (y1 - y0) * t;
                self.fill_rect(x - half, y - half, stroke_w.max(1.0), stroke_w.max(1.0), 0.0, rgb);
            }
        }

        fn draw_text(
            &mut self,
            x: f32,
            y: f32,
            text: &str,
            font_size: f32,
            weight: FontWeight,
            align: TextAlign,
            rgb: u32,
        ) -> f32 {
            let w = self.measure_text(text, font_size, weight);
            self.texts.push(TextCall {
                x,
                y,
                text: text.to_string(),
                font_size,
                weight,
                align,
                rgb,
            });
            w
        }

        fn measure_text(&mut self, text: &str, font_size: f32, _weight: FontWeight) -> f32 {
            (text.chars().count() as f32) * font_size * 0.55
        }

        fn draw_rgba_image(
            &mut self,
            _tex_key: u64,
            _src_w: u32,
            _src_h: u32,
            _rgba: &[u8],
            dst_x: f32,
            dst_y: f32,
            dst_w: f32,
            dst_h: f32,
            _radius: f32,
        ) {
            self.fill_rect(dst_x, dst_y, dst_w, dst_h, 0.0, TEST_THEME.fg1);
        }
    }

    const SAMPLE_HELP: PluginHelpContent = PluginHelpContent {
        title_en: "Sudoku",
        title_uk: "Судоку",
        controls: &[
            HelpControl::same_key("D-Pad", "Move cursor", "Рух курсора"),
            HelpControl::same_key("A", "Place digit", "Поставити цифру"),
            HelpControl::new("Hold A + D-Pad", "Утр. A + D-Pad", "3x3 Quick-Dial", "Швидкий набір 3x3"),
            HelpControl::same_key("L / R", "Prev / Next digit", "Попер. / Наст. цифра"),
            HelpControl::same_key("X", "Toggle Ink / Notes", "Чорнило / Нотатки"),
            HelpControl::same_key("Y", "Clear or Undo", "Очистити / Скасувати"),
        ],
        rules_en: &[
            "Fill every row, column, and 3x3 box with digits 1-9.",
            "Peer pencil marks clear automatically when placing Ink.",
            "Every generated puzzle has one unique logical solution.",
        ],
        rules_uk: &[
            "Заповніть кожен рядок, стовпець і блок 3x3 цифрами 1-9.",
            "Нотатки очищаються автоматично при вставці цифри.",
            "Кожна головоломка має єдиний логічний розв'язок.",
        ],
    };

    #[test]
    fn draw_header_and_status_strip_pixel_snapshot_parity() {
        let mut fb = SoftwareCanvas::new(0);
        draw_header(&mut fb, TEST_THEME, "Sudoku", 1);
        draw_status_strip(&mut fb, TEST_THEME, "Easy • Ink [5]", "01:24 • 42/81");

        // Exact `(32, 112, 960, 4)` `fg1` divider bar
        for y in 112..116 {
            assert_eq!(fb.pixel(31, y), TEST_THEME.bg);
            assert_eq!(fb.pixel(32, y), TEST_THEME.fg1);
            assert_eq!(fb.pixel(512, y), TEST_THEME.fg1);
            assert_eq!(fb.pixel(991, y), TEST_THEME.fg1);
            assert_eq!(fb.pixel(992, y), TEST_THEME.bg);
        }

        // Play indicator rendered on left (`x = 38..68`) + SD & Battery icons rendered on right (`x = 870..992`)
        assert!(fb.count_color_in_rect(36, 44, 36, 40, TEST_THEME.fg2) > 40);
        assert!(fb.count_color_in_rect(870, 44, 122, 42, TEST_THEME.fg2) > 80);
        assert!(fb.count_color_in_rect(930, 50, 56, 28, TEST_THEME.fg1) > 40);

        // Centered 48px SemiBold header title + 28px SemiBold status strip
        assert_eq!(fb.texts.len(), 3);
        assert_eq!(fb.texts[0].text, "Sudoku");
        assert_eq!(fb.texts[0].font_size, 48.0);
        assert_eq!(fb.texts[0].weight, FontWeight::SemiBold);
        assert_eq!(fb.texts[0].align, TextAlign::Center);
        assert_eq!(fb.texts[0].x, 512.0);

        assert_eq!(fb.texts[1].text, "Easy • Ink [5]");
        assert_eq!(fb.texts[1].font_size, 28.0);
        assert_eq!(fb.texts[1].y, 144.0);
        assert_eq!(fb.texts[2].text, "01:24 • 42/81");
        assert_eq!(fb.texts[2].font_size, 28.0);
        assert_eq!(fb.texts[2].align, TextAlign::Right);

        // Pause state (`audio_status == 2`) swaps left glyph deterministically
        let play_hash = fb.fnv1a_hash();
        fb.clear(0);
        draw_header(&mut fb, TEST_THEME, "Sudoku", 2);
        draw_status_strip(&mut fb, TEST_THEME, "Easy • Ink [5]", "01:24 • 42/81");
        assert_ne!(fb.fnv1a_hash(), play_hash);
        assert!(fb.count_color_in_rect(38, 46, 30, 36, TEST_THEME.fg2) > 60);
    }

    #[test]
    fn context_menu_help_row_opens_scrollable_help_modal_and_closes_on_b() {
        let rows = vec![
            NativeMenuRow::action("Continue"),
            NativeMenuRow::submenu("New Game"),
            NativeMenuRow::submenu("Help"),
            NativeMenuRow::action("Exit"),
        ];
        let mut menu = PluginContextMenu::new();
        menu.open();
        assert!(menu.active_menu_desc("Sudoku", rows.clone()).is_some());

        // Navigate down twice (`0 -> 1 -> 2` = `Help`) and press `A`
        assert_eq!(
            menu.handle_input(btn::DOWN, rows.len(), 2, &SAMPLE_HELP, false),
            ContextMenuEvent::Handled
        );
        assert_eq!(
            menu.handle_input(btn::DOWN, rows.len(), 2, &SAMPLE_HELP, false),
            ContextMenuEvent::Handled
        );
        assert_eq!(menu.sel, 2);
        assert_eq!(
            menu.handle_input(btn::A, rows.len(), 2, &SAMPLE_HELP, false),
            ContextMenuEvent::Handled
        );
        assert!(menu.is_help_open());
        assert!(menu.active_menu_desc("Sudoku", rows.clone()).is_none());

        // Render `PluginHelpModal` onto `SoftwareCanvas`: verify full main-app font scale (>= 26px) & scrollbar
        let mut fb = SoftwareCanvas::new(TEST_THEME.bg);
        menu.draw_canvas(&mut fb, TEST_THEME, "Sudoku", &rows, &SAMPLE_HELP, false, 0);
        assert!(fb.texts.iter().any(|t| t.text == "Sudoku — Help" && t.font_size == 48.0));
        assert!(fb.texts.iter().any(|t| t.text == "Controls" && t.font_size >= 28.0));
        assert!(fb.texts.iter().all(|t| t.font_size >= 26.0));
        // Scrollbar track (`fg1`) + thumb (`fg`) drawn at `x = 970..980` because total lines (11) > visible
        assert!(fb.count_color_in_rect(970, 156, 10, 560, TEST_THEME.fg) > 200);
        assert!(fb.count_color_in_rect(970, 156, 10, 560, TEST_THEME.fg1) > 100);

        // Scroll down inside Help, verify `Rules` section becomes visible
        assert_eq!(
            menu.handle_input(btn::R, rows.len(), 2, &SAMPLE_HELP, false),
            ContextMenuEvent::Handled
        );
        assert!(menu.help_modal.scroll > 0);
        fb.clear(TEST_THEME.bg);
        menu.draw_canvas(&mut fb, TEST_THEME, "Sudoku", &rows, &SAMPLE_HELP, false, 0);
        assert!(fb.texts.iter().any(|t| t.text == "Rules"));

        // Press `B` -> closes `PluginHelpModal` cleanly and restores `PluginContextMenu` at `sel == 2`!
        assert_eq!(
            menu.handle_input(btn::B, rows.len(), 2, &SAMPLE_HELP, false),
            ContextMenuEvent::Handled
        );
        assert!(!menu.is_help_open());
        assert!(menu.open);
        assert_eq!(menu.sel, 2);

        // Render context menu list: verify 48px SemiBold rows + inverted `fg` highlight bar
        fb.clear(TEST_THEME.bg);
        menu.draw_canvas(&mut fb, TEST_THEME, "Sudoku", &rows, &SAMPLE_HELP, false, 0);
        assert!(fb.texts.iter().any(|t| t.text == "Help" && t.font_size == 48.0 && t.rgb == TEST_THEME.bg));
        assert!(fb.count_color_in_rect(32, 136, 960, 400, TEST_THEME.fg) > 20_000);

        // Pressing `B` again closes the context menu itself
        assert_eq!(
            menu.handle_input(btn::B, rows.len(), 2, &SAMPLE_HELP, false),
            ContextMenuEvent::Closed
        );
        assert!(!menu.open);
    }

    #[test]
    fn native_toast_and_confirm_popup_game_over_flow_and_pixel_snapshot() {
        let mut fb = SoftwareCanvas::new(TEST_THEME.bg);

        // 1. Passive `NativeToastPopup` timed lifecycle + centered OSD card chrome
        let mut toast = NativeToastPopup::new();
        toast.show("Press A to Launch", "Clear all bricks", 1_000, 1_500);
        assert!(toast.is_visible(1_000));
        assert!(toast.is_visible(2_499));
        assert!(!toast.is_visible(2_500));

        toast.draw(&mut fb, TEST_THEME, 1_200);
        assert_eq!(fb.texts.len(), 2);
        assert_eq!(fb.texts[0].text, "Press A to Launch");
        assert_eq!(fb.texts[0].font_size, 34.0);
        assert_eq!(fb.texts[1].text, "Clear all bricks");
        assert_eq!(fb.texts[1].font_size, 26.0);
        // Verify `fg2` 4px card border + `fg1` offset shadow pixels exist
        assert!(fb.count_color_in_rect(180, 170, 664, 140, TEST_THEME.fg2) > 400);
        assert!(fb.count_color_in_rect(180, 170, 664, 140, TEST_THEME.fg1) > 200);

        // 2. Interactive `NativeConfirmPopup` (`Game Over` flow)
        fb.clear(TEST_THEME.bg);
        let mut popup = NativeConfirmPopup::new();
        popup.open_result(
            "Game Over",
            "Score: 1280  •  Best: 2048",
            vec!["New Game".to_string(), "Exit".to_string()],
        );
        assert!(popup.open);
        assert_eq!(popup.selected, 0);

        popup.draw(&mut fb, TEST_THEME);
        // Title (36px Bold), stats (28px SemiBold), and 2 pill buttons (28px SemiBold)
        assert!(fb.texts.iter().any(|t| t.text == "Game Over" && t.font_size == 36.0));
        assert!(fb
            .texts
            .iter()
            .any(|t| t.text == "Score: 1280  •  Best: 2048" && t.font_size == 28.0));
        assert!(fb
            .texts
            .iter()
            .any(|t| t.text == "New Game" && t.font_size == 28.0 && t.rgb == TEST_THEME.bg));
        assert!(fb
            .texts
            .iter()
            .any(|t| t.text == "Exit" && t.font_size == 28.0 && t.rgb == TEST_THEME.fg));
        // Inverted `fg` pill fill + `fg2` card/unselected pill stroke
        assert!(fb.count_color_in_rect(200, 320, 624, 280, TEST_THEME.fg) > 5_000);
        assert!(fb.count_color_in_rect(200, 320, 624, 280, TEST_THEME.fg2) > 1_000);

        // Navigate Right -> selects `"Exit"` (`index 1`), confirm with `A`, and test `B` cancel
        assert_eq!(popup.handle_input(btn::RIGHT), PopupAction::Moved);
        assert_eq!(popup.selected, 1);
        assert_eq!(popup.handle_input(btn::A), PopupAction::Selected(1));
        assert_eq!(popup.handle_input(btn::B), PopupAction::Cancelled);
    }
}
