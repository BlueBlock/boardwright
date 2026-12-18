//! PostgreSQL repository for Opt-In Generic OIDC/OAuth2 Login (`BP-059`).

use bw_core::types::UserId;
use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::{FromRow, PgPool};

use crate::error::DbError;

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct OidcProviderRecord {
    pub id: i64,
    pub slug: String,
    pub display_name: String,
    pub issuer_url: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub userinfo_endpoint: String,
    pub client_id: String,
    #[serde(skip_serializing)]
    pub client_secret_encrypted: String,
    pub scopes: String,
    pub enabled: bool,
    pub allow_registration: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct UserOidcIdentityRecord {
    pub id: i64,
    pub user_id: i64,
    pub provider_id: i64,
    pub provider_slug: String,
    pub provider_name: String,
    pub subject: String,
    pub email: String,
    pub created_at: DateTime<Utc>,
}

pub struct OidcRepo;

impl OidcRepo {
    pub async fn list_all_providers(pool: &PgPool) -> Result<Vec<OidcProviderRecord>, DbError> {
        let rows = sqlx::query_as::<_, OidcProviderRecord>(
            "SELECT id, slug, display_name, issuer_url, authorization_endpoint, token_endpoint,
                    userinfo_endpoint, client_id, client_secret_encrypted, scopes, enabled,
                    allow_registration, created_at, updated_at
             FROM oidc_providers
             ORDER BY id ASC",
        )
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn list_enabled_providers(pool: &PgPool) -> Result<Vec<OidcProviderRecord>, DbError> {
        let rows = sqlx::query_as::<_, OidcProviderRecord>(
            "SELECT id, slug, display_name, issuer_url, authorization_endpoint, token_endpoint,
                    userinfo_endpoint, client_id, client_secret_encrypted, scopes, enabled,
                    allow_registration, created_at, updated_at
             FROM oidc_providers
             WHERE enabled = TRUE
             ORDER BY id ASC",
        )
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn get_by_slug(
        pool: &PgPool,
        slug: &str,
    ) -> Result<Option<OidcProviderRecord>, DbError> {
        let row = sqlx::query_as::<_, OidcProviderRecord>(
            "SELECT id, slug, display_name, issuer_url, authorization_endpoint, token_endpoint,
                    userinfo_endpoint, client_id, client_secret_encrypted, scopes, enabled,
                    allow_registration, created_at, updated_at
             FROM oidc_providers
             WHERE slug = $1",
        )
        .bind(slug.trim().to_ascii_lowercase())
        .fetch_optional(pool)
        .await?;
        Ok(row)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn create_provider(
        pool: &PgPool,
        slug: &str,
        display_name: &str,
        issuer_url: &str,
        authorization_endpoint: &str,
        token_endpoint: &str,
        userinfo_endpoint: &str,
        client_id: &str,
        client_secret_encrypted: &str,
        scopes: &str,
        enabled: bool,
        allow_registration: bool,
    ) -> Result<OidcProviderRecord, DbError> {
        let clean_slug = crate::v159_pages::validate_page_slug(slug)?;
        let clean_name = display_name.trim();
        if clean_name.is_empty() || client_id.trim().is_empty() {
            return Err(DbError::InvalidInput(
                "Display name and client_id are required.".to_string(),
            ));
        }
        let clean_scopes = if scopes.trim().is_empty() {
            "openid profile email"
        } else {
            scopes.trim()
        };
        let row = sqlx::query_as::<_, OidcProviderRecord>(
            "INSERT INTO oidc_providers (
                slug, display_name, issuer_url, authorization_endpoint, token_endpoint,
                userinfo_endpoint, client_id, client_secret_encrypted, scopes, enabled,
                allow_registration
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
             RETURNING id, slug, display_name, issuer_url, authorization_endpoint, token_endpoint,
                       userinfo_endpoint, client_id, client_secret_encrypted, scopes, enabled,
                       allow_registration, created_at, updated_at",
        )
        .bind(clean_slug)
        .bind(clean_name)
        .bind(issuer_url.trim())
        .bind(authorization_endpoint.trim())
        .bind(token_endpoint.trim())
        .bind(userinfo_endpoint.trim())
        .bind(client_id.trim())
        .bind(client_secret_encrypted)
        .bind(clean_scopes)
        .bind(enabled)
        .bind(allow_registration)
        .fetch_one(pool)
        .await?;
        Ok(row)
    }

    pub async fn toggle_provider(
        pool: &PgPool,
        provider_id: i64,
        enabled: bool,
        allow_registration: bool,
    ) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE oidc_providers
             SET enabled = $2, allow_registration = $3, updated_at = NOW()
             WHERE id = $1",
        )
        .bind(provider_id)
        .bind(enabled)
        .bind(allow_registration)
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn delete_provider(pool: &PgPool, provider_id: i64) -> Result<(), DbError> {
        sqlx::query("DELETE FROM oidc_providers WHERE id = $1")
            .bind(provider_id)
            .execute(pool)
            .await?;
        Ok(())
    }

    pub async fn find_user_id_by_identity(
        pool: &PgPool,
        provider_id: i64,
        subject: &str,
    ) -> Result<Option<UserId>, DbError> {
        let uid: Option<i64> = sqlx::query_scalar(
            "SELECT user_id FROM user_oidc_identities WHERE provider_id = $1 AND subject = $2",
        )
        .bind(provider_id)
        .bind(subject)
        .fetch_optional(pool)
        .await?;
        Ok(uid.map(UserId))
    }

    pub async fn link_identity(
        pool: &PgPool,
        user_id: UserId,
        provider_id: i64,
        subject: &str,
        email: &str,
    ) -> Result<(), DbError> {
        sqlx::query(
            "INSERT INTO user_oidc_identities (user_id, provider_id, subject, email)
             VALUES ($1, $2, $3, $4)
             ON CONFLICT (provider_id, subject) DO NOTHING",
        )
        .bind(user_id.0)
        .bind(provider_id)
        .bind(subject)
        .bind(email)
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn list_user_identities(
        pool: &PgPool,
        user_id: UserId,
    ) -> Result<Vec<UserOidcIdentityRecord>, DbError> {
        let rows = sqlx::query_as::<_, UserOidcIdentityRecord>(
            "SELECT i.id, i.user_id, i.provider_id, p.slug AS provider_slug,
                    p.display_name AS provider_name, i.subject, i.email, i.created_at
             FROM user_oidc_identities i
             JOIN oidc_providers p ON p.id = i.provider_id
             WHERE i.user_id = $1
             ORDER BY i.id ASC",
        )
        .bind(user_id.0)
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn unlink_identity(
        pool: &PgPool,
        user_id: UserId,
        identity_id: i64,
    ) -> Result<u64, DbError> {
        let res = sqlx::query("DELETE FROM user_oidc_identities WHERE id = $1 AND user_id = $2")
            .bind(identity_id)
            .bind(user_id.0)
            .execute(pool)
            .await?;
        Ok(res.rows_affected())
    }
}
