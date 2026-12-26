pub mod channel;
pub mod downloads;
pub mod home;
pub mod library;
pub mod playlist;
pub mod search;
pub mod settings;
pub mod shorts;
pub mod studio;
pub mod subscriptions;
pub mod watch;

use crate::state::Route;
use crate::ui::cards::CardsState;
use crate::ui::shared::UiEnv;
use eframe::egui;

#[derive(Default)]
pub struct PagesState {
    pub home: home::HomePageState,
    pub search: search::SearchPageState,
    pub watch: watch::WatchPageState,
    pub shorts: shorts::ShortsPageState,
    pub subscriptions: subscriptions::SubscriptionsPageState,
    pub channel: channel::ChannelPageState,
    pub playlist: playlist::PlaylistPageState,
    pub library: library::LibraryPageState,
    pub downloads: downloads::DownloadsPageState,
    pub studio: studio::StudioPageState,
    pub settings: settings::SettingsPageState,
}

impl PagesState {
    pub fn dismiss_popovers(&mut self) -> bool {
        self.watch.dismiss_popovers()
            || self.shorts.dismiss_popovers()
            || self.channel.dismiss_popovers()
            || self.studio.dismiss_popovers()
    }

    pub fn handle_custom_event(&mut self, ev: &dyn std::any::Any, env: &mut UiEnv<'_>) -> bool {
        self.home.handle_custom_event(ev, env)
            || self.search.handle_custom_event(ev, env)
            || self.watch.handle_custom_event(ev, env)
            || self.shorts.handle_custom_event(ev, env)
            || self.subscriptions.handle_custom_event(ev, env)
            || self.channel.handle_custom_event(ev, env)
            || self.playlist.handle_custom_event(ev, env)
            || self.library.handle_custom_event(ev, env)
            || self.downloads.handle_custom_event(ev, env)
            || self.studio.handle_custom_event(ev, env)
            || self.settings.handle_custom_event(ev, env)
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        frame: &mut eframe::Frame,
        cards: &mut CardsState,
        env: &mut UiEnv<'_>,
    ) {
        let route = env.nav.current().clone();
        match route {
            Route::Home => self.home.show(ui, cards, env),
            Route::Shorts { video_id } => {
                self.shorts.show(ui, frame, video_id.as_deref(), env);
            }
            Route::Search { query, filter } => {
                self.search.show(ui, &query, &filter, cards, env);
            }
            Route::Watch {
                video_id,
                playlist_id,
                start_secs,
            } => {
                self.watch.show(
                    ui,
                    frame,
                    &video_id,
                    playlist_id.as_deref(),
                    start_secs,
                    cards,
                    env,
                );
            }
            Route::Channel { channel_id } => {
                self.channel.show(ui, &channel_id, cards, env);
            }
            Route::Playlist { playlist_id } => {
                self.playlist.show(ui, &playlist_id, cards, env);
            }
            Route::Subscriptions => {
                self.subscriptions.show(ui, cards, env);
            }
            Route::Library { tab } => {
                self.library.show(ui, &tab, cards, env);
            }
            Route::Downloads => {
                self.downloads.show(ui, env);
            }
            Route::Studio { tab } => {
                self.studio.show(ui, &tab, env);
            }
            Route::Settings => {
                self.settings.show(ui, env);
            }
        }
    }
}
