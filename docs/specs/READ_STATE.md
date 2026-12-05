# 05 — Cutoff-Safe Read-State & Unread Engine Specification

This specification defines Boardwright's cutoff-safe unread tracking engine (`bw-core` + `bw-db`), canonical SQL query shapes, state transitions, edge-case invariants, SMF read-state import behavior, and unit/integration test requirements.

---

## 1. Core Invariant: Three-Tier Monotonic Cutoff Formula

For an authenticated user `u`, board `b`, and visible topic `t`, the user's effective read watermark on `t` is:

```text
effective_read_post_id(u, b, t) = GREATEST(
    u.read_cutoff_post_id,                     -- Tier 1: Global "Mark All Read" & signup baseline
    COALESCE(brs.mark_read_cutoff_post_id, 0), -- Tier 2: Per-board "Mark Board Read" cutoff
    COALESCE(trs.last_read_post_id, 0)         -- Tier 3: Per-topic reading progress / Mark Topic Read
)
```

where `brs` is `board_read_state` for `(u.id, t.board_id)` and `trs` is `topic_read_state` for `(u.id, t.id)`.

### 1.1 Why Monotonic `GREATEST(...)` + Page-Visible `cutoff_post_id` Eliminates Classic Races

1. **No Concurrent Regression:** Every read-state update uses `GREATEST(existing_value, new_value)`. An earlier request or slow tab finishing out of order can never roll a user's read position backward.
2. **Stale-Tab "Mark Read" Race Elimination:**
   - When rendering Board Index, Board View, `/unread`, or `/unread/replies`, the server embeds `cutoff_post_id = MAX(last_post_id)` among the items actually rendered on that page into the `Mark Read` form/button payload.
   - Suppose User A loads Board View showing posts up through `post_id = 1000`.
   - Before User A clicks `Mark Board Read`, User B publishes `post_id = 1001`.
   - User A clicks `Mark Board Read`, submitting `cutoff_post_id = 1000`.
   - PostgreSQL stores `mark_read_cutoff_post_id = 1000`.
   - Because `t.last_post_id (1001) > 1000`, User B's post **stays unread** instead of being silently swallowed!
3. **Server-Side Future-Cutoff Clamping (Tamper Guard):**
   - A malicious or buggy client must never be able to submit `cutoff_post_id = 9223372036854775807` (`i64::MAX`) and permanently blind their unread tracking.
   - On every `POST /mark-read`, the server rejects negative integers (`< 0`) and clamps `submitted_cutoff` against the database's current maximum visible post ID:
     `clamped_cutoff = LEAST($submitted_cutoff, COALESCE((SELECT MAX(id) FROM posts WHERE deleted_at IS NULL AND is_approved = TRUE), 0))`.

---

## 2. Canonical Read Queries (Exact PostgreSQL Shapes)

### 2.1 Topic Unread Predicate
A visible topic `t` (`t.deleted_at IS NULL AND t.is_approved = TRUE AND t.last_post_id IS NOT NULL`) is **unread** for user `u` if and only if:

```sql
t.last_post_id > GREATEST(
    $user_read_cutoff_post_id,
    COALESCE(brs.mark_read_cutoff_post_id, 0),
    COALESCE(trs.last_read_post_id, 0)
)
AND NOT COALESCE(trs.is_unwatched, FALSE)
```

### 2.2 Board Index Unread Dots (Including Sub-Board Rollup)
Using `idx_topics_board_last_post_id (board_id, last_post_id DESC)`, checking whether each accessible board directly contains at least one unread topic executes via a single `EXISTS` index scan per board (without scanning every post):

```sql
SELECT b.id,
       EXISTS (
           SELECT 1
           FROM topics t
           LEFT JOIN topic_read_state trs
                  ON trs.topic_id = t.id AND trs.user_id = $user_id
           LEFT JOIN board_read_state brs
                  ON brs.board_id = t.board_id AND brs.user_id = $user_id
           WHERE t.board_id = b.id
             AND t.deleted_at IS NULL
             AND t.is_approved = TRUE
             AND t.last_post_id IS NOT NULL
             AND NOT COALESCE(trs.is_unwatched, FALSE)
             AND t.last_post_id > GREATEST(
                 $user_read_cutoff_post_id,
                 COALESCE(brs.mark_read_cutoff_post_id, 0),
                 COALESCE(trs.last_read_post_id, 0)
             )
       ) AS has_direct_unread
FROM boards b
WHERE b.id = ANY($allowed_board_ids);
```

- **Sub-Board Rollup in Display:** In `bw-core`, compute `board.has_unread` bottom-up over the accessible board tree: a parent board displays the unread indicator if `has_direct_unread == true` **or** any accessible descendant sub-board has `has_unread == true`.

### 2.3 Jump to First Unread (`GET /topics/{id}/unread`)
1. Verify `board.view` on `t.board_id` and that `t` is visible (`deleted_at IS NULL AND is_approved = TRUE`).
2. Compute `effective_cutoff = GREATEST(u.read_cutoff_post_id, COALESCE(brs.mark_read_cutoff_post_id, 0), COALESCE(trs.last_read_post_id, 0))`.
3. Query the first unread visible post:
   ```sql
   SELECT p.id
   FROM posts p
   WHERE p.topic_id = $topic_id
     AND p.deleted_at IS NULL
     AND p.is_approved = TRUE
     AND p.id > $effective_cutoff
   ORDER BY p.created_at ASC, p.id ASC
   LIMIT 1;
   ```
4. If found (`first_unread_id`), count visible posts strictly preceding `(created_at, id)` in the topic (`position_0_based`), compute `page = (position_0_based / posts_per_page) + 1`, and redirect `302` to `/topics/{id}-{slug}[?page={page}]#post-{first_unread_id}`.
5. If no post matches (user is already caught up), redirect `302` to `/topics/{id}-{slug}?page={max_page}#post-{t.last_post_id}`.

### 2.4 `/unread` (All Unread Topics)
- Filters to `t.board_id = ANY($allowed_board_ids)` and the unread predicate in Section 2.1.
- Ordered deterministically by `t.last_post_at DESC, t.id DESC`, paginated with `topics_per_page` (`25`).
- Computes `page_cutoff_post_id = MAX(t.last_post_id)` over the returned rows (or global `MAX` visible `last_post_id` at render time when `scope = all`) for the page's `Mark All Read` / `Mark Selected Read` buttons.

### 2.5 `/unread/replies` (Participated & Watched Unread Topics)
- Applies the exact same predicate and ordering as `/unread`, adding:
  ```sql
  AND (
      EXISTS (
          SELECT 1 FROM posts p
          WHERE p.topic_id = t.id
            AND p.author_id = $user_id
            AND p.deleted_at IS NULL
            AND p.is_approved = TRUE
      )
      OR EXISTS (
          SELECT 1 FROM topic_subscriptions ts
          WHERE ts.topic_id = t.id AND ts.user_id = $user_id
      )
  )
  ```

### 2.6 Header Unread Badge (`#bw-nav-unread`)
- Avoids full `COUNT(*)` across massive forums by capping at 100 rows:
  ```sql
  SELECT COUNT(*) FROM (
      SELECT 1
      FROM topics t
      LEFT JOIN topic_read_state trs ON trs.topic_id = t.id AND trs.user_id = $user_id
      LEFT JOIN board_read_state brs ON brs.board_id = t.board_id AND brs.user_id = $user_id
      WHERE t.board_id = ANY($allowed_board_ids)
        AND t.deleted_at IS NULL
        AND t.is_approved = TRUE
        AND t.last_post_id IS NOT NULL
        AND NOT COALESCE(trs.is_unwatched, FALSE)
        AND t.last_post_id > GREATEST(
            $user_read_cutoff_post_id,
            COALESCE(brs.mark_read_cutoff_post_id, 0),
            COALESCE(trs.last_read_post_id, 0)
        )
      LIMIT 100
  ) sub;
  ```
- Displays exact integer `1..99`, `"99+"` when `100`, or omits badge when `0`.

---

## 3. State Transitions & Write Rules

### 3.1 Viewing a Topic Page (`GET /topics/{id}?page={P}`)
- **Page-Accurate Progress:** Compute `page_max_post_id = MAX(post.id)` across the visible posts actually rendered on page `P` (NOT `topics.last_post_id`, so reading page 1 of a 10-page topic never marks pages 2–10 read!).
- **No-Op Optimization:** Compare `page_max_post_id` against the viewer's current `effective_read_post_id` (already fetched when rendering `New` post badges). Only execute an upsert when `page_max_post_id > effective_read_post_id`:
  ```sql
  INSERT INTO topic_read_state (user_id, topic_id, last_read_post_id, updated_at)
  VALUES ($user_id, $topic_id, $page_max_post_id, NOW())
  ON CONFLICT (user_id, topic_id) DO UPDATE
  SET last_read_post_id = GREATEST(topic_read_state.last_read_post_id, EXCLUDED.last_read_post_id),
      updated_at = NOW();
  ```

### 3.2 Creating a Topic or Posting a Reply
- Inside the same DB transaction as `INSERT INTO posts ... RETURNING id`, upsert the author's `topic_read_state` with `last_read_post_id = new_post_id` (and clear `is_unwatched = FALSE`, `is_hidden = FALSE` if the user explicitly replied to a previously ignored topic).
- Result: authors never see their own newly created topic/reply as unread.

### 3.3 Explicit `POST /mark-read` Actions
All three scopes validate CSRF, authenticate the user, and clamp `cutoff_post_id` server-side (Section 1.1):

| Scope | Parameters | Authorization | Database Update |
|---|---|---|---|
| `all` | `cutoff_post_id` | Authenticated | `UPDATE users SET read_cutoff_post_id = GREATEST(read_cutoff_post_id, $clamped_cutoff) WHERE id = $user_id` |
| `board` | `board_id`, `cutoff_post_id`, `include_subboards` (bool) | `board.view` on target board (and accessible descendants if `include_subboards`) | Upsert `board_read_state (user_id, board_id)` setting `mark_read_cutoff_post_id = GREATEST(..., $clamped_cutoff), marked_read_at = NOW()` |
| `topics` | `items: [{ topic_id, cutoff_post_id }]` | `board.view` on each topic's `board_id` | Batch upsert `topic_read_state (user_id, topic_id)` setting `last_read_post_id = GREATEST(..., $clamped_cutoff), updated_at = NOW()` |

### 3.4 Ignore / Mute Topic (`is_unwatched`, `is_hidden`)
- Toggling "Ignore / Mute Topic" sets `topic_read_state.is_unwatched = TRUE` (and `is_hidden = TRUE` when hiding from board lists).
- Ignored topics are excluded from `/unread`, `/unread/replies`, `#bw-nav-unread`, and board unread dots.
- Un-ignoring sets `is_unwatched = FALSE, is_hidden = FALSE` without resetting `last_read_post_id`.

---

## 4. Edge Cases & Guarantees Matrix

| Scenario | Behavior & Invariant |
|---|---|
| **New User Registration** | On account creation, initialize `users.read_cutoff_post_id`: if `registration.unread_lookback_days == 0` (default), set to `COALESCE((SELECT MAX(id) FROM posts), 0)` so new users don't start with 10,000 legacy unread topics; if `> 0`, set to `COALESCE((SELECT MAX(id) FROM posts WHERE created_at < NOW() - make_interval(days => $days)), 0)`. |
| **Guests (`user = None`)** | Zero `topic_read_state` / `board_read_state` writes; no unread badges or `New` post markers rendered. |
| **Post Edits** | Editing a post updates `posts.edited_at`, not `posts.id` or `topics.last_post_id`; edits never re-trigger false unread markers. |
| **Topic Moved Between Boards** | `topic_read_state` stays keyed by `(user_id, topic_id)`. After moving from Board A to Board B, `effective_read_post_id` evaluates against Board B's `board_read_state`—if a user already read up to post `X` in `topic_read_state`, `GREATEST(...)` preserves `X`! |
| **Topic Split** | New topic gets its recalculated `last_post_id`. Note: if posts split into a brand-new topic have `id <= user.read_cutoff_post_id` or destination `board_read_state.mark_read_cutoff_post_id`, users who already marked that timeframe read won't get spurious old unread items; the acting moderator's `topic_read_state` is set to the new topic's `last_post_id`. |
| **Topic Merged** | Target topic receives merged posts and recomputed `last_post_id`. Posts older than `effective_read_post_id` stay marked read; newer posts with `id > effective_read_post_id` become visible via `/topics/{target}/unread`. |
| **Soft-Deleted Last Post** | Soft-deleting `t.last_post_id` recalculates `t.last_post_id` downward to the previous visible post `p_prev.id`. Any user who had already read `p_prev.id` (or whose board/user cutoff `>= p_prev.id`) automatically clears the false unread state. |
| **Moderated Post Approved Later** | Because `id` was allocated when the post was submitted, approving a post later makes it visible; if its `id > effective_read_post_id`, it surfaces as unread naturally. (If an older queued post was held behind newer already-read posts, `effective_read_post_id` remains strictly monotonic—a deliberate simplicity trade-off.) |
| **PM Unread Parity** | Private Messages use the identical cutoff invariant per conversation: unread iff `c.last_message_id > GREATEST(p.joined_at_pm_id, p.last_read_pm_id)` and `NOT p.is_deleted`. Viewing `/messages/{id}` advances `last_read_pm_id = GREATEST(last_read_pm_id, visible_max_pm_id)`. |

---

## 5. SMF Read-State Import Mapping Summary

Detailed column mappings live in Spec #6 (`SMF_MIGRATION_SPEC.md`); the read-state invariants preserved during import are:
- **`log_topics`** → `topic_read_state`: preserves `id_msg` → `last_read_post_id` and `unwatched` → `is_unwatched`.
- **`log_boards` + `log_mark_read`** → `board_read_state`: imports `GREATEST(log_boards.id_msg, log_mark_read.id_msg)` into `mark_read_cutoff_post_id` per `(id_member, id_board)`.
- **Imported Users Baseline:** Sets `users.read_cutoff_post_id = 0` for imported SMF users so per-board and per-topic historical read state remains exact.

---

## 6. Unit & Integration Test Matrix

### 6.1 Pure Unit Tests (`bw-core`)
- `effective_read_post_id` returns `GREATEST` across all 3 tiers (`user`, `board`, `topic`).
- Future-cutoff clamping rejects `< 0` and clamps values above `current_max_post_id`.
- Stale-tab Mark Read simulation: `cutoff_post_id = 100` followed by `post_id = 101` leaves topic unread (`101 > 100`).
- Multi-page partial read: reading page 1 (posts `1..=20` of `40`) sets `last_read_post_id = 20`, leaving posts `21..=40` unread.
- `is_unwatched = true` suppresses unread status even when `last_post_id > effective_read_post_id`.
- Sub-board unread rollup propagates unread state upward only along accessible boards (never leaking unread dots from restricted sub-boards).
- PM fence parity: `last_message_id <= joined_at_pm_id` is never unread.

### 6.2 PostgreSQL Integration Tests (`bw-db`, `#[sqlx::test]`)
- Concurrent reply (`post_id = N+1`) + `POST /mark-read` (`cutoff = N`) atomically preserves unread status for `N+1`.
- `GET /topics/{id}/unread` resolves exact page number when prior posts in the topic were soft-deleted.
- Soft-deleting a topic's latest post updates `topics.last_post_id` and clears unread dot on board index.
- `EXPLAIN (FORMAT JSON)` verification confirms board-unread and `/unread` queries use `idx_topics_board_last_post_id` / `idx_topics_board_listing` without sequential scans on `posts`.
