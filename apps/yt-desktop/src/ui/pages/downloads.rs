use crate::i18n::tr;
use crate::icons::{Icon, draw_icon};
use crate::platform::open_path_in_file_manager;
use crate::state::{AppEvent, OfflineEntryMeta};
use crate::theme::Palette;
use crate::ui::shared::{self, UiEnv};
use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, CursorIcon, FontId, Frame, Layout, Margin, Rect,
    RichText, ScrollArea, Sense, Stroke, StrokeKind, Vec2, load::SizedTexture, pos2, vec2,
};
use std::any::Any;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use yt_core::VideoItem;
use yt_store::downloads::{DownloadJobSnapshot, DownloadStatus};

fn status_label(job: &DownloadJobSnapshot, lang: &str) -> String {
    match &job.status {
        DownloadStatus::Queued => tr(lang, "Queued").to_string(),
        DownloadStatus::Downloading => tr(lang, "Downloading").to_string(),
        DownloadStatus::Paused => tr(lang, "Paused").to_string(),
        DownloadStatus::Finalizing => tr(lang, "Finalizing").to_string(),
        DownloadStatus::Completed => tr(lang, "Completed").to_string(),
        DownloadStatus::Cancelled => tr(lang, "Cancelled").to_string(),
        DownloadStatus::Failed => match &job.error {
            Some(err) if !err.is_empty() => format!("{}: {err}", tr(lang, "Failed")),
            _ => tr(lang, "Failed").to_string(),
        },
    }
}

fn container_badge(job: &DownloadJobSnapshot) -> String {
    if job.is_hls_bundle {
        return "HLS".to_string();
    }
    job.path
        .as_deref()
        .and_then(|p| Path::new(p).extension().and_then(|e| e.to_str()))
        .filter(|e| !e.is_empty())
        .map(|e| format!(".{e}"))
        .unwrap_or_else(|| {
            if job.mode == "audio" {
                ".m4a".to_string()
            } else {
                ".mp4".to_string()
            }
        })
}

fn subtitle_meta(job: &DownloadJobSnapshot) -> Option<(PathBuf, String)> {
    job.subtitle_path
        .as_ref()
        .filter(|sp| !sp.is_empty())
        .map(|sp| {
            (
                PathBuf::from(sp),
                job.subtitle_lang.clone().unwrap_or_else(|| "en".into()),
            )
        })
}

enum DownloadsAction {
    OpenFolder(PathBuf),
    Refresh,
    Pause(String),
    Resume(String),
    Cancel(String),
    Retry(String),
    RetryAll(Vec<String>),
    ClearFailed,
    Remove(String),
    PlayOffline {
        video: Box<VideoItem>,
        path: String,
        is_hls_bundle: bool,
        subtitle: Option<(PathBuf, String)>,
    },
}

#[derive(Default)]
pub struct DownloadsPageState {
    offline_err: Option<String>,
}

impl DownloadsPageState {
    pub fn handle_custom_event(&mut self, _ev: &dyn Any, _env: &mut UiEnv<'_>) -> bool {
        false
    }

    pub fn show(&mut self, ui: &mut egui::Ui, env: &mut UiEnv<'_>) {
        let palette = env.palette;
        let lang = env.lang().to_string();
        let downloads_dir = env.svc.store.downloads_dir();
        let downloads_dir_display = downloads_dir.display().to_string();

        let active_jobs: Vec<DownloadJobSnapshot> = env
            .downloads
            .iter()
            .filter(|j| {
                matches!(
                    j.status,
                    DownloadStatus::Queued
                        | DownloadStatus::Downloading
                        | DownloadStatus::Paused
                        | DownloadStatus::Finalizing
                )
            })
            .cloned()
            .collect();

        let failed_jobs: Vec<DownloadJobSnapshot> = env
            .downloads
            .iter()
            .filter(|j| matches!(j.status, DownloadStatus::Failed | DownloadStatus::Cancelled))
            .cloned()
            .collect();

        let completed_jobs: Vec<DownloadJobSnapshot> = env
            .downloads
            .iter()
            .filter(|j| j.status == DownloadStatus::Completed)
            .cloned()
            .collect();

        let mut actions: Vec<DownloadsAction> = Vec::new();

        ScrollArea::vertical()
            .id_salt("yt_downloads_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                Frame::new()
                    .inner_margin(Margin::symmetric(20, 16))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());

                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = vec2(10.0, 8.0);
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 2.0;
                                ui.label(
                                    RichText::new(tr(&lang, "Downloads"))
                                        .size(21.0)
                                        .strong()
                                        .color(palette.text_primary),
                                );
                                ui.label(
                                    RichText::new(&downloads_dir_display)
                                        .size(12.5)
                                        .color(palette.text_secondary),
                                );
                            });

                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                if shared::icon_text_button(
                                    ui,
                                    Icon::Refresh,
                                    tr(&lang, "Refresh"),
                                    false,
                                    palette,
                                )
                                .clicked()
                                {
                                    actions.push(DownloadsAction::Refresh);
                                }
                                if shared::icon_text_button(
                                    ui,
                                    Icon::Folder,
                                    tr(&lang, "Open folder"),
                                    false,
                                    palette,
                                )
                                .clicked()
                                {
                                    actions
                                        .push(DownloadsAction::OpenFolder(downloads_dir.clone()));
                                }
                            });
                        });

                        if let Some(err) = self.offline_err.clone() {
                            ui.add_space(12.0);
                            shared::error_banner(ui, &err, None, palette);
                        }

                        ui.add_space(16.0);

                        if active_jobs.is_empty()
                            && failed_jobs.is_empty()
                            && completed_jobs.is_empty()
                        {
                            shared::empty_state(
                                ui,
                                Icon::Downloads,
                                tr(&lang, "No downloads yet."),
                                None,
                                palette,
                            );
                            return;
                        }

                        if !active_jobs.is_empty() {
                            render_active_section(ui, &active_jobs, &lang, palette, &mut actions);
                            ui.add_space(18.0);
                        }

                        if !failed_jobs.is_empty() {
                            render_failed_section(ui, &failed_jobs, &lang, palette, &mut actions);
                            ui.add_space(18.0);
                        }

                        if !completed_jobs.is_empty() {
                            render_completed_section(
                                ui,
                                &completed_jobs,
                                &downloads_dir,
                                &lang,
                                env,
                                palette,
                                &mut actions,
                            );
                        }
                    });
            });

        for action in actions {
            self.apply_action(action, &completed_jobs, env);
        }
    }

    fn apply_action(
        &mut self,
        action: DownloadsAction,
        completed_jobs: &[DownloadJobSnapshot],
        env: &mut UiEnv<'_>,
    ) {
        match action {
            DownloadsAction::OpenFolder(dir) => {
                let _ = std::fs::create_dir_all(&dir);
                open_path_in_file_manager(&dir);
            }
            DownloadsAction::Refresh => {
                env.svc
                    .emit(AppEvent::DownloadsChanged(env.svc.downloads.snapshot()));
            }
            DownloadsAction::Pause(id) => {
                env.svc.downloads.pause(&id);
            }
            DownloadsAction::Resume(id) => {
                env.svc.downloads.resume(&id);
            }
            DownloadsAction::Cancel(id) => {
                env.svc.downloads.cancel(&id);
            }
            DownloadsAction::Retry(id) => {
                env.svc.downloads.retry(&id);
            }
            DownloadsAction::RetryAll(ids) => {
                for id in ids {
                    env.svc.downloads.retry(&id);
                }
            }
            DownloadsAction::ClearFailed => {
                env.svc.downloads.clear_finished_errors();
            }
            DownloadsAction::Remove(id) => {
                env.svc.downloads.remove(&id);
            }
            DownloadsAction::PlayOffline {
                video,
                path,
                is_hls_bundle,
                subtitle,
            } => {
                let target_path = PathBuf::from(&path);
                if !target_path.exists() {
                    let msg = format!("{}: {path}", env.tr("Downloaded file is missing on disk"));
                    self.offline_err = Some(msg.clone());
                    env.toast_err(msg);
                    return;
                }
                self.offline_err = None;

                let mut seen_ids = HashSet::new();
                let mut queue_entries: Vec<(VideoItem, OfflineEntryMeta)> = completed_jobs
                    .iter()
                    .filter_map(|j| {
                        let p = j.path.as_ref().filter(|p| !p.is_empty())?;
                        if !seen_ids.insert(j.video.id.clone()) {
                            return None;
                        }
                        Some((
                            j.video.clone(),
                            (PathBuf::from(p), j.is_hls_bundle, subtitle_meta(j)),
                        ))
                    })
                    .collect();

                let clicked_meta: OfflineEntryMeta =
                    (target_path.clone(), is_hls_bundle, subtitle.clone());
                let idx =
                    if let Some(pos) = queue_entries.iter().position(|(v, _)| v.id == video.id) {
                        queue_entries[pos] = ((*video).clone(), clicked_meta);
                        pos
                    } else {
                        queue_entries.push(((*video).clone(), clicked_meta));
                        queue_entries.len() - 1
                    };

                env.queue.set_offline_queue(queue_entries, idx);
                env.open_offline(*video, target_path, is_hls_bundle, subtitle);
            }
        }
    }
}

fn render_active_section(
    ui: &mut egui::Ui,
    jobs: &[DownloadJobSnapshot],
    lang: &str,
    palette: Palette,
    actions: &mut Vec<DownloadsAction>,
) {
    ui.label(
        RichText::new(tr(lang, "Active Queue"))
            .size(16.5)
            .strong()
            .color(palette.text_primary),
    );
    ui.add_space(10.0);

    for job in jobs {
        let jid = job.id.clone();
        let title = if job.video.title.is_empty() {
            job.video.id.as_str()
        } else {
            job.video.title.as_str()
        };
        let pct = (job.progress * 100.0).clamp(0.0, 100.0);
        let label = status_label(job, lang);
        let size_str = shared::format_bytes(job.downloaded_bytes);
        let can_pause = matches!(
            job.status,
            DownloadStatus::Downloading | DownloadStatus::Queued
        );
        let is_paused = job.status == DownloadStatus::Paused;
        let badge = format!("{} · {}", job.mode, job.quality_label);
        let mut sub = format!("{label} · {pct:.0}% · {size_str}");
        if job.total_segments > 0 {
            sub.push_str(&format!(
                " · {}/{} {}",
                job.completed_segments,
                job.total_segments,
                tr(lang, "parts")
            ));
        }

        ui.push_id(("dl_act", &jid), |ui| {
            shared::card_frame(palette).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 8.0;

                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
                    ui.label(
                        RichText::new(title)
                            .size(14.0)
                            .strong()
                            .color(palette.text_primary),
                    );
                    paint_pill_badge(
                        ui,
                        &badge,
                        palette.bg_surface,
                        palette.text_secondary,
                        palette,
                    );
                });

                ui.label(RichText::new(&sub).size(12.5).color(palette.text_secondary));

                paint_progress_track(ui, job.progress.clamp(0.0, 1.0), palette);

                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    if can_pause {
                        if shared::icon_text_button(
                            ui,
                            Icon::Pause,
                            tr(lang, "Pause"),
                            false,
                            palette,
                        )
                        .clicked()
                        {
                            actions.push(DownloadsAction::Pause(jid.clone()));
                        }
                    } else if is_paused
                        && primary_icon_button(ui, Icon::Play, tr(lang, "Resume"), palette)
                            .clicked()
                    {
                        actions.push(DownloadsAction::Resume(jid.clone()));
                    }
                    if shared::icon_text_button(ui, Icon::Close, tr(lang, "Cancel"), false, palette)
                        .clicked()
                    {
                        actions.push(DownloadsAction::Cancel(jid.clone()));
                    }
                });
            });
        });
        ui.add_space(10.0);
    }
}

fn render_failed_section(
    ui: &mut egui::Ui,
    jobs: &[DownloadJobSnapshot],
    lang: &str,
    palette: Palette,
    actions: &mut Vec<DownloadsAction>,
) {
    let failed_ids: Vec<String> = jobs.iter().map(|j| j.id.clone()).collect();

    ui.horizontal_wrapped(|ui| {
        ui.label(
            RichText::new(tr(lang, "Failed / Cancelled"))
                .size(16.5)
                .strong()
                .color(palette.text_primary),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if shared::icon_text_button(ui, Icon::Trash, tr(lang, "Clear failed"), false, palette)
                .clicked()
            {
                actions.push(DownloadsAction::ClearFailed);
            }
            if primary_icon_button(ui, Icon::Refresh, tr(lang, "Retry All"), palette).clicked() {
                actions.push(DownloadsAction::RetryAll(failed_ids.clone()));
            }
        });
    });
    ui.add_space(10.0);

    for job in jobs {
        let jid = job.id.clone();
        let title = if job.video.title.is_empty() {
            job.video.id.as_str()
        } else {
            job.video.title.as_str()
        };
        let label = status_label(job, lang);
        let badge = format!("{} · {}", job.mode, job.quality_label);
        let mut sub = label;
        if job.downloaded_bytes > 0 {
            sub.push_str(&format!(
                " · {}",
                shared::format_bytes(job.downloaded_bytes)
            ));
        }

        ui.push_id(("dl_fail", &jid), |ui| {
            shared::card_frame(palette).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 8.0;

                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
                    ui.label(
                        RichText::new(title)
                            .size(14.0)
                            .strong()
                            .color(palette.text_primary),
                    );
                    paint_pill_badge(
                        ui,
                        &badge,
                        palette.bg_surface,
                        palette.text_secondary,
                        palette,
                    );
                });

                ui.label(RichText::new(&sub).size(12.5).color(palette.danger));

                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    if primary_icon_button(ui, Icon::Refresh, tr(lang, "Retry"), palette).clicked()
                    {
                        actions.push(DownloadsAction::Retry(jid.clone()));
                    }
                    if shared::icon_text_button(ui, Icon::Trash, tr(lang, "Delete"), false, palette)
                        .clicked()
                    {
                        actions.push(DownloadsAction::Remove(jid.clone()));
                    }
                });
            });
        });
        ui.add_space(10.0);
    }
}

#[allow(clippy::too_many_arguments)]
fn render_completed_section(
    ui: &mut egui::Ui,
    jobs: &[DownloadJobSnapshot],
    downloads_dir: &Path,
    lang: &str,
    env: &UiEnv<'_>,
    palette: Palette,
    actions: &mut Vec<DownloadsAction>,
) {
    ui.label(
        RichText::new(tr(lang, "Completed"))
            .size(16.5)
            .strong()
            .color(palette.text_primary),
    );
    ui.add_space(10.0);

    for job in jobs {
        let jid = job.id.clone();
        let title = if job.video.title.is_empty() {
            job.video.id.as_str()
        } else {
            job.video.title.as_str()
        };
        let size_str = shared::format_bytes(job.downloaded_bytes);
        let container = container_badge(job);
        let sub_meta = subtitle_meta(job);
        let open_dir = job
            .path
            .as_deref()
            .and_then(|p| Path::new(p).parent())
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| downloads_dir.to_path_buf());

        ui.push_id(("dl_done", &jid), |ui| {
            shared::card_frame(palette).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(12.0, 8.0);

                    let thumb_size = vec2(112.0, 63.0);
                    let (thumb_rect, _) = ui.allocate_exact_size(thumb_size, Sense::hover());
                    if ui.is_rect_visible(thumb_rect) {
                        let radius = CornerRadius::same(8);
                        ui.painter()
                            .rect_filled(thumb_rect, radius, palette.bg_surface);
                        let px_w = (thumb_size.x * ui.ctx().pixels_per_point()).ceil() as u32;
                        if let Some(tex) =
                            env.images.get_or_load(ui.ctx(), &job.video.thumbnail, px_w)
                        {
                            egui::Image::from_texture(SizedTexture::new(tex, thumb_rect.size()))
                                .corner_radius(radius)
                                .paint_at(ui, thumb_rect);
                        } else {
                            ui.painter().text(
                                thumb_rect.center(),
                                Align2::CENTER_CENTER,
                                tr(lang, "No thumbnail"),
                                FontId::proportional(10.5),
                                palette.text_muted,
                            );
                        }
                    }

                    let info_w = (ui.available_width() - 320.0).max(200.0);
                    ui.allocate_ui_with_layout(
                        vec2(info_w, 0.0),
                        Layout::top_down(Align::LEFT),
                        |ui| {
                            ui.set_width(info_w);
                            ui.spacing_mut().item_spacing.y = 6.0;
                            ui.label(
                                RichText::new(title)
                                    .size(14.0)
                                    .strong()
                                    .color(palette.text_primary),
                            );
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = vec2(6.0, 4.0);
                                if !job.video.channel_name.trim().is_empty() {
                                    ui.label(
                                        RichText::new(&job.video.channel_name)
                                            .size(12.5)
                                            .color(palette.text_secondary),
                                    );
                                }
                                if !job.quality_label.trim().is_empty() {
                                    paint_pill_badge(
                                        ui,
                                        &job.quality_label,
                                        palette.bg_surface,
                                        palette.text_secondary,
                                        palette,
                                    );
                                }
                                paint_pill_badge(
                                    ui,
                                    &container,
                                    palette.bg_surface,
                                    palette.text_secondary,
                                    palette,
                                );
                                if let Some((_, ref cc_lang)) = sub_meta {
                                    paint_pill_badge(
                                        ui,
                                        &format!("CC ({cc_lang})"),
                                        palette.accent_blue.gamma_multiply(0.16),
                                        palette.accent_blue,
                                        palette,
                                    );
                                }
                                ui.label(
                                    RichText::new(&size_str)
                                        .size(12.0)
                                        .color(palette.text_muted),
                                );
                            });
                        },
                    );

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;

                        if shared::icon_text_button(
                            ui,
                            Icon::Trash,
                            tr(lang, "Delete"),
                            false,
                            palette,
                        )
                        .clicked()
                        {
                            actions.push(DownloadsAction::Remove(jid.clone()));
                        }

                        if shared::icon_text_button(
                            ui,
                            Icon::Folder,
                            tr(lang, "Open folder"),
                            false,
                            palette,
                        )
                        .clicked()
                        {
                            actions.push(DownloadsAction::OpenFolder(open_dir.clone()));
                        }

                        if let Some(path) = job.path.clone().filter(|p| !p.is_empty())
                            && primary_icon_button(
                                ui,
                                Icon::Play,
                                tr(lang, "Play Offline"),
                                palette,
                            )
                            .clicked()
                        {
                            actions.push(DownloadsAction::PlayOffline {
                                video: Box::new(job.video.clone()),
                                path,
                                is_hls_bundle: job.is_hls_bundle,
                                subtitle: sub_meta.clone(),
                            });
                        }
                    });
                });
            });
        });
        ui.add_space(10.0);
    }
}

fn paint_progress_track(ui: &mut egui::Ui, frac: f32, palette: Palette) {
    let w = ui.available_width().max(80.0);
    let (rect, _) = ui.allocate_exact_size(vec2(w, 6.0), Sense::hover());
    if ui.is_rect_visible(rect) {
        let radius = CornerRadius::same(3);
        ui.painter().rect_filled(rect, radius, palette.bg_surface);
        let fill_w = (rect.width() * frac.clamp(0.0, 1.0)).max(if frac > 0.0 { 4.0 } else { 0.0 });
        if fill_w > 0.0 {
            let fill_rect = Rect::from_min_size(rect.min, vec2(fill_w, rect.height()));
            ui.painter()
                .rect_filled(fill_rect, radius, palette.accent_red);
        }
    }
}

fn paint_pill_badge(ui: &mut egui::Ui, text: &str, bg: Color32, fg: Color32, palette: Palette) {
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_string(), FontId::proportional(11.5), fg);
    let pad = vec2(8.0, 2.5);
    let size = galley.size() + pad * 2.0;
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    if ui.is_rect_visible(rect) {
        ui.painter().rect(
            rect,
            CornerRadius::same(10),
            bg,
            Stroke::new(1.0, palette.border),
            StrokeKind::Inside,
        );
        ui.painter().galley(rect.min + pad, galley, fg);
    }
}

fn primary_icon_button(
    ui: &mut egui::Ui,
    icon: Icon,
    label: &str,
    palette: Palette,
) -> egui::Response {
    let galley = ui.painter().layout_no_wrap(
        label.to_string(),
        FontId::proportional(13.0),
        Color32::WHITE,
    );
    let icon_sz = 15.0;
    let gap = 6.0;
    let pad_x = 14.0;
    let total_w = pad_x * 2.0 + icon_sz + gap + galley.size().x;
    let (rect, resp) = ui.allocate_exact_size(vec2(total_w, 32.0), Sense::click());
    if ui.is_rect_visible(rect) {
        let bg = if resp.hovered() {
            palette.accent_red_hover
        } else {
            palette.accent_red
        };
        ui.painter().rect_filled(rect, CornerRadius::same(18), bg);
        let icon_rect = Rect::from_center_size(
            pos2(rect.left() + pad_x + icon_sz * 0.5, rect.center().y),
            Vec2::splat(icon_sz),
        );
        draw_icon(ui.painter(), icon_rect, icon, Color32::WHITE);
        let text_pos = pos2(
            icon_rect.right() + gap,
            rect.center().y - galley.size().y * 0.5,
        );
        ui.painter().galley(text_pos, galley, Color32::WHITE);
    }
    resp.on_hover_cursor(CursorIcon::PointingHand)
}
