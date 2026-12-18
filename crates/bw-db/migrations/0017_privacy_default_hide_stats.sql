-- BP-044 (IDEA-021): Enable privacy-first default hiding Info Center stats,
-- Who's Online presence, and Activity Statistics from unauthenticated guests.
-- Leaves any admin-customized setting row (updated_by IS NOT NULL) untouched.
UPDATE settings
SET value = 'true'::jsonb
WHERE key = 'site.hide_stats_from_guests'
  AND updated_by IS NULL;
