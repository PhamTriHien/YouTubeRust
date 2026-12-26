use crate::i18n::tr;
use crate::icons::{Icon, draw_icon};
use crate::image_cache::ImageCache;
use crate::player::PlayerController;
use crate::state::{AppEvent, AppServices, AuthState, NavState, QueueState, Route, UpdateState};
use crate::theme::Palette;
use eframe::egui::{self, Color32, CornerRadius, Margin, RichText, Sense, Stroke, StrokeKind, Vec2};
use std::path::PathBuf;
use yt_core::VideoItem;
use yt_store::{Settings, UploadJobSnapshot, downloads::DownloadJobSnapshot};

pub struct UiEnv<'a> {
    pub svc: &'a AppServices,
    pub settings: &'a mut Settings,
    pub nav: &'a mut NavState,
    pub auth: &'a mut AuthState,
    pub update: &'a mut UpdateState,
    pub queue: &'a mut QueueState,
    pub player: &'a mut PlayerController,
    pub images: &'a ImageCache,
    pub palette: Palette,
    pub downloads: &'a [DownloadJobSnapshot],
    pub uploads: &'a [UploadJobSnapshot],
}

impl UiEnv<'_> {
    pub fn lang(&self) -> &str {
        &self.settings.ui_language
    }

    pub fn tr(&self, key: &'static str) -> &'static str {
        tr(&self.settings.ui_language, key)
    }

    pub fn navigate(&mut self, route: Route) {
        self.nav.navigate(route);
    }

    pub fn toast(&mut self, msg: impl Into<String>) {
        self.nav.show_toast(msg, false);
    }

    pub fn toast_err(&mut self, msg: impl Into<String>) {
        self.nav.show_toast(msg, true);
    }

    pub fn apply_settings(&mut self, f: impl FnOnce(&mut Settings)) {
        let updated = self.svc.apply_settings(f);
        *self.settings = updated;
    }

    pub fn open_video(
        &mut self,
        video: VideoItem,
        playlist_id: Option<String>,
        start_secs: Option<f64>,
    ) {
        let vid = video.id.clone();
        self.queue.open_video_at(video, playlist_id.clone(), start_secs);
        self.nav.navigate(Route::Watch {
            video_id: vid,
            playlist_id,
            start_secs,
        });
    }

    pub fn open_offline(
        &mut self,
        video: VideoItem,
        path: PathBuf,
        is_hls: bool,
        subtitle: Option<(PathBuf, String)>,
    ) {
        let vid = video.id.clone();
        self.queue.open_offline(video, path, is_hls, subtitle);
        self.nav.navigate(Route::watch(vid, None));
    }

    pub fn copy_text(&mut self, ctx: &egui::Context, text: &str) {
        ctx.copy_text(text.to_string());
        let label = self.tr("Copied").to_string();
        self.toast(label);
    }

    pub fn handle_rich_action(&mut self, action: RichTextAction) {
        match action {
            RichTextAction::Seek(secs) => {
                self.player.seek_to(secs, self.queue);
            }
            RichTextAction::OpenUrl(url) => {
                if let Some(resolved) = yt_core::innertube::parse_youtube_url(&url) {
                    self.nav.navigate(crate::state::resolved_url_to_route(resolved));
                } else if crate::state::is_youtube_host(&url) {
                    crate::actions::resolve_and_navigate(
                        self.svc,
                        url,
                        yt_core::SearchFilter::default(),
                    );
                } else {
                    crate::platform::open_external_url(&url);
                }
            }
            RichTextAction::Search(q) => {
                self.nav.navigate(Route::Search {
                    query: q,
                    filter: yt_core::SearchFilter::default(),
                });
            }
            RichTextAction::ResolveMention(handle) => {
                let svc = self.svc.clone();
                let url = format!("https://www.youtube.com/{handle}");
                svc.rt.clone().spawn(async move {
                    match svc.yt.resolve_url(&url).await {
                        Ok(resolved) => {
                            svc.emit(AppEvent::Navigate(crate::state::resolved_url_to_route(
                                resolved,
                            )));
                        }
                        Err(_) => {
                            svc.emit(AppEvent::Navigate(Route::Search {
                                query: handle,
                                filter: yt_core::SearchFilter::default(),
                            }));
                        }
                    }
                });
            }
        }
    }
}

#[derive(Debug, Clone)]
pub enum RichSegment {
    Text(String),
    Timestamp { label: String, secs: f64 },
    Url(String),
    Hashtag(String),
    Mention(String),
}

#[derive(Debug, Clone)]
pub enum RichTextAction {
    Seek(f64),
    OpenUrl(String),
    Search(String),
    ResolveMention(String),
}

pub fn parse_rich_segments(input: &str) -> Vec<RichSegment> {
    let mut out = Vec::new();
    let mut text_buf = String::new();
    let flush_text = |buf: &mut String, out: &mut Vec<RichSegment>| {
        if !buf.is_empty() {
            out.push(RichSegment::Text(std::mem::take(buf)));
        }
    };

    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    while i < len {
        let rest = &input[i..];

        if rest.starts_with("https://") || rest.starts_with("http://") {
            let mut end = rest
                .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '\''))
                .unwrap_or(rest.len());
            while end > 0
                && matches!(
                    rest.as_bytes()[end - 1],
                    b'.' | b',' | b')' | b']' | b';' | b'!' | b'?'
                )
            {
                end -= 1;
            }
            if end > 8 {
                flush_text(&mut text_buf, &mut out);
                out.push(RichSegment::Url(rest[..end].to_string()));
                i += end;
                continue;
            }
        }

        let prev_boundary = i == 0
            || input[..i]
                .chars()
                .next_back()
                .is_none_or(|c| c.is_whitespace() || matches!(c, '(' | '[' | '{' | '-' | '/' | ',' | ':'));

        if prev_boundary {
            if let Some((tok_len, secs)) = try_parse_timestamp(rest) {
                flush_text(&mut text_buf, &mut out);
                out.push(RichSegment::Timestamp {
                    label: rest[..tok_len].to_string(),
                    secs,
                });
                i += tok_len;
                continue;
            }

            if let Some(stripped) = rest.strip_prefix('#') {
                let end = stripped
                    .find(|c: char| !c.is_alphanumeric() && c != '_')
                    .map(|p| p + 1)
                    .unwrap_or(rest.len());
                if end > 1 {
                    flush_text(&mut text_buf, &mut out);
                    out.push(RichSegment::Hashtag(rest[..end].to_string()));
                    i += end;
                    continue;
                }
            }

            if let Some(stripped) = rest.strip_prefix('@') {
                let end = stripped
                    .find(|c: char| {
                        !c.is_alphanumeric() && !matches!(c, '_' | '-' | '.')
                    })
                    .map(|p| p + 1)
                    .unwrap_or(rest.len());
                let trimmed = rest[..end].trim_end_matches('.');
                if trimmed.len() > 2 {
                    flush_text(&mut text_buf, &mut out);
                    out.push(RichSegment::Mention(trimmed.to_string()));
                    i += trimmed.len();
                    continue;
                }
            }
        }

        let ch = rest.chars().next().unwrap_or(' ');
        text_buf.push(ch);
        i += ch.len_utf8();
    }

    flush_text(&mut text_buf, &mut out);
    out
}

fn try_parse_timestamp(rest: &str) -> Option<(usize, f64)> {
    let mut end = 0usize;
    for (idx, ch) in rest.char_indices() {
        if ch.is_ascii_digit() || ch == ':' {
            end = idx + ch.len_utf8();
        } else {
            break;
        }
    }
    if !(4..=8).contains(&end) {
        return None;
    }
    let token = &rest[..end];
    if let Some(next_ch) = rest[end..].chars().next()
        && (next_ch.is_alphanumeric() || next_ch == ':')
    {
        return None;
    }
    let parts: Vec<&str> = token.split(':').collect();
    match parts.as_slice() {
        [m, s] if m.len() <= 2 && s.len() == 2 => {
            let mins: u64 = m.parse().ok()?;
            let secs: u64 = s.parse().ok()?;
            if secs >= 60 {
                return None;
            }
            Some((end, (mins * 60 + secs) as f64))
        }
        [h, m, s] if h.len() <= 2 && m.len() == 2 && s.len() == 2 => {
            let hrs: u64 = h.parse().ok()?;
            let mins: u64 = m.parse().ok()?;
            let secs: u64 = s.parse().ok()?;
            if mins >= 60 || secs >= 60 {
                return None;
            }
            Some((end, (hrs * 3600 + mins * 60 + secs) as f64))
        }
        _ => None,
    }
}

pub fn parse_rich_lines(text: &str) -> Vec<Vec<RichSegment>> {
    split_segments_by_line(parse_rich_segments(text))
}

pub fn render_rich_segment(
    ui: &mut egui::Ui,
    seg: &RichSegment,
    max_duration: Option<f64>,
    allow_timestamps: bool,
    palette: Palette,
    actions: &mut Vec<RichTextAction>,
) {
    match seg {
        RichSegment::Text(s) => {
            ui.label(RichText::new(s.as_str()).size(13.0).color(palette.text_primary));
        }
        RichSegment::Timestamp { label, secs } => {
            let valid =
                allow_timestamps && max_duration.is_none_or(|d| d <= 0.0 || *secs <= d + 1.0);
            if valid {
                let resp = ui
                    .add(
                        egui::Label::new(
                            RichText::new(label.as_str())
                                .size(13.0)
                                .color(palette.accent_blue),
                        )
                        .sense(Sense::click()),
                    )
                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                if resp.clicked() {
                    actions.push(RichTextAction::Seek(*secs));
                }
            } else {
                ui.label(
                    RichText::new(label.as_str())
                        .size(13.0)
                        .color(palette.text_primary),
                );
            }
        }
        RichSegment::Url(u) => {
            let display: std::borrow::Cow<'_, str> = if u.chars().nth(54).is_some() {
                let mut s: String = u.chars().take(51).collect();
                s.push_str("...");
                std::borrow::Cow::Owned(s)
            } else {
                std::borrow::Cow::Borrowed(u.as_str())
            };
            let resp = ui
                .add(
                    egui::Label::new(
                        RichText::new(display.as_ref())
                            .size(13.0)
                            .color(palette.accent_blue),
                    )
                    .sense(Sense::click()),
                )
                .on_hover_text(u.as_str())
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            if resp.clicked() {
                actions.push(RichTextAction::OpenUrl(u.clone()));
            }
        }
        RichSegment::Hashtag(tag) => {
            let resp = ui
                .add(
                    egui::Label::new(
                        RichText::new(tag.as_str())
                            .size(13.0)
                            .color(palette.accent_blue),
                    )
                    .sense(Sense::click()),
                )
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            if resp.clicked() {
                actions.push(RichTextAction::Search(tag.clone()));
            }
        }
        RichSegment::Mention(handle) => {
            let resp = ui
                .add(
                    egui::Label::new(
                        RichText::new(handle.as_str())
                            .size(13.0)
                            .color(palette.accent_blue),
                    )
                    .sense(Sense::click()),
                )
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            if resp.clicked() {
                actions.push(RichTextAction::ResolveMention(handle.clone()));
            }
        }
    }
}

pub fn render_rich_lines(
    ui: &mut egui::Ui,
    lines: &[Vec<RichSegment>],
    max_duration: Option<f64>,
    allow_timestamps: bool,
    palette: Palette,
    actions: &mut Vec<RichTextAction>,
) {
    for line_segments in lines {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            for seg in line_segments {
                render_rich_segment(ui, seg, max_duration, allow_timestamps, palette, actions);
            }
        });
    }
}

pub fn render_rich_text(
    ui: &mut egui::Ui,
    text: &str,
    max_duration: Option<f64>,
    allow_timestamps: bool,
    palette: Palette,
    actions: &mut Vec<RichTextAction>,
) {
    let lines = parse_rich_lines(text);
    render_rich_lines(ui, &lines, max_duration, allow_timestamps, palette, actions);
}

fn split_segments_by_line(segments: Vec<RichSegment>) -> Vec<Vec<RichSegment>> {
    let mut lines: Vec<Vec<RichSegment>> = vec![Vec::new()];
    for seg in segments {
        match seg {
            RichSegment::Text(s) => {
                if !s.contains('\n') {
                    if !s.is_empty() {
                        lines.last_mut().unwrap().push(RichSegment::Text(s));
                    }
                } else {
                    let mut parts = s.split('\n');
                    if let Some(first) = parts.next()
                        && !first.is_empty()
                    {
                        lines.last_mut().unwrap().push(RichSegment::Text(first.to_string()));
                    }
                    for next in parts {
                        lines.push(Vec::new());
                        if !next.is_empty() {
                            lines.last_mut().unwrap().push(RichSegment::Text(next.to_string()));
                        }
                    }
                }
            }
            other => {
                lines.last_mut().unwrap().push(other);
            }
        }
    }
    lines
}

pub fn format_time_secs(secs: f64) -> String {
    if !secs.is_finite() || secs < 0.0 {
        return "0:00".to_string();
    }
    let total = secs.floor() as u64;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

pub fn initial_for(name: &str) -> String {
    name.trim()
        .chars()
        .find(|c| c.is_alphanumeric())
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_else(|| "?".to_string())
}

pub fn format_optimistic_likes(
    base_text: Option<&str>,
    ryd_likes: Option<u64>,
    rating_delta: i8,
) -> String {
    let base_num = base_text
        .and_then(yt_core::json::parse_count)
        .or(ryd_likes);
    match base_num {
        Some(n) => {
            let adjusted = if rating_delta > 0 {
                n.saturating_add(1)
            } else if rating_delta < 0 {
                n.saturating_sub(1)
            } else {
                n
            };
            yt_core::json::compact_number(adjusted)
        }
        None => base_text.unwrap_or("").to_string(),
    }
}

pub fn card_frame(palette: Palette) -> egui::Frame {
    egui::Frame::new()
        .fill(palette.bg_card)
        .stroke(Stroke::new(1.0, palette.border))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(12))
}

pub fn surface_frame(palette: Palette) -> egui::Frame {
    egui::Frame::new()
        .fill(palette.bg_surface)
        .stroke(Stroke::new(1.0, palette.border))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(12))
}

pub fn pill_chip(
    ui: &mut egui::Ui,
    label: &str,
    selected: bool,
    palette: Palette,
) -> egui::Response {
    let (fill, text_color, stroke) = if selected {
        (palette.text_primary, palette.bg_canvas, Stroke::NONE)
    } else {
        (
            palette.bg_card,
            palette.text_primary,
            Stroke::new(1.0, palette.border),
        )
    };
    let btn = egui::Button::new(RichText::new(label).size(12.5).color(text_color))
        .fill(fill)
        .stroke(stroke)
        .corner_radius(CornerRadius::same(16))
        .min_size(Vec2::new(0.0, 30.0));
    ui.add(btn).on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub fn primary_button(ui: &mut egui::Ui, label: &str, palette: Palette) -> egui::Response {
    let btn = egui::Button::new(RichText::new(label).size(13.0).color(Color32::WHITE).strong())
        .fill(palette.accent_red)
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(18))
        .min_size(Vec2::new(0.0, 32.0));
    ui.add(btn).on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub fn secondary_button(ui: &mut egui::Ui, label: &str, palette: Palette) -> egui::Response {
    let btn = egui::Button::new(RichText::new(label).size(13.0).color(palette.text_primary))
        .fill(palette.bg_card)
        .stroke(Stroke::new(1.0, palette.border))
        .corner_radius(CornerRadius::same(18))
        .min_size(Vec2::new(0.0, 32.0));
    ui.add(btn).on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub fn danger_button(ui: &mut egui::Ui, label: &str, palette: Palette) -> egui::Response {
    let btn = egui::Button::new(RichText::new(label).size(13.0).color(Color32::WHITE).strong())
        .fill(palette.danger)
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(18))
        .min_size(Vec2::new(0.0, 32.0));
    ui.add(btn).on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub fn icon_text_button(
    ui: &mut egui::Ui,
    icon: Icon,
    label: &str,
    active: bool,
    palette: Palette,
) -> egui::Response {
    let fill = if active {
        palette.accent_red.gamma_multiply(0.22)
    } else {
        palette.bg_card
    };
    let fg = if active {
        palette.accent_red
    } else {
        palette.text_primary
    };
    let stroke = if active {
        Stroke::new(1.0, palette.accent_red.gamma_multiply(0.55))
    } else {
        Stroke::new(1.0, palette.border)
    };
    let galley = ui.painter().layout_no_wrap(
        label.to_string(),
        egui::FontId::proportional(12.5),
        fg,
    );
    let icon_sz = 15.0;
    let gap = if label.is_empty() { 0.0 } else { 6.0 };
    let pad_x = 12.0;
    let total_w = pad_x * 2.0 + icon_sz + gap + galley.size().x;
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(total_w, 32.0), Sense::click());
    if ui.is_rect_visible(rect) {
        let bg = if resp.hovered() {
            if active {
                palette.accent_red.gamma_multiply(0.30)
            } else {
                palette.bg_card_hover
            }
        } else {
            fill
        };
        ui.painter()
            .rect(rect, CornerRadius::same(16), bg, stroke, StrokeKind::Inside);
        let icon_rect = egui::Rect::from_center_size(
            egui::pos2(rect.left() + pad_x + icon_sz * 0.5, rect.center().y),
            Vec2::splat(icon_sz),
        );
        draw_icon(ui.painter(), icon_rect, icon, fg);
        if !label.is_empty() {
            let text_pos = egui::pos2(
                icon_rect.right() + gap,
                rect.center().y - galley.size().y * 0.5,
            );
            ui.painter().galley(text_pos, galley, fg);
        }
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub fn draw_avatar(
    ui: &mut egui::Ui,
    url: Option<&str>,
    name: &str,
    diameter: f32,
    images: &ImageCache,
    palette: Palette,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(diameter), Sense::click());
    if ui.is_rect_visible(rect) {
        let radius = (diameter * 0.5).round().clamp(1.0, 255.0) as u8;
        if let Some(u) = url.filter(|s| !s.is_empty())
            && let Some(tex) = images.get_or_load(ui.ctx(), u, (diameter * 2.0) as u32)
        {
            let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
            ui.painter().add(egui::Shape::Rect(
                egui::epaint::RectShape::filled(rect, CornerRadius::same(radius), Color32::WHITE)
                    .with_texture(tex, uv),
            ));
            ui.painter().circle_stroke(
                rect.center(),
                diameter * 0.5,
                Stroke::new(1.0, palette.border),
            );
            return resp;
        }
        ui.painter().rect_filled(
            rect,
            CornerRadius::same(radius),
            palette.accent_blue.gamma_multiply(0.28),
        );
        ui.painter().text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            initial_for(name),
            egui::FontId::proportional((diameter * 0.44).max(10.0)),
            palette.text_primary,
        );
    }
    resp
}

pub fn draw_badge(
    painter: &egui::Painter,
    pos_right_bottom: egui::Pos2,
    text: &str,
    bg: Color32,
    fg: Color32,
) {
    let galley = painter.layout_no_wrap(text.to_string(), egui::FontId::proportional(11.0), fg);
    let pad = Vec2::new(6.0, 2.5);
    let size = galley.size() + pad * 2.0;
    let rect = egui::Rect::from_min_size(pos_right_bottom - size, size);
    painter.rect_filled(rect, CornerRadius::same(4), bg);
    painter.galley(rect.min + pad, galley, fg);
}

pub fn empty_state(
    ui: &mut egui::Ui,
    icon: Icon,
    title: &str,
    subtitle: Option<&str>,
    palette: Palette,
) {
    ui.vertical_centered(|ui| {
        ui.add_space(48.0);
        let (icon_rect, _) = ui.allocate_exact_size(Vec2::splat(40.0), Sense::hover());
        draw_icon(ui.painter(), icon_rect, icon, palette.text_muted);
        ui.add_space(10.0);
        ui.label(RichText::new(title).size(16.0).strong().color(palette.text_primary));
        if let Some(sub) = subtitle {
            ui.add_space(4.0);
            ui.label(RichText::new(sub).size(13.0).color(palette.text_secondary));
        }
        ui.add_space(16.0);
    });
}

pub fn error_banner(
    ui: &mut egui::Ui,
    msg: &str,
    retry_label: Option<&str>,
    palette: Palette,
) -> bool {
    let mut clicked = false;
    egui::Frame::new()
        .fill(palette.danger.gamma_multiply(0.14))
        .stroke(Stroke::new(1.0, palette.danger.gamma_multiply(0.45)))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(12))
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(msg).size(13.0).color(palette.text_primary));
                if let Some(lbl) = retry_label
                    && secondary_button(ui, lbl, palette).clicked()
                {
                    clicked = true;
                }
            });
        });
    clicked
}

pub fn loading_spinner(ui: &mut egui::Ui, label: &str, palette: Palette) {
    ui.vertical_centered(|ui| {
        ui.add_space(40.0);
        ui.spinner();
        if !label.is_empty() {
            ui.add_space(8.0);
            ui.label(RichText::new(label).size(13.0).color(palette.text_secondary));
        }
    });
}

pub fn responsive_grid_columns(avail_width: f32, min_card_width: f32, gap: f32) -> usize {
    let usable = (avail_width + gap).max(min_card_width);
    ((usable / (min_card_width + gap)).floor() as usize).clamp(1, 6)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_timestamps_urls_hashtags_and_mentions() {
        let segs = parse_rich_segments("Intro 0:15 and 1:02:03 https://youtu.be/abc12345678 #rust @yt");
        assert!(segs.iter().any(|s| matches!(s, RichSegment::Timestamp { secs, .. } if (*secs - 15.0).abs() < 0.01)));
        assert!(segs.iter().any(|s| matches!(s, RichSegment::Timestamp { secs, .. } if (*secs - 3723.0).abs() < 0.01)));
        assert!(segs.iter().any(|s| matches!(s, RichSegment::Url(u) if u == "https://youtu.be/abc12345678")));
        assert!(segs.iter().any(|s| matches!(s, RichSegment::Hashtag(h) if h == "#rust")));
        assert!(segs.iter().any(|s| matches!(s, RichSegment::Mention(m) if m == "@yt")));
    }

    #[test]
    fn formats_time_and_bytes() {
        assert_eq!(format_time_secs(65.0), "1:05");
        assert_eq!(format_time_secs(3661.0), "1:01:01");
        assert_eq!(format_bytes(1536 * 1024), "1.5 MB");
    }
}
