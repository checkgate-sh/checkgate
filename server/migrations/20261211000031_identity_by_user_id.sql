-- Identity by user id (v0.3.0 M1.0, finding S-02). Authorization decisions
-- that used to compare email strings now compare `users.id`: an email is a
-- contact attribute that a later release (single sign-on) lets change or move
-- to another person, while a user id is never reused (BIGSERIAL).
--
-- Adds three nullable columns, with no foreign key:
--
--   change_requests.requested_by_user_id  who asked. Decides "withdraw your
--                                         own request" and self-approval.
--   change_requests.reviewed_by_user_id   who approved or rejected it.
--   flag_audit_log.actor_user_id          who made the change.
--
-- The email columns stay and are still written, as display snapshots. No
-- foreign key: the id of a deleted account must keep naming that account and
-- nobody else. ON DELETE SET NULL would turn it into "unknown", and CASCADE
-- would delete history.
--
-- Backfill, change_requests only (one row per proposal a person made). A row
-- gets the id of the account that now holds its email address only if that
-- account already existed five minutes before the request was made. Email
-- addresses are unique and no release before this one can change one, so
-- that account held the address at the time: it is the requester. An account
-- created later with the same address (the original was deleted and a new one
-- created, possibly for a different person) never matches. The margin covers
-- `created_at` being the start of a transaction, not its commit: an account
-- whose INSERT waited on the address's unique index while the old account's
-- deletion was still open can carry a timestamp slightly older than requests
-- the old account made meanwhile. A request made within five minutes of its
-- account's creation is therefore left unresolved too: a false negative only
-- fails closed. Unresolved rows stay NULL, keep their email snapshot, and
-- belong to nobody: nobody can withdraw them as their own and nobody can
-- approve them (the requester cannot be told apart from the reviewer); an
-- admin can cancel them and a reviewer can reject them.
--
-- flag_audit_log is not backfilled: it is unbounded, and rewriting it would
-- hold a long lock. Older rows keep actor_email, which is what attributed
-- them before, and they still read the same after the account is deleted.
--
-- Mixed versions. While older instances still run against this database
-- (a rolling upgrade, or after a rollback), they write change_requests rows
-- with the email only. A trigger fills the id at write time from the account
-- that holds that address, with the same "already existed" guard. The older
-- binary has just authenticated that account, so the lookup names the person
-- who acted, under the same five-minute guard. The trigger never overwrites
-- an id, and it never reads the requester's address on UPDATE, because by
-- then it may belong to someone else. Current binaries always write the ids themselves, so for them the
-- trigger only checks two columns for NULL. There is no email fallback at
-- read time.
--
-- An older binary ignores the new columns and the trigger. Like every
-- migration since 0.2.0, it refuses to start once this one is applied.
-- Rollback: stop every instance of this version, then
--   DELETE FROM _sqlx_migrations WHERE version = 20261211000031;
-- The columns and the trigger may stay: older binaries ignore the columns,
-- and the trigger keeps the ids correct for rows written during the
-- rollback. Starting this version again re-applies this file: every
-- statement is idempotent.

ALTER TABLE change_requests ADD COLUMN IF NOT EXISTS requested_by_user_id BIGINT;
ALTER TABLE change_requests ADD COLUMN IF NOT EXISTS reviewed_by_user_id BIGINT;

UPDATE change_requests cr
   SET requested_by_user_id = u.id
  FROM users u
 WHERE cr.requested_by_user_id IS NULL
   AND u.email = cr.requested_by
   AND u.created_at <= cr.created_at - interval '5 minutes';

UPDATE change_requests cr
   SET reviewed_by_user_id = u.id
  FROM users u
 WHERE cr.reviewed_by_user_id IS NULL
   AND cr.reviewed_by IS NOT NULL
   AND cr.reviewed_at IS NOT NULL
   AND u.email = cr.reviewed_by
   AND u.created_at <= cr.reviewed_at - interval '5 minutes';

CREATE OR REPLACE FUNCTION change_requests_fill_user_ids() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'INSERT' AND NEW.requested_by_user_id IS NULL THEN
        SELECT u.id INTO NEW.requested_by_user_id
          FROM users u
         WHERE u.email = NEW.requested_by
           AND u.created_at <= NEW.created_at - interval '5 minutes';
    END IF;
    IF NEW.reviewed_by_user_id IS NULL
       AND NEW.reviewed_by IS NOT NULL
       AND (TG_OP = 'INSERT' OR NEW.reviewed_by IS DISTINCT FROM OLD.reviewed_by) THEN
        SELECT u.id INTO NEW.reviewed_by_user_id
          FROM users u
         WHERE u.email = NEW.reviewed_by
           AND u.created_at <= COALESCE(NEW.reviewed_at, NOW()) - interval '5 minutes';
    END IF;
    RETURN NEW;
END $$;

DROP TRIGGER IF EXISTS change_requests_fill_user_ids ON change_requests;
CREATE TRIGGER change_requests_fill_user_ids
    BEFORE INSERT OR UPDATE OF reviewed_by ON change_requests
    FOR EACH ROW EXECUTE FUNCTION change_requests_fill_user_ids();

-- Last, so the exclusive lock on the (busy, unbounded) audit log is held for
-- as short a time as possible: the statement is a catalog change (nullable,
-- no default, no rewrite) and the transaction commits right after it.
ALTER TABLE flag_audit_log ADD COLUMN IF NOT EXISTS actor_user_id BIGINT;
