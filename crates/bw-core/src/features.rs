//! Composable Feature Packs & coarse-grained Individual Features catalog (`BP-039` / `IDEA-016`).
//!
//! Pure domain metadata and conflict/impact evaluation with zero HTTP or SQL coupling.

use std::collections::HashSet;

use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FeatureCategory {
    LiveAndPresence,
    ComposerAndMedia,
    CommunityAndSocial,
    KnowledgeAndNavigation,
    SecurityAndPrivacy,
    Integrations,
}

impl FeatureCategory {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::LiveAndPresence => "Live & Presence",
            Self::ComposerAndMedia => "Composer & Media",
            Self::CommunityAndSocial => "Community & Social",
            Self::KnowledgeAndNavigation => "Knowledge & Navigation",
            Self::SecurityAndPrivacy => "Security & Privacy",
            Self::Integrations => "Integrations",
        }
    }

    #[must_use]
    pub const fn all() -> &'static [Self] {
        &[
            Self::LiveAndPresence,
            Self::ComposerAndMedia,
            Self::CommunityAndSocial,
            Self::KnowledgeAndNavigation,
            Self::SecurityAndPrivacy,
            Self::Integrations,
        ]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CalloutLevel {
    Warning,
    Info,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FeatureCallout {
    pub level: CalloutLevel,
    pub code: &'static str,
    pub message: String,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct FeatureDefinition {
    pub id: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub category: FeatureCategory,
    pub default_enabled: bool,
    pub outbound_network: bool,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct FeaturePackDefinition {
    pub id: &'static str,
    pub name: &'static str,
    pub tagline: &'static str,
    pub description: &'static str,
    pub included_features: &'static [&'static str],
    pub optional_features: &'static [&'static str],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PackState {
    Full,
    Partial,
    Off,
}

pub const CORE_FORUM_CAPABILITIES: &[(&str, &str)] = &[
    (
        "Board Hierarchy & Numbered Pagination",
        "Categories, boards, sub-boards, chronological threads, and classic numbered pages.",
    ),
    (
        "Cutoff-Safe Unread Engine & Visual Dividers",
        "3-tier monotonic read cutoffs, \"New posts\" divider, :target highlight, and Mark Unread From Here.",
    ),
    (
        "Cross-Tab Sync & Relative Timestamps",
        "Zero-server BroadcastChannel read/badge sync across tabs and live relative timestamps.",
    ),
    (
        "Auth, RBAC, CSRF, 2FA & Moderation",
        "Argon2id/Passkeys/TOTP, deny-wins permissions, Private Messages, Full-Text Search, and full mod tools.",
    ),
];

pub const FEATURE_CATALOG: &[FeatureDefinition] = &[
    // Live & Presence
    FeatureDefinition {
        id: "live_updates.enabled",
        label: "Real-Time SSE Live Updates",
        description: "Streams live reply pills, live nav badges, open-thread lock/edit/delete notices, and board/PM activity over Server-Sent Events.",
        category: FeatureCategory::LiveAndPresence,
        default_enabled: true,
        outbound_network: false,
    },
    FeatureDefinition {
        id: "live_updates.auto_load",
        label: "Opt-In Auto-Load New Replies",
        description: "Allows members to opt into automatic in-place reply appending on the last page (auto-pauses when scrolled up or editing).",
        category: FeatureCategory::LiveAndPresence,
        default_enabled: true,
        outbound_network: false,
    },
    FeatureDefinition {
        id: "live_updates.presence_refresh",
        label: "Dynamic Who's Online & Viewing Refresh",
        description: "Quietly refreshes /who, Board Index online users, and Viewing-this-board/topic strips without extending idle sessions.",
        category: FeatureCategory::LiveAndPresence,
        default_enabled: true,
        outbound_network: false,
    },
    FeatureDefinition {
        id: "live_updates.popovers",
        label: "Header Alerts & PMs Quick-Peek Popovers",
        description: "Opens quick-peek dropdown panels for Alerts and PMs without navigating away from the current thread.",
        category: FeatureCategory::LiveAndPresence,
        default_enabled: true,
        outbound_network: false,
    },
    FeatureDefinition {
        id: "live_updates.mod_badge",
        label: "Live Staff Moderation Queue Badge",
        description: "Displays a live-updating queue counter on the Mod nav link strictly for staff and administrators.",
        category: FeatureCategory::LiveAndPresence,
        default_enabled: true,
        outbound_network: false,
    },
    FeatureDefinition {
        id: "live_updates.desktop_notifications",
        label: "Opt-In Browser Desktop Notifications",
        description: "Lets members explicitly opt into browser notifications for PMs, @mentions, and quotes while tabs are hidden.",
        category: FeatureCategory::LiveAndPresence,
        default_enabled: true,
        outbound_network: false,
    },
    // Composer & Media
    FeatureDefinition {
        id: "feature.visual_composer",
        label: "Live Visual Markdown Composer",
        description: "Enables the self-hosted zero-CDN Visual | Source | Preview editor for Markdown posts while keeping BBCode lossless.",
        category: FeatureCategory::ComposerAndMedia,
        default_enabled: true,
        outbound_network: false,
    },
    FeatureDefinition {
        id: "plugin.embeds.enabled",
        label: "Rich Media & Link Embeds (bw-embeds)",
        description: "Renders click-to-load YouTube/Vimeo cards and SSRF-guarded OpenGraph/X preview cards.",
        category: FeatureCategory::ComposerAndMedia,
        default_enabled: true,
        outbound_network: true,
    },
    FeatureDefinition {
        id: "media.mirror_external_images",
        label: "External Image Mirroring (Anti-Link-Rot)",
        description: "Asynchronously caches external post images locally with SSRF/EXIF hardening so third-party links never rot.",
        category: FeatureCategory::ComposerAndMedia,
        default_enabled: false,
        outbound_network: true,
    },
    FeatureDefinition {
        id: "uploads.video_enabled",
        label: "Inline Video Attachment Uploads",
        description: "Allows members to upload MP4/WebM/Ogg videos with zero-FFmpeg client-captured posters and chunked byte-range streaming.",
        category: FeatureCategory::ComposerAndMedia,
        default_enabled: true,
        outbound_network: false,
    },
    FeatureDefinition {
        id: "uploads.audio_enabled",
        label: "Inline Audio Attachment Uploads",
        description: "Allows members to upload MP3/Ogg/WAV/FLAC/AAC audio clips with inline HTML5 players.",
        category: FeatureCategory::ComposerAndMedia,
        default_enabled: true,
        outbound_network: false,
    },
    // Community & Social
    FeatureDefinition {
        id: "plugin.reactions.enabled",
        label: "Post Reactions (bw-reactions)",
        description: "Enables configurable emoji reaction pills under posts with live count updates.",
        category: FeatureCategory::CommunityAndSocial,
        default_enabled: true,
        outbound_network: false,
    },
    FeatureDefinition {
        id: "plugin.bookmarks.enabled",
        label: "Personal Post Bookmarks (bw-bookmarks)",
        description: "Allows members to bookmark individual posts with personal notes under /plugins/bookmarks.",
        category: FeatureCategory::CommunityAndSocial,
        default_enabled: true,
        outbound_network: false,
    },
    FeatureDefinition {
        id: "plugin.activity.enabled",
        label: "Community Activity Statistics (bw-activity)",
        description: "Displays the 14-day community activity panel and tabbed historical/rhythm charts under /plugins/activity.",
        category: FeatureCategory::CommunityAndSocial,
        default_enabled: true,
        outbound_network: false,
    },
    FeatureDefinition {
        id: "feature.topic_ratings",
        label: "Per-Board 1-5 Star Topic Ratings",
        description: "Allows boards with ratings enabled to display interactive 1-5 star ratings and rating search filters.",
        category: FeatureCategory::CommunityAndSocial,
        default_enabled: true,
        outbound_network: false,
    },
    FeatureDefinition {
        id: "feature.tags",
        label: "Topic Tags & /tags Discovery",
        description: "Allows tagging topics with up to 5 searchable tags and browsing RBAC-filtered /tags/{slug} pages.",
        category: FeatureCategory::CommunityAndSocial,
        default_enabled: true,
        outbound_network: false,
    },
    FeatureDefinition {
        id: "feature.mentions",
        label: "@mention Autocomplete Suggestions",
        description: "Provides an authenticated @username autocomplete dropdown while composing posts.",
        category: FeatureCategory::CommunityAndSocial,
        default_enabled: true,
        outbound_network: false,
    },
    // Knowledge & Navigation
    FeatureDefinition {
        id: "feature.solutions",
        label: "Accepted Solutions (Q&A / Solved Mode)",
        description: "Enables marking an accepted solution post on boards configured for Q&A / Solved threads.",
        category: FeatureCategory::KnowledgeAndNavigation,
        default_enabled: true,
        outbound_network: false,
    },
    FeatureDefinition {
        id: "feature.threadmarks",
        label: "Threadmarks & Reader Mode",
        description: "Lets topic authors and moderators curate chapter threadmarks and a streamlined Reader Mode view.",
        category: FeatureCategory::KnowledgeAndNavigation,
        default_enabled: true,
        outbound_network: false,
    },
    FeatureDefinition {
        id: "feature.backlinks",
        label: "Internal Topic Backlinks (\"Referenced In\")",
        description: "Displays RBAC-filtered cross-topic backlink panels showing where a thread is referenced.",
        category: FeatureCategory::KnowledgeAndNavigation,
        default_enabled: true,
        outbound_network: false,
    },
    FeatureDefinition {
        id: "feature.saved_searches",
        label: "User Saved Searches",
        description: "Allows signed-in members to save and revisit structured search queries on /search.",
        category: FeatureCategory::KnowledgeAndNavigation,
        default_enabled: true,
        outbound_network: false,
    },
    FeatureDefinition {
        id: "feature.custom_pages",
        label: "Custom Markdown Pages (/pages/{slug})",
        description: "Allows administrators to publish Markdown pages (Rules, FAQ, About, Privacy) with visibility controls and header/footer pinning.",
        category: FeatureCategory::KnowledgeAndNavigation,
        default_enabled: true,
        outbound_network: false,
    },
    // Security & Privacy
    FeatureDefinition {
        id: "site.private_forum_mode",
        label: "Private Forum Mode (Members Only)",
        description: "Blocks all guest browsing behind Layer-1 PrivateForumGuard so only authenticated members can view content.",
        category: FeatureCategory::SecurityAndPrivacy,
        default_enabled: false,
        outbound_network: false,
    },
    FeatureDefinition {
        id: "site.hide_stats_from_guests",
        label: "Hide Online Presence & Stats from Guests",
        description: "Hides Who's Online, Users Viewing strips, Info Center stats, and Activity Statistics from unauthenticated guests.",
        category: FeatureCategory::SecurityAndPrivacy,
        default_enabled: true,
        outbound_network: false,
    },
    FeatureDefinition {
        id: "feature.ip_allowlist",
        label: "Per-User Login IP/CIDR Allowlist",
        description: "Lets members lock down their own login access to specific IP addresses or CIDR ranges in Account Settings.",
        category: FeatureCategory::SecurityAndPrivacy,
        default_enabled: true,
        outbound_network: false,
    },
    FeatureDefinition {
        id: "security.probation_enabled",
        label: "New-Member Probation Queue",
        description: "Holds new members' initial posts in the moderation approval queue until they pass the probation post threshold.",
        category: FeatureCategory::SecurityAndPrivacy,
        default_enabled: false,
        outbound_network: false,
    },
    // Integrations
    FeatureDefinition {
        id: "federation.enabled",
        label: "ActivityPub Federation Bridge",
        description: "Exposes public boards over ActivityPub/WebFinger/NodeInfo/FEP-1b12/FEP-7888 (automatically blocked when Private Forum Mode is enabled).",
        category: FeatureCategory::Integrations,
        default_enabled: false,
        outbound_network: true,
    },
    FeatureDefinition {
        id: "feature.subscribed_boards",
        label: "Subscribed Federated Boards (Allowlist-Only)",
        description: "Allows mapping local boards to explicitly allowlisted remote FEP-1b12 Group actors with retention caps and read-only defaults.",
        category: FeatureCategory::Integrations,
        default_enabled: false,
        outbound_network: true,
    },
    FeatureDefinition {
        id: "feature.oidc_login",
        label: "Generic OIDC / OAuth2 External Login",
        description: "Strictly opt-in external OIDC sign-in with PKCE (S256) and encrypted client secrets alongside primary local password & passkey auth.",
        category: FeatureCategory::Integrations,
        default_enabled: false,
        outbound_network: true,
    },
    FeatureDefinition {
        id: "feature.webhooks",
        label: "Outgoing Signed Webhooks",
        description: "Delivers HMAC-SHA256 signed event payloads to admin-configured external webhook URLs.",
        category: FeatureCategory::Integrations,
        default_enabled: true,
        outbound_network: true,
    },
    FeatureDefinition {
        id: "feature.wasm_plugins",
        label: "Sandboxed WASM Plugins & Registry",
        description: "Enables installing and managing post-quantum signed drop-in .bwp WASM plugins under /admin/plugins.",
        category: FeatureCategory::Integrations,
        default_enabled: true,
        outbound_network: false,
    },
    FeatureDefinition {
        id: "plugin.rss_importer.enabled",
        label: "RSS/Atom-to-Board Feed Importer (PLG-001)",
        description: "Periodically polls admin-configured SSRF-checked RSS/Atom feeds and imports deduplicated discussion topics into designated boards.",
        category: FeatureCategory::Integrations,
        default_enabled: false,
        outbound_network: true,
    },
    FeatureDefinition {
        id: "plugin.bluesky_crosspost.enabled",
        label: "Bluesky / ATProto Outbound Cross-Poster (PLG-002)",
        description: "Syndicates new public board topics to an admin-configured Bluesky/ATProto account (encrypted credentials, strictly blocked on private boards and Private Forum Mode).",
        category: FeatureCategory::Integrations,
        default_enabled: false,
        outbound_network: true,
    },
    FeatureDefinition {
        id: "plugin.sponsors.enabled",
        label: "Privacy-First Sponsor & Banner Slots (PLG-006)",
        description: "Renders self-hosted sponsor banners in header, footer, and between-posts slots with group exemptions and local-only counters (zero external ad scripts).",
        category: FeatureCategory::CommunityAndSocial,
        default_enabled: false,
        outbound_network: false,
    },
    FeatureDefinition {
        id: "plugin.classifieds.enabled",
        label: "Classifieds / Marketplace Boards (PLG-003)",
        description: "Designates specific boards as structured Classifieds boards with Price, Currency, Location, Condition, status pills, Sold strikethrough/auto-lock, and expiry reminders.",
        category: FeatureCategory::CommunityAndSocial,
        default_enabled: false,
        outbound_network: false,
    },
    FeatureDefinition {
        id: "plugin.downloads.enabled",
        label: "Downloads & Resource Directory (PLG-004)",
        description: "Structured file & resource catalog with categories, version history, changelogs, EXIF-stripped screenshots, RBAC-scoped downloads, and auto-linked discussion topics.",
        category: FeatureCategory::KnowledgeAndNavigation,
        default_enabled: false,
        outbound_network: false,
    },
    FeatureDefinition {
        id: "plugin.gallery.enabled",
        label: "Site-Wide Media Gallery & Member Albums (PLG-005)",
        description: "Aggregates RBAC-filtered thread photo attachments alongside member albums with lightbox browsing, captions/tags, and strict automatic EXIF/GPS stripping.",
        category: FeatureCategory::ComposerAndMedia,
        default_enabled: false,
        outbound_network: false,
    },
];

pub const FEATURE_PACKS: &[FeaturePackDefinition] = &[
    FeaturePackDefinition {
        id: "live_experience",
        name: "Live & Dynamic Experience",
        tagline: "Real-time SSE replies, live badges, popovers & dynamic presence",
        description: "Adds calm, classic-forum-friendly live updates with sticky reply pills, quick-peek Alerts/PM popovers, dynamic Who's Online refresh, and live staff mod badges.",
        included_features: &[
            "live_updates.enabled",
            "live_updates.popovers",
            "live_updates.presence_refresh",
            "live_updates.mod_badge",
        ],
        optional_features: &[
            "live_updates.auto_load",
            "live_updates.desktop_notifications",
        ],
    },
    FeaturePackDefinition {
        id: "rich_media",
        name: "Rich Media & Visual Authoring",
        tagline: "Live visual Markdown composer, rich link embeds & image archiving",
        description: "Upgrades posting and media durability with the self-hosted visual editor, privacy-preserving click-to-load embeds, and optional external image mirroring.",
        included_features: &["feature.visual_composer", "plugin.embeds.enabled"],
        optional_features: &["media.mirror_external_images", "plugin.gallery.enabled"],
    },
    FeaturePackDefinition {
        id: "community_engagement",
        name: "Community Engagement",
        tagline: "Reactions, bookmarks, topic ratings, tags, @mentions & activity charts",
        description: "Gives active communities lightweight interaction tools, historical activity analytics, and discovery tags without algorithmic feed clutter.",
        included_features: &[
            "plugin.reactions.enabled",
            "plugin.bookmarks.enabled",
            "plugin.activity.enabled",
            "feature.topic_ratings",
            "feature.tags",
            "feature.mentions",
        ],
        optional_features: &["plugin.classifieds.enabled", "plugin.sponsors.enabled"],
    },
    FeaturePackDefinition {
        id: "knowledge_base",
        name: "Long-Form & Q&A Knowledge Base",
        tagline: "Accepted solutions, threadmarks, Reader Mode, backlinks & saved searches",
        description: "Ideal for technical forums, build logs, and support communities that curate durable answers and multi-part guides.",
        included_features: &[
            "feature.solutions",
            "feature.threadmarks",
            "feature.backlinks",
            "feature.saved_searches",
        ],
        optional_features: &["plugin.downloads.enabled"],
    },
    FeaturePackDefinition {
        id: "private_security",
        name: "Private & High-Security Community",
        tagline: "Members-only access, hidden guest stats, IP allowlists & probation",
        description: "Hardens private or invite-only communities with Layer-1 Private Forum Mode, member login IP allowlists, and optional new-member anti-spam probation.",
        included_features: &[
            "site.private_forum_mode",
            "site.hide_stats_from_guests",
            "feature.ip_allowlist",
        ],
        optional_features: &["security.probation_enabled"],
    },
    FeaturePackDefinition {
        id: "integrations",
        name: "Federation & External Integrations",
        tagline: "Signed webhooks, sandboxed WASM plugins & optional ActivityPub",
        description: "Connects your forum with bots, external automations, drop-in WASM extensions, and optional public ActivityPub federation.",
        included_features: &["feature.webhooks", "feature.wasm_plugins"],
        optional_features: &[
            "federation.enabled",
            "plugin.rss_importer.enabled",
            "plugin.bluesky_crosspost.enabled",
        ],
    },
];

#[must_use]
pub fn find_feature(id: &str) -> Option<&'static FeatureDefinition> {
    FEATURE_CATALOG.iter().find(|f| f.id == id)
}

#[must_use]
pub fn pack_state(pack: &FeaturePackDefinition, enabled: &HashSet<String>) -> PackState {
    if pack.included_features.is_empty() {
        return PackState::Off;
    }
    let count = pack
        .included_features
        .iter()
        .filter(|id| enabled.contains(**id))
        .count();
    if count == pack.included_features.len() {
        PackState::Full
    } else if count > 0
        || pack
            .optional_features
            .iter()
            .any(|id| enabled.contains(*id))
    {
        PackState::Partial
    } else {
        PackState::Off
    }
}

/// Evaluates cross-feature conflicts, dependencies, and outbound-network callouts
/// shown in the `/admin/features` Active Configuration Summary before saving.
#[must_use]
pub fn evaluate_feature_impacts(enabled: &HashSet<String>) -> Vec<FeatureCallout> {
    let mut out = Vec::new();

    if enabled.contains("federation.enabled") && enabled.contains("site.private_forum_mode") {
        out.push(FeatureCallout {
            level: CalloutLevel::Warning,
            code: "conflict.private_federation",
            message: "Conflict: ActivityPub Federation is automatically blocked while Private Forum Mode is enabled.".to_string(),
        });
    }

    if enabled.contains("plugin.bluesky_crosspost.enabled")
        && enabled.contains("site.private_forum_mode")
    {
        out.push(FeatureCallout {
            level: CalloutLevel::Warning,
            code: "conflict.private_bluesky",
            message: "Conflict: Bluesky / ATProto Cross-Poster is strictly blocked while Private Forum Mode is enabled.".to_string(),
        });
    }

    let live_on = enabled.contains("live_updates.enabled");
    if !live_on {
        let orphaned: Vec<&str> = [
            "live_updates.auto_load",
            "live_updates.presence_refresh",
            "live_updates.desktop_notifications",
        ]
        .into_iter()
        .filter(|id| enabled.contains(*id))
        .collect();
        if !orphaned.is_empty() {
            out.push(FeatureCallout {
                level: CalloutLevel::Info,
                code: "dependency.live_master",
                message: "Real-Time SSE Live Updates is disabled, so live sub-features (Auto-Load, Dynamic Presence, Desktop Notifications) remain inactive until SSE is turned back on.".to_string(),
            });
        }
    }

    let outbound: Vec<&str> = FEATURE_CATALOG
        .iter()
        .filter(|f| f.outbound_network && enabled.contains(f.id))
        .map(|f| f.label)
        .collect();
    if !outbound.is_empty() {
        out.push(FeatureCallout {
            level: CalloutLevel::Info,
            code: "impact.outbound_network",
            message: format!(
                "Outbound server-side network requests enabled by: {}.",
                outbound.join(", ")
            ),
        });
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_forum_and_federation_flags_conflict_warning() {
        let mut set = HashSet::new();
        set.insert("site.private_forum_mode".to_string());
        set.insert("federation.enabled".to_string());
        let callouts = evaluate_feature_impacts(&set);
        assert!(
            callouts.iter().any(
                |c| c.code == "conflict.private_federation" && c.level == CalloutLevel::Warning
            )
        );
    }

    #[test]
    fn disabled_live_master_flags_dependency_callout() {
        let mut set = HashSet::new();
        set.insert("live_updates.auto_load".to_string());
        let callouts = evaluate_feature_impacts(&set);
        assert!(
            callouts
                .iter()
                .any(|c| c.code == "dependency.live_master" && c.level == CalloutLevel::Info)
        );
    }

    #[test]
    fn pack_state_distinguishes_full_partial_and_off() {
        let pack = &FEATURE_PACKS[1]; // rich_media: visual_composer + embeds (optional: mirror)
        let mut set = HashSet::new();
        assert_eq!(pack_state(pack, &set), PackState::Off);
        set.insert("feature.visual_composer".to_string());
        assert_eq!(pack_state(pack, &set), PackState::Partial);
        set.insert("plugin.embeds.enabled".to_string());
        assert_eq!(pack_state(pack, &set), PackState::Full);
    }

    #[test]
    fn private_forum_and_bluesky_flags_conflict_warning() {
        let mut set = HashSet::new();
        set.insert("site.private_forum_mode".to_string());
        set.insert("plugin.bluesky_crosspost.enabled".to_string());
        let callouts = evaluate_feature_impacts(&set);
        assert!(
            callouts
                .iter()
                .any(|c| c.code == "conflict.private_bluesky" && c.level == CalloutLevel::Warning)
        );
    }

    #[test]
    fn all_pack_feature_references_exist_in_catalog() {
        for pack in FEATURE_PACKS {
            for id in pack
                .included_features
                .iter()
                .chain(pack.optional_features.iter())
            {
                assert!(
                    find_feature(id).is_some(),
                    "pack {} references unknown feature {}",
                    pack.id,
                    id
                );
            }
        }
    }
}
