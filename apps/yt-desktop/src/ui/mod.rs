pub mod auth_modal;
pub mod cards;
pub mod comments;
pub mod pages;
pub mod queue_drawer;
pub mod shared;
pub mod shell;

use crate::state::Route;
use crate::ui::auth_modal::AuthModalState;
use crate::ui::cards::CardsState;
use crate::ui::pages::PagesState;
use crate::ui::queue_drawer::QueueDrawerState;
use crate::ui::shared::UiEnv;
use crate::ui::shell::ShellState;
use eframe::egui;

#[derive(Default)]
pub struct UiRoot {
    pub shell: ShellState,
    pub cards: CardsState,
    pub auth_modal: AuthModalState,
    pub queue_drawer: QueueDrawerState,
    pub pages: PagesState,
}

impl UiRoot {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn handle_custom_event(&mut self, ev: &dyn std::any::Any, env: &mut UiEnv<'_>) {
        if self.shell.handle_custom_event(ev, env) {
            return;
        }
        if self.cards.handle_custom_event(ev, env) {
            return;
        }
        if self.auth_modal.handle_custom_event(ev, env) {
            return;
        }
        if self.queue_drawer.handle_custom_event(ev, env) {
            return;
        }
        let _ = self.pages.handle_custom_event(ev, env);
    }

    pub fn show(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame, env: &mut UiEnv<'_>) {
        let ctx = ui.ctx().clone();

        // Intercept Escape for transient UI popovers/modals before player fullscreen/PiP exit.
        let mut consumed_escape = false;
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) && !egui::Popup::is_any_open(&ctx) {
            if self.cards.dismiss_menus()
                || self.shell.dismiss_popovers()
                || self.pages.dismiss_popovers()
            {
                consumed_escape = true;
            } else if env.auth.show_modal {
                self.auth_modal.cancel_inflight();
                env.auth.show_modal = false;
                consumed_escape = true;
            }
        }

        if !consumed_escape {
            env.player.handle_shortcuts(
                &ctx,
                env.svc,
                env.settings,
                env.nav,
                env.auth,
                env.queue,
            );
        }

        if env.nav.search_focused {
            self.shell.focus_search();
            env.nav.search_focused = false;
        }

        let is_fullscreen = env.queue.is_fullscreen;
        let is_pip = env.queue.pip_window;

        if is_pip && env.queue.active.is_some() {
            egui::CentralPanel::default()
                .frame(egui::Frame::new().fill(egui::Color32::BLACK))
                .show(ui, |ui| {
                    let rect = ui.max_rect();
                    env.player.paint_stage(
                        ui,
                        frame,
                        rect,
                        0.0,
                        false,
                        env.svc,
                        env.settings,
                        env.nav,
                        env.auth,
                        env.queue,
                        env.images,
                        env.palette,
                    );
                });
            self.shell.show_toast(&ctx, env);
            return;
        }

        if !is_fullscreen {
            self.shell.show_top_bar(ui, env);
            self.shell.show_update_banner(ui, env);
            self.shell.show_sidebar(ui, env);
        }

        let panel_frame = if is_fullscreen {
            egui::Frame::new().fill(egui::Color32::BLACK)
        } else {
            egui::Frame::new()
                .fill(env.palette.bg_canvas)
                .inner_margin(egui::Margin::symmetric(16, 12))
        };

        egui::CentralPanel::default()
            .frame(panel_frame)
            .show(ui, |ui| {
                self.pages.show(ui, frame, &mut self.cards, env);
            });

        // Floating Mini-Player whenever media is active and not docked on Watch/Shorts.
        let show_mini = !is_fullscreen
            && !is_pip
            && env.queue.active.is_some()
            && match env.nav.current() {
                Route::Watch { .. } => env.queue.force_mini,
                Route::Shorts { .. } => false,
                _ => true,
            };
        if show_mini {
            env.player.paint_mini_player(
                &ctx,
                frame,
                env.svc,
                env.settings,
                env.nav,
                env.auth,
                env.queue,
                env.images,
                env.palette,
            );
        }

        self.cards.show_context_menu(&ctx, env);
        self.queue_drawer.show(&ctx, env);
        self.auth_modal.show(&ctx, env);
        env.player
            .paint_shortcuts_modal(&ctx, &env.settings.ui_language, env.palette);
        self.shell.show_toast(&ctx, env);
    }
}
