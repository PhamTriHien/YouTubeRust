use crate::icons::{Icon, draw_icon, icon_button};
use crate::state::{AppEvent, Route};
use crate::theme::Palette;
use crate::ui::shared::{self, UiEnv};
use eframe::egui::{
    self, Align, Align2, Color32, ComboBox, CornerRadius, CursorIcon, FontId, Id, Layout, Margin,
    Order, Rect, RichText, ScrollArea, Sense, Stroke, StrokeKind, TextEdit, TextFormat, Vec2,
    load::SizedTexture, pos2, text::LayoutJob, vec2,
};
use std::any::Any;
use yt_core::{PlaylistPrivacy, VideoItem};

const DRAWER_WIDTH: f32 = 380.0;
const TOP_BAR_HEIGHT: f32 = 54.0;

enum QueueDrawerEvent {
    PlaylistSaved {
        title: String,
        count: usize,
        res: Result<String, String>,
    },
}

pub struct QueueDrawerState {
    show_save_form: bool,
    save_name: String,
    save_privacy: PlaylistPrivacy,
    saving: bool,
}

impl Default for QueueDrawerState {
    fn default() -> Self {
        Self::new()
    }
}

impl QueueDrawerState {
    pub fn new() -> Self {
        Self {
            show_save_form: false,
            save_name: String::new(),
            save_privacy: PlaylistPrivacy::Private,
            saving: false,
        }
    }

    pub fn handle_custom_event(&mut self, ev: &dyn Any, env: &mut UiEnv<'_>) -> bool {
        let Some(q_ev) = ev.downcast_ref::<QueueDrawerEvent>() else {
            return false;
        };
        match q_ev {
            QueueDrawerEvent::PlaylistSaved { title, count, res } => {
                self.saving = false;
                self.show_save_form = false;
                match res {
                    Ok(_) => {
                        crate::actions::refresh_cloud_playlists(env.svc);
                        env.nav.bump_playlists();
                        self.save_name.clear();
                        self.save_privacy = PlaylistPrivacy::Private;
                        env.toast(format!(
                            "{} ({count}) — \"{title}\"",
                            env.tr("Saved to YouTube")
                        ));
                    }
                    Err(err) => {
                        env.toast_err(format!("{}: {err}", env.tr("Failed to save playlist")));
                    }
                }
            }
        }
        true
    }

    pub fn show(&mut self, ctx: &egui::Context, env: &mut UiEnv<'_>) {
        if !env.queue.show_queue {
            return;
        }

        let palette = env.palette;
        let content = ctx.content_rect();
        let drawer_w = DRAWER_WIDTH.min((content.width() - 24.0).max(280.0));
        let top_y = (content.top() + TOP_BAR_HEIGHT).min(content.bottom() - 220.0);
        let drawer_h = (content.bottom() - top_y).max(220.0);
        let origin = pos2(content.right() - drawer_w, top_y);

        let q_len = env.queue.queue.len();
        let active_vid = env.queue.active_video_id();
        let shuffle = env.queue.shuffle;
        let repeat_mode = env.queue.repeat_mode;
        let use_shuffle_view = shuffle && env.queue.shuffle_order.len() == q_len && q_len > 0;
        let display_items: Vec<(usize, usize, VideoItem)> = if use_shuffle_view {
            env.queue
                .shuffle_order
                .iter()
                .enumerate()
                .filter_map(|(spos, &qidx)| {
                    env.queue
                        .queue
                        .get(qidx)
                        .cloned()
                        .map(|it| (spos, qidx, it))
                })
                .collect()
        } else {
            env.queue
                .queue
                .iter()
                .cloned()
                .enumerate()
                .map(|(i, it)| (i, i, it))
                .collect()
        };
        let disp_len = display_items.len();

        let mut close_drawer = false;
        let mut toggle_shuffle = false;
        let mut cycle_repeat = false;
        let mut clear_queue = false;
        let mut play_idx: Option<(usize, String)> = None;
        let mut enqueue_next_vid: Option<VideoItem> = None;
        let mut move_up: Option<(usize, usize)> = None;
        let mut move_down: Option<(usize, usize)> = None;
        let mut remove_q_idx: Option<usize> = None;
        let mut trigger_save_playlist = false;
        let mut open_auth_for_save = false;

        let repeat_label = match repeat_mode {
            1 => env.tr("Repeat All"),
            2 => env.tr("Repeat One"),
            _ => env.tr("Off"),
        };

        let footer_h = if self.show_save_form && env.auth.has_web {
            92.0
        } else {
            46.0
        };
        let header_h = 84.0;
        let list_h = (drawer_h - header_h - footer_h - 32.0).max(80.0);

        egui::Area::new(Id::unique("yt_queue_drawer"))
            .order(Order::Foreground)
            .movable(false)
            .fixed_pos(origin)
            .constrain(true)
            .show(ctx, |ui| {
                let shadow = ui.style().visuals.window_shadow;
                egui::Frame::new()
                    .fill(palette.bg_surface)
                    .stroke(Stroke::new(1.0, palette.border))
                    .corner_radius(CornerRadius {
                        nw: 12,
                        ne: 0,
                        sw: 12,
                        se: 0,
                    })
                    .inner_margin(Margin::same(12))
                    .shadow(shadow)
                    .show(ui, |ui| {
                        let inner_w = (drawer_w - 24.0).max(240.0);
                        ui.set_width(inner_w);
                        ui.set_min_height((drawer_h - 24.0).max(180.0));
                        ui.spacing_mut().item_spacing.y = 8.0;

                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!("{} ({q_len})", env.tr("Playback queue")))
                                    .size(15.0)
                                    .strong()
                                    .color(palette.text_primary),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if icon_button(
                                    ui,
                                    Icon::Close,
                                    16.0,
                                    palette.text_secondary,
                                    env.tr("Close"),
                                )
                                .clicked()
                                {
                                    close_drawer = true;
                                }
                            });
                        });

                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                            if shared::icon_text_button(
                                ui,
                                Icon::Shuffle,
                                env.tr("Shuffle"),
                                shuffle,
                                palette,
                            )
                            .clicked()
                            {
                                toggle_shuffle = true;
                            }

                            let repeat_icon = if repeat_mode == 2 {
                                Icon::RepeatOne
                            } else {
                                Icon::Repeat
                            };
                            if shared::icon_text_button(
                                ui,
                                repeat_icon,
                                repeat_label,
                                repeat_mode != 0,
                                palette,
                            )
                            .clicked()
                            {
                                cycle_repeat = true;
                            }

                            if ui
                                .add_enabled_ui(q_len > 0, |ui| {
                                    shared::icon_text_button(
                                        ui,
                                        Icon::Trash,
                                        env.tr("Clear Queue"),
                                        false,
                                        palette,
                                    )
                                    .clicked()
                                })
                                .inner
                            {
                                clear_queue = true;
                            }
                        });

                        ui.separator();

                        ScrollArea::vertical()
                            .id_salt("yt_queue_drawer_list")
                            .max_height(list_h)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                ui.set_width((inner_w - 6.0).max(220.0));
                                if display_items.is_empty() {
                                    shared::empty_state(
                                        ui,
                                        Icon::Queue,
                                        env.tr("Empty queue"),
                                        None,
                                        palette,
                                    );
                                    return;
                                }

                                ui.spacing_mut().item_spacing.y = 4.0;
                                for (disp_idx, q_idx, item) in &display_items {
                                    let is_current =
                                        active_vid.as_deref() == Some(item.id.as_str());
                                    let row_action = render_queue_row(
                                        ui, *disp_idx, disp_len, item, is_current, env, palette,
                                    );
                                    match row_action {
                                        QueueRowAction::None => {}
                                        QueueRowAction::Play => {
                                            play_idx = Some((*q_idx, item.id.clone()));
                                        }
                                        QueueRowAction::PlayNext => {
                                            enqueue_next_vid = Some(item.clone());
                                        }
                                        QueueRowAction::MoveUp => {
                                            move_up = Some((*disp_idx, *q_idx));
                                        }
                                        QueueRowAction::MoveDown => {
                                            move_down = Some((*disp_idx, *q_idx));
                                        }
                                        QueueRowAction::Remove => {
                                            remove_q_idx = Some(*q_idx);
                                        }
                                    }
                                }
                            });

                        ui.separator();

                        if self.show_save_form && env.auth.has_web {
                            let name_resp = ui.add(
                                TextEdit::singleline(&mut self.save_name)
                                    .desired_width(f32::INFINITY)
                                    .interactive(!self.saving)
                                    .hint_text(env.tr("New playlist name")),
                            );
                            if name_resp.lost_focus()
                                && ctx.input(|i| i.key_pressed(egui::Key::Enter))
                                && !self.saving
                                && q_len > 0
                            {
                                trigger_save_playlist = true;
                            }

                            ui.horizontal(|ui| {
                                ui.add_enabled_ui(!self.saving, |ui| {
                                    ComboBox::from_id_salt("queue_save_privacy")
                                        .width(120.0)
                                        .selected_text(privacy_label(self.save_privacy, env))
                                        .show_ui(ui, |ui| {
                                            ui.selectable_value(
                                                &mut self.save_privacy,
                                                PlaylistPrivacy::Private,
                                                env.tr("Private"),
                                            );
                                            ui.selectable_value(
                                                &mut self.save_privacy,
                                                PlaylistPrivacy::Unlisted,
                                                env.tr("Unlisted"),
                                            );
                                            ui.selectable_value(
                                                &mut self.save_privacy,
                                                PlaylistPrivacy::Public,
                                                env.tr("Public"),
                                            );
                                        });
                                });

                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    let cancel_clicked = ui
                                        .add_enabled_ui(!self.saving, |ui| {
                                            shared::secondary_button(ui, env.tr("Cancel"), palette)
                                                .clicked()
                                        })
                                        .inner;
                                    if cancel_clicked {
                                        self.show_save_form = false;
                                        self.save_name.clear();
                                        self.save_privacy = PlaylistPrivacy::Private;
                                    }

                                    let save_lbl = if self.saving {
                                        env.tr("Creating...")
                                    } else {
                                        env.tr("Save")
                                    };
                                    let save_clicked = ui
                                        .add_enabled_ui(!self.saving && q_len > 0, |ui| {
                                            shared::primary_button(ui, save_lbl, palette).clicked()
                                        })
                                        .inner;
                                    if save_clicked {
                                        trigger_save_playlist = true;
                                    }
                                });
                            });
                        } else {
                            let clicked = ui
                                .add_enabled_ui(q_len > 0 && !self.saving, |ui| {
                                    shared::secondary_button(
                                        ui,
                                        env.tr("Save as Playlist"),
                                        palette,
                                    )
                                    .clicked()
                                })
                                .inner;
                            if clicked {
                                if !env.auth.has_web {
                                    open_auth_for_save = true;
                                } else {
                                    if self.save_name.trim().is_empty() {
                                        self.save_name = env.tr("Saved Queue").to_string();
                                    }
                                    self.show_save_form = true;
                                }
                            }
                        }
                    });
            });

        if toggle_shuffle {
            env.queue.toggle_shuffle();
        }
        if cycle_repeat {
            env.queue.cycle_repeat();
        }
        if clear_queue {
            env.queue.clear_queue();
        }

        if let Some((q_idx, vid_id)) = play_idx {
            let cur_route = env.nav.current();
            let on_watch = matches!(cur_route, Route::Watch { .. });
            let on_shorts = matches!(cur_route, Route::Shorts { .. });
            env.queue.play_queue_index(q_idx);
            if on_shorts {
                env.queue.loop_playback = false;
                env.queue.force_mini = false;
            }
            if on_watch || on_shorts {
                let pl = env
                    .queue
                    .active
                    .as_ref()
                    .and_then(|a| a.playlist_id.clone());
                env.navigate(Route::Watch {
                    video_id: vid_id,
                    playlist_id: pl,
                    start_secs: None,
                });
            }
        }

        if let Some(vid) = enqueue_next_vid {
            env.queue.enqueue_next(vid);
        }

        if let Some((disp_idx, q_idx)) = move_up {
            if use_shuffle_view {
                env.queue
                    .move_shuffle_pos(disp_idx, disp_idx.saturating_sub(1));
            } else {
                env.queue.move_queue(q_idx, -1);
            }
        }

        if let Some((disp_idx, q_idx)) = move_down {
            if use_shuffle_view {
                env.queue.move_shuffle_pos(disp_idx, disp_idx + 1);
            } else {
                env.queue.move_queue(q_idx, 1);
            }
        }

        if let Some(q_idx) = remove_q_idx {
            env.queue.remove_queue_at(q_idx);
        }

        if open_auth_for_save {
            if env.auth.signed_in {
                env.auth.open_connect_method();
            } else {
                env.auth.open_add_account();
            }
        }

        if trigger_save_playlist && !self.saving && env.auth.has_web {
            let vid_ids: Vec<String> = env
                .queue
                .queue
                .iter()
                .map(|v| v.id.clone())
                .filter(|id| yt_core::json::is_valid_video_id(id))
                .collect();
            if !vid_ids.is_empty() {
                let trimmed = self.save_name.trim();
                let title = if trimmed.is_empty() {
                    env.tr("Saved Queue").to_string()
                } else {
                    trimmed.to_string()
                };
                let privacy = self.save_privacy;
                let count = vid_ids.len();
                self.saving = true;
                let svc = env.svc.clone();
                svc.rt.clone().spawn(async move {
                    let id_refs: Vec<&str> = vid_ids.iter().map(String::as_str).collect();
                    let res = svc
                        .yt
                        .playlist_create(&title, privacy, &id_refs)
                        .await
                        .map_err(|e| e.to_string());
                    svc.emit(AppEvent::Custom(Box::new(
                        QueueDrawerEvent::PlaylistSaved { title, count, res },
                    )));
                });
            }
        }

        let esc = !ctx.egui_wants_keyboard_input()
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
        if close_drawer || esc {
            env.queue.show_queue = false;
        }
    }
}

enum QueueRowAction {
    None,
    Play,
    PlayNext,
    MoveUp,
    MoveDown,
    Remove,
}

fn render_queue_row(
    ui: &mut egui::Ui,
    disp_idx: usize,
    disp_len: usize,
    item: &VideoItem,
    is_current: bool,
    env: &UiEnv<'_>,
    palette: Palette,
) -> QueueRowAction {
    let mut action = QueueRowAction::None;
    let row_w = ui.available_width().max(200.0);

    let bg = if is_current {
        palette.accent_red.gamma_multiply(0.14)
    } else {
        Color32::TRANSPARENT
    };
    let stroke = if is_current {
        Stroke::new(1.0, palette.accent_red.gamma_multiply(0.45))
    } else {
        Stroke::NONE
    };

    let resp = egui::Frame::new()
        .fill(bg)
        .stroke(stroke)
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(6, 5))
        .show(ui, |ui| {
            let inner_w = (row_w - 12.0).max(180.0);
            ui.set_width(inner_w);
            let idx_w = 18.0;
            let thumb_w = 68.0;
            let thumb_h = 38.0;
            let actions_w = 96.0;
            let text_w = (inner_w - idx_w - thumb_w - actions_w - 20.0).max(60.0);

            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;

                let (idx_rect, idx_resp) =
                    ui.allocate_exact_size(vec2(idx_w, thumb_h), Sense::click());
                if ui.is_rect_visible(idx_rect) {
                    if is_current {
                        draw_icon(
                            ui.painter(),
                            Rect::from_center_size(idx_rect.center(), Vec2::splat(12.0)),
                            Icon::Play,
                            palette.accent_red,
                        );
                    } else {
                        ui.painter().text(
                            idx_rect.center(),
                            Align2::CENTER_CENTER,
                            format!("{}", disp_idx + 1),
                            FontId::proportional(11.0),
                            palette.text_muted,
                        );
                    }
                }
                if idx_resp.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                    action = QueueRowAction::Play;
                }

                let (t_rect, t_resp) =
                    ui.allocate_exact_size(vec2(thumb_w, thumb_h), Sense::click());
                if ui.is_rect_visible(t_rect) {
                    let px_w = (thumb_w * ui.ctx().pixels_per_point()).ceil() as u32;
                    ui.painter()
                        .rect_filled(t_rect, CornerRadius::same(5), palette.bg_card);
                    if let Some(tex) = env.images.get_or_load(ui.ctx(), &item.thumbnail, px_w) {
                        egui::Image::from_texture(SizedTexture::new(tex, t_rect.size()))
                            .corner_radius(CornerRadius::same(5))
                            .paint_at(ui, t_rect);
                    }
                }
                if t_resp.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                    action = QueueRowAction::Play;
                }

                ui.allocate_ui_with_layout(
                    vec2(text_w, thumb_h),
                    Layout::top_down(Align::LEFT),
                    |ui| {
                        ui.set_width(text_w);
                        ui.spacing_mut().item_spacing.y = 2.0;

                        let title_color = if is_current {
                            palette.accent_red
                        } else {
                            palette.text_primary
                        };
                        if single_line_elided(
                            ui,
                            &item.title,
                            12.5,
                            title_color,
                            text_w,
                            Sense::click(),
                        )
                        .on_hover_cursor(CursorIcon::PointingHand)
                        .clicked()
                        {
                            action = QueueRowAction::Play;
                        }

                        if !item.channel_name.trim().is_empty()
                            && single_line_elided(
                                ui,
                                &item.channel_name,
                                11.0,
                                palette.text_secondary,
                                text_w,
                                Sense::click(),
                            )
                            .on_hover_cursor(CursorIcon::PointingHand)
                            .clicked()
                        {
                            action = QueueRowAction::Play;
                        }
                    },
                );

                ui.spacing_mut().item_spacing.x = 2.0;
                if mini_row_icon_btn(
                    ui,
                    Icon::SkipNext,
                    !is_current,
                    env.tr("Play next in queue"),
                    palette,
                ) {
                    action = QueueRowAction::PlayNext;
                }
                if mini_row_icon_btn(
                    ui,
                    Icon::ChevronUp,
                    disp_idx > 0,
                    env.tr("Move up"),
                    palette,
                ) {
                    action = QueueRowAction::MoveUp;
                }
                if mini_row_icon_btn(
                    ui,
                    Icon::ChevronDown,
                    disp_idx + 1 < disp_len,
                    env.tr("Move down"),
                    palette,
                ) {
                    action = QueueRowAction::MoveDown;
                }
                if mini_row_icon_btn(ui, Icon::Close, true, env.tr("Remove"), palette) {
                    action = QueueRowAction::Remove;
                }
            });
        })
        .response;

    if !is_current && ui.rect_contains_pointer(resp.rect) {
        ui.painter().rect_stroke(
            resp.rect,
            CornerRadius::same(8),
            Stroke::new(1.0, palette.border),
            StrokeKind::Inside,
        );
    }

    action
}

fn single_line_elided(
    ui: &mut egui::Ui,
    text: &str,
    size: f32,
    color: Color32,
    max_width: f32,
    sense: Sense,
) -> egui::Response {
    let mut job = LayoutJob::default();
    job.append(
        text,
        0.0,
        TextFormat::simple(FontId::proportional(size), color),
    );
    job.wrap.max_width = max_width.max(20.0);
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    ui.add(egui::Label::new(job).wrap().selectable(false).sense(sense))
}

fn mini_row_icon_btn(
    ui: &mut egui::Ui,
    icon: Icon,
    enabled: bool,
    tooltip: &str,
    palette: Palette,
) -> bool {
    let (rect, resp) = ui.allocate_exact_size(
        Vec2::splat(22.0),
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    if ui.is_rect_visible(rect) {
        if enabled && resp.hovered() {
            ui.painter()
                .circle_filled(rect.center(), rect.width() * 0.5, palette.bg_card_hover);
        }
        let fg = if enabled {
            palette.text_secondary
        } else {
            palette.text_muted.gamma_multiply(0.45)
        };
        draw_icon(
            ui.painter(),
            Rect::from_center_size(rect.center(), Vec2::splat(13.0)),
            icon,
            fg,
        );
    }
    let resp = if enabled {
        resp.on_hover_cursor(CursorIcon::PointingHand)
    } else {
        resp
    };
    let resp = resp.on_hover_text(tooltip);
    enabled && resp.clicked()
}

fn privacy_label(privacy: PlaylistPrivacy, env: &UiEnv<'_>) -> &'static str {
    match privacy {
        PlaylistPrivacy::Private => env.tr("Private"),
        PlaylistPrivacy::Unlisted => env.tr("Unlisted"),
        PlaylistPrivacy::Public => env.tr("Public"),
    }
}
