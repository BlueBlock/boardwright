//! `BoardwrightPlugin` trait, UI slots, moderation guards, and registry (Spec #7).

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

use crate::rbac::{PermissionEffect, PermissionScope};
use crate::types::{BoardId, PostId, TopicId, UserId};

#[derive(Debug, Error)]
pub enum PluginError {
    #[error("plugin initialization failed: {0}")]
    Init(String),
    #[error("plugin execution failed: {0}")]
    Execution(String),
}

#[derive(Debug, Clone)]
pub struct PluginMetadata {
    pub id: &'static str,
    pub name: &'static str,
    pub version: &'static str,
    pub description: &'static str,
    pub default_enabled: bool,
}

#[derive(Debug, Clone)]
pub struct PluginMigration {
    pub version: i64,
    pub sql: &'static str,
}

#[derive(Debug, Clone)]
pub struct PluginPermissionDef {
    pub key: String,
    pub scope: PermissionScope,
    pub description: String,
    pub default_member_effect: Option<PermissionEffect>,
}

#[derive(Debug, Clone)]
pub struct CustomBbcodeTag {
    pub name: String,
}

#[derive(Debug, Clone)]
pub struct PluginJobDef {
    pub kind: String,
    pub interval_seconds: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UiSlot {
    TopNavItems,
    BoardIndexPanel,
    TopicHeaderActions,
    PostAuthorMeta,
    PostActionBar,
    ComposerAfterBody,
    ProfileTabs,
    AdminNavItems,
    AdminSettingsPanel,
    HeadAssets,
    FooterSlot,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlotContext {
    pub viewer_id: Option<UserId>,
    pub board_id: Option<BoardId>,
    pub topic_id: Option<TopicId>,
    pub post_id: Option<PostId>,
    pub extra: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PostGuardInput {
    pub author_id: UserId,
    pub board_id: BoardId,
    pub topic_id: Option<TopicId>,
    pub subject: String,
    pub body_raw: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegistrationGuardInput {
    pub username: String,
    pub email: String,
    pub client_ip: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum ModerationDecision {
    Allow,
    HoldForApproval { reason: String },
    Reject { user_message: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", content = "data", rename_all = "snake_case")]
pub enum DomainEvent {
    PostCreated {
        post_id: PostId,
        topic_id: TopicId,
        board_id: BoardId,
        author_id: Option<UserId>,
    },
    TopicCreated {
        topic_id: TopicId,
        board_id: BoardId,
        author_id: Option<UserId>,
    },
    TopicMoved {
        topic_id: TopicId,
        from_board_id: BoardId,
        to_board_id: BoardId,
        moderator_id: UserId,
    },
    UserRegistered {
        user_id: UserId,
        username: String,
    },
    ReportCreated {
        report_id: i64,
        board_id: Option<BoardId>,
    },
}

#[async_trait]
pub trait BoardwrightPlugin: Send + Sync {
    fn metadata(&self) -> PluginMetadata;

    fn migrations(&self) -> Vec<PluginMigration> {
        Vec::new()
    }

    fn permissions(&self) -> Vec<PluginPermissionDef> {
        Vec::new()
    }

    fn bbcode_tags(&self) -> Vec<CustomBbcodeTag> {
        Vec::new()
    }

    fn job_handlers(&self) -> Vec<PluginJobDef> {
        Vec::new()
    }

    fn templates(&self) -> Vec<(&'static str, &'static str)> {
        Vec::new()
    }

    async fn before_post_create(
        &self,
        _input: &PostGuardInput,
    ) -> Result<ModerationDecision, PluginError> {
        Ok(ModerationDecision::Allow)
    }

    async fn before_user_register(
        &self,
        _input: &RegistrationGuardInput,
    ) -> Result<ModerationDecision, PluginError> {
        Ok(ModerationDecision::Allow)
    }

    async fn on_post_rendered(&self, html: String) -> Result<String, PluginError> {
        Ok(html)
    }

    async fn on_event(&self, _event: &DomainEvent) -> Result<(), PluginError> {
        Ok(())
    }

    async fn render_slot(
        &self,
        _slot: UiSlot,
        _ctx: &SlotContext,
    ) -> Result<Option<String>, PluginError> {
        Ok(None)
    }
}

#[derive(Default)]
pub struct PluginRegistry {
    plugins: Vec<Arc<dyn BoardwrightPlugin>>,
}

impl PluginRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, plugin: Arc<dyn BoardwrightPlugin>) {
        self.plugins.push(plugin);
    }

    pub fn plugins(&self) -> &[Arc<dyn BoardwrightPlugin>] {
        &self.plugins
    }

    pub fn get(&self, id: &str) -> Option<Arc<dyn BoardwrightPlugin>> {
        self.plugins.iter().find(|p| p.metadata().id == id).cloned()
    }

    pub fn all_permissions(&self) -> Vec<(String, PluginPermissionDef)> {
        let mut out = Vec::new();
        for p in &self.plugins {
            let pid = p.metadata().id.to_string();
            for perm in p.permissions() {
                out.push((pid.clone(), perm));
            }
        }
        out
    }

    pub fn all_templates(&self) -> HashMap<String, String> {
        let mut out = HashMap::new();
        for p in &self.plugins {
            for (name, body) in p.templates() {
                out.insert(name.to_string(), body.to_string());
            }
        }
        out
    }
}
