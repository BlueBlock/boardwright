//! PostgreSQL repository for interactive polls, choices, and votes.

use bw_core::types::{TopicId, UserId};
use chrono::{DateTime, Duration, Utc};
use sqlx::{FromRow, PgPool};

use crate::error::DbError;

#[derive(Debug, Clone, FromRow)]
pub struct PollRecord {
    pub id: i64,
    pub question: String,
    pub author_id: Option<i64>,
    pub max_votes: i16,
    pub change_vote: bool,
    pub hide_results_mode: String,
    pub guest_vote: bool,
    pub is_locked: bool,
    pub expires_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct PollChoiceRecord {
    pub id: i64,
    pub poll_id: i64,
    pub label: String,
    pub sort_order: i32,
    pub vote_count: i32,
}

#[derive(Debug, Clone)]
pub struct PollView {
    pub poll: PollRecord,
    pub topic_id: Option<i64>,
    pub board_id: Option<i64>,
    pub topic_slug: Option<String>,
    pub choices: Vec<PollChoiceRecord>,
    pub viewer_choice_ids: Vec<i64>,
    pub total_voters: i64,
    pub total_votes: i64,
}

#[derive(Debug, Clone)]
pub struct NewPollInput<'a> {
    pub question: &'a str,
    pub author_id: Option<UserId>,
    pub max_votes: i16,
    pub change_vote: bool,
    pub hide_results_mode: &'a str,
    pub guest_vote: bool,
    pub expires_in_days: Option<i64>,
    pub choices: &'a [String],
}

pub struct PollRepo;

impl PollRepo {
    pub async fn create_poll_for_topic(
        pool: &PgPool,
        topic_id: TopicId,
        input: NewPollInput<'_>,
    ) -> Result<i64, DbError> {
        let question = input.question.trim();
        if question.is_empty() {
            return Err(DbError::InvalidInput(
                "Poll question cannot be empty.".to_string(),
            ));
        }
        let clean_choices: Vec<String> = input
            .choices
            .iter()
            .map(|c| c.trim().to_string())
            .filter(|c| !c.is_empty())
            .collect();
        if clean_choices.len() < 2 {
            return Err(DbError::InvalidInput(
                "Poll must have at least 2 non-empty choices.".to_string(),
            ));
        }

        let hide_mode = match input.hide_results_mode {
            "after_vote" | "after_expiry" => input.hide_results_mode,
            _ => "always_visible",
        };
        let max_votes = input
            .max_votes
            .clamp(1, i16::try_from(clean_choices.len()).unwrap_or(1));
        let expires_at = input
            .expires_in_days
            .filter(|&d| d > 0)
            .map(|d| Utc::now() + Duration::days(d.min(3650)));

        let mut tx = pool.begin().await?;
        let poll_id: i64 = sqlx::query_scalar(
            "INSERT INTO polls (question, author_id, max_votes, change_vote, hide_results_mode, guest_vote, expires_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7)
             RETURNING id",
        )
        .bind(question)
        .bind(input.author_id.map(|u| u.0))
        .bind(max_votes)
        .bind(input.change_vote)
        .bind(hide_mode)
        .bind(input.guest_vote)
        .bind(expires_at)
        .fetch_one(&mut *tx)
        .await?;

        for (idx, label) in clean_choices.iter().enumerate() {
            sqlx::query(
                "INSERT INTO poll_choices (poll_id, label, sort_order, vote_count)
                 VALUES ($1, $2, $3, 0)",
            )
            .bind(poll_id)
            .bind(label)
            .bind(i32::try_from(idx).unwrap_or(0))
            .execute(&mut *tx)
            .await?;
        }

        sqlx::query("UPDATE topics SET poll_id = $2 WHERE id = $1")
            .bind(topic_id.0)
            .bind(poll_id)
            .execute(&mut *tx)
            .await?;

        tx.commit().await?;
        Ok(poll_id)
    }

    pub async fn get_poll_view(
        pool: &PgPool,
        poll_id: i64,
        viewer_id: Option<UserId>,
    ) -> Result<Option<PollView>, DbError> {
        let poll_fut = sqlx::query_as::<_, PollRecord>(
            "SELECT id, question, author_id, max_votes, change_vote, hide_results_mode,
                    guest_vote, is_locked, expires_at, created_at
             FROM polls WHERE id = $1",
        )
        .bind(poll_id)
        .fetch_optional(pool);

        let topic_fut = sqlx::query_as::<_, (i64, i64, String)>(
            "SELECT id, board_id, slug FROM topics WHERE poll_id = $1 AND deleted_at IS NULL LIMIT 1",
        )
        .bind(poll_id)
        .fetch_optional(pool);

        let choices_fut = sqlx::query_as::<_, PollChoiceRecord>(
            "SELECT id, poll_id, label, sort_order, vote_count
             FROM poll_choices
             WHERE poll_id = $1
             ORDER BY sort_order ASC, id ASC",
        )
        .bind(poll_id)
        .fetch_all(pool);

        let voters_fut = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(DISTINCT user_id) FROM poll_votes WHERE poll_id = $1",
        )
        .bind(poll_id)
        .fetch_one(pool);

        let viewer_fut = async {
            if let Some(uid) = viewer_id {
                sqlx::query_scalar::<_, i64>(
                    "SELECT choice_id FROM poll_votes WHERE poll_id = $1 AND user_id = $2",
                )
                .bind(poll_id)
                .bind(uid.0)
                .fetch_all(pool)
                .await
            } else {
                Ok(Vec::new())
            }
        };

        let (poll_opt, topic_opt, choices, total_voters, viewer_choice_ids) =
            tokio::try_join!(poll_fut, topic_fut, choices_fut, voters_fut, viewer_fut)?;

        let Some(poll) = poll_opt else {
            return Ok(None);
        };
        let total_votes: i64 = choices.iter().map(|c| i64::from(c.vote_count)).sum();
        let (topic_id, board_id, topic_slug) = match topic_opt {
            Some((tid, bid, slug)) => (Some(tid), Some(bid), Some(slug)),
            None => (None, None, None),
        };

        Ok(Some(PollView {
            poll,
            topic_id,
            board_id,
            topic_slug,
            choices,
            viewer_choice_ids,
            total_voters,
            total_votes,
        }))
    }

    pub async fn cast_vote(
        pool: &PgPool,
        poll_id: i64,
        user_id: UserId,
        raw_choice_ids: &[i64],
    ) -> Result<(), DbError> {
        let mut choice_ids = Vec::new();
        for &cid in raw_choice_ids {
            if !choice_ids.contains(&cid) {
                choice_ids.push(cid);
            }
        }
        if choice_ids.is_empty() {
            return Err(DbError::InvalidInput(
                "Select at least one option to vote.".to_string(),
            ));
        }

        let mut tx = pool.begin().await?;
        let poll: Option<PollRecord> = sqlx::query_as::<_, PollRecord>(
            "SELECT id, question, author_id, max_votes, change_vote, hide_results_mode,
                    guest_vote, is_locked, expires_at, created_at
             FROM polls WHERE id = $1 FOR UPDATE",
        )
        .bind(poll_id)
        .fetch_optional(&mut *tx)
        .await?;

        let Some(poll) = poll else {
            return Err(DbError::NotFound("Poll not found".to_string()));
        };

        if poll.is_locked {
            return Err(DbError::InvalidInput("This poll is locked.".to_string()));
        }
        if let Some(exp) = poll.expires_at
            && exp <= Utc::now()
        {
            return Err(DbError::InvalidInput("This poll has closed.".to_string()));
        }
        if choice_ids.len() > usize::try_from(poll.max_votes.max(1)).unwrap_or(1) {
            return Err(DbError::InvalidInput(format!(
                "You may select at most {} option(s).",
                poll.max_votes
            )));
        }

        let valid_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM poll_choices WHERE poll_id = $1 AND id = ANY($2)",
        )
        .bind(poll_id)
        .bind(&choice_ids)
        .fetch_one(&mut *tx)
        .await?;
        if valid_count != i64::try_from(choice_ids.len()).unwrap_or(0) {
            return Err(DbError::InvalidInput("Invalid poll option.".to_string()));
        }

        let existing_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM poll_votes WHERE poll_id = $1 AND user_id = $2",
        )
        .bind(poll_id)
        .bind(user_id.0)
        .fetch_one(&mut *tx)
        .await?;
        if existing_count > 0 && !poll.change_vote {
            return Err(DbError::InvalidInput(
                "Changing votes is disabled for this poll.".to_string(),
            ));
        }

        sqlx::query("DELETE FROM poll_votes WHERE poll_id = $1 AND user_id = $2")
            .bind(poll_id)
            .bind(user_id.0)
            .execute(&mut *tx)
            .await?;

        for cid in choice_ids {
            sqlx::query("INSERT INTO poll_votes (poll_id, choice_id, user_id) VALUES ($1, $2, $3)")
                .bind(poll_id)
                .bind(cid)
                .bind(user_id.0)
                .execute(&mut *tx)
                .await?;
        }

        sqlx::query(
            "UPDATE poll_choices pc
             SET vote_count = (
                 SELECT COUNT(*)::int FROM poll_votes pv
                 WHERE pv.poll_id = $1 AND pv.choice_id = pc.id
             )
             WHERE pc.poll_id = $1",
        )
        .bind(poll_id)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;
        Ok(())
    }
}
