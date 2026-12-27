use std::borrow::Cow;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, CursorIcon, FontId, Layout, Margin, Mesh, Order,
    PointerButton, Pos2, Rect, RichText, Sense, Shape, Shadow, Stroke, StrokeKind, Ui, UiBuilder,
    Vec2, epaint::RectShape, pos2, vec2,
};
use yt_core::innertube::default_thumb;
use yt_core::json::{format_duration, now_unix};
use yt_services::{sponsor_category_color, sponsor_category_name};
use yt_store::Settings;

use crate::i18n::{tr, tr_str};
use crate::icons::{Icon, draw_icon, icon_button, icon_toggle_button};
use crate::image_cache::ImageCache;
use crate::state::{AppServices, AuthState, NavState, QueueState, Route};
use crate::theme::Palette;
use crate::ui::shared::{format_time_secs, primary_button, secondary_button};

use super::{
    PlayerController, SPEED_OPTIONS, SleepTimerPreset, StageSwipeState, TRANSLATE_LANGS,
    active_chapter_title, is_auth_required_error, is_terminal_unavailable_error,
};

fn full_uv() -> Rect {
    Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0))
}

fn active_poster_url(queue: &QueueState) -> Cow<'_, str> {
    match queue.active.as_ref() {
        Some(a) if !a.video.thumbnail.is_empty() => Cow::Borrowed(&a.video.thumbnail),
        Some(a) => Cow::Owned(default_thumb(&a.video.id)),
        None => Cow::Borrowed(""),
    }
}

const SB_SUBMIT_CATS: &[&str] = &[
    "sponsor",
    "selfpromo",
    "interaction",
    "intro",
    "outro",
    "preview",
    "filler",
    "music_offtopic",
];

#[allow(clippy::too_many_arguments)]
pub fn paint_stage(
    ctrl: &mut PlayerController,
    ui: &mut Ui,
    frame: &mut eframe::Frame,
    rect: Rect,
    corner_radius: f32,
    is_shorts: bool,
    svc: &AppServices,
    settings: &mut Settings,
    nav: &mut NavState,
    auth: &mut AuthState,
    queue: &mut QueueState,
    images: &ImageCache,
    palette: Palette,
) {
    if !rect.is_positive() {
        return;
    }

    let ctx = ui.ctx().clone();
    let lang = settings.ui_language.clone();
    let rounding = CornerRadius::same(corner_radius.clamp(0.0, 255.0).round() as u8);

    // Track pointer motion over the stage to wake auto-hiding controls.
    let pointer_in_stage = ui.rect_contains_pointer(rect);
    let pointer_moved = ctx.input(|i| i.pointer.delta().length_sq() > 0.25 || i.pointer.any_click());
    if pointer_in_stage && pointer_moved {
        ctrl.controls_last_active = Instant::now();
        ctrl.controls_visible = true;
    }

    let painter = ui.painter().with_clip_rect(rect);

    let is_live = ctrl.is_live(queue);
    let dur = ctrl.duration(queue);
    let cur = ctrl.current_time();

    // Paint live video frame or audio-only poster backdrop.
    if ctrl.mpv_error().is_none() && !queue.audio_only {
        let rendered = ctrl.paint_surface_video(ui, frame, rect, corner_radius);
        if !rendered || ctrl.loading || !ctrl.snapshot().file_loaded {
            painter.rect_filled(rect, rounding, Color32::BLACK);
            let poster_url = active_poster_url(queue);
            if !poster_url.is_empty() {
                paint_cover_image(
                    &painter,
                    &ctx,
                    images,
                    &poster_url,
                    rect,
                    rounding,
                    Color32::WHITE,
                );
            }
        }
    } else if queue.audio_only {
        painter.rect_filled(rect, rounding, Color32::BLACK);
        let poster_url = active_poster_url(queue);
        if !poster_url.is_empty() {
            paint_cover_image(
                &painter,
                &ctx,
                images,
                &poster_url,
                rect,
                rounding,
                Color32::from_white_alpha(112),
            );
        }
        paint_audio_only_pill(&painter, rect, &lang);
    } else {
        painter.rect_filled(rect, rounding, Color32::BLACK);
    }

    let blocking_overlay = ctrl.mpv_error().is_some()
        || ctrl.playback_error.is_some()
        || (ctrl.upnext_countdown.is_some() && !is_shorts);

    let show_bar = ctrl.controls_visible && !blocking_overlay;
    let bar_h = if is_shorts { 58.0 } else { 80.0 };

    // Stage interactive surface (click/double-click/horizontal drag-to-seek).
    if !blocking_overlay {
        let hit_bottom = if show_bar {
            (rect.max.y - bar_h).max(rect.min.y)
        } else {
            rect.max.y
        };
        let hit_rect = Rect::from_min_max(rect.min, pos2(rect.max.x, hit_bottom));
        handle_stage_gestures(
            ctrl, ui, hit_rect, rect, is_shorts, is_live, cur, dur, settings, queue, &lang,
        );
    }

    // Active swipe-seek delta HUD pill.
    if let Some(swipe) = ctrl.stage_swipe
        && swipe.active
    {
        let target = (swipe.start_time + swipe.current_delta).clamp(0.0, dur.max(0.0));
        let sign = if swipe.current_delta >= 0.0 { "+" } else { "" };
        let delta_i = swipe.current_delta.round() as i64;
        let label = format!("{sign}{delta_i}s  ·  {}", format_time_secs(target));
        paint_center_pill(&painter, rect.center(), &label);
    }

    // Top-center OSD pill.
    if let Some((ref text, _)) = ctrl.osd {
        paint_center_pill(&painter, pos2(rect.center().x, rect.min.y + 34.0), text);
    }

    // Top-left Stats for nerds diagnostic overlay.
    if ctrl.show_stats {
        paint_stats_overlay(ctrl, ui, rect, queue, &lang);
    }

    // Status overlays: engine error, loading, playback error, buffering.
    if let Some(err) = ctrl.mpv_error().map(str::to_string) {
        paint_engine_error_overlay(ui, rect, &lang, &err, palette);
    } else if ctrl.loading {
        paint_spinner_overlay(ui, rect, tr(&lang, "Loading..."));
    } else if let Some(err) = ctrl.playback_error.clone() {
        paint_playback_error_overlay(
            ctrl, ui, rect, &err, is_shorts, svc, settings, nav, auth, queue, palette,
        );
    } else if ctrl.is_buffering() {
        paint_spinner_overlay(ui, rect, tr(&lang, "Buffering..."));
    }

    // Up Next 5-second countdown overlay.
    if !is_shorts && ctrl.upnext_countdown.is_some() {
        paint_upnext_overlay(ctrl, ui, rect, settings, nav, queue, images, palette);
    }

    // Floating SponsorBlock auto-skip toast (bottom-left above controls).
    let overlay_bottom = if show_bar {
        rect.max.y - bar_h - 12.0
    } else {
        rect.max.y - 16.0
    };
    if ctrl.sb_toast.is_some() && !blocking_overlay {
        paint_sb_toast(ctrl, ui, rect, overlay_bottom, svc, settings, queue, palette);
    }

    // Manual SponsorBlock Skip / Jump to Highlight pill (bottom-right above controls).
    if !blocking_overlay {
        paint_manual_sb_pill(ctrl, ui, rect, overlay_bottom, svc, settings, queue, palette);
    }

    // Auto-hiding bottom gradient control bar.
    if show_bar {
        paint_control_bar(
            ctrl,
            ui,
            rect,
            bar_h,
            is_shorts,
            is_live,
            svc,
            settings,
            nav,
            queue,
            images,
            palette,
        );
    }

    // Floating Settings popover anchored above bottom-right of stage.
    if ctrl.show_settings {
        paint_settings_popover(ctrl, &ctx, rect, bar_h, is_live, svc, settings, queue, palette);
    }
}

#[allow(clippy::too_many_arguments)]
pub fn paint_mini_player(
    ctrl: &mut PlayerController,
    ctx: &egui::Context,
    frame: &mut eframe::Frame,
    svc: &AppServices,
    settings: &mut Settings,
    nav: &mut NavState,
    _auth: &mut AuthState,
    queue: &mut QueueState,
    images: &ImageCache,
    palette: Palette,
) {
    let Some(active) = queue.active.as_ref() else {
        return;
    };
    let vid = active.video.id.clone();
    let pl = active.playlist_id.clone();
    let title = active.video.title.clone();
    let lang = settings.ui_language.clone();
    let is_live = ctrl.is_live(queue);
    let dur = ctrl.duration(queue);
    let cur = ctrl.current_time();

    let card_w = 360.0;
    let card_h = 244.0;
    let header_h = 32.0;
    let seek_h = 8.0;
    let controls_h = 36.0;
    let video_h = card_h - header_h - seek_h - controls_h;

    let card_frame = egui::Frame::new()
        .fill(palette.bg_surface)
        .stroke(Stroke::new(1.0, palette.border))
        .corner_radius(CornerRadius::same(12))
        .shadow(Shadow::NONE)
        .inner_margin(Margin::ZERO);

    egui::Area::new(egui::Id::unique("yt_mini_player"))
        .anchor(Align2::RIGHT_BOTTOM, vec2(-16.0, -16.0))
        .movable(true)
        .order(Order::Foreground)
        .show(ctx, |ui| {
            card_frame.show(ui, |ui| {
                ui.set_width(card_w);
                ui.set_height(card_h);
                ui.spacing_mut().item_spacing = Vec2::ZERO;

                // Title bar (click title to expand back to Watch).
                let (hdr_rect, _) =
                    ui.allocate_exact_size(vec2(card_w, header_h), Sense::hover());
                let mut expand_clicked = false;
                let mut close_clicked = false;
                ui.scope_builder(
                    UiBuilder::new()
                        .id_salt("mini_hdr")
                        .max_rect(hdr_rect.shrink2(vec2(10.0, 2.0))),
                    |ui| {
                        ui.horizontal_centered(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            let title_w = (ui.available_width() - 62.0).max(80.0);
                            let (t_rect, t_resp) =
                                ui.allocate_exact_size(vec2(title_w, 24.0), Sense::click());
                            let clipped = truncate_text(&title, 36);
                            ui.painter().text(
                                pos2(t_rect.min.x, t_rect.center().y),
                                Align2::LEFT_CENTER,
                                clipped,
                                FontId::proportional(12.5),
                                palette.text_primary,
                            );
                            if t_resp
                                .on_hover_cursor(CursorIcon::PointingHand)
                                .on_hover_text(tr(&lang, "Expand"))
                                .clicked()
                            {
                                expand_clicked = true;
                            }
                            if icon_button(
                                ui,
                                Icon::ExternalLink,
                                14.0,
                                palette.text_secondary,
                                tr(&lang, "Expand"),
                            )
                            .clicked()
                            {
                                expand_clicked = true;
                            }
                            if icon_button(
                                ui,
                                Icon::Close,
                                14.0,
                                palette.text_secondary,
                                tr(&lang, "Close"),
                            )
                            .clicked()
                            {
                                close_clicked = true;
                            }
                        });
                    },
                );

                // Live video stage.
                let (vid_rect, vid_resp) =
                    ui.allocate_exact_size(vec2(card_w, video_h), Sense::click());
                let vp = ui.painter().with_clip_rect(vid_rect);
                if ctrl.mpv_error().is_none() && !queue.audio_only {
                    let rendered = ctrl.paint_surface_video(ui, frame, vid_rect, 0.0);
                    if !rendered || ctrl.loading || !ctrl.snapshot().file_loaded {
                        vp.rect_filled(vid_rect, CornerRadius::ZERO, Color32::BLACK);
                        let poster_url = active_poster_url(queue);
                        if !poster_url.is_empty() {
                            paint_cover_image(
                                &vp,
                                ctx,
                                images,
                                &poster_url,
                                vid_rect,
                                CornerRadius::ZERO,
                                Color32::WHITE,
                            );
                        }
                    }
                } else {
                    vp.rect_filled(vid_rect, CornerRadius::ZERO, Color32::BLACK);
                    let poster_url = active_poster_url(queue);
                    if !poster_url.is_empty() {
                        paint_cover_image(
                            &vp,
                            ctx,
                            images,
                            &poster_url,
                            vid_rect,
                            CornerRadius::ZERO,
                            Color32::from_white_alpha(110),
                        );
                    }
                    paint_audio_only_pill(&vp, vid_rect, &lang);
                }
                if vid_resp
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .clicked()
                {
                    ctrl.toggle_pause();
                }

                // Thin interactive seekbar.
                let (seek_rect, seek_resp) =
                    ui.allocate_exact_size(vec2(card_w, seek_h), Sense::click_and_drag());
                let frac = if dur > 0.0 {
                    (cur / dur).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let bar_h_vis = if seek_resp.hovered() || seek_resp.dragged() {
                    4.5
                } else {
                    3.0
                };
                let track = Rect::from_min_max(
                    pos2(seek_rect.min.x, seek_rect.center().y - bar_h_vis * 0.5),
                    pos2(seek_rect.max.x, seek_rect.center().y + bar_h_vis * 0.5),
                );
                ui.painter()
                    .rect_filled(track, CornerRadius::ZERO, palette.border);
                let fill_w = track.width() * frac as f32;
                if fill_w > 0.5 {
                    let fill_rect = Rect::from_min_max(
                        track.min,
                        pos2(track.min.x + fill_w, track.max.y),
                    );
                    ui.painter()
                        .rect_filled(fill_rect, CornerRadius::ZERO, palette.accent_red);
                }
                if (seek_resp.clicked() || seek_resp.dragged())
                    && !is_live
                    && dur > 0.0
                    && let Some(pos) = seek_resp.interact_pointer_pos()
                {
                    let f = f64::from(((pos.x - seek_rect.min.x) / seek_rect.width().max(1.0)).clamp(0.0, 1.0));
                    ctrl.seek_to(f * dur, queue);
                }
                let _ = seek_resp.on_hover_cursor(CursorIcon::PointingHand);

                // Bottom transport controls.
                let (ctrl_rect, _) =
                    ui.allocate_exact_size(vec2(card_w, controls_h), Sense::hover());
                let has_prev = queue.has_prev_track();
                let has_next = queue.has_next_candidate(settings.autoplay_next, settings.hide_shorts);
                ui.scope_builder(
                    UiBuilder::new()
                        .id_salt("mini_ctrls")
                        .max_rect(ctrl_rect.shrink2(vec2(8.0, 2.0))),
                    |ui| {
                        ui.horizontal_centered(|ui| {
                            ui.spacing_mut().item_spacing.x = 3.0;

                            let prev_color = if has_prev {
                                palette.text_primary
                            } else {
                                palette.text_muted
                            };
                            if icon_button(
                                ui,
                                Icon::SkipPrev,
                                15.0,
                                prev_color,
                                tr(&lang, "Previous"),
                            )
                            .clicked()
                                && has_prev
                            {
                                ctrl.play_prev_track(nav, queue);
                            }

                            let pp_icon = if ctrl.is_paused() {
                                Icon::Play
                            } else {
                                Icon::Pause
                            };
                            let pp_tip = tr(&lang, if ctrl.is_paused() { "Play" } else { "Pause" });
                            if icon_button(ui, pp_icon, 16.0, palette.text_primary, pp_tip)
                                .clicked()
                            {
                                ctrl.toggle_pause();
                            }

                            let next_color = if has_next {
                                palette.text_primary
                            } else {
                                palette.text_muted
                            };
                            if icon_button(
                                ui,
                                Icon::SkipNext,
                                15.0,
                                next_color,
                                tr(&lang, "Next"),
                            )
                            .clicked()
                                && has_next
                            {
                                ctrl.play_next_track(settings, nav, queue);
                            }

                            let vol_icon = volume_icon(ctrl.muted(), ctrl.volume());
                            let mute_tip = tr(&lang, if ctrl.muted() { "Unmute" } else { "Mute" });
                            if icon_button(ui, vol_icon, 15.0, palette.text_primary, mute_tip)
                                .clicked()
                            {
                                ctrl.toggle_mute();
                            }

                            let mut vol_val = if ctrl.muted() { 0.0 } else { ctrl.volume() };
                            ui.spacing_mut().slider_width = 56.0;
                            let slider_resp = ui.add(
                                egui::Slider::new(&mut vol_val, 0.0..=100.0)
                                    .show_value(false)
                                    .trailing_fill(true),
                            );
                            if slider_resp.changed() || slider_resp.drag_stopped() {
                                ctrl.set_volume(
                                    vol_val,
                                    svc,
                                    settings,
                                    slider_resp.drag_stopped() || slider_resp.clicked(),
                                );
                            }

                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if is_live {
                                    let at_edge = dur <= 0.0 || (dur - cur) <= 15.0;
                                    let lbl = if at_edge {
                                        tr(&lang, "LIVE").to_string()
                                    } else {
                                        format!(
                                            "-{} · {}",
                                            format_time_secs((dur - cur).max(0.0)),
                                            tr(&lang, "LIVE")
                                        )
                                    };
                                    let resp = ui.add(
                                        egui::Button::new(
                                            RichText::new(lbl)
                                                .size(11.0)
                                                .strong()
                                                .color(if at_edge {
                                                    palette.accent_red
                                                } else {
                                                    palette.text_secondary
                                                }),
                                        )
                                        .frame(false),
                                    );
                                    if resp.clicked() {
                                        ctrl.jump_to_live(queue);
                                    }
                                } else {
                                    ui.label(
                                        RichText::new(format!(
                                            "{} / {}",
                                            format_time_secs(cur),
                                            format_time_secs(dur)
                                        ))
                                        .size(11.0)
                                        .color(palette.text_secondary),
                                    );
                                }
                            });
                        });
                    },
                );

                if close_clicked {
                    queue.close();
                } else if expand_clicked {
                    queue.force_mini = false;
                    nav.navigate(Route::Watch {
                        video_id: vid,
                        playlist_id: pl,
                        start_secs: None,
                    });
                }
            });
        });
}

pub fn paint_shortcuts_modal(
    ctrl: &mut PlayerController,
    ctx: &egui::Context,
    lang: &str,
    palette: Palette,
) {
    if !ctrl.show_shortcuts {
        return;
    }

    let modal_frame = egui::Frame::new()
        .fill(palette.bg_elevated)
        .stroke(Stroke::new(1.0, palette.border))
        .corner_radius(CornerRadius::same(14))
        .inner_margin(Margin::same(18))
        .shadow(Shadow {
            offset: [0, 10],
            blur: 28,
            spread: 0,
            color: Color32::from_black_alpha(130),
        });

    let mut close_clicked = false;
    let resp = egui::Modal::new(egui::Id::unique("yt_shortcuts_modal"))
        .frame(modal_frame)
        .show(ctx, |ui| {
            ui.set_width(560.0);
            ui.horizontal(|ui| {
                let (ic_rect, _) = ui.allocate_exact_size(Vec2::splat(20.0), Sense::hover());
                draw_icon(ui.painter(), ic_rect, Icon::Keyboard, palette.text_primary);
                ui.label(
                    RichText::new(tr(lang, "Keyboard shortcuts"))
                        .size(16.0)
                        .strong()
                        .color(palette.text_primary),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if icon_button(
                        ui,
                        Icon::Close,
                        16.0,
                        palette.text_secondary,
                        tr(lang, "Close"),
                    )
                    .clicked()
                    {
                        close_clicked = true;
                    }
                });
            });

            ui.add_space(10.0);
            ui.separator();
            ui.add_space(10.0);

            let rows: [(String, &str); 20] = [
                (
                    format!("{} / {}", tr(lang, "Play"), tr(lang, "Pause")),
                    "Space / K",
                ),
                (tr(lang, "Seek -10s / +10s").to_string(), "J / L"),
                (tr(lang, "Seek -5s / +5s").to_string(), "Left / Right"),
                (tr(lang, "Chapters").to_string(), "Ctrl + Left / Right"),
                (tr(lang, "Volume Up / Down").to_string(), "Up / Down"),
                (tr(lang, "Mute").to_string(), "M"),
                (tr(lang, "Toggle Fullscreen").to_string(), "F / F11"),
                (tr(lang, "Toggle Theater mode").to_string(), "T"),
                (tr(lang, "Toggle Miniplayer").to_string(), "I"),
                (tr(lang, "Toggle Captions").to_string(), "C"),
                ("0% .. 90%".to_string(), "0 .. 9"),
                (tr(lang, "Frame step").to_string(), ", / ."),
                (tr(lang, "Slower / Faster speed").to_string(), "< / >"),
                (format!("0:00 / {}", tr(lang, "Live")), "Home / End"),
                (
                    tr(lang, "Previous / Next track").to_string(),
                    "Shift + P / N",
                ),
                (
                    format!("{} / {}", tr(lang, "Back"), tr(lang, "Forward")),
                    "Alt + Left / Right",
                ),
                (tr(lang, "UI scale").to_string(), "Ctrl + +/-/0"),
                (tr(lang, "Search").to_string(), "/"),
                (tr(lang, "Keyboard shortcuts").to_string(), "?"),
                (tr(lang, "Close").to_string(), "Esc"),
            ];

            egui::Grid::new("yt_shortcuts_grid")
                .num_columns(2)
                .spacing(vec2(20.0, 8.0))
                .show(ui, |ui| {
                    for pair in rows.chunks(2) {
                        for (label, keys) in pair {
                            ui.allocate_ui(vec2(266.0, 24.0), |ui| {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(label)
                                            .size(12.5)
                                            .color(palette.text_secondary),
                                    );
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        egui::Frame::new()
                                            .fill(palette.bg_card)
                                            .stroke(Stroke::new(1.0, palette.border))
                                            .corner_radius(CornerRadius::same(6))
                                            .inner_margin(Margin::symmetric(7, 2))
                                            .show(ui, |ui| {
                                                ui.label(
                                                    RichText::new(*keys)
                                                        .size(11.5)
                                                        .strong()
                                                        .color(palette.text_primary),
                                                );
                                            });
                                    });
                                });
                            });
                        }
                        ui.end_row();
                    }
                });
        });

    if close_clicked || resp.should_close() {
        ctrl.show_shortcuts = false;
    }
}

// ---------------------------------------------------------------------------
// Stage gestures & overlays
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn handle_stage_gestures(
    ctrl: &mut PlayerController,
    ui: &mut Ui,
    hit_rect: Rect,
    stage_rect: Rect,
    is_shorts: bool,
    is_live: bool,
    cur: f64,
    dur: f64,
    settings: &Settings,
    queue: &mut QueueState,
    lang: &str,
) {
    let resp = ui.interact(
        hit_rect,
        ui.scope_id().with(("yt_stage_surface", is_shorts)),
        Sense::click_and_drag(),
    );

    if resp.drag_started_by(PointerButton::Primary)
        && !is_live
        && dur > 0.0
        && let Some(pos) = resp.interact_pointer_pos()
    {
        ctrl.stage_swipe = Some(StageSwipeState {
            start_pos: pos,
            start_time: cur,
            current_delta: 0.0,
            active: false,
        });
    }

    if resp.dragged_by(PointerButton::Primary)
        && let Some(pos) = resp.interact_pointer_pos()
        && let Some(swipe) = ctrl.stage_swipe.as_mut()
    {
        let dx = pos.x - swipe.start_pos.x;
        let dy = pos.y - swipe.start_pos.y;
        if !swipe.active && dx.abs() > 14.0 && dx.abs() > dy.abs() * 1.25 {
            swipe.active = true;
            ctrl.pending_single_click = None;
        }
        if swipe.active {
            let span = dur.clamp(30.0, 240.0);
            let raw_delta = f64::from(dx / stage_rect.width().max(240.0)) * span;
            let clamped_target = (swipe.start_time + raw_delta).clamp(0.0, dur);
            swipe.current_delta = clamped_target - swipe.start_time;
            ctrl.controls_last_active = Instant::now();
            ctrl.controls_visible = true;
        }
    }

    if resp.drag_stopped()
        && let Some(swipe) = ctrl.stage_swipe.take()
        && swipe.active
    {
        let target = (swipe.start_time + swipe.current_delta).clamp(0.0, dur.max(0.0));
        ctrl.seek_to(target, queue);
        ctrl.last_stage_swipe_at = Some(Instant::now());
        ctrl.pending_single_click = None;
    }

    if resp.double_clicked_by(PointerButton::Primary) {
        ctrl.pending_single_click = None;
        ctrl.controls_last_active = Instant::now();
        ctrl.controls_visible = true;
        if is_shorts {
            ctrl.shorts_double_clicked = true;
            ctrl.set_osd(tr(lang, "Like"));
        } else if let Some(pos) = resp.interact_pointer_pos() {
            let rel_x = (pos.x - stage_rect.min.x) / stage_rect.width().max(1.0);
            if rel_x < 0.33 {
                ctrl.seek_relative(-10.0, queue);
                ctrl.set_osd("-10s");
            } else if rel_x > 0.67 {
                ctrl.seek_relative(10.0, queue);
                ctrl.set_osd("+10s");
            } else {
                ctrl.toggle_fullscreen(ui.ctx(), settings, queue);
            }
        }
        return;
    }

    if resp.clicked_by(PointerButton::Primary) {
        let recent_swipe = ctrl
            .last_stage_swipe_at
            .is_some_and(|t| t.elapsed() < Duration::from_millis(220));
        if recent_swipe {
            return;
        }
        ctrl.controls_last_active = Instant::now();
        ctrl.controls_visible = true;
        if ctrl.show_settings {
            if !egui::Popup::is_any_open(ui.ctx()) {
                ctrl.show_settings = false;
            }
        } else {
            ctrl.pending_single_click = Some(Instant::now());
            ui.ctx().request_repaint_after(Duration::from_millis(190));
        }
    }
}

fn paint_cover_image(
    painter: &egui::Painter,
    ctx: &egui::Context,
    images: &ImageCache,
    url: &str,
    rect: Rect,
    rounding: CornerRadius,
    tint: Color32,
) {
    let max_w = (rect.width() * ctx.pixels_per_point()).round().clamp(320.0, 1280.0) as u32;
    if let Some(tex) = images.get_or_load(ctx, url, max_w) {
        painter.add(RectShape::filled(rect, rounding, tint).with_texture(tex, full_uv()));
    }
}

fn paint_audio_only_pill(painter: &egui::Painter, rect: Rect, lang: &str) {
    let label = tr(lang, "Audio only mode");
    let galley = painter.layout_no_wrap(label.to_string(), FontId::proportional(14.0), Color32::WHITE);
    let icon_sz = 18.0;
    let pad = vec2(16.0, 10.0);
    let size = vec2(pad.x * 2.0 + icon_sz + 8.0 + galley.size().x, galley.size().y.max(icon_sz) + pad.y * 2.0);
    let pill = Rect::from_center_size(rect.center(), size);
    painter.rect(
        pill,
        CornerRadius::same(22),
        Color32::from_black_alpha(190),
        Stroke::new(1.0, Color32::from_white_alpha(38)),
        StrokeKind::Inside,
    );
    let icon_rect = Rect::from_center_size(
        pos2(pill.min.x + pad.x + icon_sz * 0.5, pill.center().y),
        Vec2::splat(icon_sz),
    );
    draw_icon(painter, icon_rect, Icon::VolumeHigh, Color32::WHITE);
    painter.galley(
        pos2(icon_rect.max.x + 8.0, pill.center().y - galley.size().y * 0.5),
        galley,
        Color32::WHITE,
    );
}

fn paint_center_pill(painter: &egui::Painter, center: Pos2, text: &str) {
    let galley = painter.layout_no_wrap(text.to_string(), FontId::proportional(14.0), Color32::WHITE);
    let pad = vec2(14.0, 7.0);
    let pill = Rect::from_center_size(center, galley.size() + pad * 2.0);
    painter.rect_filled(pill, CornerRadius::same(16), Color32::from_black_alpha(190));
    painter.galley(pill.min + pad, galley, Color32::WHITE);
}

fn paint_spinner_overlay(ui: &mut Ui, rect: Rect, label: &str) {
    let box_rect = Rect::from_center_size(rect.center(), vec2(190.0, 76.0));
    ui.scope_builder(UiBuilder::new().id_salt("yt_stage_spinner").max_rect(box_rect), |ui| {
        ui.centered_and_justified(|ui| {
            egui::Frame::new()
                .fill(Color32::from_black_alpha(185))
                .corner_radius(CornerRadius::same(14))
                .inner_margin(Margin::symmetric(18, 12))
                .show(ui, |ui| {
                    ui.vertical_centered(|ui| {
                        ui.spinner();
                        ui.add_space(6.0);
                        ui.label(RichText::new(label).size(12.5).color(Color32::WHITE));
                    });
                });
        });
    });
}

fn paint_engine_error_overlay(
    ui: &mut Ui,
    rect: Rect,
    lang: &str,
    err: &str,
    palette: Palette,
) {
    let box_rect = Rect::from_center_size(
        rect.center(),
        vec2((rect.width() - 40.0).clamp(240.0, 460.0), 140.0),
    );
    ui.scope_builder(UiBuilder::new().id_salt("yt_engine_err").max_rect(box_rect), |ui| {
        ui.centered_and_justified(|ui| {
            egui::Frame::new()
                .fill(Color32::from_black_alpha(220))
                .stroke(Stroke::new(1.0, palette.danger.gamma_multiply(0.55)))
                .corner_radius(CornerRadius::same(14))
                .inner_margin(Margin::same(18))
                .show(ui, |ui| {
                    ui.vertical_centered(|ui| {
                        ui.label(
                            RichText::new(tr(lang, "Playback engine failed to start"))
                                .size(14.5)
                                .strong()
                                .color(Color32::WHITE),
                        );
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(err)
                                .size(12.0)
                                .color(Color32::from_white_alpha(200)),
                        );
                    });
                });
        });
    });
}

#[allow(clippy::too_many_arguments)]
fn paint_playback_error_overlay(
    ctrl: &mut PlayerController,
    ui: &mut Ui,
    rect: Rect,
    err: &str,
    is_shorts: bool,
    svc: &AppServices,
    settings: &Settings,
    nav: &mut NavState,
    auth: &mut AuthState,
    queue: &mut QueueState,
    palette: Palette,
) {
    let lang = &settings.ui_language;
    let vid = queue.active_video_id().unwrap_or_default();
    let terminal_unavail = is_terminal_unavailable_error(err);
    let needs_signin = is_auth_required_error(err) && !auth.signed_in;
    let has_next = is_shorts
        || queue.has_next_candidate(settings.autoplay_next, settings.hide_shorts);
    let offline_fb = ctrl.find_offline_fallback(svc, &vid);

    let box_w = (rect.width() - 40.0).clamp(260.0, 480.0);
    let box_rect = Rect::from_center_size(rect.center(), vec2(box_w, 160.0));
    ui.scope_builder(UiBuilder::new().id_salt("yt_play_err").max_rect(box_rect), |ui| {
        ui.centered_and_justified(|ui| {
            egui::Frame::new()
                .fill(Color32::from_black_alpha(220))
                .stroke(Stroke::new(1.0, Color32::from_white_alpha(32)))
                .corner_radius(CornerRadius::same(14))
                .inner_margin(Margin::same(18))
                .show(ui, |ui| {
                    ui.vertical_centered(|ui| {
                        ui.label(
                            RichText::new(tr_str(lang, err))
                                .size(14.0)
                                .strong()
                                .color(Color32::WHITE),
                        );
                        ui.add_space(12.0);
                        ui.horizontal_wrapped(|ui| {
                            if needs_signin
                                && primary_button(ui, tr(lang, "Sign in"), palette).clicked()
                            {
                                auth.open_add_account();
                            }
                            if !terminal_unavail {
                                let retry_resp = if needs_signin {
                                    secondary_button(ui, tr(lang, "Retry"), palette)
                                } else {
                                    primary_button(ui, tr(lang, "Retry"), palette)
                                };
                                if retry_resp.clicked() {
                                    if !vid.is_empty() {
                                        svc.yt.invalidate_stream(&vid);
                                    }
                                    let resume_t = ctrl.current_time();
                                    if !ctrl.is_live(queue) && resume_t > 5.0 {
                                        queue.initial_seek = Some(resume_t);
                                    }
                                    queue.reload_current();
                                }
                            }
                            if let Some((ov, opath, ohls, osub, oentries)) = offline_fb.clone()
                                && secondary_button(ui, tr(lang, "Play Offline"), palette).clicked()
                            {
                                let idx = oentries
                                    .iter()
                                    .position(|(v, _)| v.id == ov.id)
                                    .unwrap_or(0);
                                if !oentries.is_empty() {
                                    queue.set_offline_queue(oentries, idx);
                                }
                                queue.open_offline(ov, opath, ohls, osub);
                            }
                            if terminal_unavail
                                && has_next
                                && primary_button(ui, tr(lang, "Next"), palette).clicked()
                            {
                                if is_shorts {
                                    ctrl.shorts_nav_delta += 1;
                                } else {
                                    ctrl.play_next_track(settings, nav, queue);
                                }
                            }
                        });
                    });
                });
        });
    });
}

#[allow(clippy::too_many_arguments)]
fn paint_upnext_overlay(
    ctrl: &mut PlayerController,
    ui: &mut Ui,
    rect: Rect,
    settings: &Settings,
    nav: &mut NavState,
    queue: &mut QueueState,
    images: &ImageCache,
    palette: Palette,
) {
    let Some(cd) = ctrl.upnext_countdown.clone() else {
        return;
    };
    let lang = &settings.ui_language;
    let rem = u64::from(cd.total_secs).saturating_sub(cd.started_at.elapsed().as_secs());
    let thumb_url = if cd.video.thumbnail.is_empty() {
        default_thumb(&cd.video.id)
    } else {
        cd.video.thumbnail.clone()
    };

    let card_w = (rect.width() - 48.0).clamp(260.0, 340.0);
    let card_rect = Rect::from_center_size(rect.center(), vec2(card_w, 232.0));
    let mut play_now = false;
    let mut cancel = false;

    ui.scope_builder(UiBuilder::new().id_salt("yt_upnext_card").max_rect(card_rect), |ui| {
        ui.centered_and_justified(|ui| {
            egui::Frame::new()
                .fill(Color32::from_rgba_unmultiplied(16, 16, 22, 232))
                .stroke(Stroke::new(1.0, Color32::from_white_alpha(38)))
                .corner_radius(CornerRadius::same(14))
                .inner_margin(Margin::same(16))
                .show(ui, |ui| {
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new(format!(
                                "{} · {} {}s",
                                tr(lang, "Up Next"),
                                tr(lang, "Playing next in"),
                                rem
                            ))
                            .size(12.0)
                            .color(Color32::from_white_alpha(200)),
                        );
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            let (t_rect, _) =
                                ui.allocate_exact_size(vec2(112.0, 63.0), Sense::hover());
                            ui.painter().rect_filled(
                                t_rect,
                                CornerRadius::same(6),
                                Color32::from_gray(32),
                            );
                            paint_cover_image(
                                ui.painter(),
                                ui.ctx(),
                                images,
                                &thumb_url,
                                t_rect,
                                CornerRadius::same(6),
                                Color32::WHITE,
                            );
                            ui.add_space(8.0);
                            ui.vertical(|ui| {
                                ui.label(
                                    RichText::new(truncate_text(&cd.video.title, 54))
                                        .size(13.0)
                                        .strong()
                                        .color(Color32::WHITE),
                                );
                                if !cd.video.channel_name.is_empty() {
                                    ui.label(
                                        RichText::new(&cd.video.channel_name)
                                            .size(11.5)
                                            .color(Color32::from_white_alpha(185)),
                                    );
                                }
                            });
                        });
                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            if secondary_button(ui, tr(lang, "Cancel"), palette).clicked() {
                                cancel = true;
                            }
                            ui.add_space(6.0);
                            if primary_button(ui, tr(lang, "Play now"), palette).clicked() {
                                play_now = true;
                            }
                        });
                    });
                });
        });
    });

    if cancel {
        ctrl.cancel_upnext();
    } else if play_now {
        ctrl.advance_upnext(settings, nav, queue);
    }
}

fn paint_stats_overlay(
    ctrl: &mut PlayerController,
    ui: &mut Ui,
    rect: Rect,
    queue: &QueueState,
    lang: &str,
) {
    let snap = ctrl.snapshot().clone();
    let vid = queue.active_video_id().unwrap_or_default();
    let (stream_str, fallback_res, fallback_codecs) = ctrl
        .playback_stats
        .as_ref()
        .map(|s| {
            (
                format!("{} · {}", s.mode_label, s.source_label),
                s.resolution_label.clone(),
                s.codecs_label.clone(),
            )
        })
        .unwrap_or_else(|| ("-".into(), "-".into(), "-".into()));

    let res_str = if snap.video_w > 0 && snap.video_h > 0 {
        format!("{}x{}", snap.video_w, snap.video_h)
    } else {
        fallback_res
    };

    let codec_str = match (
        !snap.video_codec.is_empty(),
        !snap.audio_codec.is_empty(),
    ) {
        (true, true) => format!("{} / {}", snap.video_codec, snap.audio_codec),
        (true, false) => snap.video_codec.clone(),
        (false, true) => snap.audio_codec.clone(),
        (false, false) => fallback_codecs,
    };

    let spd = if ctrl.is_live(queue) {
        1.0
    } else {
        ctrl.selected_speed()
    };
    let vol = if ctrl.muted() { 0.0 } else { ctrl.volume() };

    let stats_rect = Rect::from_min_size(
        rect.min + vec2(12.0, 12.0),
        vec2((rect.width() - 24.0).min(360.0), 170.0),
    );
    let mut close = false;

    ui.scope_builder(UiBuilder::new().id_salt("yt_stats_box").max_rect(stats_rect), |ui| {
        egui::Frame::new()
            .fill(Color32::from_rgba_unmultiplied(12, 12, 16, 215))
            .stroke(Stroke::new(1.0, Color32::from_white_alpha(34)))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::same(10))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(tr(lang, "Stats for nerds"))
                            .size(12.5)
                            .strong()
                            .color(Color32::WHITE),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if icon_button(ui, Icon::Close, 13.0, Color32::WHITE, tr(lang, "Close"))
                            .clicked()
                        {
                            close = true;
                        }
                    });
                });
                ui.add_space(4.0);
                let lines = [
                    format!("{}: {vid}", tr(lang, "Video ID")),
                    format!("{}: {stream_str}", tr(lang, "Stream")),
                    format!("{}: {res_str}", tr(lang, "Resolution")),
                    format!("{}: {codec_str}", tr(lang, "Codecs")),
                    format!(
                        "{}: {spd}x · {}: {vol:.0}%",
                        tr(lang, "Speed"),
                        tr(lang, "Volume")
                    ),
                    format!(
                        "{}: {:.1}s",
                        tr(lang, "Buffer Health"),
                        snap.cache_duration.max(0.0)
                    ),
                ];
                for line in lines {
                    ui.label(
                        RichText::new(line)
                            .monospace()
                            .size(11.0)
                            .color(Color32::from_white_alpha(230)),
                    );
                }
            });
    });

    if close {
        ctrl.show_stats = false;
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_sb_toast(
    ctrl: &mut PlayerController,
    ui: &mut Ui,
    rect: Rect,
    bottom_y: f32,
    svc: &AppServices,
    settings: &mut Settings,
    queue: &QueueState,
    palette: Palette,
) {
    let Some(toast) = ctrl.sb_toast.clone() else {
        return;
    };
    let lang = settings.ui_language.clone();
    let toast_rect = Rect::from_min_max(
        pos2(rect.min.x + 14.0, (bottom_y - 42.0).max(rect.min.y + 8.0)),
        pos2((rect.min.x + 420.0).min(rect.max.x - 14.0), bottom_y),
    );

    let mut do_unskip = false;
    let mut do_vote: Option<bool> = None;
    let mut do_close = false;

    ui.scope_builder(UiBuilder::new().id_salt("yt_sb_toast").max_rect(toast_rect), |ui| {
        egui::Frame::new()
            .fill(Color32::from_rgba_unmultiplied(16, 18, 24, 228))
            .stroke(Stroke::new(1.0, Color32::from_white_alpha(38)))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::symmetric(10, 6))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    ui.label(
                        RichText::new(format!("{} {}", tr(&lang, "Skipped"), toast.category_name))
                            .size(12.0)
                            .strong()
                            .color(Color32::WHITE),
                    );
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new(tr(&lang, "Unskip"))
                                    .size(11.5)
                                    .color(palette.accent_blue),
                            )
                            .fill(Color32::from_white_alpha(18))
                            .corner_radius(CornerRadius::same(6)),
                        )
                        .on_hover_cursor(CursorIcon::PointingHand)
                        .clicked()
                    {
                        do_unskip = true;
                    }
                    if !toast.uuid.is_empty() {
                        if icon_button(
                            ui,
                            Icon::ThumbUp,
                            13.0,
                            Color32::WHITE,
                            tr(&lang, "Upvote"),
                        )
                        .clicked()
                        {
                            do_vote = Some(true);
                        }
                        if icon_button(
                            ui,
                            Icon::ThumbDown,
                            13.0,
                            Color32::WHITE,
                            tr(&lang, "Downvote"),
                        )
                        .clicked()
                        {
                            do_vote = Some(false);
                        }
                    }
                    if let Some(ref st) = toast.vote_status {
                        ui.label(
                            RichText::new(st)
                                .size(11.0)
                                .color(Color32::from_white_alpha(200)),
                        );
                    }
                    if icon_button(ui, Icon::Close, 13.0, Color32::WHITE, tr(&lang, "Close"))
                        .clicked()
                    {
                        do_close = true;
                    }
                });
            });
    });

    if do_unskip {
        ctrl.unskip_sb_toast(queue);
    } else if let Some(up) = do_vote {
        ctrl.vote_sb_segment(svc, settings, toast.uuid, up);
    } else if do_close {
        ctrl.sb_toast = None;
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_manual_sb_pill(
    ctrl: &mut PlayerController,
    ui: &mut Ui,
    rect: Rect,
    bottom_y: f32,
    svc: &AppServices,
    settings: &mut Settings,
    queue: &QueueState,
    palette: Palette,
) {
    let Some((uuid, label, target_secs)) = ctrl.manual_sb_target(settings, queue) else {
        return;
    };
    let lang = settings.ui_language.clone();
    let vote_msg = ctrl
        .sb_manual_vote_status
        .as_ref()
        .filter(|(u, _, _)| u == &uuid)
        .map(|(_, m, _)| m.clone());

    let pill_w = 270.0_f32.min(rect.width() - 28.0);
    let pill_rect = Rect::from_min_max(
        pos2(rect.max.x - pill_w - 14.0, (bottom_y - 40.0).max(rect.min.y + 8.0)),
        pos2(rect.max.x - 14.0, bottom_y),
    );

    let mut do_jump = false;
    let mut do_vote: Option<bool> = None;

    ui.scope_builder(
        UiBuilder::new()
            .id_salt("yt_sb_manual")
            .max_rect(pill_rect)
            .layout(Layout::right_to_left(Align::Center)),
        |ui| {
            egui::Frame::new()
                .fill(Color32::from_rgba_unmultiplied(16, 18, 24, 228))
                .stroke(Stroke::new(1.0, Color32::from_white_alpha(40)))
                .corner_radius(CornerRadius::same(18))
                .inner_margin(Margin::symmetric(10, 5))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 5.0;
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new(&label)
                                        .size(12.0)
                                        .strong()
                                        .color(Color32::WHITE),
                                )
                                .fill(palette.accent_red)
                                .corner_radius(CornerRadius::same(14)),
                            )
                            .on_hover_cursor(CursorIcon::PointingHand)
                            .clicked()
                        {
                            do_jump = true;
                        }
                        if !uuid.is_empty() {
                            if icon_button(
                                ui,
                                Icon::ThumbUp,
                                13.0,
                                Color32::WHITE,
                                tr(&lang, "Upvote"),
                            )
                            .clicked()
                            {
                                do_vote = Some(true);
                            }
                            if icon_button(
                                ui,
                                Icon::ThumbDown,
                                13.0,
                                Color32::WHITE,
                                tr(&lang, "Downvote"),
                            )
                            .clicked()
                            {
                                do_vote = Some(false);
                            }
                        }
                        if let Some(ref msg) = vote_msg {
                            ui.label(
                                RichText::new(msg)
                                    .size(11.0)
                                    .color(Color32::from_white_alpha(200)),
                            );
                        }
                    });
                });
        },
    );

    if do_jump {
        ctrl.seek_to(target_secs, queue);
    } else if let Some(up) = do_vote {
        ctrl.vote_sb_segment(svc, settings, uuid, up);
    }
}

// ---------------------------------------------------------------------------
// Bottom gradient control bar & high-precision seekbar
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn paint_control_bar(
    ctrl: &mut PlayerController,
    ui: &mut Ui,
    rect: Rect,
    bar_h: f32,
    is_shorts: bool,
    is_live: bool,
    svc: &AppServices,
    settings: &mut Settings,
    nav: &mut NavState,
    queue: &mut QueueState,
    images: &ImageCache,
    palette: Palette,
) {
    let lang = settings.ui_language.clone();
    let scrim_h = (bar_h + 36.0).min(rect.height());
    let scrim_rect = Rect::from_min_max(pos2(rect.min.x, rect.max.y - scrim_h), rect.max);

    let mut mesh = Mesh::default();
    let top_col = Color32::TRANSPARENT;
    let bot_col = Color32::from_black_alpha(222);
    mesh.colored_vertex(scrim_rect.left_top(), top_col);
    mesh.colored_vertex(scrim_rect.right_top(), top_col);
    mesh.colored_vertex(scrim_rect.right_bottom(), bot_col);
    mesh.colored_vertex(scrim_rect.left_bottom(), bot_col);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    ui.painter().with_clip_rect(rect).add(Shape::mesh(mesh));

    let pad_x = 14.0;
    let seek_h = 22.0;
    let transport_h = 40.0;
    let seek_rect = Rect::from_min_max(
        pos2(rect.min.x + pad_x, rect.max.y - transport_h - seek_h - 6.0),
        pos2(rect.max.x - pad_x, rect.max.y - transport_h - 6.0),
    );
    paint_seekbar(ctrl, ui, rect, seek_rect, is_live, svc, settings, queue, images, palette);

    let transport_rect = Rect::from_min_max(
        pos2(rect.min.x + pad_x, rect.max.y - transport_h - 4.0),
        pos2(rect.max.x - pad_x, rect.max.y - 4.0),
    );

    let dur = ctrl.duration(queue);
    let cur = ctrl
        .scrub_frac
        .filter(|_| dur > 0.0)
        .map(|f| f * dur)
        .unwrap_or_else(|| ctrl.current_time());
    let chapter_title = queue
        .active
        .as_ref()
        .and_then(|a| active_chapter_title(a.watch.as_deref(), cur))
        .map(str::to_string);

    let has_prev = is_shorts || queue.has_prev_track();
    let has_next =
        is_shorts || queue.has_next_candidate(settings.autoplay_next, settings.hide_shorts);
    let on_watch = matches!(nav.current(), Route::Watch { .. });
    let has_caps = !ctrl.captions.is_empty();
    let caps_on = ctrl.selected_caption().is_some();

    let mut do_prev = false;
    let mut do_play_pause = false;
    let mut do_next = false;
    let mut do_mute = false;
    let mut do_jump_live = false;
    let mut do_captions = false;
    let mut do_settings = false;
    let mut do_theater = false;
    let mut do_mini = false;
    let mut do_pip = false;
    let mut do_fullscreen = false;
    let mut new_vol: Option<(f64, bool)> = None;

    ui.scope_builder(
        UiBuilder::new()
            .id_salt(("yt_transport", is_shorts))
            .max_rect(transport_rect),
        |ui| {
            ui.horizontal_centered(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;

                // Left transport cluster.
                let prev_col = if has_prev {
                    Color32::WHITE
                } else {
                    Color32::from_white_alpha(95)
                };
                if icon_button(ui, Icon::SkipPrev, 17.0, prev_col, tr(&lang, "Previous"))
                    .clicked()
                    && has_prev
                {
                    do_prev = true;
                }

                let pp_icon = if ctrl.is_paused() {
                    Icon::Play
                } else {
                    Icon::Pause
                };
                let pp_tip = tr(&lang, if ctrl.is_paused() { "Play" } else { "Pause" });
                if icon_button(ui, pp_icon, 19.0, Color32::WHITE, pp_tip).clicked() {
                    do_play_pause = true;
                }

                let next_col = if has_next {
                    Color32::WHITE
                } else {
                    Color32::from_white_alpha(95)
                };
                if icon_button(ui, Icon::SkipNext, 17.0, next_col, tr(&lang, "Next")).clicked()
                    && has_next
                {
                    do_next = true;
                }

                let v_icon = volume_icon(ctrl.muted(), ctrl.volume());
                let m_tip = tr(&lang, if ctrl.muted() { "Unmute" } else { "Mute" });
                if icon_button(ui, v_icon, 17.0, Color32::WHITE, m_tip).clicked() {
                    do_mute = true;
                }

                if transport_rect.width() > 380.0 {
                    let mut v = if ctrl.muted() { 0.0 } else { ctrl.volume() };
                    ui.spacing_mut().slider_width = 68.0;
                    let s_resp = ui.add(
                        egui::Slider::new(&mut v, 0.0..=100.0)
                            .show_value(false)
                            .trailing_fill(true),
                    );
                    if s_resp.changed() || s_resp.drag_stopped() {
                        new_vol = Some((v, s_resp.drag_stopped() || s_resp.clicked()));
                    }
                }

                ui.add_space(6.0);

                // Time display / LIVE indicator + active chapter pill.
                if is_live {
                    let at_edge = dur <= 0.0 || (dur - cur) <= 15.0;
                    let lbl = if at_edge {
                        tr(&lang, "LIVE").to_string()
                    } else {
                        format!(
                            "-{} · {}",
                            format_time_secs((dur - cur).max(0.0)),
                            tr(&lang, "LIVE")
                        )
                    };
                    let dot_color = if at_edge {
                        palette.accent_red
                    } else {
                        Color32::from_white_alpha(150)
                    };
                    let (btn_rect, btn_resp) = ui.allocate_exact_size(
                        vec2(if at_edge { 56.0 } else { 108.0 }, 24.0),
                        Sense::click(),
                    );
                    if btn_resp.hovered() {
                        ui.painter().rect_filled(
                            btn_rect,
                            CornerRadius::same(12),
                            Color32::from_white_alpha(26),
                        );
                    }
                    ui.painter()
                        .circle_filled(pos2(btn_rect.min.x + 9.0, btn_rect.center().y), 4.0, dot_color);
                    ui.painter().text(
                        pos2(btn_rect.min.x + 18.0, btn_rect.center().y),
                        Align2::LEFT_CENTER,
                        lbl,
                        FontId::proportional(12.0),
                        Color32::WHITE,
                    );
                    if btn_resp
                        .on_hover_cursor(CursorIcon::PointingHand)
                        .on_hover_text(tr(&lang, if at_edge { "Live" } else { "Jump to latest" }))
                        .clicked()
                    {
                        do_jump_live = true;
                    }
                } else {
                    ui.label(
                        RichText::new(format!(
                            "{} / {}",
                            format_time_secs(cur),
                            format_time_secs(dur)
                        ))
                        .size(12.0)
                        .color(Color32::WHITE),
                    );
                }

                let right_reserve = if is_shorts { 108.0 } else { 216.0 };
                if let Some(ch) = chapter_title
                    && ui.available_width() > right_reserve + 72.0
                {
                    let max_chars = (((ui.available_width() - right_reserve) / 7.2) as usize).clamp(12, 48);
                    ui.label(
                        RichText::new(format!("· {}", truncate_text(&ch, max_chars)))
                            .size(12.0)
                            .color(Color32::from_white_alpha(210)),
                    );
                }

                // Right controls cluster.
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 3.0;

                    let fs_icon = if queue.is_fullscreen {
                        Icon::FullscreenExit
                    } else {
                        Icon::Fullscreen
                    };
                    if icon_toggle_button(
                        ui,
                        fs_icon,
                        17.0,
                        queue.is_fullscreen,
                        palette.accent_red,
                        Color32::WHITE,
                        tr(&lang, "Fullscreen (f)"),
                    )
                    .clicked()
                    {
                        do_fullscreen = true;
                    }

                    if !is_shorts {
                        let pip_tip = tr(
                            &lang,
                            if queue.pip_window {
                                "Exit floating PiP window"
                            } else {
                                "Floating PiP window"
                            },
                        );
                        if icon_toggle_button(
                            ui,
                            Icon::Pip,
                            17.0,
                            queue.pip_window,
                            palette.accent_red,
                            Color32::WHITE,
                            pip_tip,
                        )
                        .clicked()
                        {
                            do_pip = true;
                        }

                        if icon_button(
                            ui,
                            Icon::MiniPlayer,
                            17.0,
                            Color32::WHITE,
                            tr(&lang, "Miniplayer (i)"),
                        )
                        .clicked()
                        {
                            do_mini = true;
                        }

                        if on_watch
                            && !queue.is_fullscreen
                            && icon_toggle_button(
                                ui,
                                Icon::Theater,
                                17.0,
                                queue.theater,
                                palette.accent_red,
                                Color32::WHITE,
                                tr(&lang, "Theater mode (t)"),
                            )
                            .clicked()
                        {
                            do_theater = true;
                        }
                    }

                    if icon_toggle_button(
                        ui,
                        Icon::Settings,
                        17.0,
                        ctrl.show_settings,
                        palette.accent_red,
                        Color32::WHITE,
                        tr(&lang, "Settings"),
                    )
                    .clicked()
                    {
                        do_settings = true;
                    }

                    let cap_inactive = if has_caps {
                        Color32::WHITE
                    } else {
                        Color32::from_white_alpha(95)
                    };
                    if icon_toggle_button(
                        ui,
                        Icon::Captions,
                        17.0,
                        caps_on,
                        palette.accent_red,
                        cap_inactive,
                        tr(&lang, "Subtitles/closed captions (c)"),
                    )
                    .clicked()
                        && has_caps
                    {
                        do_captions = true;
                    }
                });
            });
        },
    );

    if do_prev {
        if is_shorts {
            ctrl.shorts_nav_delta -= 1;
        } else {
            ctrl.play_prev_track(nav, queue);
        }
    }
    if do_play_pause {
        ctrl.toggle_pause();
    }
    if do_next {
        if is_shorts {
            ctrl.shorts_nav_delta += 1;
        } else {
            ctrl.play_next_track(settings, nav, queue);
        }
    }
    if do_mute {
        ctrl.toggle_mute();
    }
    if let Some((vol, persist)) = new_vol {
        ctrl.set_volume(vol, svc, settings, persist);
    }
    if do_jump_live {
        ctrl.jump_to_live(queue);
    }
    if do_captions {
        ctrl.toggle_captions(svc, queue, settings);
    }
    if do_settings {
        ctrl.show_settings = !ctrl.show_settings;
    }
    if do_theater {
        queue.theater = !queue.theater;
        let theater = queue.theater;
        let updated = svc.apply_settings(|s| s.theater_mode = theater);
        *settings = updated;
    }
    if do_mini {
        ctrl.toggle_miniplayer(ui.ctx(), nav, queue);
    }
    if do_pip {
        ctrl.toggle_pip_window(ui.ctx(), settings, queue);
    }
    if do_fullscreen {
        ctrl.toggle_fullscreen(ui.ctx(), settings, queue);
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_seekbar(
    ctrl: &mut PlayerController,
    ui: &mut Ui,
    stage_rect: Rect,
    seek_rect: Rect,
    is_live: bool,
    svc: &AppServices,
    settings: &Settings,
    queue: &QueueState,
    images: &ImageCache,
    palette: Palette,
) {
    let dur = ctrl.duration(queue);
    let cur = ctrl.current_time();
    let resp = ui
        .interact(
            seek_rect,
            ui.scope_id().with("yt_seekbar"),
            Sense::click_and_drag(),
        )
        .on_hover_cursor(CursorIcon::PointingHand);

    let hovered = resp.hovered();
    let dragging = resp.dragged_by(PointerButton::Primary);
    let expanded = hovered || dragging || ctrl.scrub_frac.is_some();

    if (hovered || dragging) && dur > 0.0 {
        ctrl.ensure_storyboard_registered(&svc.proxy, queue);
    }

    if let Some(ptr) = ui.ctx().pointer_hover_pos()
        && (hovered || dragging)
    {
        let f = f64::from(((ptr.x - seek_rect.min.x) / seek_rect.width().max(1.0)).clamp(0.0, 1.0));
        ctrl.hover_frac = Some(f);
        if dragging {
            ctrl.scrub_frac = Some(f);
            ctrl.controls_last_active = Instant::now();
            ctrl.controls_visible = true;
        }
    } else if !dragging {
        ctrl.hover_frac = None;
    }

    if resp.drag_stopped() {
        if let Some(f) = ctrl.scrub_frac.take()
            && dur > 0.0
        {
            ctrl.seek_to(f * dur, queue);
        }
    } else if resp.clicked_by(PointerButton::Primary)
        && dur > 0.0
        && let Some(pos) = resp.interact_pointer_pos()
    {
        let f = f64::from(((pos.x - seek_rect.min.x) / seek_rect.width().max(1.0)).clamp(0.0, 1.0));
        ctrl.scrub_frac = None;
        ctrl.seek_to(f * dur, queue);
    }

    let track_h = if expanded { 6.0 } else { 4.0 };
    let track = Rect::from_min_max(
        pos2(seek_rect.min.x, seek_rect.center().y - track_h * 0.5),
        pos2(seek_rect.max.x, seek_rect.center().y + track_h * 0.5),
    );
    let painter = ui.painter();

    // YouTube heatmap curve painted directly above the seekbar track.
    if let Some(watch) = queue.active.as_ref().and_then(|a| a.watch.as_deref())
        && !watch.heatmap.is_empty()
        && !is_live
    {
        paint_heatmap(painter, track, &watch.heatmap, dur, expanded);
    }

    // Track base fill.
    let track_rad = CornerRadius::same((track_h * 0.5).round() as u8);
    painter.rect_filled(track, track_rad, Color32::from_white_alpha(64));

    // Buffered ahead fill.
    if dur > 0.0 {
        let buf_frac = ((cur + ctrl.snapshot().cache_duration) / dur).clamp(0.0, 1.0) as f32;
        if buf_frac > 0.001 {
            let buf_rect = Rect::from_min_max(
                track.min,
                pos2(track.min.x + track.width() * buf_frac, track.max.y),
            );
            painter.rect_filled(buf_rect, track_rad, Color32::from_white_alpha(104));
        }
    }

    let play_frac = if dur > 0.0 {
        ctrl.scrub_frac.unwrap_or((cur / dur).clamp(0.0, 1.0))
    } else if is_live {
        1.0
    } else {
        0.0
    };

    // Played progress fill.
    if play_frac > 0.001 {
        let play_rect = Rect::from_min_max(
            track.min,
            pos2(track.min.x + track.width() * play_frac as f32, track.max.y),
        );
        painter.rect_filled(play_rect, track_rad, palette.accent_red);
    }

    // SponsorBlock colored segment overlays.
    if settings.sponsorblock
        && dur > 0.0
        && let Some(active) = queue.active.as_ref()
    {
        for seg in active.segments.iter() {
            let act = settings
                .sb_actions
                .get(&seg.category)
                .map(String::as_str)
                .unwrap_or("show");
            if act == "off" || seg.action == "full" {
                continue;
            }
            let rgb = sponsor_category_color(&seg.category);
            let col = Color32::from_rgb(
                ((rgb >> 16) & 0xFF) as u8,
                ((rgb >> 8) & 0xFF) as u8,
                (rgb & 0xFF) as u8,
            );
            if seg.action == "poi" {
                let x = track.min.x + track.width() * (seg.start / dur).clamp(0.0, 1.0) as f32;
                painter.circle_filled(pos2(x, track.center().y), track_h * 0.65, col);
            } else if seg.end > seg.start {
                let x0 = track.min.x + track.width() * (seg.start / dur).clamp(0.0, 1.0) as f32;
                let x1 = track.min.x + track.width() * (seg.end / dur).clamp(0.0, 1.0) as f32;
                if x1 - x0 >= 1.5 {
                    let seg_rect = Rect::from_min_max(pos2(x0, track.min.y), pos2(x1, track.max.y));
                    painter.rect_filled(seg_rect, CornerRadius::ZERO, col);
                }
            }
        }
    }

    // Chapter tick separators.
    if dur > 0.0
        && let Some(watch) = queue.active.as_ref().and_then(|a| a.watch.as_deref())
    {
        for ch in &watch.chapters {
            if ch.start > 0.5 && ch.start < dur - 0.5 {
                let x = track.min.x + track.width() * (ch.start / dur).clamp(0.0, 1.0) as f32;
                painter.rect_filled(
                    Rect::from_min_max(pos2(x - 1.0, track.min.y), pos2(x + 1.0, track.max.y)),
                    CornerRadius::ZERO,
                    Color32::from_black_alpha(205),
                );
            }
        }
    }

    // Seek thumb knob.
    let thumb_x = track.min.x + track.width() * play_frac as f32;
    let thumb_r = if expanded { 6.5 } else { 4.2 };
    painter.circle_filled(pos2(thumb_x, track.center().y), thumb_r, palette.accent_red);

    // Hover / scrub storyboard + timestamp + chapter preview tooltip.
    if let Some(h_frac) = ctrl.scrub_frac.or(ctrl.hover_frac)
        && dur > 0.0
    {
        paint_seek_preview_tooltip(
            ctrl,
            ui.ctx(),
            stage_rect,
            track,
            h_frac,
            dur,
            queue,
            images,
        );
    }
}

fn paint_heatmap(
    painter: &egui::Painter,
    track: Rect,
    heatmap: &[(f64, f64, f32)],
    total_dur: f64,
    expanded: bool,
) {
    let inferred_end = heatmap
        .iter()
        .map(|(s, d, _)| (*s + *d).max(0.0))
        .fold(0.0_f64, f64::max);
    let total = if total_dur > 0.0 {
        total_dur
    } else {
        inferred_end
    };
    if total <= 0.0 {
        return;
    }
    let max_val = heatmap
        .iter()
        .map(|(_, _, v)| v.max(0.0))
        .fold(0.0_f32, f32::max);
    if max_val <= 0.0 {
        return;
    }

    let hm_h = if expanded { 26.0 } else { 18.0 };
    let base_y = track.min.y - 1.0;
    let fill = Color32::from_white_alpha(if expanded { 98 } else { 64 });

    let mut pts: Vec<(f32, f32)> = Vec::with_capacity(heatmap.len() + 2);
    pts.push((track.min.x, base_y));
    for &(start, dur, val) in heatmap {
        let frac = ((start + dur * 0.5) / total).clamp(0.0, 1.0) as f32;
        let norm = (val.max(0.0) / max_val).clamp(0.0, 1.0);
        let x = track.min.x + track.width() * frac;
        let y = base_y - norm * hm_h;
        pts.push((x, y));
    }
    pts.push((track.max.x, base_y));

    if pts.len() < 2 {
        return;
    }

    let mut mesh = Mesh::default();
    for (i, &(x, y)) in pts.iter().enumerate() {
        mesh.colored_vertex(pos2(x, base_y), fill);
        mesh.colored_vertex(pos2(x, y), fill);
        if i > 0 {
            let prev = ((i - 1) * 2) as u32;
            let cur = (i * 2) as u32;
            mesh.add_triangle(prev, prev + 1, cur + 1);
            mesh.add_triangle(prev, cur + 1, cur);
        }
    }
    painter.add(Shape::mesh(mesh));
}

#[allow(clippy::too_many_arguments)]
fn paint_seek_preview_tooltip(
    ctrl: &PlayerController,
    ctx: &egui::Context,
    stage_rect: Rect,
    track: Rect,
    frac: f64,
    dur: f64,
    queue: &QueueState,
    images: &ImageCache,
) {
    let hover_secs = (frac * dur).clamp(0.0, dur);
    let ts_text = format_time_secs(hover_secs);
    let ch_text = queue
        .active
        .as_ref()
        .and_then(|a| active_chapter_title(a.watch.as_deref(), hover_secs))
        .map(str::to_string);

    let sb_frame = queue
        .active
        .as_ref()
        .and_then(|a| a.stream.as_deref())
        .and_then(|s| s.storyboard.as_ref())
        .and_then(|sb| {
            if ctrl.storyboard_sheets.is_empty() || sb.cols == 0 || sb.rows == 0 {
                return None;
            }
            let (raw_url, col, row) = sb.frame_at(hover_secs, dur)?;
            let sheet_idx = (0..ctrl.storyboard_sheets.len())
                .find(|idx| sb.url_template.replace("$M", &idx.to_string()) == raw_url)
                .unwrap_or(0);
            let proxy_url = ctrl.storyboard_sheets.get(sheet_idx)?.clone();
            let (disp_w, disp_h) = if sb.width > 0 && sb.height > 0 {
                let target_w = 160.0_f32;
                let h = (sb.height as f32 * target_w / sb.width as f32).clamp(48.0, 120.0);
                (target_w, h)
            } else {
                (160.0, 90.0)
            };
            let u0 = col as f32 / sb.cols as f32;
            let v0 = row as f32 / sb.rows as f32;
            let u1 = (col + 1) as f32 / sb.cols as f32;
            let v1 = (row + 1) as f32 / sb.rows as f32;
            let uv = Rect::from_min_max(pos2(u0, v0), pos2(u1, v1));
            Some((proxy_url, disp_w, disp_h, uv))
        });

    let label = match &ch_text {
        Some(ch) => format!("{ts_text} · {}", truncate_text(ch, 34)),
        None => ts_text,
    };

    let fg = ctx.layer_painter(egui::LayerId::new(
        Order::Tooltip,
        egui::Id::unique("yt_seek_preview"),
    ));
    let galley = fg.layout_no_wrap(label, FontId::proportional(11.5), Color32::WHITE);

    let (img_w, img_h) = sb_frame
        .as_ref()
        .map(|(_, w, h, _)| (*w, *h))
        .unwrap_or((0.0, 0.0));
    let pad = 6.0;
    let card_w = img_w.max(galley.size().x + 12.0) + pad * 2.0;
    let card_h = if img_h > 0.0 {
        img_h + galley.size().y + pad * 2.0 + 6.0
    } else {
        galley.size().y + pad * 2.0
    };

    let raw_cx = track.min.x + track.width() * frac as f32;
    let min_cx = stage_rect.min.x + card_w * 0.5 + 8.0;
    let max_cx = stage_rect.max.x - card_w * 0.5 - 8.0;
    let cx = if min_cx <= max_cx {
        raw_cx.clamp(min_cx, max_cx)
    } else {
        stage_rect.center().x
    };
    let bottom_y = track.min.y - 12.0;
    let card_rect = Rect::from_min_max(
        pos2(cx - card_w * 0.5, bottom_y - card_h),
        pos2(cx + card_w * 0.5, bottom_y),
    );

    fg.rect(
        card_rect,
        CornerRadius::same(8),
        Color32::from_rgba_unmultiplied(14, 14, 18, 236),
        Stroke::new(1.0, Color32::from_white_alpha(45)),
        StrokeKind::Inside,
    );

    if let Some((proxy_url, w, h, uv)) = sb_frame {
        let img_rect = Rect::from_min_size(
            pos2(card_rect.center().x - w * 0.5, card_rect.min.y + pad),
            vec2(w, h),
        );
        fg.rect_filled(img_rect, CornerRadius::same(4), Color32::from_gray(28));
        if let Some(tex) = images.get_or_load(ctx, &proxy_url, 640) {
            fg.add(RectShape::filled(img_rect, CornerRadius::same(4), Color32::WHITE).with_texture(tex, uv));
        }
        fg.galley(
            pos2(
                card_rect.center().x - galley.size().x * 0.5,
                img_rect.max.y + 5.0,
            ),
            galley,
            Color32::WHITE,
        );
    } else {
        fg.galley(
            pos2(
                card_rect.center().x - galley.size().x * 0.5,
                card_rect.center().y - galley.size().y * 0.5,
            ),
            galley,
            Color32::WHITE,
        );
    }
}

// ---------------------------------------------------------------------------
// Settings popover
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn paint_settings_popover(
    ctrl: &mut PlayerController,
    ctx: &egui::Context,
    stage_rect: Rect,
    bar_h: f32,
    is_live: bool,
    svc: &AppServices,
    settings: &mut Settings,
    queue: &mut QueueState,
    palette: Palette,
) {
    let lang = settings.ui_language.clone();
    let pop_w = 308.0;
    let screen = ctx.content_rect();
    let min_rx = screen.min.x + pop_w + 8.0;
    let max_rx = (screen.max.x - 8.0).max(min_rx);
    let anchor_right_x = (stage_rect.max.x - 14.0).clamp(min_rx, max_rx);
    let min_by = screen.min.y + 120.0;
    let max_by = (screen.max.y - 8.0).max(min_by);
    let anchor_bottom_y = (stage_rect.max.y - bar_h - 8.0).clamp(min_by, max_by);

    let frame = egui::Frame::new()
        .fill(Color32::from_rgba_unmultiplied(20, 20, 26, 246))
        .stroke(Stroke::new(1.0, Color32::from_white_alpha(38)))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(12))
        .shadow(Shadow {
            offset: [0, 8],
            blur: 24,
            spread: 0,
            color: Color32::from_black_alpha(140),
        });

    let mut set_quality_to: Option<u32> = None;
    let mut set_audio_to: Option<Option<String>> = None;
    let mut set_speed_to: Option<f64> = None;
    let mut set_caption_to: Option<Option<usize>> = None;
    let mut set_tlang_to: Option<Option<String>> = None;
    let mut set_audio_only_to: Option<bool> = None;
    let mut set_sleep_to: Option<SleepTimerPreset> = None;
    let mut do_sb_submit = false;

    egui::Area::new(egui::Id::unique("yt_player_settings_popover"))
        .pivot(Align2::RIGHT_BOTTOM)
        .fixed_pos(pos2(anchor_right_x, anchor_bottom_y))
        .movable(false)
        .order(Order::Middle)
        .show(ctx, |ui| {
            frame.show(ui, |ui| {
                ui.set_width(pop_w - 24.0);
                ui.spacing_mut().item_spacing.y = 7.0;

                // Header.
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(tr(&lang, "Settings"))
                            .size(13.5)
                            .strong()
                            .color(Color32::WHITE),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if icon_button(ui, Icon::Close, 14.0, Color32::WHITE, tr(&lang, "Close"))
                            .clicked()
                        {
                            ctrl.show_settings = false;
                        }
                    });
                });
                ui.separator();

                // Quality selector (online only).
                if !ctrl.offline_mode {
                    let cur_q = ctrl.selected_quality();
                    let cur_q_label = if cur_q == 0 {
                        tr(&lang, "Auto").to_string()
                    } else {
                        format!("{cur_q}p")
                    };
                    let q_opts = ctrl.quality_options().to_vec();
                    settings_row(ui, tr(&lang, "Quality"), |ui| {
                        egui::ComboBox::from_id_salt("player_quality_cb")
                            .width(136.0)
                            .selected_text(&cur_q_label)
                            .show_ui(ui, |ui| {
                                if ui.selectable_label(cur_q == 0, tr(&lang, "Auto")).clicked() {
                                    set_quality_to = Some(0);
                                }
                                for q in q_opts {
                                    if ui.selectable_label(cur_q == q, format!("{q}p")).clicked() {
                                        set_quality_to = Some(q);
                                    }
                                }
                            });
                    });
                }

                // Audio track selector.
                if !ctrl.offline_mode && !ctrl.audio_options().is_empty() {
                    let a_opts = ctrl.audio_options().to_vec();
                    let cur_a = ctrl.selected_audio().map(str::to_string);
                    let cur_a_label = cur_a
                        .clone()
                        .unwrap_or_else(|| tr(&lang, "Auto").to_string());
                    settings_row(ui, tr(&lang, "Audio track"), |ui| {
                        egui::ComboBox::from_id_salt("player_audio_cb")
                            .width(136.0)
                            .selected_text(&cur_a_label)
                            .show_ui(ui, |ui| {
                                if ui.selectable_label(cur_a.is_none(), tr(&lang, "Auto")).clicked()
                                {
                                    set_audio_to = Some(None);
                                }
                                for a in a_opts {
                                    let selected = cur_a.as_deref() == Some(a.as_str());
                                    if ui.selectable_label(selected, &a).clicked() {
                                        set_audio_to = Some(Some(a));
                                    }
                                }
                            });
                    });
                }

                // Speed selector.
                let cur_spd = if is_live { 1.0 } else { ctrl.selected_speed() };
                let spd_label = if (cur_spd - 1.0).abs() < 0.005 {
                    tr(&lang, "Normal (1x)").to_string()
                } else {
                    format!("{cur_spd}x")
                };
                settings_row(ui, tr(&lang, "Speed"), |ui| {
                    ui.add_enabled_ui(!is_live, |ui| {
                        egui::ComboBox::from_id_salt("player_speed_cb")
                            .width(136.0)
                            .selected_text(&spd_label)
                            .show_ui(ui, |ui| {
                                for &spd in SPEED_OPTIONS {
                                    let sel = (cur_spd - spd).abs() < 0.005;
                                    let txt = if (spd - 1.0).abs() < 0.005 {
                                        tr(&lang, "Normal (1x)").to_string()
                                    } else {
                                        format!("{spd}x")
                                    };
                                    if ui.selectable_label(sel, txt).clicked() {
                                        set_speed_to = Some(spd);
                                    }
                                }
                            });
                    });
                });

                // Captions track selector.
                let cur_cap = ctrl.selected_caption();
                let cap_label = cur_cap
                    .and_then(|i| ctrl.captions.get(i))
                    .map(|c| c.name.clone())
                    .unwrap_or_else(|| tr(&lang, "Off").to_string());
                let caps_snapshot = ctrl.captions.clone();
                settings_row(ui, tr(&lang, "Captions"), |ui| {
                    egui::ComboBox::from_id_salt("player_captions_cb")
                        .width(136.0)
                        .selected_text(truncate_text(&cap_label, 18))
                        .show_ui(ui, |ui| {
                            if ui.selectable_label(cur_cap.is_none(), tr(&lang, "Off")).clicked() {
                                set_caption_to = Some(None);
                            }
                            for (idx, c) in caps_snapshot.iter().enumerate() {
                                let label = if c.auto {
                                    format!("{} (auto)", c.name)
                                } else {
                                    c.name.clone()
                                };
                                if ui.selectable_label(cur_cap == Some(idx), label).clicked() {
                                    set_caption_to = Some(Some(idx));
                                }
                            }
                        });
                });

                // Auto-translate selector (when selected caption is translatable).
                let can_translate = cur_cap
                    .and_then(|i| ctrl.captions.get(i))
                    .is_some_and(|c| c.is_translatable);
                if can_translate {
                    let cur_tl = ctrl.translate_lang().map(str::to_string);
                    let tl_label = cur_tl
                        .as_deref()
                        .and_then(|code| {
                            TRANSLATE_LANGS
                                .iter()
                                .find(|(c, _)| *c == code)
                                .map(|(_, name)| (*name).to_string())
                        })
                        .unwrap_or_else(|| tr(&lang, "Original").to_string());
                    settings_row(ui, tr(&lang, "Auto-translate"), |ui| {
                        egui::ComboBox::from_id_salt("player_tlang_cb")
                            .width(136.0)
                            .selected_text(&tl_label)
                            .show_ui(ui, |ui| {
                                if ui
                                    .selectable_label(cur_tl.is_none(), tr(&lang, "Original"))
                                    .clicked()
                                {
                                    set_tlang_to = Some(None);
                                }
                                for &(code, name) in TRANSLATE_LANGS {
                                    if ui
                                        .selectable_label(cur_tl.as_deref() == Some(code), name)
                                        .clicked()
                                    {
                                        set_tlang_to = Some(Some(code.to_string()));
                                    }
                                }
                            });
                    });
                }

                // Sleep timer selector.
                let sleep_left = ctrl.sleep_timer_end.map(|ts| ((ts - now_unix()).max(0) + 59) / 60);
                let sleep_title = match sleep_left {
                    Some(mins) => format!("{} ({mins}m)", tr(&lang, "Sleep timer")),
                    None => tr(&lang, "Sleep timer").to_string(),
                };
                let cur_sleep = ctrl.sleep_preset;
                let sleep_val_label = sleep_preset_label(cur_sleep, &lang);
                settings_row(ui, &sleep_title, |ui| {
                    egui::ComboBox::from_id_salt("player_sleep_cb")
                        .width(136.0)
                        .selected_text(sleep_val_label)
                        .show_ui(ui, |ui| {
                            for preset in [
                                SleepTimerPreset::Off,
                                SleepTimerPreset::Mins15,
                                SleepTimerPreset::Mins30,
                                SleepTimerPreset::Mins45,
                                SleepTimerPreset::Mins60,
                                SleepTimerPreset::EndOfVideo,
                            ] {
                                if ui
                                    .selectable_label(
                                        cur_sleep == preset,
                                        sleep_preset_label(preset, &lang),
                                    )
                                    .clicked()
                                {
                                    set_sleep_to = Some(preset);
                                }
                            }
                        });
                });

                ui.separator();

                // Toggle rows.
                if toggle_row(ui, tr(&lang, "Loop video"), queue.loop_playback, &lang, palette) {
                    queue.loop_playback = !queue.loop_playback;
                }
                if !ctrl.offline_mode
                    && toggle_row(
                        ui,
                        tr(&lang, "Audio only mode"),
                        queue.audio_only,
                        &lang,
                        palette,
                    )
                {
                    set_audio_only_to = Some(!queue.audio_only);
                }
                if toggle_row(
                    ui,
                    tr(&lang, "Stats for nerds"),
                    ctrl.show_stats,
                    &lang,
                    palette,
                ) {
                    ctrl.show_stats = !ctrl.show_stats;
                }

                // Inline Submit SponsorBlock segment panel.
                if !ctrl.offline_mode && queue.active.is_some() {
                    ui.separator();
                    if expand_row(
                        ui,
                        tr(&lang, "Submit SponsorBlock segment"),
                        ctrl.sb_submit_open,
                    ) {
                        ctrl.sb_submit_open = !ctrl.sb_submit_open;
                    }

                    if ctrl.sb_submit_open {
                        let cur_t = ctrl.current_time();
                        ui.horizontal(|ui| {
                            let start_lbl = match ctrl.sb_mark_start {
                                Some(s) => format!(
                                    "{} ({})",
                                    tr(&lang, "Mark Start"),
                                    format_duration(s.max(0.0) as u64)
                                ),
                                None => tr(&lang, "Mark Start").to_string(),
                            };
                            if secondary_button(ui, &start_lbl, palette).clicked() {
                                ctrl.sb_mark_start = Some(cur_t);
                                ctrl.sb_submit_msg = None;
                            }
                            let end_lbl = match ctrl.sb_mark_end {
                                Some(e) => format!(
                                    "{} ({})",
                                    tr(&lang, "Mark End"),
                                    format_duration(e.max(0.0) as u64)
                                ),
                                None => tr(&lang, "Mark End").to_string(),
                            };
                            if secondary_button(ui, &end_lbl, palette).clicked() {
                                ctrl.sb_mark_end = Some(cur_t);
                                ctrl.sb_submit_msg = None;
                            }
                        });

                        ui.horizontal(|ui| {
                            let cur_cat = ctrl.sb_submit_cat.clone();
                            egui::ComboBox::from_id_salt("player_sb_cat_cb")
                                .width(170.0)
                                .selected_text(sponsor_category_name(&cur_cat))
                                .show_ui(ui, |ui| {
                                    for &cat in SB_SUBMIT_CATS {
                                        if ui
                                            .selectable_label(
                                                cur_cat == cat,
                                                sponsor_category_name(cat),
                                            )
                                            .clicked()
                                        {
                                            ctrl.sb_submit_cat = cat.to_string();
                                        }
                                    }
                                });
                            let can_submit = !ctrl.sb_submitting
                                && ctrl.sb_mark_start.is_some()
                                && ctrl.sb_mark_end.is_some();
                            ui.add_enabled_ui(can_submit, |ui| {
                                if primary_button(ui, tr(&lang, "Submit"), palette).clicked() {
                                    do_sb_submit = true;
                                }
                            });
                        });

                        if let Some((is_err, ref msg)) = ctrl.sb_submit_msg {
                            ui.label(
                                RichText::new(msg).size(11.5).color(if is_err {
                                    palette.danger
                                } else {
                                    palette.success
                                }),
                            );
                        }
                    }
                }
            });
        });

    if let Some(q) = set_quality_to {
        ctrl.set_quality(q, svc, queue, settings);
    }
    if let Some(a) = set_audio_to {
        ctrl.set_audio_lang(a, svc, queue, settings);
    }
    if let Some(spd) = set_speed_to {
        ctrl.set_speed(spd, svc, settings, is_live);
    }
    if let Some(cap) = set_caption_to {
        ctrl.set_caption(cap, svc, queue, settings);
    }
    if let Some(tl) = set_tlang_to {
        ctrl.set_translate_lang(tl, svc, queue, settings);
    }
    if let Some(ao) = set_audio_only_to {
        ctrl.set_audio_only(ao, svc, queue, settings);
    }
    if let Some(preset) = set_sleep_to {
        ctrl.set_sleep_timer(preset);
    }
    if do_sb_submit {
        ctrl.submit_sb_segment(svc, settings, queue);
    }
}

fn settings_row(ui: &mut Ui, label: &str, right: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(label)
                .size(12.5)
                .color(Color32::from_white_alpha(230)),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), right);
    });
}

fn toggle_row(ui: &mut Ui, label: &str, value: bool, lang: &str, palette: Palette) -> bool {
    let row_w = ui.available_width().max(120.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(row_w, 28.0), Sense::click());
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    resp.widget_info(|| {
        egui::WidgetInfo::selected(egui::Role::CheckBox, ui.is_enabled(), value, label)
    });

    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        if resp.hovered() || resp.has_focus() {
            painter.rect_filled(
                rect,
                CornerRadius::same(6),
                Color32::from_white_alpha(20),
            );
        }

        painter.text(
            pos2(rect.min.x + 6.0, rect.center().y),
            Align2::LEFT_CENTER,
            label,
            FontId::proportional(12.5),
            Color32::from_white_alpha(235),
        );

        let switch_size = vec2(32.0, 18.0);
        let switch_rect = Rect::from_min_size(
            pos2(
                rect.max.x - 6.0 - switch_size.x,
                rect.center().y - switch_size.y * 0.5,
            ),
            switch_size,
        );
        let track_fill = if value {
            palette.accent_red
        } else {
            Color32::from_white_alpha(52)
        };
        painter.rect_filled(
            switch_rect,
            CornerRadius::same((switch_size.y * 0.5) as u8),
            track_fill,
        );
        let knob_r = switch_size.y * 0.5 - 2.5;
        let knob_x = if value {
            switch_rect.max.x - knob_r - 2.5
        } else {
            switch_rect.min.x + knob_r + 2.5
        };
        painter.circle_filled(pos2(knob_x, switch_rect.center().y), knob_r, Color32::WHITE);

        let txt = tr(lang, if value { "On" } else { "Off" });
        let col = if value {
            palette.accent_red
        } else {
            Color32::from_white_alpha(165)
        };
        painter.text(
            pos2(switch_rect.min.x - 8.0, rect.center().y),
            Align2::RIGHT_CENTER,
            txt,
            FontId::proportional(11.5),
            col,
        );
    }

    resp.clicked()
}

fn expand_row(ui: &mut Ui, label: &str, expanded: bool) -> bool {
    let row_w = ui.available_width().max(120.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(row_w, 28.0), Sense::click());
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), label));

    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        if resp.hovered() || resp.has_focus() {
            painter.rect_filled(
                rect,
                CornerRadius::same(6),
                Color32::from_white_alpha(20),
            );
        }

        painter.text(
            pos2(rect.min.x + 6.0, rect.center().y),
            Align2::LEFT_CENTER,
            label,
            FontId::proportional(12.5),
            Color32::WHITE,
        );
        painter.text(
            pos2(rect.max.x - 6.0, rect.center().y),
            Align2::RIGHT_CENTER,
            if expanded { "−" } else { "+" },
            FontId::proportional(14.0),
            Color32::from_white_alpha(215),
        );
    }

    resp.clicked()
}

fn sleep_preset_label(preset: SleepTimerPreset, lang: &str) -> &'static str {
    match preset {
        SleepTimerPreset::Off => tr(lang, "Off"),
        SleepTimerPreset::Mins15 => "15m",
        SleepTimerPreset::Mins30 => "30m",
        SleepTimerPreset::Mins45 => "45m",
        SleepTimerPreset::Mins60 => "60m",
        SleepTimerPreset::EndOfVideo => tr(lang, "End of video"),
    }
}

fn volume_icon(muted: bool, volume: f64) -> Icon {
    if muted || volume <= 0.5 {
        Icon::VolumeMute
    } else if volume < 50.0 {
        Icon::VolumeLow
    } else {
        Icon::VolumeHigh
    }
}

fn truncate_text(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars || max_chars <= 3 {
        s.to_string()
    } else {
        let head: String = s.chars().take(max_chars - 1).collect();
        format!("{head}…")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme;

    fn run_frame(ctx: &egui::Context, events: Vec<egui::Event>, mut f: impl FnMut(&egui::Context)) {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900.0, 640.0))),
            events,
            ..Default::default()
        };
        let out = ctx.run_pass(input, |c| f(c));
        out.drop_without_applying_deltas();
    }

    fn click_at(ctx: &egui::Context, pos: Pos2, mut f: impl FnMut(&egui::Context)) {
        run_frame(ctx, vec![egui::Event::PointerMoved(pos)], &mut f);
        run_frame(
            ctx,
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            &mut f,
        );
        run_frame(
            ctx,
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            &mut f,
        );
    }

    struct PopoverTestState {
        loop_on: bool,
        audio_only: bool,
        stats_on: bool,
        sb_open: bool,
        quality: u32,
        row_rects: [Rect; 4],
        combo_rect: Rect,
        opt_720_rect: Rect,
    }

    fn render_popover(ctx: &egui::Context, state: &mut PopoverTestState, pal: Palette) {
        egui::Area::new(egui::Id::unique("yt_player_settings_popover_test"))
            .pivot(Align2::RIGHT_BOTTOM)
            .fixed_pos(pos2(860.0, 560.0))
            .movable(false)
            .order(Order::Middle)
            .show(ctx, |ui| {
                ui.set_width(284.0);
                settings_row(ui, "Quality", |ui| {
                    let cb = egui::ComboBox::from_id_salt("test_quality_cb")
                        .width(136.0)
                        .selected_text(format!("{}p", state.quality))
                        .show_ui(ui, |ui| {
                            let r720 = ui.selectable_label(state.quality == 720, "720p");
                            state.opt_720_rect = r720.rect;
                            if r720.clicked() {
                                state.quality = 720;
                            }
                            if ui
                                .selectable_label(state.quality == 1080, "1080p")
                                .clicked()
                            {
                                state.quality = 1080;
                            }
                        });
                    state.combo_rect = cb.response.rect;
                });

                let before = ui.cursor().min;
                if toggle_row(ui, "Lặp lại video", state.loop_on, "vi", pal) {
                    state.loop_on = !state.loop_on;
                }
                state.row_rects[0] = Rect::from_min_size(before, vec2(284.0, 28.0));

                let before = ui.cursor().min;
                if toggle_row(ui, "Chỉ phát âm thanh", state.audio_only, "vi", pal) {
                    state.audio_only = !state.audio_only;
                }
                state.row_rects[1] = Rect::from_min_size(before, vec2(284.0, 28.0));

                let before = ui.cursor().min;
                if toggle_row(ui, "Thống kê chi tiết", state.stats_on, "vi", pal) {
                    state.stats_on = !state.stats_on;
                }
                state.row_rects[2] = Rect::from_min_size(before, vec2(284.0, 28.0));

                let before = ui.cursor().min;
                if expand_row(ui, "Gửi phân đoạn SponsorBlock", state.sb_open) {
                    state.sb_open = !state.sb_open;
                }
                state.row_rects[3] = Rect::from_min_size(before, vec2(284.0, 28.0));
            });
    }

    #[test]
    fn settings_popover_toggles_and_combobox_respond_across_full_row() {
        let ctx = egui::Context::default();
        let pal = theme::palette(false);

        let mut state = PopoverTestState {
            loop_on: false,
            audio_only: false,
            stats_on: false,
            sb_open: false,
            quality: 1080,
            row_rects: [Rect::NOTHING; 4],
            combo_rect: Rect::NOTHING,
            opt_720_rect: Rect::NOTHING,
        };

        // Two layout passes to settle Area sizing pass before interaction.
        run_frame(&ctx, vec![], |c| render_popover(c, &mut state, pal));
        run_frame(&ctx, vec![], |c| render_popover(c, &mut state, pal));

        // Click directly over left label text, right switch/status text, and center.
        let left_loop = pos2(state.row_rects[0].min.x + 24.0, state.row_rects[0].center().y);
        click_at(&ctx, left_loop, |c| render_popover(c, &mut state, pal));
        assert!(state.loop_on, "clicking left label of Loop video must enable it");

        let right_audio = pos2(state.row_rects[1].max.x - 16.0, state.row_rects[1].center().y);
        click_at(&ctx, right_audio, |c| render_popover(c, &mut state, pal));
        assert!(
            state.audio_only,
            "clicking right toggle of Audio only must enable it"
        );

        let left_stats = pos2(state.row_rects[2].min.x + 30.0, state.row_rects[2].center().y);
        click_at(&ctx, left_stats, |c| render_popover(c, &mut state, pal));
        assert!(
            state.stats_on,
            "clicking left label of Stats for nerds must enable it"
        );

        let right_sb = pos2(state.row_rects[3].max.x - 10.0, state.row_rects[3].center().y);
        click_at(&ctx, right_sb, |c| render_popover(c, &mut state, pal));
        assert!(
            state.sb_open,
            "clicking right + of SponsorBlock row must expand it"
        );

        // Open ComboBox inside Order::Middle popover and select 720p in Order::Foreground popup.
        let cb_center = state.combo_rect.center();
        click_at(&ctx, cb_center, |c| render_popover(c, &mut state, pal));
        run_frame(&ctx, vec![], |c| render_popover(c, &mut state, pal));
        assert!(
            state.opt_720_rect.is_positive(),
            "ComboBox popup must open above popover"
        );
        let opt_center = state.opt_720_rect.center();
        click_at(&ctx, opt_center, |c| render_popover(c, &mut state, pal));
        assert_eq!(state.quality, 720, "clicking ComboBox option must update quality");
    }
}
