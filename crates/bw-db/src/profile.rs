//! PostgreSQL repository for custom profile fields and user field values.

use bw_core::types::UserId;
use serde_json::Value;
use sqlx::{FromRow, PgPool};

use crate::error::DbError;

#[derive(Debug, Clone, FromRow)]
pub struct CustomProfileField {
    pub id: i64,
    pub slug: String,
    pub name: String,
    pub description: String,
    pub field_type: String,
    pub options_json: Value,
    pub show_on_profile: bool,
    pub show_on_post: bool,
    pub editable_by: String,
    pub sort_order: i32,
}

#[derive(Debug, Clone, FromRow)]
pub struct UserCustomFieldEntry {
    pub field_id: i64,
    pub slug: String,
    pub name: String,
    pub description: String,
    pub field_type: String,
    pub options_json: Value,
    pub show_on_profile: bool,
    pub show_on_post: bool,
    pub editable_by: String,
    pub value: String,
}

pub struct ProfileRepo;

impl ProfileRepo {
    pub async fn list_fields(pool: &PgPool) -> Result<Vec<CustomProfileField>, DbError> {
        let rows = sqlx::query_as::<_, CustomProfileField>(
            "SELECT id, slug, name, description, field_type, options_json,
                    show_on_profile, show_on_post, editable_by, sort_order
             FROM custom_profile_fields
             ORDER BY sort_order ASC, id ASC",
        )
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn create_field(
        pool: &PgPool,
        slug: &str,
        name: &str,
        description: &str,
        field_type: &str,
        options_json: Value,
        show_on_profile: bool,
        show_on_post: bool,
        editable_by: &str,
        sort_order: i32,
    ) -> Result<CustomProfileField, DbError> {
        let ftype = match field_type {
            "textarea" | "select" | "checkbox" => field_type,
            _ => "text",
        };
        let ed = match editable_by {
            "staff" | "admin" => editable_by,
            _ => "user",
        };
        let rec = sqlx::query_as::<_, CustomProfileField>(
            "INSERT INTO custom_profile_fields (
                slug, name, description, field_type, options_json,
                show_on_profile, show_on_post, editable_by, sort_order
             )
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
             RETURNING id, slug, name, description, field_type, options_json,
                       show_on_profile, show_on_post, editable_by, sort_order",
        )
        .bind(slug.trim())
        .bind(name.trim())
        .bind(description.trim())
        .bind(ftype)
        .bind(options_json)
        .bind(show_on_profile)
        .bind(show_on_post)
        .bind(ed)
        .bind(sort_order)
        .fetch_one(pool)
        .await?;
        Ok(rec)
    }

    pub async fn delete_field(pool: &PgPool, field_id: i64) -> Result<(), DbError> {
        sqlx::query("DELETE FROM custom_profile_fields WHERE id = $1")
            .bind(field_id)
            .execute(pool)
            .await?;
        Ok(())
    }

    pub async fn get_user_field_values(
        pool: &PgPool,
        user_id: UserId,
    ) -> Result<Vec<UserCustomFieldEntry>, DbError> {
        let rows = sqlx::query_as::<_, UserCustomFieldEntry>(
            "SELECT f.id AS field_id, f.slug, f.name, f.description, f.field_type,
                    f.options_json, f.show_on_profile, f.show_on_post, f.editable_by,
                    COALESCE(v.value, '') AS value
             FROM custom_profile_fields f
             LEFT JOIN user_custom_field_values v
               ON v.field_id = f.id AND v.user_id = $1
             ORDER BY f.sort_order ASC, f.id ASC",
        )
        .bind(user_id.0)
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn set_user_field_values(
        pool: &PgPool,
        user_id: UserId,
        updates: &[(i64, String)],
        is_staff: bool,
        is_admin: bool,
    ) -> Result<(), DbError> {
        let fields = Self::list_fields(pool).await?;
        let mut tx = pool.begin().await?;
        for (fid, val) in updates {
            let Some(def) = fields.iter().find(|f| f.id == *fid) else {
                continue;
            };
            let allowed = match def.editable_by.as_str() {
                "admin" => is_admin,
                "staff" => is_staff || is_admin,
                _ => true,
            };
            if !allowed {
                continue;
            }
            let clean_val = val.trim();
            if clean_val.is_empty() {
                sqlx::query(
                    "DELETE FROM user_custom_field_values WHERE user_id = $1 AND field_id = $2",
                )
                .bind(user_id.0)
                .bind(fid)
                .execute(&mut *tx)
                .await?;
            } else {
                sqlx::query(
                    "INSERT INTO user_custom_field_values (user_id, field_id, value, updated_at)
                     VALUES ($1, $2, $3, NOW())
                     ON CONFLICT (user_id, field_id) DO UPDATE
                     SET value = EXCLUDED.value, updated_at = NOW()",
                )
                .bind(user_id.0)
                .bind(fid)
                .bind(clean_val)
                .execute(&mut *tx)
                .await?;
            }
        }
        tx.commit().await?;
        Ok(())
    }
}
