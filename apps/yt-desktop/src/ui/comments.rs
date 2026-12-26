use crate::i18n::{tr, tr_str};
use crate::icons::{Icon, draw_icon};
use crate::image_cache::ImageCache;
use crate::state::{AppEvent, Route};
use crate::theme::Palette;
use crate::ui::shared::{self, RichSegment, RichTextAction, UiEnv};
use eframe::egui::{
    self, Color32, CornerRadius, CursorIcon, FontId, Margin, Rect, RichText, Sense, Stroke,
    StrokeKind, Vec2, pos2,
};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use yt_core::{Comment, CommentPage};

const MAX_COMMENTS: usize = 200;
const MAX_REPLIES_PER_THREAD: usize = 100;
const MAX_RICH_CACHE_ENTRIES: usize = 512;
const CLAMP_MAX_LINES: usize = 4;
const CLAMP_MAX_CHARS: usize = 240;

type RichLinesCache = HashMap<String, [Option<Vec<Vec<RichSegment>>>; 2]>;

static NEXT_INSTANCE_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Default)]
struct ReplyThreadState {
    items: Vec<Comment>,
    continuation: Option<String>,
    loading: bool,
    expanded: bool,
}

struct CommentsEvent {
    instance_id: u64,
    load_seq: u64,
    kind: CommentsEventKind,
}

enum CommentsEventKind {
    InitialLoaded(Result<CommentPage, String>),
    MoreLoaded(Result<CommentPage, String>),
    RepliesLoaded {
        parent_id: String,
        append: bool,
        res: Result<CommentPage, String>,
    },
    CreateDone {
        temp_id: String,
        submitted_text: String,
        res: Result<(Option<String>, Option<CommentPage>), String>,
    },
    ReplyDone {
        parent_id: String,
        reply_params: String,
        prefill_author: String,
        temp_id: String,
        submitted_text: String,
        res: Result<(Option<String>, Option<CommentPage>), String>,
    },
    EditDone {
        comment_id: String,
        update_params: String,
        prev_text: String,
        new_text: String,
        res: Result<(), String>,
    },
    DeleteDone {
        comment_id: String,
        res: Result<(), String>,
    },
    VoteDone {
        comment_id: String,
        prev_vote: i8,
        prev_likes: String,
        res: Result<(), String>,
    },
}

enum UiAction {
    SwitchSort(usize),
    Retry,
    SubmitTop,
    LoadMore,
    NavigateChannel(String),
    ToggleExpand(String),
    Vote {
        comment_id: String,
        target_like: bool,
        like_token: Option<String>,
        unlike_token: Option<String>,
        dislike_token: Option<String>,
        undislike_token: Option<String>,
        current_vote: i8,
        current_likes: String,
    },
    StartReply {
        parent_id: String,
        reply_params: String,
        prefill_author: String,
        is_reply_target: bool,
    },
    SubmitReply {
        parent_id: String,
        reply_params: String,
        prefill_author: String,
        parent_replies_token: Option<String>,
    },
    CancelReply,
    StartEdit {
        comment_id: String,
        edit_params: String,
        initial_text: String,
    },
    SubmitEdit {
        comment_id: String,
        edit_params: String,
    },
    CancelEdit,
    PromptDelete(String),
    ConfirmDelete {
        comment_id: String,
        delete_token: String,
    },
    CancelDelete,
    ToggleReplies {
        parent_id: String,
        replies_token: Option<String>,
    },
    LoadMoreReplies {
        parent_id: String,
        token: String,
    },
    OpenAuthModal,
}

pub struct CommentsState {
    instance_id: u64,
    owner_key: String,
    initial_token: Option<String>,
    synced_auth_ver: u64,
    load_seq: u64,
    nonce: u64,
    loading: bool,
    loading_more: bool,
    error: Option<String>,
    count_text: Option<String>,
    comments: Vec<Comment>,
    continuation: Option<String>,
    sort_tokens: Vec<(String, String)>,
    active_sort: usize,
    create_params: Option<String>,
    is_post: bool,
    top_composer_text: String,
    top_submitting: bool,
    replying_to: Option<(String, String, String)>,
    reply_text: String,
    reply_submitting: bool,
    focus_reply_input: bool,
    editing: Option<(String, String)>,
    edit_text: String,
    edit_submitting: bool,
    focus_edit_input: bool,
    confirm_delete_id: Option<String>,
    deleting_ids: HashSet<String>,
    expanded_comments: HashSet<String>,
    replies: HashMap<String, ReplyThreadState>,
    voted: HashMap<String, i8>,
    voting_inflight: HashSet<String>,
    deleted_ids: HashSet<String>,
    cached_rich_lines: RichLinesCache,
    cached_heights: HashMap<String, f32>,
    cached_layout_width: f32,
}

impl Default for CommentsState {
    fn default() -> Self {
        Self::new()
    }
}

impl CommentsState {
    pub fn new() -> Self {
        Self {
            instance_id: NEXT_INSTANCE_ID.fetch_add(1, Ordering::Relaxed),
            owner_key: String::new(),
            initial_token: None,
            synced_auth_ver: u64::MAX,
            load_seq: 0,
            nonce: 0,
            loading: false,
            loading_more: false,
            error: None,
            count_text: None,
            comments: Vec::new(),
            continuation: None,
            sort_tokens: Vec::new(),
            active_sort: 0,
            create_params: None,
            is_post: false,
            top_composer_text: String::new(),
            top_submitting: false,
            replying_to: None,
            reply_text: String::new(),
            reply_submitting: false,
            focus_reply_input: false,
            editing: None,
            edit_text: String::new(),
            edit_submitting: false,
            focus_edit_input: false,
            confirm_delete_id: None,
            deleting_ids: HashSet::new(),
            expanded_comments: HashSet::new(),
            replies: HashMap::new(),
            voted: HashMap::new(),
            voting_inflight: HashSet::new(),
            deleted_ids: HashSet::new(),
            cached_rich_lines: HashMap::new(),
            cached_heights: HashMap::new(),
            cached_layout_width: 0.0,
        }
    }

    pub fn sync_source(
        &mut self,
        owner_key: &str,
        token: Option<&str>,
        is_post: bool,
        env: &UiEnv<'_>,
    ) {
        let norm = token.map(str::trim).filter(|t| !t.is_empty());
        let auth_ver = env.auth.version;

        let owner_changed = self.owner_key != owner_key || self.is_post != is_post;
        let token_changed = self.initial_token.as_deref() != norm;
        let auth_changed = self.synced_auth_ver != auth_ver;

        if !owner_changed && !token_changed && !auth_changed {
            return;
        }

        if owner_changed {
            self.reset_all();
            self.owner_key = owner_key.to_string();
            self.is_post = is_post;
        } else {
            self.reset_feed_state();
        }

        self.initial_token = norm.map(str::to_string);
        self.synced_auth_ver = auth_ver;

        if let Some(tok) = norm {
            self.active_sort = 0;
            self.start_initial_load(tok.to_string(), env);
        } else {
            self.bump_seq();
            self.loading = false;
            self.loading_more = false;
        }
    }

    pub fn handle_custom_event(&mut self, ev: &dyn std::any::Any, env: &mut UiEnv<'_>) -> bool {
        let Some(event) = ev.downcast_ref::<CommentsEvent>() else {
            return false;
        };
        if event.instance_id != self.instance_id {
            return false;
        }
        if event.load_seq != self.load_seq {
            return true;
        }

        match &event.kind {
            CommentsEventKind::InitialLoaded(res) => {
                self.loading = false;
                self.loading_more = false;
                match res {
                    Ok(page) => {
                        self.error = None;
                        self.apply_initial_page(page);
                    }
                    Err(err) => {
                        self.error = Some(err.clone());
                    }
                }
            }
            CommentsEventKind::MoreLoaded(res) => {
                self.loading_more = false;
                match res {
                    Ok(page) => {
                        self.error = None;
                        self.append_comments_page(page);
                    }
                    Err(err) => {
                        self.error = Some(err.clone());
                        env.toast_err(err.clone());
                    }
                }
            }
            CommentsEventKind::RepliesLoaded {
                parent_id,
                append,
                res,
            } => {
                self.cached_heights.remove(parent_id);
                if let Some(thread) = self.replies.get_mut(parent_id) {
                    thread.loading = false;
                    match res {
                        Ok(page) => {
                            self.error = None;
                            apply_replies_page(
                                thread,
                                page,
                                *append,
                                &self.deleted_ids,
                                &self.voted,
                            );
                        }
                        Err(err) => {
                            self.error = Some(err.clone());
                            env.toast_err(err.clone());
                        }
                    }
                }
            }
            CommentsEventKind::CreateDone {
                temp_id,
                submitted_text,
                res,
            } => {
                self.top_submitting = false;
                self.cached_rich_lines.remove(temp_id);
                self.cached_heights.clear();
                match res {
                    Ok((new_id, refreshed_page)) => {
                        self.error = None;
                        if let Some(real_id) = new_id
                            && let Some(c) = self.comments.iter_mut().find(|c| c.id == *temp_id)
                        {
                            c.id = real_id.clone();
                        }
                        let target_id = new_id.as_deref().unwrap_or(temp_id.as_str()).to_string();
                        if let Some(page) = refreshed_page {
                            let created_copy =
                                self.comments.iter().find(|c| c.id == target_id).cloned();
                            self.apply_refreshed_top_page(page, created_copy);
                        }
                        env.toast(env.tr("Submitted"));
                    }
                    Err(err) => {
                        self.comments.retain(|c| c.id != *temp_id);
                        if self.top_composer_text.trim().is_empty() {
                            self.top_composer_text = submitted_text.clone();
                        }
                        self.error = Some(err.clone());
                        env.toast_err(err.clone());
                    }
                }
            }
            CommentsEventKind::ReplyDone {
                parent_id,
                reply_params,
                prefill_author,
                temp_id,
                submitted_text,
                res,
            } => {
                self.reply_submitting = false;
                self.cached_rich_lines.remove(temp_id);
                self.cached_heights.remove(parent_id);
                match res {
                    Ok((new_id, refreshed_page)) => {
                        self.error = None;
                        let target_id = new_id.as_deref().unwrap_or(temp_id.as_str()).to_string();
                        if let Some(thread) = self.replies.get_mut(parent_id) {
                            if let Some(real_id) = new_id
                                && let Some(r) = thread.items.iter_mut().find(|r| r.id == *temp_id)
                            {
                                r.id = real_id.clone();
                            }
                            if let Some(page) = refreshed_page {
                                let created_copy =
                                    thread.items.iter().find(|r| r.id == target_id).cloned();
                                merge_refreshed_replies_page(
                                    thread,
                                    page,
                                    created_copy,
                                    &self.deleted_ids,
                                    &self.voted,
                                );
                            }
                        }
                        if self
                            .replying_to
                            .as_ref()
                            .is_some_and(|(pid, _, _)| pid == parent_id)
                        {
                            self.replying_to = None;
                        }
                        env.toast(env.tr("Submitted"));
                    }
                    Err(err) => {
                        if let Some(thread) = self.replies.get_mut(parent_id) {
                            thread.items.retain(|r| r.id != *temp_id);
                            if thread.items.is_empty() && !thread.loading {
                                thread.expanded = false;
                            }
                        }
                        self.replying_to = Some((
                            parent_id.clone(),
                            reply_params.clone(),
                            prefill_author.clone(),
                        ));
                        if self.reply_text.trim().is_empty() {
                            self.reply_text = submitted_text.clone();
                        }
                        self.error = Some(err.clone());
                        env.toast_err(err.clone());
                    }
                }
            }
            CommentsEventKind::EditDone {
                comment_id,
                update_params,
                prev_text,
                new_text,
                res,
            } => {
                self.edit_submitting = false;
                match res {
                    Ok(()) => {
                        self.error = None;
                        self.set_comment_text(comment_id, new_text);
                        if self
                            .editing
                            .as_ref()
                            .is_some_and(|(eid, _)| eid == comment_id)
                        {
                            self.editing = None;
                            self.edit_text.clear();
                        }
                        env.toast(env.tr("Saved"));
                    }
                    Err(err) => {
                        self.set_comment_text(comment_id, prev_text);
                        self.editing = Some((comment_id.clone(), update_params.clone()));
                        self.edit_text = new_text.clone();
                        self.error = Some(err.clone());
                        env.toast_err(err.clone());
                    }
                }
            }
            CommentsEventKind::DeleteDone { comment_id, res } => {
                self.deleting_ids.remove(comment_id);
                match res {
                    Ok(()) => {
                        self.error = None;
                        self.remove_comment_entry(comment_id);
                        if self
                            .replying_to
                            .as_ref()
                            .is_some_and(|(pid, _, _)| pid == comment_id)
                        {
                            self.replying_to = None;
                            self.reply_text.clear();
                        }
                        if self
                            .editing
                            .as_ref()
                            .is_some_and(|(eid, _)| eid == comment_id)
                        {
                            self.editing = None;
                            self.edit_text.clear();
                        }
                        if self.confirm_delete_id.as_deref() == Some(comment_id.as_str()) {
                            self.confirm_delete_id = None;
                        }
                        env.toast(env.tr("Comment deleted"));
                    }
                    Err(err) => {
                        self.deleted_ids.remove(comment_id);
                        self.cached_heights.clear();
                        self.error = Some(err.clone());
                        env.toast_err(err.clone());
                    }
                }
            }
            CommentsEventKind::VoteDone {
                comment_id,
                prev_vote,
                prev_likes,
                res,
            } => {
                self.voting_inflight.remove(comment_id);
                if let Err(err) = res {
                    self.voted.insert(comment_id.clone(), *prev_vote);
                    self.apply_vote_to_entry(comment_id, *prev_vote, prev_likes.clone());
                    self.error = Some(err.clone());
                    env.toast_err(err.clone());
                }
            }
        }

        true
    }

    pub fn show(&mut self, ui: &mut egui::Ui, max_duration: Option<f64>, env: &mut UiEnv<'_>) {
        let palette = env.palette;
        let lang = env.lang().to_string();
        let mut actions = Vec::new();
        let mut rich_actions = Vec::new();

        let section_id = (
            "comments_section",
            self.instance_id,
            egui::Id::unique(&self.owner_key),
        );
        ui.push_id(section_id, |ui| {
            self.render_header(ui, &lang, palette, &mut actions);
            ui.add_space(8.0);

            let comments_enabled = self.initial_token.is_some()
                || self.create_params.is_some()
                || !self.comments.is_empty();
            let can_compose_top = comments_enabled
                && (self.create_params.is_some() || (!self.is_post && !self.owner_key.is_empty()));

            if can_compose_top {
                self.render_top_composer(ui, env, palette, &mut actions);
                ui.add_space(10.0);
            }

            if let Some(err) = &self.error {
                let retry_lbl = if self.initial_token.is_some() || !self.sort_tokens.is_empty() {
                    Some(tr(&lang, "Retry"))
                } else {
                    None
                };
                if shared::error_banner(ui, err, retry_lbl, palette) {
                    actions.push(UiAction::Retry);
                }
                ui.add_space(8.0);
            }

            let visible_count = self
                .comments
                .iter()
                .filter(|c| !self.deleted_ids.contains(&c.id))
                .count();

            if self.loading && visible_count == 0 {
                shared::loading_spinner(ui, tr(&lang, "Loading..."), palette);
                return;
            }

            if !comments_enabled && visible_count == 0 {
                let msg = if self.is_post {
                    tr(&lang, "Comments are unavailable for this post.")
                } else {
                    tr(&lang, "Comments are turned off.")
                };
                ui.label(RichText::new(msg).size(13.0).color(palette.text_secondary));
                return;
            }

            if visible_count == 0 && self.error.is_none() {
                ui.label(
                    RichText::new(tr(&lang, "No comments."))
                        .size(13.0)
                        .color(palette.text_secondary),
                );
                return;
            }

            let allow_timestamps = !self.is_post;
            let comments = &self.comments;
            let replies = &self.replies;
            let expanded_comments = &self.expanded_comments;
            let voted = &self.voted;
            let voting_inflight = &self.voting_inflight;
            let deleted_ids = &self.deleted_ids;
            let deleting_ids = &self.deleting_ids;
            let replying_to = &self.replying_to;
            let reply_submitting = self.reply_submitting;
            let reply_text = &mut self.reply_text;
            let focus_reply_input = &mut self.focus_reply_input;
            let editing = &self.editing;
            let edit_submitting = self.edit_submitting;
            let edit_text = &mut self.edit_text;
            let focus_edit_input = &mut self.focus_edit_input;
            let confirm_delete_id = &self.confirm_delete_id;
            let avail_w = ui.available_width();
            if (avail_w - self.cached_layout_width).abs() > 2.0 {
                self.cached_heights.clear();
                self.cached_layout_width = avail_w;
            }
            let clip = ui.clip_rect();
            let vis_top = clip.top() - 80.0;
            let vis_bottom = clip.bottom() + 80.0;
            let item_spacing_y = ui.spacing().item_spacing.y;
            let cached_heights = &mut self.cached_heights;
            let cached_rich_lines = &mut self.cached_rich_lines;

            let view_ctx = CommentViewCtx {
                lang: &lang,
                palette,
                images: env.images,
                max_duration,
                allow_timestamps,
                expanded_comments,
                voted,
                voting_inflight,
                deleted_ids,
                deleting_ids,
                editing,
                edit_submitting,
                confirm_delete_id,
            };

            let mut rendered_idx = 0usize;
            for (idx, comment) in comments.iter().enumerate() {
                if deleted_ids.contains(&comment.id) {
                    continue;
                }
                let is_first = rendered_idx == 0;
                rendered_idx += 1;

                let has_active_input = replying_to
                    .as_ref()
                    .is_some_and(|(pid, _, _)| *pid == comment.id)
                    || editing.as_ref().is_some_and(|(eid, _)| {
                        *eid == comment.id
                            || replies
                                .get(&comment.id)
                                .is_some_and(|t| t.items.iter().any(|r| r.id == *eid))
                    });

                let start_y = ui.cursor().top();
                if !has_active_input
                    && !comment.id.is_empty()
                    && let Some(&h) = cached_heights.get(&comment.id)
                    && (start_y + h + item_spacing_y < vis_top || start_y > vis_bottom)
                {
                    ui.allocate_exact_size(Vec2::new(avail_w.max(1.0), h), Sense::hover());
                    continue;
                }

                if !is_first {
                    ui.add_space(6.0);
                    let line_rect = ui.allocate_space(Vec2::new(ui.available_width(), 1.0)).1;
                    ui.painter().line_segment(
                        [
                            pos2(line_rect.left(), line_rect.center().y),
                            pos2(line_rect.right(), line_rect.center().y),
                        ],
                        Stroke::new(1.0, palette.border.gamma_multiply(0.55)),
                    );
                    ui.add_space(6.0);
                }

                ui.push_id(("comment", idx, &comment.id), |ui| {
                    let row_target = CommentRowTarget {
                        parent_id: &comment.id,
                        parent_reply_params: comment.reply_params.as_deref(),
                        is_reply: false,
                    };
                    render_comment_item(
                        ui,
                        comment,
                        &row_target,
                        &view_ctx,
                        cached_rich_lines,
                        edit_text,
                        focus_edit_input,
                        &mut actions,
                        &mut rich_actions,
                    );

                    if let Some((pid, rparams, prefill_author)) = replying_to
                        && *pid == comment.id
                    {
                        egui::Frame::new()
                            .inner_margin(Margin {
                                left: 40,
                                right: 0,
                                top: 2,
                                bottom: 0,
                            })
                            .show(ui, |ui| {
                                render_reply_composer(
                                    ui,
                                    &comment.id,
                                    rparams,
                                    prefill_author,
                                    comment.replies_token.as_deref(),
                                    reply_text,
                                    reply_submitting,
                                    focus_reply_input,
                                    &lang,
                                    palette,
                                    &mut actions,
                                );
                            });
                    }

                    let thread = replies.get(&comment.id);
                    let local_visible_replies = thread.map_or(0, |t| {
                        t.items
                            .iter()
                            .filter(|r| !deleted_ids.contains(&r.id))
                            .count()
                    });
                    let has_replies_control =
                        comment.replies_token.is_some() || local_visible_replies > 0;

                    if has_replies_control {
                        let is_expanded = thread.is_some_and(|t| t.expanded);
                        egui::Frame::new()
                            .inner_margin(Margin {
                                left: 40,
                                right: 0,
                                top: 2,
                                bottom: 0,
                            })
                            .show(ui, |ui| {
                                let toggle_label = format_replies_toggle_label(
                                    &lang,
                                    is_expanded,
                                    &comment.reply_count,
                                    local_visible_replies,
                                );
                                let toggle_icon = if is_expanded {
                                    Icon::ChevronUp
                                } else {
                                    Icon::ChevronDown
                                };
                                if compact_accent_toggle(ui, toggle_icon, &toggle_label, palette)
                                    .clicked()
                                {
                                    actions.push(UiAction::ToggleReplies {
                                        parent_id: comment.id.clone(),
                                        replies_token: comment.replies_token.clone(),
                                    });
                                }

                                if is_expanded && let Some(thread) = thread {
                                    ui.add_space(4.0);
                                    let frame_resp = egui::Frame::new()
                                        .inner_margin(Margin {
                                            left: 12,
                                            right: 0,
                                            top: 4,
                                            bottom: 4,
                                        })
                                        .show(ui, |ui| {
                                            if thread.loading && local_visible_replies == 0 {
                                                ui.horizontal(|ui| {
                                                    ui.spinner();
                                                    ui.label(
                                                        RichText::new(tr(&lang, "Loading..."))
                                                            .size(12.5)
                                                            .color(palette.text_secondary),
                                                    );
                                                });
                                            }

                                            let mut rep_rendered = 0usize;
                                            for (ridx, rep) in thread.items.iter().enumerate() {
                                                if deleted_ids.contains(&rep.id) {
                                                    continue;
                                                }
                                                if rep_rendered > 0 {
                                                    ui.add_space(6.0);
                                                }
                                                rep_rendered += 1;
                                                ui.push_id(("reply", ridx, &rep.id), |ui| {
                                                    let rep_target = CommentRowTarget {
                                                        parent_id: &comment.id,
                                                        parent_reply_params: comment
                                                            .reply_params
                                                            .as_deref(),
                                                        is_reply: true,
                                                    };
                                                    render_comment_item(
                                                        ui,
                                                        rep,
                                                        &rep_target,
                                                        &view_ctx,
                                                        cached_rich_lines,
                                                        edit_text,
                                                        focus_edit_input,
                                                        &mut actions,
                                                        &mut rich_actions,
                                                    );
                                                });
                                            }

                                            if let Some(next_tok) = &thread.continuation
                                                && thread.items.len() < MAX_REPLIES_PER_THREAD
                                            {
                                                ui.add_space(6.0);
                                                let more_lbl = if thread.loading {
                                                    tr(&lang, "Loading...")
                                                } else {
                                                    tr(&lang, "Load more")
                                                };
                                                let clicked = ui
                                                    .add_enabled_ui(!thread.loading, |ui| {
                                                        shared::secondary_button(
                                                            ui, more_lbl, palette,
                                                        )
                                                        .clicked()
                                                    })
                                                    .inner;
                                                if clicked {
                                                    actions.push(UiAction::LoadMoreReplies {
                                                        parent_id: comment.id.clone(),
                                                        token: next_tok.clone(),
                                                    });
                                                }
                                            }
                                        })
                                        .response;

                                    let border_x = frame_resp.rect.left() + 2.0;
                                    ui.painter().line_segment(
                                        [
                                            pos2(border_x, frame_resp.rect.top() + 2.0),
                                            pos2(border_x, frame_resp.rect.bottom() - 2.0),
                                        ],
                                        Stroke::new(2.0, palette.border),
                                    );
                                }
                            });
                    }
                });

                if !comment.id.is_empty() {
                    let h = (ui.cursor().top() - start_y - item_spacing_y).max(1.0);
                    if let Some(entry) = cached_heights.get_mut(&comment.id) {
                        *entry = h;
                    } else {
                        cached_heights.insert(comment.id.clone(), h);
                    }
                }
            }

            if self.continuation.is_some() && self.comments.len() < MAX_COMMENTS {
                ui.add_space(12.0);
                ui.vertical_centered(|ui| {
                    let lbl = if self.loading_more {
                        tr(&lang, "Loading more...")
                    } else {
                        tr(&lang, "Load more")
                    };
                    let clicked = ui
                        .add_enabled_ui(!self.loading_more && !self.loading, |ui| {
                            shared::secondary_button(ui, lbl, palette).clicked()
                        })
                        .inner;
                    if clicked {
                        actions.push(UiAction::LoadMore);
                    }
                });
            }
        });

        for rich in rich_actions {
            env.handle_rich_action(rich);
        }
        for action in actions {
            self.execute_action(action, env);
        }
    }

    fn render_header(
        &self,
        ui: &mut egui::Ui,
        lang: &str,
        palette: Palette,
        actions: &mut Vec<UiAction>,
    ) {
        ui.horizontal_wrapped(|ui| {
            let heading = match self.count_text.as_deref().map(str::trim) {
                Some(cnt) if !cnt.is_empty() => format!("{} ({cnt})", tr(lang, "Comments")),
                _ => tr(lang, "Comments").to_string(),
            };
            ui.label(
                RichText::new(heading)
                    .size(16.0)
                    .strong()
                    .color(palette.text_primary),
            );

            if !self.sort_tokens.is_empty() {
                ui.add_space(8.0);
                for (idx, (label, _)) in self.sort_tokens.iter().enumerate() {
                    let selected = idx == self.active_sort;
                    let text = tr_str(lang, label);
                    if shared::pill_chip(ui, text, selected, palette).clicked()
                        && (!selected || self.error.is_some())
                    {
                        actions.push(UiAction::SwitchSort(idx));
                    }
                }
            }
        });
    }

    fn render_top_composer(
        &mut self,
        ui: &mut egui::Ui,
        env: &UiEnv<'_>,
        palette: Palette,
        actions: &mut Vec<UiAction>,
    ) {
        if !env.auth.has_web {
            if shared::secondary_button(ui, env.tr("Sign in to comment"), palette).clicked() {
                actions.push(UiAction::OpenAuthModal);
            }
            return;
        }

        let (acc_name, acc_avatar) = env
            .auth
            .account
            .as_ref()
            .map(|a| (a.name.as_str(), a.avatar.as_deref()))
            .unwrap_or((env.tr("You"), None));

        ui.horizontal_top(|ui| {
            let _ = shared::draw_avatar(ui, acc_avatar, acc_name, 32.0, env.images, palette);
            ui.add_space(4.0);
            ui.vertical(|ui| {
                let edit_resp = ui.add_enabled(
                    !self.top_submitting,
                    egui::TextEdit::multiline(&mut self.top_composer_text)
                        .desired_rows(2)
                        .desired_width(f32::INFINITY)
                        .hint_text(env.tr("Add a comment...")),
                );

                let has_text = !self.top_composer_text.trim().is_empty();
                if edit_resp.has_focus() && has_text && !self.top_submitting && is_ctrl_enter(ui) {
                    actions.push(UiAction::SubmitTop);
                }

                ui.add_space(6.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let submit_lbl = if self.top_submitting {
                        env.tr("Loading...")
                    } else {
                        env.tr("Comment")
                    };
                    let submit_clicked = ui
                        .add_enabled_ui(!self.top_submitting && has_text, |ui| {
                            shared::primary_button(ui, submit_lbl, palette).clicked()
                        })
                        .inner;
                    if submit_clicked {
                        actions.push(UiAction::SubmitTop);
                    }

                    if !self.top_composer_text.is_empty()
                        && !self.top_submitting
                        && shared::secondary_button(ui, env.tr("Cancel"), palette).clicked()
                    {
                        self.top_composer_text.clear();
                    }
                });
            });
        });
    }

    fn execute_action(&mut self, action: UiAction, env: &mut UiEnv<'_>) {
        match action {
            UiAction::OpenAuthModal => {
                env.auth.show_modal = true;
            }
            UiAction::NavigateChannel(channel_id) => {
                env.navigate(Route::Channel { channel_id });
            }
            UiAction::ToggleExpand(comment_id) => {
                self.invalidate_comment_height(&comment_id);
                if !self.expanded_comments.remove(&comment_id) {
                    self.expanded_comments.insert(comment_id);
                }
            }
            UiAction::SwitchSort(idx) => {
                let Some((_, tok)) = self.sort_tokens.get(idx).cloned() else {
                    return;
                };
                self.active_sort = idx;
                self.reset_feed_state();
                self.start_initial_load(tok, env);
            }
            UiAction::Retry => {
                let tok = self
                    .sort_tokens
                    .get(self.active_sort)
                    .map(|(_, t)| t.clone())
                    .or_else(|| self.initial_token.clone());
                if let Some(tok) = tok {
                    self.error = None;
                    self.start_initial_load(tok, env);
                }
            }
            UiAction::SubmitTop => {
                self.submit_top_comment(env);
            }
            UiAction::LoadMore => {
                if self.loading_more || self.loading || self.comments.len() >= MAX_COMMENTS {
                    return;
                }
                let Some(tok) = self.continuation.clone() else {
                    return;
                };
                self.loading_more = true;
                self.error = None;
                let instance_id = self.instance_id;
                let load_seq = self.load_seq;
                let svc = env.svc.clone();
                svc.rt.clone().spawn(async move {
                    let res = svc.yt.comments(&tok).await.map_err(|e| e.to_string());
                    svc.emit(AppEvent::Custom(Box::new(CommentsEvent {
                        instance_id,
                        load_seq,
                        kind: CommentsEventKind::MoreLoaded(res),
                    })));
                });
            }
            UiAction::Vote {
                comment_id,
                target_like,
                like_token,
                unlike_token,
                dislike_token,
                undislike_token,
                current_vote,
                current_likes,
            } => {
                if !env.auth.has_web {
                    env.auth.show_modal = true;
                    return;
                }
                if self.voting_inflight.contains(&comment_id) {
                    return;
                }
                let (tok_opt, next_vote, next_likes, unavail_msg) = if target_like {
                    let is_liked = current_vote == 1;
                    let tok = if is_liked { unlike_token } else { like_token };
                    let next = if is_liked { 0 } else { 1 };
                    let delta = if next == 1 { 1 } else { -1 };
                    let likes = adjust_simple_like_text(&current_likes, delta);
                    (
                        tok,
                        next,
                        likes,
                        "Like action is unavailable for this comment.",
                    )
                } else {
                    let is_disliked = current_vote == -1;
                    let tok = if is_disliked {
                        undislike_token
                    } else {
                        dislike_token
                    };
                    let next = if is_disliked { 0 } else { -1 };
                    let likes = if next == -1 && current_vote == 1 {
                        adjust_simple_like_text(&current_likes, -1)
                    } else {
                        current_likes.clone()
                    };
                    (
                        tok,
                        next,
                        likes,
                        "Dislike action is unavailable for this comment.",
                    )
                };

                let Some(tok) = tok_opt else {
                    env.toast_err(env.tr(unavail_msg));
                    return;
                };

                self.voting_inflight.insert(comment_id.clone());
                self.error = None;
                self.voted.insert(comment_id.clone(), next_vote);
                self.apply_vote_to_entry(&comment_id, next_vote, next_likes);

                let instance_id = self.instance_id;
                let load_seq = self.load_seq;
                let svc = env.svc.clone();
                svc.rt.clone().spawn(async move {
                    let res = svc.yt.comment_action(&tok).await.map_err(|e| e.to_string());
                    svc.emit(AppEvent::Custom(Box::new(CommentsEvent {
                        instance_id,
                        load_seq,
                        kind: CommentsEventKind::VoteDone {
                            comment_id,
                            prev_vote: current_vote,
                            prev_likes: current_likes,
                            res,
                        },
                    })));
                });
            }
            UiAction::StartReply {
                parent_id,
                reply_params,
                prefill_author,
                is_reply_target,
            } => {
                if !env.auth.has_web {
                    env.auth.show_modal = true;
                    return;
                }
                if let Some((old_pid, _, _)) = &self.replying_to {
                    let old = old_pid.clone();
                    self.cached_heights.remove(&old);
                }
                self.cached_heights.remove(&parent_id);
                let toggling_same = !is_reply_target
                    && self
                        .replying_to
                        .as_ref()
                        .is_some_and(|(pid, _, pref)| *pid == parent_id && pref.is_empty());
                if toggling_same {
                    self.replying_to = None;
                    self.reply_text.clear();
                } else {
                    let prefill = if is_reply_target {
                        format_reply_prefill(&prefill_author)
                    } else {
                        String::new()
                    };
                    self.reply_text = prefill;
                    self.replying_to = Some((parent_id, reply_params, prefill_author));
                    self.focus_reply_input = true;
                }
            }
            UiAction::SubmitReply {
                parent_id,
                reply_params,
                prefill_author,
                parent_replies_token,
            } => {
                self.submit_reply(
                    parent_id,
                    reply_params,
                    prefill_author,
                    parent_replies_token,
                    env,
                );
            }
            UiAction::CancelReply => {
                if let Some((old_pid, _, _)) = self.replying_to.take() {
                    self.cached_heights.remove(&old_pid);
                }
                self.reply_text.clear();
            }
            UiAction::StartEdit {
                comment_id,
                edit_params,
                initial_text,
            } => {
                if let Some(old_cid) = self.confirm_delete_id.take() {
                    self.invalidate_comment_height(&old_cid);
                }
                if let Some((old_eid, _)) = self.editing.take() {
                    self.invalidate_comment_height(&old_eid);
                }
                self.invalidate_comment_height(&comment_id);
                self.editing = Some((comment_id, edit_params));
                self.edit_text = initial_text;
                self.focus_edit_input = true;
            }
            UiAction::SubmitEdit {
                comment_id,
                edit_params,
            } => {
                let new_text = self.edit_text.trim().to_string();
                if new_text.is_empty() || self.edit_submitting {
                    return;
                }
                let prev_text = self.get_comment_text(&comment_id).unwrap_or_default();
                self.edit_submitting = true;
                self.error = None;
                self.set_comment_text(&comment_id, &new_text);

                let instance_id = self.instance_id;
                let load_seq = self.load_seq;
                let svc = env.svc.clone();
                svc.rt.clone().spawn(async move {
                    let res = svc
                        .yt
                        .update_comment(&edit_params, &new_text)
                        .await
                        .map_err(|e| e.to_string());
                    svc.emit(AppEvent::Custom(Box::new(CommentsEvent {
                        instance_id,
                        load_seq,
                        kind: CommentsEventKind::EditDone {
                            comment_id,
                            update_params: edit_params,
                            prev_text,
                            new_text,
                            res,
                        },
                    })));
                });
            }
            UiAction::CancelEdit => {
                if let Some((old_eid, _)) = self.editing.take() {
                    self.invalidate_comment_height(&old_eid);
                }
                self.edit_text.clear();
            }
            UiAction::PromptDelete(comment_id) => {
                if let Some((old_eid, _)) = self.editing.take() {
                    self.invalidate_comment_height(&old_eid);
                }
                if let Some(old_cid) = self.confirm_delete_id.take() {
                    self.invalidate_comment_height(&old_cid);
                }
                self.invalidate_comment_height(&comment_id);
                self.confirm_delete_id = Some(comment_id);
            }
            UiAction::ConfirmDelete {
                comment_id,
                delete_token,
            } => {
                if self.deleting_ids.contains(&comment_id) {
                    return;
                }
                self.deleting_ids.insert(comment_id.clone());
                self.deleted_ids.insert(comment_id.clone());
                self.confirm_delete_id = None;
                self.cached_heights.clear();
                self.error = None;

                let instance_id = self.instance_id;
                let load_seq = self.load_seq;
                let svc = env.svc.clone();
                svc.rt.clone().spawn(async move {
                    let res = svc
                        .yt
                        .delete_comment(&delete_token)
                        .await
                        .map_err(|e| e.to_string());
                    svc.emit(AppEvent::Custom(Box::new(CommentsEvent {
                        instance_id,
                        load_seq,
                        kind: CommentsEventKind::DeleteDone { comment_id, res },
                    })));
                });
            }
            UiAction::CancelDelete => {
                if let Some(old_cid) = self.confirm_delete_id.take() {
                    self.invalidate_comment_height(&old_cid);
                }
            }
            UiAction::ToggleReplies {
                parent_id,
                replies_token,
            } => {
                self.cached_heights.remove(&parent_id);
                let needs_fetch = {
                    let thread = self.replies.entry(parent_id.clone()).or_default();
                    if thread.expanded {
                        thread.expanded = false;
                        false
                    } else {
                        thread.expanded = true;
                        let should_load =
                            thread.items.is_empty() && !thread.loading && replies_token.is_some();
                        if should_load {
                            thread.loading = true;
                        }
                        should_load
                    }
                };
                if needs_fetch && let Some(tok) = replies_token {
                    self.fetch_replies(parent_id, tok, false, env);
                }
            }
            UiAction::LoadMoreReplies { parent_id, token } => {
                self.cached_heights.remove(&parent_id);
                let should_load = {
                    let thread = self.replies.entry(parent_id.clone()).or_default();
                    if thread.loading || thread.items.len() >= MAX_REPLIES_PER_THREAD {
                        false
                    } else {
                        thread.loading = true;
                        true
                    }
                };
                if should_load {
                    self.fetch_replies(parent_id, token, true, env);
                }
            }
        }
    }

    fn submit_top_comment(&mut self, env: &mut UiEnv<'_>) {
        let txt = self.top_composer_text.trim().to_string();
        if txt.is_empty() || self.top_submitting {
            return;
        }
        if !env.auth.has_web {
            env.auth.show_modal = true;
            return;
        }
        self.top_submitting = true;
        self.error = None;

        let temp_id = self.next_temp_id("top");
        let created = build_optimistic_comment(temp_id.clone(), txt.clone(), env);
        self.comments.insert(0, created);
        if self.comments.len() > MAX_COMMENTS {
            self.comments.truncate(MAX_COMMENTS);
        }
        self.cached_heights.clear();
        self.top_composer_text.clear();

        let owner_key = self.owner_key.clone();
        let server_params = self.create_params.clone();
        let refresh_tok = self.active_refresh_token();
        let instance_id = self.instance_id;
        let load_seq = self.load_seq;
        let svc = env.svc.clone();
        svc.rt.clone().spawn(async move {
            let res = match svc
                .yt
                .create_comment(&owner_key, &txt, server_params.as_deref())
                .await
            {
                Ok(new_id) => {
                    let refreshed = if new_id.is_some()
                        && let Some(rtok) = refresh_tok
                    {
                        svc.yt.comments(&rtok).await.ok()
                    } else {
                        None
                    };
                    Ok((new_id, refreshed))
                }
                Err(e) => Err(e.to_string()),
            };
            svc.emit(AppEvent::Custom(Box::new(CommentsEvent {
                instance_id,
                load_seq,
                kind: CommentsEventKind::CreateDone {
                    temp_id,
                    submitted_text: txt,
                    res,
                },
            })));
        });
    }

    fn submit_reply(
        &mut self,
        parent_id: String,
        reply_params: String,
        prefill_author: String,
        parent_replies_token: Option<String>,
        env: &mut UiEnv<'_>,
    ) {
        let txt = self.reply_text.trim().to_string();
        if txt.is_empty() || self.reply_submitting {
            return;
        }
        if !env.auth.has_web {
            env.auth.show_modal = true;
            return;
        }
        self.reply_submitting = true;
        self.error = None;

        let temp_id = self.next_temp_id("reply");
        let created = build_optimistic_comment(temp_id.clone(), txt.clone(), env);
        self.cached_heights.remove(&parent_id);
        let thread = self.replies.entry(parent_id.clone()).or_default();
        thread.items.push(created);
        thread.expanded = true;
        self.reply_text.clear();

        let instance_id = self.instance_id;
        let load_seq = self.load_seq;
        let svc = env.svc.clone();
        svc.rt.clone().spawn(async move {
            let res = match svc.yt.reply_comment(&reply_params, &txt).await {
                Ok(new_id) => {
                    let refreshed = if new_id.is_some()
                        && let Some(rtok) = parent_replies_token
                    {
                        svc.yt.comments(&rtok).await.ok()
                    } else {
                        None
                    };
                    Ok((new_id, refreshed))
                }
                Err(e) => Err(e.to_string()),
            };
            svc.emit(AppEvent::Custom(Box::new(CommentsEvent {
                instance_id,
                load_seq,
                kind: CommentsEventKind::ReplyDone {
                    parent_id,
                    reply_params,
                    prefill_author,
                    temp_id,
                    submitted_text: txt,
                    res,
                },
            })));
        });
    }

    fn start_initial_load(&mut self, token: String, env: &UiEnv<'_>) {
        self.bump_seq();
        self.loading = true;
        self.loading_more = false;
        self.error = None;
        self.continuation = None;

        let instance_id = self.instance_id;
        let load_seq = self.load_seq;
        let svc = env.svc.clone();
        svc.rt.clone().spawn(async move {
            let res = svc.yt.comments(&token).await.map_err(|e| e.to_string());
            svc.emit(AppEvent::Custom(Box::new(CommentsEvent {
                instance_id,
                load_seq,
                kind: CommentsEventKind::InitialLoaded(res),
            })));
        });
    }

    fn fetch_replies(&self, parent_id: String, token: String, append: bool, env: &UiEnv<'_>) {
        let instance_id = self.instance_id;
        let load_seq = self.load_seq;
        let svc = env.svc.clone();
        svc.rt.clone().spawn(async move {
            let res = svc.yt.comments(&token).await.map_err(|e| e.to_string());
            svc.emit(AppEvent::Custom(Box::new(CommentsEvent {
                instance_id,
                load_seq,
                kind: CommentsEventKind::RepliesLoaded {
                    parent_id,
                    append,
                    res,
                },
            })));
        });
    }

    fn apply_initial_page(&mut self, page: &CommentPage) {
        let mut loaded: Vec<Comment> = page
            .comments
            .iter()
            .filter(|c| !self.deleted_ids.contains(&c.id))
            .cloned()
            .collect();
        apply_vote_overrides(&self.voted, &mut loaded);
        let hit_cap = loaded.len() >= MAX_COMMENTS;
        loaded.truncate(MAX_COMMENTS);
        self.comments = loaded;
        self.cached_heights.clear();
        self.continuation = if hit_cap {
            None
        } else {
            page.continuation.clone()
        };
        if page.count_text.is_some() {
            self.count_text = page.count_text.clone();
        }
        self.update_sort_tokens(page);
        if page.create_comment_params.is_some() {
            self.create_params = page.create_comment_params.clone();
        }
    }

    fn apply_refreshed_top_page(&mut self, page: &CommentPage, created_copy: Option<Comment>) {
        let mut next: Vec<Comment> = page
            .comments
            .iter()
            .filter(|c| !self.deleted_ids.contains(&c.id))
            .cloned()
            .collect();
        if let Some(created) = created_copy
            && !self.deleted_ids.contains(&created.id)
            && !next.iter().any(|c| c.id == created.id)
        {
            next.insert(0, created);
        }
        apply_vote_overrides(&self.voted, &mut next);
        let hit_cap = next.len() >= MAX_COMMENTS;
        next.truncate(MAX_COMMENTS);
        self.comments = next;
        self.cached_heights.clear();
        self.continuation = if hit_cap {
            None
        } else {
            page.continuation.clone()
        };
        if page.count_text.is_some() {
            self.count_text = page.count_text.clone();
        }
        self.update_sort_tokens(page);
        if page.create_comment_params.is_some() {
            self.create_params = page.create_comment_params.clone();
        }
    }

    fn append_comments_page(&mut self, page: &CommentPage) {
        let mut seen: HashSet<String> = self
            .comments
            .iter()
            .filter(|c| !c.id.is_empty())
            .map(|c| c.id.clone())
            .collect();
        for mut c in page.comments.iter().cloned() {
            if self.comments.len() >= MAX_COMMENTS {
                break;
            }
            if self.deleted_ids.contains(&c.id) {
                continue;
            }
            if c.id.is_empty() || seen.insert(c.id.clone()) {
                apply_vote_override_single(&self.voted, &mut c);
                self.comments.push(c);
            }
        }
        self.continuation = if self.comments.len() >= MAX_COMMENTS {
            None
        } else {
            page.continuation.clone()
        };
    }

    fn update_sort_tokens(&mut self, page: &CommentPage) {
        if page.sort_top_token.is_none() && page.sort_new_token.is_none() {
            return;
        }
        let mut next = Vec::with_capacity(2);
        if let Some(tok) = &page.sort_top_token {
            next.push(("Top".to_string(), tok.clone()));
        }
        if let Some(tok) = &page.sort_new_token {
            next.push(("Newest".to_string(), tok.clone()));
        }
        if !next.is_empty() {
            self.sort_tokens = next;
            if self.active_sort >= self.sort_tokens.len() {
                self.active_sort = 0;
            }
        }
    }

    fn active_refresh_token(&self) -> Option<String> {
        self.sort_tokens
            .get(self.active_sort)
            .map(|(_, tok)| tok.clone())
            .or_else(|| self.initial_token.clone())
    }

    fn next_temp_id(&mut self, prefix: &str) -> String {
        self.nonce = self.nonce.wrapping_add(1);
        format!("pending-{prefix}-{}-{}", self.load_seq, self.nonce)
    }

    fn bump_seq(&mut self) {
        self.load_seq = self.load_seq.wrapping_add(1).max(1);
    }

    fn reset_all(&mut self) {
        self.reset_feed_state();
        self.count_text = None;
        self.sort_tokens.clear();
        self.active_sort = 0;
        self.create_params = None;
        self.top_composer_text.clear();
        self.top_submitting = false;
    }

    fn reset_feed_state(&mut self) {
        self.loading = false;
        self.loading_more = false;
        self.error = None;
        self.comments.clear();
        self.continuation = None;
        self.replying_to = None;
        self.reply_text.clear();
        self.reply_submitting = false;
        self.focus_reply_input = false;
        self.editing = None;
        self.edit_text.clear();
        self.edit_submitting = false;
        self.focus_edit_input = false;
        self.confirm_delete_id = None;
        self.deleting_ids.clear();
        self.expanded_comments.clear();
        self.replies.clear();
        self.voted.clear();
        self.voting_inflight.clear();
        self.deleted_ids.clear();
        self.cached_rich_lines.clear();
        self.cached_heights.clear();
    }

    fn invalidate_comment_height(&mut self, comment_id: &str) {
        self.cached_heights.remove(comment_id);
        for (parent_id, thread) in &self.replies {
            if thread.items.iter().any(|r| r.id == comment_id) {
                self.cached_heights.remove(parent_id);
            }
        }
    }

    fn get_comment_text(&self, comment_id: &str) -> Option<String> {
        if let Some(c) = self.comments.iter().find(|c| c.id == comment_id) {
            return Some(c.text.clone());
        }
        for thread in self.replies.values() {
            if let Some(r) = thread.items.iter().find(|r| r.id == comment_id) {
                return Some(r.text.clone());
            }
        }
        None
    }

    fn set_comment_text(&mut self, comment_id: &str, new_text: &str) {
        self.cached_rich_lines.remove(comment_id);
        self.invalidate_comment_height(comment_id);
        if let Some(c) = self.comments.iter_mut().find(|c| c.id == comment_id) {
            c.text = new_text.to_string();
            return;
        }
        for thread in self.replies.values_mut() {
            if let Some(r) = thread.items.iter_mut().find(|r| r.id == comment_id) {
                r.text = new_text.to_string();
                return;
            }
        }
    }

    fn remove_comment_entry(&mut self, comment_id: &str) {
        self.cached_rich_lines.remove(comment_id);
        if let Some(pos) = self.comments.iter().position(|c| c.id == comment_id) {
            self.comments.remove(pos);
            self.replies.remove(comment_id);
            self.cached_heights.clear();
            return;
        }
        for (parent_id, thread) in self.replies.iter_mut() {
            if let Some(pos) = thread.items.iter().position(|r| r.id == comment_id) {
                thread.items.remove(pos);
                self.cached_heights.remove(parent_id);
                return;
            }
        }
    }

    fn apply_vote_to_entry(&mut self, comment_id: &str, vote: i8, likes_text: String) {
        if let Some(c) = self.comments.iter_mut().find(|c| c.id == comment_id) {
            c.is_liked = vote == 1;
            c.is_disliked = vote == -1;
            c.likes = likes_text;
            return;
        }
        for thread in self.replies.values_mut() {
            if let Some(r) = thread.items.iter_mut().find(|r| r.id == comment_id) {
                r.is_liked = vote == 1;
                r.is_disliked = vote == -1;
                r.likes = likes_text;
                return;
            }
        }
    }
}

struct CommentViewCtx<'a> {
    lang: &'a str,
    palette: Palette,
    images: &'a ImageCache,
    max_duration: Option<f64>,
    allow_timestamps: bool,
    expanded_comments: &'a HashSet<String>,
    voted: &'a HashMap<String, i8>,
    voting_inflight: &'a HashSet<String>,
    deleted_ids: &'a HashSet<String>,
    deleting_ids: &'a HashSet<String>,
    editing: &'a Option<(String, String)>,
    edit_submitting: bool,
    confirm_delete_id: &'a Option<String>,
}

struct CommentRowTarget<'a> {
    parent_id: &'a str,
    parent_reply_params: Option<&'a str>,
    is_reply: bool,
}

#[allow(clippy::too_many_arguments)]
fn render_comment_item(
    ui: &mut egui::Ui,
    comment: &Comment,
    target: &CommentRowTarget<'_>,
    ctx: &CommentViewCtx<'_>,
    cached_rich_lines: &mut RichLinesCache,
    edit_text: &mut String,
    focus_edit_input: &mut bool,
    actions: &mut Vec<UiAction>,
    rich_actions: &mut Vec<RichTextAction>,
) {
    let palette = ctx.palette;
    let avatar_size = if target.is_reply { 24.0 } else { 32.0 };

    ui.horizontal_top(|ui| {
        let mut av_resp = shared::draw_avatar(
            ui,
            comment.author_avatar.as_deref(),
            &comment.author,
            avatar_size,
            ctx.images,
            palette,
        );
        if let Some(ch_id) = &comment.author_id {
            av_resp = av_resp.on_hover_cursor(CursorIcon::PointingHand);
            if av_resp.clicked() {
                actions.push(UiAction::NavigateChannel(ch_id.clone()));
            }
        }

        ui.add_space(4.0);
        ui.vertical(|ui| {
            ui.set_min_width(0.0);

            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;

                let author_text = RichText::new(&comment.author)
                    .size(if target.is_reply { 12.0 } else { 12.5 })
                    .strong()
                    .color(palette.text_primary);
                if let Some(ch_id) = &comment.author_id {
                    let resp = ui
                        .add(egui::Label::new(author_text).sense(Sense::click()))
                        .on_hover_cursor(CursorIcon::PointingHand);
                    if resp.clicked() {
                        actions.push(UiAction::NavigateChannel(ch_id.clone()));
                    }
                } else {
                    ui.label(author_text);
                }

                if comment.is_creator {
                    egui::Frame::new()
                        .fill(palette.bg_card_hover)
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(Margin::symmetric(6, 1))
                        .show(ui, |ui| {
                            ui.label(
                                RichText::new(tr(ctx.lang, "Creator"))
                                    .size(11.0)
                                    .strong()
                                    .color(palette.text_primary),
                            );
                        });
                }

                if comment.is_verified {
                    let (icon_rect, resp) =
                        ui.allocate_exact_size(Vec2::splat(13.0), Sense::hover());
                    draw_icon(
                        ui.painter(),
                        icon_rect,
                        Icon::Verified,
                        palette.text_secondary,
                    );
                    resp.on_hover_text(tr(ctx.lang, "Verified"));
                }

                if comment.is_pinned {
                    let (icon_rect, _) = ui.allocate_exact_size(Vec2::splat(12.0), Sense::hover());
                    draw_icon(ui.painter(), icon_rect, Icon::Pin, palette.text_secondary);
                    ui.label(
                        RichText::new(tr(ctx.lang, "Pinned"))
                            .size(11.5)
                            .color(palette.text_secondary),
                    );
                }

                if !comment.published.is_empty() {
                    ui.label(
                        RichText::new(format!("· {}", comment.published))
                            .size(11.5)
                            .color(palette.text_muted),
                    );
                }
            });

            ui.add_space(2.0);

            if let Some((_, edit_params)) =
                ctx.editing.as_ref().filter(|(eid, _)| *eid == comment.id)
            {
                let edit_resp = ui.add_enabled(
                    !ctx.edit_submitting,
                    egui::TextEdit::multiline(edit_text)
                        .desired_rows(2)
                        .desired_width(f32::INFINITY),
                );
                if *focus_edit_input {
                    *focus_edit_input = false;
                    edit_resp.request_focus();
                }
                let has_text = !edit_text.trim().is_empty();
                if edit_resp.has_focus() && has_text && !ctx.edit_submitting && is_ctrl_enter(ui) {
                    actions.push(UiAction::SubmitEdit {
                        comment_id: comment.id.clone(),
                        edit_params: edit_params.clone(),
                    });
                }
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let save_lbl = if ctx.edit_submitting {
                        tr(ctx.lang, "Saving...")
                    } else {
                        tr(ctx.lang, "Save")
                    };
                    let save_clicked = ui
                        .add_enabled_ui(!ctx.edit_submitting && has_text, |ui| {
                            shared::primary_button(ui, save_lbl, palette).clicked()
                        })
                        .inner;
                    if save_clicked {
                        actions.push(UiAction::SubmitEdit {
                            comment_id: comment.id.clone(),
                            edit_params: edit_params.clone(),
                        });
                    }
                    let cancel_clicked = ui
                        .add_enabled_ui(!ctx.edit_submitting, |ui| {
                            shared::secondary_button(ui, tr(ctx.lang, "Cancel"), palette).clicked()
                        })
                        .inner;
                    if cancel_clicked {
                        actions.push(UiAction::CancelEdit);
                    }
                });
            } else {
                let clamp_needed = needs_clamp(&comment.text);
                let is_expanded = ctx.expanded_comments.contains(&comment.id);
                let use_full = !clamp_needed || is_expanded;
                if comment.emojis.is_empty() && !comment.id.is_empty() {
                    let slot_idx = usize::from(use_full);
                    let has_entry = cached_rich_lines
                        .get(comment.id.as_str())
                        .is_some_and(|slots| slots[slot_idx].is_some());
                    if !has_entry {
                        if cached_rich_lines.len() >= MAX_RICH_CACHE_ENTRIES
                            && !cached_rich_lines.contains_key(comment.id.as_str())
                        {
                            cached_rich_lines.clear();
                        }
                        let parsed = if use_full {
                            shared::parse_rich_lines(&comment.text)
                        } else {
                            let clamped = clamp_comment_text(&comment.text);
                            shared::parse_rich_lines(&clamped)
                        };
                        if let Some(slots) = cached_rich_lines.get_mut(comment.id.as_str()) {
                            slots[slot_idx] = Some(parsed);
                        } else {
                            let mut slots: [Option<Vec<Vec<RichSegment>>>; 2] = [None, None];
                            slots[slot_idx] = Some(parsed);
                            cached_rich_lines.insert(comment.id.clone(), slots);
                        }
                    }
                    if let Some(lines) = cached_rich_lines
                        .get(comment.id.as_str())
                        .and_then(|slots| slots[slot_idx].as_deref())
                    {
                        shared::render_rich_lines(
                            ui,
                            lines,
                            ctx.max_duration,
                            ctx.allow_timestamps,
                            palette,
                            rich_actions,
                        );
                    }
                } else if !use_full {
                    let clamped = clamp_comment_text(&comment.text);
                    render_comment_text(
                        ui,
                        &clamped,
                        &comment.emojis,
                        ctx.max_duration,
                        ctx.allow_timestamps,
                        ctx.images,
                        palette,
                        rich_actions,
                    );
                } else {
                    render_comment_text(
                        ui,
                        &comment.text,
                        &comment.emojis,
                        ctx.max_duration,
                        ctx.allow_timestamps,
                        ctx.images,
                        palette,
                        rich_actions,
                    );
                }
                if clamp_needed {
                    let toggle_txt = if is_expanded {
                        tr(ctx.lang, "Show less")
                    } else {
                        tr(ctx.lang, "Read more")
                    };
                    let resp = ui
                        .add(
                            egui::Label::new(
                                RichText::new(toggle_txt)
                                    .size(12.0)
                                    .strong()
                                    .color(palette.text_secondary),
                            )
                            .sense(Sense::click()),
                        )
                        .on_hover_cursor(CursorIcon::PointingHand);
                    if resp.clicked() {
                        actions.push(UiAction::ToggleExpand(comment.id.clone()));
                    }
                }
            }

            if let Some((img_url, aspect_ratio)) = &comment.image {
                ui.add_space(6.0);
                render_comment_image(ui, img_url, *aspect_ratio, ctx.images, palette);
            }

            ui.add_space(4.0);
            render_comment_actions(ui, comment, target, ctx, actions);
        });
    });
}

fn render_comment_actions(
    ui: &mut egui::Ui,
    comment: &Comment,
    target: &CommentRowTarget<'_>,
    ctx: &CommentViewCtx<'_>,
    actions: &mut Vec<UiAction>,
) {
    let palette = ctx.palette;
    let vote = ctx.voted.get(&comment.id).copied().unwrap_or(
        if comment.is_liked {
            1
        } else if comment.is_disliked {
            -1
        } else {
            0
        },
    );
    let is_liked = vote == 1;
    let is_disliked = vote == -1;
    let vote_locked = ctx.voting_inflight.contains(&comment.id);

    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;

        let like_clicked = ui
            .add_enabled_ui(!vote_locked, |ui| {
                compact_action_button(ui, Some(Icon::ThumbUp), &comment.likes, is_liked, palette)
                    .on_hover_text(tr(ctx.lang, "Like"))
                    .clicked()
            })
            .inner;
        if like_clicked {
            actions.push(UiAction::Vote {
                comment_id: comment.id.clone(),
                target_like: true,
                like_token: comment.like_token.clone(),
                unlike_token: comment.unlike_token.clone(),
                dislike_token: comment.dislike_token.clone(),
                undislike_token: comment.undislike_token.clone(),
                current_vote: vote,
                current_likes: comment.likes.clone(),
            });
        }

        let dislike_clicked = ui
            .add_enabled_ui(!vote_locked, |ui| {
                compact_action_button(ui, Some(Icon::ThumbDown), "", is_disliked, palette)
                    .on_hover_text(tr(ctx.lang, "Dislike"))
                    .clicked()
            })
            .inner;
        if dislike_clicked {
            actions.push(UiAction::Vote {
                comment_id: comment.id.clone(),
                target_like: false,
                like_token: comment.like_token.clone(),
                unlike_token: comment.unlike_token.clone(),
                dislike_token: comment.dislike_token.clone(),
                undislike_token: comment.undislike_token.clone(),
                current_vote: vote,
                current_likes: comment.likes.clone(),
            });
        }

        if comment.hearted {
            let (heart_rect, resp) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
            draw_icon(ui.painter(), heart_rect, Icon::Heart, palette.accent_red);
            resp.on_hover_text(tr(ctx.lang, "Hearted by creator"));
        }

        let reply_params = comment
            .reply_params
            .as_deref()
            .or(target.parent_reply_params);
        if let Some(rp) = reply_params
            && compact_action_button(ui, None, tr(ctx.lang, "Reply"), false, palette).clicked()
        {
            actions.push(UiAction::StartReply {
                parent_id: target.parent_id.to_string(),
                reply_params: rp.to_string(),
                prefill_author: if target.is_reply {
                    comment.author.clone()
                } else {
                    String::new()
                },
                is_reply_target: target.is_reply,
            });
        }

        if (comment.is_owner || comment.edit_params.is_some())
            && let Some(ep) = &comment.edit_params
            && compact_action_button(ui, Some(Icon::Edit), tr(ctx.lang, "Edit"), false, palette)
                .clicked()
        {
            actions.push(UiAction::StartEdit {
                comment_id: comment.id.clone(),
                edit_params: ep.clone(),
                initial_text: comment.text.clone(),
            });
        }

        if (comment.is_owner || comment.delete_token.is_some())
            && let Some(dtok) = &comment.delete_token
        {
            if ctx.confirm_delete_id.as_deref() == Some(comment.id.as_str()) {
                let deleting =
                    ctx.deleting_ids.contains(&comment.id) || ctx.deleted_ids.contains(&comment.id);
                let confirm_lbl = if deleting {
                    tr(ctx.lang, "Deleting...")
                } else {
                    tr(ctx.lang, "Confirm")
                };
                let confirm_clicked = ui
                    .add_enabled_ui(!deleting, |ui| {
                        compact_danger_button(ui, confirm_lbl, palette).clicked()
                    })
                    .inner;
                if confirm_clicked {
                    actions.push(UiAction::ConfirmDelete {
                        comment_id: comment.id.clone(),
                        delete_token: dtok.clone(),
                    });
                }
                if compact_action_button(ui, None, tr(ctx.lang, "Cancel"), false, palette).clicked()
                {
                    actions.push(UiAction::CancelDelete);
                }
            } else if compact_action_button(
                ui,
                Some(Icon::Trash),
                tr(ctx.lang, "Delete"),
                false,
                palette,
            )
            .clicked()
            {
                actions.push(UiAction::PromptDelete(comment.id.clone()));
            }
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn render_reply_composer(
    ui: &mut egui::Ui,
    parent_id: &str,
    reply_params: &str,
    prefill_author: &str,
    parent_replies_token: Option<&str>,
    reply_text: &mut String,
    reply_submitting: bool,
    focus_reply_input: &mut bool,
    lang: &str,
    palette: Palette,
    actions: &mut Vec<UiAction>,
) {
    ui.add_space(4.0);
    let edit_resp = ui.add_enabled(
        !reply_submitting,
        egui::TextEdit::multiline(reply_text)
            .desired_rows(2)
            .desired_width(f32::INFINITY)
            .hint_text(tr(lang, "Write a reply... (Ctrl+Enter to submit)")),
    );
    if *focus_reply_input {
        *focus_reply_input = false;
        edit_resp.request_focus();
    }
    let has_text = !reply_text.trim().is_empty();
    if edit_resp.has_focus() && has_text && !reply_submitting && is_ctrl_enter(ui) {
        actions.push(UiAction::SubmitReply {
            parent_id: parent_id.to_string(),
            reply_params: reply_params.to_string(),
            prefill_author: prefill_author.to_string(),
            parent_replies_token: parent_replies_token.map(str::to_string),
        });
    }

    ui.add_space(4.0);
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        let submit_lbl = if reply_submitting {
            tr(lang, "Loading...")
        } else {
            tr(lang, "Reply")
        };
        let submit_clicked = ui
            .add_enabled_ui(!reply_submitting && has_text, |ui| {
                shared::primary_button(ui, submit_lbl, palette).clicked()
            })
            .inner;
        if submit_clicked {
            actions.push(UiAction::SubmitReply {
                parent_id: parent_id.to_string(),
                reply_params: reply_params.to_string(),
                prefill_author: prefill_author.to_string(),
                parent_replies_token: parent_replies_token.map(str::to_string),
            });
        }
        let cancel_clicked = ui
            .add_enabled_ui(!reply_submitting, |ui| {
                shared::secondary_button(ui, tr(lang, "Cancel"), palette).clicked()
            })
            .inner;
        if cancel_clicked {
            actions.push(UiAction::CancelReply);
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn render_comment_text(
    ui: &mut egui::Ui,
    text: &str,
    emojis: &[(String, String)],
    max_duration: Option<f64>,
    allow_timestamps: bool,
    images: &ImageCache,
    palette: Palette,
    rich_actions: &mut Vec<RichTextAction>,
) {
    if emojis.is_empty() {
        shared::render_rich_text(
            ui,
            text,
            max_duration,
            allow_timestamps,
            palette,
            rich_actions,
        );
        return;
    }

    for line in text.split('\n') {
        let parts = split_comment_emojis(line, emojis);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            for part in parts {
                match part {
                    TextPart::Plain(plain) => {
                        for seg in shared::parse_rich_segments(&plain) {
                            shared::render_rich_segment(
                                ui,
                                &seg,
                                max_duration,
                                allow_timestamps,
                                palette,
                                rich_actions,
                            );
                        }
                    }
                    TextPart::Emoji { code, url } => {
                        if let Some(tex) = images.get_or_load(ui.ctx(), &url, 32) {
                            let (rect, resp) =
                                ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                            ui.painter().image(
                                tex,
                                rect,
                                Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                                Color32::WHITE,
                            );
                            resp.on_hover_text(&code);
                        } else {
                            ui.label(RichText::new(&code).size(13.0).color(palette.text_primary));
                        }
                    }
                }
            }
        });
    }
}

fn render_comment_image(
    ui: &mut egui::Ui,
    url: &str,
    aspect_ratio: f32,
    images: &ImageCache,
    palette: Palette,
) {
    let ratio = if aspect_ratio.is_finite() && aspect_ratio > 0.0 {
        aspect_ratio.clamp(0.2, 5.0)
    } else {
        1.0
    };
    let max_w = ui.available_width().clamp(80.0, 320.0);
    let max_h = 220.0_f32;
    let mut w = max_w;
    let mut h = w / ratio;
    if h > max_h {
        h = max_h;
        w = (h * ratio).min(max_w);
    }
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, h), Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let rounding = CornerRadius::same(8);
    if let Some(tex) = images.get_or_load(ui.ctx(), url, 640) {
        let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        ui.painter().add(
            egui::epaint::RectShape::filled(rect, rounding, Color32::WHITE).with_texture(tex, uv),
        );
        ui.painter().rect_stroke(
            rect,
            rounding,
            Stroke::new(1.0, palette.border),
            StrokeKind::Inside,
        );
    } else {
        ui.painter().rect(
            rect,
            rounding,
            palette.bg_card,
            Stroke::new(1.0, palette.border),
            StrokeKind::Inside,
        );
    }
}

fn compact_action_button(
    ui: &mut egui::Ui,
    icon: Option<Icon>,
    label: &str,
    active: bool,
    palette: Palette,
) -> egui::Response {
    let fg = if active {
        palette.accent_red
    } else {
        palette.text_secondary
    };
    let base_fill = if active {
        palette.accent_red.gamma_multiply(0.16)
    } else {
        Color32::TRANSPARENT
    };
    let stroke = if active {
        Stroke::new(1.0, palette.accent_red.gamma_multiply(0.45))
    } else {
        Stroke::NONE
    };
    let galley = if label.is_empty() {
        None
    } else {
        Some(
            ui.painter()
                .layout_no_wrap(label.to_string(), FontId::proportional(11.5), fg),
        )
    };
    let icon_sz = if icon.is_some() { 13.0 } else { 0.0 };
    let gap = if icon.is_some() && galley.is_some() {
        4.0
    } else {
        0.0
    };
    let text_w = galley.as_ref().map_or(0.0, |g| g.size().x);
    let pad_x = 8.0;
    let total_w = pad_x * 2.0 + icon_sz + gap + text_w;
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(total_w, 24.0), Sense::click());
    if ui.is_rect_visible(rect) {
        let bg = if resp.hovered() {
            if active {
                palette.accent_red.gamma_multiply(0.24)
            } else {
                palette.bg_card_hover
            }
        } else {
            base_fill
        };
        ui.painter()
            .rect(rect, CornerRadius::same(12), bg, stroke, StrokeKind::Inside);
        let mut cursor_x = rect.left() + pad_x;
        if let Some(ic) = icon {
            let icon_rect = Rect::from_center_size(
                pos2(cursor_x + icon_sz * 0.5, rect.center().y),
                Vec2::splat(icon_sz),
            );
            draw_icon(ui.painter(), icon_rect, ic, fg);
            cursor_x += icon_sz + gap;
        }
        if let Some(g) = galley {
            let text_pos = pos2(cursor_x, rect.center().y - g.size().y * 0.5);
            ui.painter().galley(text_pos, g, fg);
        }
    }
    resp.on_hover_cursor(CursorIcon::PointingHand)
}

fn compact_danger_button(ui: &mut egui::Ui, label: &str, palette: Palette) -> egui::Response {
    let btn = egui::Button::new(
        RichText::new(label)
            .size(11.5)
            .color(Color32::WHITE)
            .strong(),
    )
    .fill(palette.danger)
    .stroke(Stroke::NONE)
    .corner_radius(CornerRadius::same(12))
    .min_size(Vec2::new(0.0, 24.0));
    ui.add(btn).on_hover_cursor(CursorIcon::PointingHand)
}

fn compact_accent_toggle(
    ui: &mut egui::Ui,
    icon: Icon,
    label: &str,
    palette: Palette,
) -> egui::Response {
    let fg = palette.accent_blue;
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), FontId::proportional(12.0), fg);
    let icon_sz = 13.0;
    let gap = 5.0;
    let pad_x = 8.0;
    let total_w = pad_x * 2.0 + icon_sz + gap + galley.size().x;
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(total_w, 26.0), Sense::click());
    if ui.is_rect_visible(rect) {
        let bg = if resp.hovered() {
            palette.accent_blue.gamma_multiply(0.14)
        } else {
            Color32::TRANSPARENT
        };
        ui.painter().rect_filled(rect, CornerRadius::same(13), bg);
        let icon_rect = Rect::from_center_size(
            pos2(rect.left() + pad_x + icon_sz * 0.5, rect.center().y),
            Vec2::splat(icon_sz),
        );
        draw_icon(ui.painter(), icon_rect, icon, fg);
        let text_pos = pos2(
            icon_rect.right() + gap,
            rect.center().y - galley.size().y * 0.5,
        );
        ui.painter().galley(text_pos, galley, fg);
    }
    resp.on_hover_cursor(CursorIcon::PointingHand)
}

fn is_ctrl_enter(ui: &egui::Ui) -> bool {
    ui.input(|i| (i.modifiers.ctrl || i.modifiers.command) && i.key_pressed(egui::Key::Enter))
}

fn build_optimistic_comment(id: String, text: String, env: &UiEnv<'_>) -> Comment {
    let author = env
        .auth
        .account
        .as_ref()
        .map(|a| a.name.clone())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| env.tr("You").to_string());
    let avatar = env.auth.account.as_ref().and_then(|a| a.avatar.clone());
    Comment {
        id,
        author,
        author_avatar: avatar,
        text,
        published: env.tr("Just now").to_string(),
        is_owner: true,
        ..Default::default()
    }
}

fn apply_replies_page(
    thread: &mut ReplyThreadState,
    page: &CommentPage,
    append: bool,
    deleted_ids: &HashSet<String>,
    voted: &HashMap<String, i8>,
) {
    if !append {
        let mut loaded: Vec<Comment> = page
            .comments
            .iter()
            .filter(|r| !deleted_ids.contains(&r.id))
            .cloned()
            .collect();
        apply_vote_overrides(voted, &mut loaded);
        let hit_cap = loaded.len() >= MAX_REPLIES_PER_THREAD;
        loaded.truncate(MAX_REPLIES_PER_THREAD);
        thread.items = loaded;
        thread.continuation = if hit_cap {
            None
        } else {
            page.continuation.clone()
        };
        return;
    }

    let mut seen: HashSet<String> = thread
        .items
        .iter()
        .filter(|r| !r.id.is_empty())
        .map(|r| r.id.clone())
        .collect();
    for mut rep in page.comments.iter().cloned() {
        if thread.items.len() >= MAX_REPLIES_PER_THREAD {
            break;
        }
        if deleted_ids.contains(&rep.id) {
            continue;
        }
        if rep.id.is_empty() || seen.insert(rep.id.clone()) {
            apply_vote_override_single(voted, &mut rep);
            thread.items.push(rep);
        }
    }
    thread.continuation = if thread.items.len() >= MAX_REPLIES_PER_THREAD {
        None
    } else {
        page.continuation.clone()
    };
}

fn merge_refreshed_replies_page(
    thread: &mut ReplyThreadState,
    page: &CommentPage,
    created_copy: Option<Comment>,
    deleted_ids: &HashSet<String>,
    voted: &HashMap<String, i8>,
) {
    let had_existing = thread.items.len() > 1;
    let existing = std::mem::take(&mut thread.items);
    let mut next: Vec<Comment> = page
        .comments
        .iter()
        .filter(|r| !deleted_ids.contains(&r.id))
        .cloned()
        .collect();
    let mut seen: HashSet<String> = next
        .iter()
        .filter(|r| !r.id.is_empty())
        .map(|r| r.id.clone())
        .collect();
    for old in existing {
        if deleted_ids.contains(&old.id) {
            continue;
        }
        if !old.id.is_empty() {
            if seen.insert(old.id.clone()) {
                next.push(old);
            }
        } else if !next
            .iter()
            .any(|r| r.author == old.author && r.text == old.text)
        {
            next.push(old);
        }
    }
    if let Some(created) = created_copy
        && !deleted_ids.contains(&created.id)
        && !next.iter().any(|r| r.id == created.id)
    {
        next.push(created);
    }
    apply_vote_overrides(voted, &mut next);
    if next.len() > MAX_REPLIES_PER_THREAD {
        let excess = next.len() - MAX_REPLIES_PER_THREAD;
        next.drain(0..excess);
    }
    let hit_cap = next.len() >= MAX_REPLIES_PER_THREAD;
    thread.items = next;
    if hit_cap {
        thread.continuation = None;
    } else if !had_existing {
        thread.continuation = page.continuation.clone();
    }
}

fn apply_vote_overrides(voted: &HashMap<String, i8>, list: &mut [Comment]) {
    if voted.is_empty() {
        return;
    }
    for c in list {
        apply_vote_override_single(voted, c);
    }
}

fn apply_vote_override_single(voted: &HashMap<String, i8>, c: &mut Comment) {
    if let Some(&v) = voted.get(&c.id) {
        c.is_liked = v == 1;
        c.is_disliked = v == -1;
    }
}

fn format_replies_toggle_label(
    lang: &str,
    expanded: bool,
    reply_count: &str,
    local_visible: usize,
) -> String {
    let trimmed = reply_count.trim();
    if expanded {
        if trimmed.is_empty() {
            tr(lang, "Hide replies").to_string()
        } else {
            format!("{} ({trimmed})", tr(lang, "Hide replies"))
        }
    } else if !trimmed.is_empty() {
        format!("{} ({trimmed})", tr(lang, "Replies"))
    } else if local_visible > 0 {
        format!("{} ({local_visible})", tr(lang, "Replies"))
    } else {
        tr(lang, "Replies").to_string()
    }
}

fn format_reply_prefill(author: &str) -> String {
    let trimmed = author.trim();
    if trimmed.is_empty() {
        String::new()
    } else if trimmed.starts_with('@') {
        format!("{trimmed} ")
    } else {
        format!("@{trimmed} ")
    }
}

fn adjust_simple_like_text(current: &str, delta: i64) -> String {
    let trimmed = current.trim();
    if trimmed.is_empty() {
        return if delta > 0 { "1".into() } else { String::new() };
    }
    if let Ok(n) = trimmed.parse::<i64>() {
        let next = (n + delta).max(0);
        if next == 0 {
            return String::new();
        }
        return next.to_string();
    }
    current.to_string()
}

fn needs_clamp(text: &str) -> bool {
    text.lines().nth(CLAMP_MAX_LINES).is_some() || text.chars().nth(CLAMP_MAX_CHARS).is_some()
}

fn clamp_comment_text(text: &str) -> String {
    let mut out = String::new();
    let mut char_count = 0usize;
    let mut truncated = false;

    for (line_idx, line) in text.split('\n').enumerate() {
        if line_idx >= CLAMP_MAX_LINES {
            truncated = true;
            break;
        }
        if line_idx > 0 {
            if char_count + 1 >= CLAMP_MAX_CHARS {
                truncated = true;
                break;
            }
            out.push('\n');
            char_count += 1;
        }
        for ch in line.chars() {
            if char_count >= CLAMP_MAX_CHARS {
                truncated = true;
                break;
            }
            out.push(ch);
            char_count += 1;
        }
        if truncated {
            break;
        }
    }

    if truncated {
        while out.ends_with(char::is_whitespace) {
            out.pop();
        }
        out.push_str("...");
    }
    out
}

#[derive(Clone, Debug, PartialEq)]
enum TextPart {
    Plain(String),
    Emoji { code: String, url: String },
}

fn split_comment_emojis(text: &str, emojis: &[(String, String)]) -> Vec<TextPart> {
    if emojis.is_empty() || text.is_empty() {
        return vec![TextPart::Plain(text.to_string())];
    }
    let mut parts = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let mut best: Option<(usize, &str, &str)> = None;
        for (code, url) in emojis {
            if code.is_empty() || url.is_empty() {
                continue;
            }
            if let Some(pos) = rest.find(code.as_str()) {
                let replace = match best {
                    None => true,
                    Some((best_pos, best_code, _)) => {
                        pos < best_pos || (pos == best_pos && code.len() > best_code.len())
                    }
                };
                if replace {
                    best = Some((pos, code.as_str(), url.as_str()));
                }
            }
        }
        match best {
            Some((pos, code, url)) => {
                if pos > 0 {
                    parts.push(TextPart::Plain(rest[..pos].to_string()));
                }
                parts.push(TextPart::Emoji {
                    code: code.to_string(),
                    url: url.to_string(),
                });
                rest = &rest[pos + code.len()..];
            }
            None => {
                parts.push(TextPart::Plain(rest.to_string()));
                break;
            }
        }
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adjusts_simple_numeric_like_counts() {
        assert_eq!(adjust_simple_like_text("", 1), "1");
        assert_eq!(adjust_simple_like_text("", -1), "");
        assert_eq!(adjust_simple_like_text("1", -1), "");
        assert_eq!(adjust_simple_like_text("41", 1), "42");
        assert_eq!(adjust_simple_like_text("1.2K", 1), "1.2K");
    }

    #[test]
    fn clamps_long_multiline_and_unicode_comments() {
        assert!(!needs_clamp("short comment"));
        let five_lines = "a\nb\nc\nd\ne";
        assert!(needs_clamp(five_lines));
        assert_eq!(clamp_comment_text(five_lines), "a\nb\nc\nd...");

        let long_vi = "Bình luận tiếng Việt ".repeat(20);
        assert!(needs_clamp(&long_vi));
        let clamped = clamp_comment_text(&long_vi);
        assert!(clamped.ends_with("..."));
        assert!(clamped.chars().count() <= CLAMP_MAX_CHARS + 3);
    }

    #[test]
    fn formats_reply_prefill_without_double_at() {
        assert_eq!(format_reply_prefill(""), "");
        assert_eq!(format_reply_prefill("Alice"), "@Alice ");
        assert_eq!(format_reply_prefill("@alice_dev"), "@alice_dev ");
    }

    #[test]
    fn splits_comment_emojis_preferring_earliest_longest_match() {
        let emojis = vec![
            (
                ":cat:".to_string(),
                "https://example.com/cat.png".to_string(),
            ),
            (
                ":cat_hi:".to_string(),
                "https://example.com/cat_hi.png".to_string(),
            ),
        ];
        let parts = split_comment_emojis("Hi :cat_hi: and :cat:!", &emojis);
        assert_eq!(
            parts,
            vec![
                TextPart::Plain("Hi ".into()),
                TextPart::Emoji {
                    code: ":cat_hi:".into(),
                    url: "https://example.com/cat_hi.png".into(),
                },
                TextPart::Plain(" and ".into()),
                TextPart::Emoji {
                    code: ":cat:".into(),
                    url: "https://example.com/cat.png".into(),
                },
                TextPart::Plain("!".into()),
            ]
        );
    }

    #[test]
    fn assigns_unique_instance_ids() {
        let a = CommentsState::new();
        let b = CommentsState::default();
        assert_ne!(a.instance_id, b.instance_id);
    }
}
