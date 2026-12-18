//! Canonical Intermediate Representation (IR) for source-agnostic forum imports.

use std::collections::BTreeMap;
use std::path::PathBuf;

use bw_core::types::{AccountStatus, BodyFormat, PasswordScheme};
use chrono::{DateTime, Utc};
use ipnet::IpNet;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default)]
pub struct ImportSettings {
    pub site_name: Option<String>,
    pub allow_guest_access: Option<bool>,
    pub recycle_board_id: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct ImportCategory {
    pub id: i64,
    pub name: String,
    pub slug: String,
    pub sort_order: i32,
}

#[derive(Debug, Clone)]
pub struct ImportGroup {
    pub id: i64,
    pub name: String,
    pub description: String,
    pub badge_color: Option<String>,
    pub min_posts: Option<i32>,
    pub is_staff: bool,
    pub is_admin: bool,
    pub require_2fa: bool,
    pub sort_order: i32,
}

#[derive(Debug, Clone)]
pub struct ImportPermissionProfile {
    pub id: i64,
    pub name: String,
    pub is_system: bool,
}

#[derive(Debug, Clone)]
pub struct ImportGlobalPermission {
    pub group_id: i64,
    pub permission_key: String,
    pub allow: bool,
}

#[derive(Debug, Clone)]
pub struct ImportBoardPermission {
    pub profile_id: i64,
    pub group_id: i64,
    pub permission_key: String,
    pub allow: bool,
}

#[derive(Debug, Clone)]
pub struct ImportUser {
    pub id: i64,
    pub username: String,
    pub display_name: String,
    pub email: String,
    pub password_hash: String,
    pub password_scheme: PasswordScheme,
    pub status: AccountStatus,
    pub primary_group_id: i64,
    pub additional_group_ids: Vec<i64>,
    pub post_count: i32,
    pub custom_title: String,
    pub signature_raw: String,
    pub signature_format: BodyFormat,
    pub avatar_url: Option<String>,
    pub totp_secret_raw: Option<Vec<u8>>,
    pub last_login_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct ImportBoard {
    pub id: i64,
    pub category_id: i64,
    pub parent_board_id: Option<i64>,
    pub permission_profile_id: i64,
    pub name: String,
    pub slug: String,
    pub description: String,
    pub sort_order: i32,
    pub count_posts: bool,
    pub is_recycle_bin: bool,
    pub redirect_url: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ImportBoardModerator {
    pub board_id: i64,
    pub user_id: i64,
}

#[derive(Debug, Clone)]
pub struct ImportBoardModeratorGroup {
    pub board_id: i64,
    pub group_id: i64,
}

#[derive(Debug, Clone)]
pub struct ImportPoll {
    pub id: i64,
    pub question: String,
    pub author_id: Option<i64>,
    pub max_votes: i16,
    pub change_vote: bool,
    pub hide_results_mode: String,
    pub guest_vote: bool,
    pub is_locked: bool,
    pub expires_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
pub struct ImportPollChoice {
    pub poll_id: i64,
    pub source_choice_index: i32,
    pub label: String,
    pub sort_order: i32,
}

#[derive(Debug, Clone)]
pub struct ImportPollVote {
    pub poll_id: i64,
    pub source_choice_index: i32,
    pub user_id: i64,
}

#[derive(Debug, Clone)]
pub struct ImportTopic {
    pub id: i64,
    pub board_id: i64,
    pub author_id: Option<i64>,
    pub author_name_snapshot: String,
    pub title: String,
    pub slug: String,
    pub is_sticky: bool,
    pub is_locked: bool,
    pub is_approved: bool,
    pub view_count: i64,
    pub poll_id: Option<i64>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct ImportMergedTopicRedirect {
    pub legacy_topic_id: i64,
    pub target_topic_id: i64,
}

#[derive(Debug, Clone)]
pub struct ImportPost {
    pub id: i64,
    pub topic_id: i64,
    pub board_id: i64,
    pub author_id: Option<i64>,
    pub author_name_snapshot: String,
    pub subject: String,
    pub body_raw: String,
    pub body_format: BodyFormat,
    pub is_approved: bool,
    pub edited_at: Option<DateTime<Utc>>,
    pub edit_reason: String,
    pub ip_addr: Option<std::net::IpAddr>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub enum AttachmentPayload {
    FilePath(PathBuf),
    Bytes(Vec<u8>),
}

#[derive(Debug, Clone)]
pub struct ImportAttachment {
    pub id: i64,
    pub post_id: Option<i64>,
    pub uploader_id: Option<i64>,
    pub avatar_user_id: Option<i64>,
    pub is_avatar: bool,
    pub filename: String,
    pub mime_hint: String,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub expected_size_bytes: Option<i64>,
    pub download_count: i32,
    pub payload: Option<AttachmentPayload>,
    pub thumbnail_payload: Option<AttachmentPayload>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct ImportSmiley {
    pub code: String,
    pub filename: String,
    pub description: String,
    pub sort_order: i32,
    pub show_in_toolbar: bool,
}

#[derive(Debug, Clone)]
pub struct ImportCustomField {
    pub id: i64,
    pub slug: String,
    pub name: String,
    pub description: String,
    pub field_type: String,
    pub options_json: serde_json::Value,
    pub show_on_profile: bool,
    pub show_on_post: bool,
    pub sort_order: i32,
}

#[derive(Debug, Clone)]
pub struct ImportCustomFieldValue {
    pub user_id: i64,
    pub field_id: i64,
    pub value: String,
}

#[derive(Debug, Clone)]
pub struct ImportPmConversation {
    pub id: i64,
    pub subject: String,
    pub created_by: Option<i64>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct ImportPmParticipant {
    pub conversation_id: i64,
    pub user_id: i64,
    pub last_read_pm_id: i64,
    pub is_deleted: bool,
}

#[derive(Debug, Clone)]
pub struct ImportPmMessage {
    pub id: i64,
    pub conversation_id: i64,
    pub sender_id: Option<i64>,
    pub sender_name_snapshot: String,
    pub body_raw: String,
    pub body_format: BodyFormat,
    pub ip_addr: Option<std::net::IpAddr>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct ImportPmLabel {
    pub id: i64,
    pub user_id: i64,
    pub name: String,
    pub color: Option<String>,
    pub sort_order: i32,
}

#[derive(Debug, Clone)]
pub struct ImportPmConversationLabel {
    pub conversation_id: i64,
    pub user_id: i64,
    pub label_id: i64,
}

#[derive(Debug, Clone)]
pub enum ImportBanRule {
    UserId(i64),
    EmailPattern(String),
    IpCidr(IpNet),
}

#[derive(Debug, Clone)]
pub struct ImportBan {
    pub id: i64,
    pub scope: String,
    pub reason: String,
    pub staff_notes: String,
    pub expires_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub rules: Vec<ImportBanRule>,
}

#[derive(Debug, Clone)]
pub struct ImportTopicReadState {
    pub user_id: i64,
    pub topic_id: i64,
    pub last_read_post_id: i64,
    pub is_unwatched: bool,
}

#[derive(Debug, Clone)]
pub struct ImportBoardReadState {
    pub user_id: i64,
    pub board_id: i64,
    pub mark_read_cutoff_post_id: i64,
}

#[derive(Debug, Clone)]
pub struct ImportBoardSubscription {
    pub user_id: i64,
    pub board_id: i64,
}

#[derive(Debug, Clone)]
pub struct ImportTopicSubscription {
    pub user_id: i64,
    pub topic_id: i64,
}

#[derive(Debug, Clone)]
pub struct ImportDraft {
    pub user_id: i64,
    pub board_id: Option<i64>,
    pub topic_id: Option<i64>,
    pub subject: String,
    pub body_raw: String,
    pub body_format: BodyFormat,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct ImportReport {
    pub id: i64,
    pub target_type: String,
    pub target_id: i64,
    pub board_id: Option<i64>,
    pub reporter_id: Option<i64>,
    pub reason: String,
    pub status: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct ImportReportComment {
    pub id: i64,
    pub report_id: i64,
    pub author_id: Option<i64>,
    pub body: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct ImportAuditEvent {
    pub actor_id: Option<i64>,
    pub actor_name_snapshot: String,
    pub action: String,
    pub target_type: String,
    pub target_id: Option<i64>,
    pub ip_addr: Option<std::net::IpAddr>,
    pub metadata: serde_json::Value,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct ImportReactionType {
    pub reaction_key: String,
    pub emoji: String,
    pub label: String,
    pub sort_order: i32,
    pub is_enabled: bool,
}

#[derive(Debug, Clone)]
pub struct ImportPostReaction {
    pub post_id: i64,
    pub user_id: i64,
    pub reaction_key: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct ImportBookmark {
    pub user_id: i64,
    pub post_id: i64,
    pub note: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct ImportTopicRating {
    pub topic_id: i64,
    pub user_id: i64,
    pub rating: i16,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct ImportTopicRatingSummary {
    pub topic_id: i64,
    pub rating_avg: f32,
    pub rating_count: i32,
}

#[derive(Debug, Clone)]
pub struct ImportMonthlyActivityPeak {
    pub year_month: String,
    pub board_id: i64,
    pub peak_members_online: i32,
    pub avg_members_online: f32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ImportWatermark {
    pub max_user_id: i64,
    pub max_topic_id: i64,
    pub max_post_id: i64,
    pub max_attach_id: i64,
    pub max_pm_id: i64,
    pub max_edited_at: i64,
}

#[derive(Debug, Clone, Default)]
pub struct ImportDataset {
    pub settings: ImportSettings,
    pub categories: Vec<ImportCategory>,
    pub groups: Vec<ImportGroup>,
    pub permission_profiles: Vec<ImportPermissionProfile>,
    pub global_permissions: Vec<ImportGlobalPermission>,
    pub board_permissions: Vec<ImportBoardPermission>,
    pub users: Vec<ImportUser>,
    pub boards: Vec<ImportBoard>,
    pub board_moderators: Vec<ImportBoardModerator>,
    pub board_moderator_groups: Vec<ImportBoardModeratorGroup>,
    pub polls: Vec<ImportPoll>,
    pub poll_choices: Vec<ImportPollChoice>,
    pub poll_votes: Vec<ImportPollVote>,
    pub topics: Vec<ImportTopic>,
    pub merged_topic_redirects: Vec<ImportMergedTopicRedirect>,
    pub posts: Vec<ImportPost>,
    pub attachments: Vec<ImportAttachment>,
    pub smileys: Vec<ImportSmiley>,
    pub smiley_map: BTreeMap<String, String>,
    pub custom_fields: Vec<ImportCustomField>,
    pub custom_field_values: Vec<ImportCustomFieldValue>,
    pub pm_conversations: Vec<ImportPmConversation>,
    pub pm_participants: Vec<ImportPmParticipant>,
    pub pm_messages: Vec<ImportPmMessage>,
    pub pm_labels: Vec<ImportPmLabel>,
    pub pm_conversation_labels: Vec<ImportPmConversationLabel>,
    pub bans: Vec<ImportBan>,
    pub topic_read_states: Vec<ImportTopicReadState>,
    pub board_read_states: Vec<ImportBoardReadState>,
    pub board_subscriptions: Vec<ImportBoardSubscription>,
    pub topic_subscriptions: Vec<ImportTopicSubscription>,
    pub drafts: Vec<ImportDraft>,
    pub reports: Vec<ImportReport>,
    pub report_comments: Vec<ImportReportComment>,
    pub audit_events: Vec<ImportAuditEvent>,
    pub reaction_types: Vec<ImportReactionType>,
    pub post_reactions: Vec<ImportPostReaction>,
    pub bookmarks: Vec<ImportBookmark>,
    pub topic_ratings: Vec<ImportTopicRating>,
    pub topic_rating_summaries: Vec<ImportTopicRatingSummary>,
    pub monthly_activity_peaks: Vec<ImportMonthlyActivityPeak>,
    pub watermark: ImportWatermark,
}
