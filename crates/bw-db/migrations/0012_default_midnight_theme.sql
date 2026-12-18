-- Upgrade stock default color scheme ('auto') to the flagship colorful dark scheme ('midnight').
-- Leaves any explicitly customized site default scheme untouched.
UPDATE settings
SET value = '"midnight"'::jsonb
WHERE key = 'theme.default_color_scheme'
  AND value = '"auto"'::jsonb;
