use base64::Engine;
use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct VideoItem {
    pub id: String,
    pub title: String,
    pub channel_name: String,
    pub channel_id: Option<String>,
    pub channel_avatar: Option<String>,
    pub thumbnail: String,
    pub duration_text: Option<String>,
    pub duration_secs: Option<u64>,
    pub views_text: Option<String>,
    pub published_text: Option<String>,
    pub published_ts: Option<i64>,
    pub description_snippet: Option<String>,
    pub is_live: bool,
    pub is_short: bool,
    pub is_upcoming: bool,
    #[serde(default)]
    pub set_video_id: Option<String>,
    #[serde(default)]
    pub is_verified: bool,
    #[serde(default)]
    pub preview_thumb: Option<String>,
    #[serde(default)]
    pub watched_percent: Option<u8>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ChannelItem {
    pub id: String,
    pub name: String,
    pub avatar: Option<String>,
    pub handle: Option<String>,
    pub subscribers_text: Option<String>,
    pub video_count_text: Option<String>,
    pub description: Option<String>,
    #[serde(default)]
    pub is_verified: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct PlaylistItem {
    pub id: String,
    pub title: String,
    pub thumbnail: Option<String>,
    pub channel_name: Option<String>,
    pub channel_id: Option<String>,
    pub video_count_text: Option<String>,
    pub first_video_id: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PostPollChoice {
    pub text: String,
    pub vote_ratio: Option<f64>,
    pub votes_text: Option<String>,
    pub selected: bool,
    pub vote_params: Option<String>,
}

impl fmt::Display for PostPollChoice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct PostItem {
    pub id: String,
    pub author: String,
    pub author_id: Option<String>,
    pub author_avatar: Option<String>,
    pub published_text: Option<String>,
    pub content: String,
    pub images: Vec<String>,
    pub likes_text: Option<String>,
    pub comments_text: Option<String>,
    pub poll_choices: Vec<PostPollChoice>,
    pub poll_options: Vec<String>,
    pub poll_total_votes: Option<String>,
    pub attached_video: Option<Box<VideoItem>>,
    pub attached_playlist: Option<Box<PlaylistItem>>,
    pub like_token: Option<String>,
    pub unlike_token: Option<String>,
    pub comments_token: Option<String>,
    pub is_liked: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub enum Item {
    Video(VideoItem),
    Channel(ChannelItem),
    Playlist(PlaylistItem),
    Post(PostItem),
}

impl Item {
    pub fn as_video(&self) -> Option<&VideoItem> {
        match self {
            Item::Video(v) => Some(v),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Page {
    pub items: Vec<Item>,
    pub continuation: Option<String>,
    #[serde(default)]
    pub spelling_correction: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChannelNotificationPref {
    All,
    Personalized,
    None,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Chapter {
    pub title: String,
    pub start: f64,
    pub thumbnail: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct WatchInfo {
    pub id: String,
    pub title: String,
    pub views_text: String,
    pub date_text: String,
    pub likes_text: Option<String>,
    pub description: String,
    pub channel: ChannelItem,
    pub chapters: Vec<Chapter>,
    pub heatmap: Vec<(f64, f64, f32)>,
    pub related: Vec<Item>,
    pub related_continuation: Option<String>,
    pub comments_token: Option<String>,
    pub comments_sort: (Option<String>, Option<String>),
    pub comment_count_text: Option<String>,
    pub is_live: bool,
    pub live_chat: Option<(String, String)>,
    #[serde(default)]
    pub live_chat_is_replay: bool,
    pub playlist: Option<WatchPlaylist>,
    #[serde(default)]
    pub like_status: i8,
    #[serde(default)]
    pub is_subscribed: bool,
    #[serde(default)]
    pub create_comment_params: Option<String>,
    #[serde(default)]
    pub notification_pref: Option<ChannelNotificationPref>,
    #[serde(default)]
    pub notification_pref_all_params: Option<String>,
    #[serde(default)]
    pub notification_pref_personalized_params: Option<String>,
    #[serde(default)]
    pub notification_pref_none_params: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct WatchPlaylist {
    pub id: String,
    pub title: String,
    pub items: Vec<VideoItem>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Comment {
    pub id: String,
    pub author: String,
    pub author_id: Option<String>,
    pub author_avatar: Option<String>,
    pub text: String,
    pub published: String,
    pub likes: String,
    pub reply_count: String,
    pub replies_token: Option<String>,
    pub is_creator: bool,
    pub is_verified: bool,
    pub is_pinned: bool,
    pub hearted: bool,
    pub emojis: Vec<(String, String)>,
    pub image: Option<(String, f32)>,
    #[serde(default)]
    pub is_liked: bool,
    #[serde(default)]
    pub is_disliked: bool,
    #[serde(default)]
    pub reply_params: Option<String>,
    #[serde(default)]
    pub like_token: Option<String>,
    #[serde(default)]
    pub unlike_token: Option<String>,
    #[serde(default)]
    pub dislike_token: Option<String>,
    #[serde(default)]
    pub undislike_token: Option<String>,
    #[serde(default)]
    pub is_owner: bool,
    #[serde(default)]
    pub delete_token: Option<String>,
    #[serde(default)]
    pub edit_params: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct CommentPage {
    pub comments: Vec<Comment>,
    pub continuation: Option<String>,
    pub count_text: Option<String>,
    pub sort_top_token: Option<String>,
    pub sort_new_token: Option<String>,
    #[serde(default)]
    pub create_comment_params: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ChannelTab {
    pub title: String,
    pub params: Option<String>,
    pub selected: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ChannelSortChip {
    pub title: String,
    pub token: String,
    pub selected: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ChannelShelf {
    pub title: String,
    pub items: Vec<Item>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ChannelPage {
    pub info: ChannelItem,
    pub banner: Option<String>,
    pub tabs: Vec<ChannelTab>,
    pub page: Page,
    #[serde(default)]
    pub shelves: Vec<ChannelShelf>,
    #[serde(default)]
    pub is_subscribed: bool,
    #[serde(default)]
    pub sort_chips: Vec<ChannelSortChip>,
    #[serde(default)]
    pub notification_pref: Option<ChannelNotificationPref>,
    #[serde(default)]
    pub notification_pref_all_params: Option<String>,
    #[serde(default)]
    pub notification_pref_personalized_params: Option<String>,
    #[serde(default)]
    pub notification_pref_none_params: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct PlaylistPage {
    pub info: PlaylistItem,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub privacy: Option<PlaylistPrivacy>,
    pub videos: Vec<VideoItem>,
    pub continuation: Option<String>,
    #[serde(default)]
    pub is_editable: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct RemotePlaylistsSnapshot {
    pub owned: Vec<PlaylistItem>,
    pub saved: Vec<PlaylistItem>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum StreamSource {
    #[default]
    VisionOs,
    Ios,
    IosProducer,
    Android,
    AndroidVr,
    TvHtml5,
    WebSafari,
    Mweb,
    WebAuthed,
}

impl StreamSource {
    pub fn as_str(self) -> &'static str {
        match self {
            StreamSource::VisionOs => "visionos",
            StreamSource::Ios => "ios",
            StreamSource::IosProducer => "ios_producer",
            StreamSource::Android => "android",
            StreamSource::AndroidVr => "android_vr",
            StreamSource::TvHtml5 => "tv_html5",
            StreamSource::WebSafari => "web_safari",
            StreamSource::Mweb => "mweb",
            StreamSource::WebAuthed => "web_authed",
        }
    }
}

impl fmt::Display for StreamSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct StreamFormat {
    pub itag: u32,
    pub url: String,
    pub mime: String,
    pub codecs: String,
    pub bitrate: u64,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub quality_label: String,
    pub audio_language: Option<String>,
    pub audio_default: bool,
    pub content_length: Option<u64>,
    pub is_audio: bool,
    pub is_muxed: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct CaptionTrack {
    pub lang: String,
    pub name: String,
    pub url: String,
    pub auto: bool,
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub is_translatable: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Storyboard {
    pub url_template: String,
    pub width: u32,
    pub height: u32,
    pub count: u32,
    pub cols: u32,
    pub rows: u32,
    pub interval_ms: u32,
}

impl Storyboard {
    pub fn frame_at(&self, secs: f64, duration: f64) -> Option<(String, u32, u32)> {
        if self.count == 0 || self.cols == 0 || self.rows == 0 {
            return None;
        }
        let idx = if self.interval_ms > 0 {
            ((secs * 1000.0) / self.interval_ms as f64) as u32
        } else if duration > 0.0 {
            ((secs / duration) * self.count as f64) as u32
        } else {
            0
        };
        let idx = idx.min(self.count - 1);
        let per = self.cols * self.rows;
        let sheet = idx / per;
        let within = idx % per;
        Some((
            self.url_template.replace("$M", &sheet.to_string()),
            within % self.cols,
            within / self.cols,
        ))
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct StreamInfo {
    pub id: String,
    pub title: String,
    pub author: String,
    pub channel_id: String,
    pub length_secs: u64,
    pub view_count: Option<u64>,
    pub description: String,
    pub is_live: bool,
    pub hls_url: Option<String>,
    pub video: Vec<StreamFormat>,
    pub audio: Vec<StreamFormat>,
    pub muxed: Vec<StreamFormat>,
    pub captions: Vec<CaptionTrack>,
    pub storyboard: Option<Storyboard>,
    pub source: StreamSource,
    pub hls_only: bool,
    #[serde(skip)]
    pub hls_master_manifest: Option<(String, String)>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChatRole {
    #[default]
    Viewer,
    Member,
    Moderator,
    Owner,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ChatRun {
    pub text: Option<String>,
    pub emoji_url: Option<String>,
    pub emoji_alt: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ChatMessage {
    pub id: String,
    pub author: String,
    pub author_photo: Option<String>,
    pub text: String,
    #[serde(default)]
    pub runs: Vec<ChatRun>,
    pub role: ChatRole,
    pub verified: bool,
    pub paid: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ChatBatch {
    pub messages: Vec<ChatMessage>,
    pub next: Option<String>,
    pub timeout_ms: u64,
    #[serde(default)]
    pub send_params: Option<String>,
    #[serde(default)]
    pub is_replay: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResolvedUrl {
    Video(String),
    Short(String),
    VideoAt {
        video_id: String,
        playlist_id: Option<String>,
        start_secs: Option<u64>,
    },
    Channel(String),
    Playlist(String),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchFilter {
    /// 0 relevance, 1 rating, 2 upload date, 3 view count
    pub sort: u8,
    /// 0 any, 1 hour, 2 today, 3 week, 4 month, 5 year
    pub date: u8,
    /// 0 any, 1 video, 2 channel, 3 playlist, 4 movie
    pub kind: u8,
    /// 0 any, 1 short (<4m), 2 long (>20m), 3 medium (4-20m)
    pub duration: u8,
    pub hd: bool,
    pub subtitles: bool,
    pub creative_commons: bool,
    pub live: bool,
    pub four_k: bool,
    pub hdr: bool,
}

impl SearchFilter {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Encodes the protobuf `sp` parameter for InnerTube search.
    pub fn encode(&self) -> Option<String> {
        if self.is_default() {
            return None;
        }
        fn varint(out: &mut Vec<u8>, mut v: u64) {
            loop {
                let b = (v & 0x7f) as u8;
                v >>= 7;
                if v == 0 {
                    out.push(b);
                    break;
                }
                out.push(b | 0x80);
            }
        }
        fn field(out: &mut Vec<u8>, num: u64, v: u64) {
            varint(out, num << 3);
            varint(out, v);
        }

        let mut filters = Vec::new();
        if self.date > 0 {
            field(&mut filters, 1, self.date as u64);
        }
        if self.kind > 0 {
            field(&mut filters, 2, self.kind as u64);
        }
        if self.duration > 0 {
            field(&mut filters, 3, self.duration as u64);
        }
        if self.hd {
            field(&mut filters, 4, 1);
        }
        if self.subtitles {
            field(&mut filters, 5, 1);
        }
        if self.creative_commons {
            field(&mut filters, 6, 1);
        }
        if self.live {
            field(&mut filters, 8, 1);
        }
        if self.four_k {
            field(&mut filters, 14, 1);
        }
        if self.hdr {
            field(&mut filters, 25, 1);
        }

        let mut out = Vec::new();
        if self.sort > 0 {
            field(&mut out, 1, self.sort as u64);
        }
        if !filters.is_empty() {
            varint(&mut out, (2 << 3) | 2);
            varint(&mut out, filters.len() as u64);
            out.extend(filters);
        }
        Some(base64::engine::general_purpose::STANDARD.encode(out))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AccountInfo {
    pub name: String,
    pub handle: Option<String>,
    pub email: Option<String>,
    pub avatar: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ChannelAccount {
    pub name: String,
    pub handle: Option<String>,
    pub avatar: Option<String>,
    pub page_id: Option<String>,
    pub session_index: u32,
    pub selected: bool,
    pub subscriber_text: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DeviceCode {
    pub device_code: String,
    pub user_code: String,
    pub verification_url: String,
    pub interval: u64,
    pub expires_in: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum DevicePollResult {
    Pending,
    SlowDown,
    Done(AccountInfo),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum NotificationTarget {
    Video(String),
    Short(String),
    Channel(String),
    Playlist(String),
    Url(String),
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NotificationItem {
    pub id: String,
    pub title: String,
    pub sent_time: Option<String>,
    pub thumbnail: Option<String>,
    pub video_id: Option<String>,
    pub channel_avatar: Option<String>,
    pub is_read: bool,
    #[serde(default)]
    pub target: Option<NotificationTarget>,
    #[serde(default)]
    pub record_click_params: Option<String>,
    #[serde(default)]
    pub dismiss_token: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct HomeChip {
    pub title: String,
    pub params: Option<String>,
    #[serde(default)]
    pub continuation: Option<String>,
    pub selected: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct HomeFeedPage {
    pub chips: Vec<HomeChip>,
    pub page: Page,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TranscriptCue {
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Transcript {
    pub lang: String,
    pub name: String,
    pub cues: Vec<TranscriptCue>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PlaylistPrivacy {
    #[default]
    Public,
    Unlisted,
    Private,
}

impl PlaylistPrivacy {
    pub fn as_api_str(self) -> &'static str {
        match self {
            Self::Public => "PUBLIC",
            Self::Unlisted => "UNLISTED",
            Self::Private => "PRIVATE",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChannelHealth {
    #[default]
    Active,
    BannedOrDeleted { reason: String },
    CheckFailed { reason: String },
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelAudit {
    pub channel_id: String,
    pub health: ChannelHealth,
    pub latest_upload_ts: Option<i64>,
    pub latest_upload_text: Option<String>,
    pub video_count_sample: usize,
    pub name: Option<String>,
    pub avatar: Option<String>,
    pub subscribers_text: Option<String>,
}
