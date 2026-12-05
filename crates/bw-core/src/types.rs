//! Core strongly-typed domain identifiers and value types.

use serde::{Deserialize, Serialize};

macro_rules! id_newtype {
    ($name:ident) => {
        #[derive(
            Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
        )]
        #[serde(transparent)]
        pub struct $name(pub i64);
    };
}

id_newtype!(UserId);
id_newtype!(GroupId);
id_newtype!(CategoryId);
id_newtype!(BoardId);
id_newtype!(TopicId);
id_newtype!(PostId);
id_newtype!(AttachmentId);
id_newtype!(PollId);
id_newtype!(PmConversationId);
id_newtype!(PmMessageId);

pub const GUEST_GROUP_ID: GroupId = GroupId(-1);
pub const REGISTERED_GROUP_ID: GroupId = GroupId(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BodyFormat {
    Markdown,
    SmfBbcode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PasswordScheme {
    Argon2id,
    SmfBcrypt,
    SmfSha1,
    Disabled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountStatus {
    PendingEmail,
    PendingApproval,
    Active,
    Deactivated,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BanScope {
    Full,
    PostOnly,
    RegisterOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PollHideResultsMode {
    AlwaysVisible,
    AfterVote,
    AfterExpiry,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemePreference {
    pub theme_id: Option<String>,
    pub color_scheme: Option<String>,
}
