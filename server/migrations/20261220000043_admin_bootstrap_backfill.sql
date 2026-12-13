-- One-time administrator bootstrap, backfill widened (v0.3.0 M8 review L1).
--
-- Migration 042 consumed the bootstrap for workspaces that have, or had,
-- two administrators, but counted only ENABLED administrators and relied on
-- audit events that retention may have deleted. A workspace whose second
-- administrator (added by an earlier bootstrap) was later disabled, with
-- that event purged, kept the bootstrap available. A disabled
-- administrator is proof enough that two existed.
--
-- Additive and idempotent (042 is not edited: changing an applied migration
-- changes its checksum). Can only move the marker towards "consumed".

UPDATE admin_bootstrap
   SET consumed_at = NOW(), consumed_reason = 'migration'
 WHERE consumed_at IS NULL
   AND (SELECT count(*) FROM users WHERE role = 'admin') >= 2;
