# Audit log

<Since v="0.3.0" />

The audit log records who did what in the workspace, and when. It covers:
- sign-ins and sessions;
- accounts, administrator grants, emergency access and sign-in recovery;
- single sign-on providers, provisioning and group synchronization;
- roles, project members and group access;
- personal access tokens, service accounts and their tokens, and SDK keys;
- projects and environments, including approval and protection;
- flags, segments, experiments, scheduled changes and change requests;
- webhooks and chat alerts;
- audit exports and retention.

Open it from **Workspace → Audit log** in the dashboard. Each flag's own history stays under **Environment → Flag history**, unchanged.

## What an event contains

| Field | Meaning |
|---|---|
| When | The database clock at the start of the change's transaction (a change and its events share one time) |
| What happened | A stable action name (`flag.update`, `admin.service_account.token.create`, …) and its category |
| Result | `success`, `failure` (wrong password, a test that could not reach its target) or `denied` (refused: locked out, disabled, not allowed) |
| Who | The kind of actor (a person, a service account, an SDK key, or Checkgate itself, such as the scheduler or retention), its id, and its name or address *at the time*. The id never changes and is never reused, so renaming or deleting the account changes no event: the dashboard shows "(now …)" or "(deleted)" next to the recorded name |
| How | A dashboard session, a personal access token or a service token, and the id of that session or token (never the secret) |
| From | Client address and user agent |
| Affected | What changed (a flag key, an account id, a token id, …), its project and environment |
| Details | Before and after values where they matter: roles, policies, flags, segments, settings |

A successful change and its event are written in **one database transaction**: an event is never lost while its change stands, and never recorded for a change that was rolled back. If the event cannot be written, the change fails. Failed and refused attempts change nothing and are recorded on their own. Refused sensitive changes are recorded with outcome `denied` and the reason's code in the details: account creation, role changes, disabling, reactivation and removal (for example the last administrator, or an approval being required), emergency access, administrator-grant, recovery and change-request approvals (for example by the requester, or of a disabled requester's request), and personal access tokens refused for their scope or lifetime.

## What is never recorded

Passwords, tokens of any kind, SDK key values, client secrets, webhook signing secrets, the path and query of webhook and chat-alert URLs (only the host), sign-in invite and recovery codes, and identity-provider claims beyond the mapped values. Every event's details pass through a filter on the server that also replaces any value shaped like a Checkgate credential, so a mistake in one handler cannot leak one. A failed sign-in does not record the address that was typed. Details larger than 16 KiB keep only their small fields; the full flag values stay in the flag's history.

## Who can see what

| | Workspace administrators | Others |
|---|---|---|
| Events of the whole workspace (sign-ins, accounts, single sign-on, tokens) | Yes | No |
| Events of a project | Yes | With a role that includes **View the flag audit log** (`audit.read`) in that project, through their own membership, a group or, for a service account, its project role |
| Where other people acted from (address, user agent, session or token id) | Yes | Only their own |
| Change the retention period | From the dashboard, after a recent sign-in; a shorter period needs a second administrator's approval | No |

The same rule applies to search, event details and exports. An event outside your access answers "not found", so its existence is not disclosed.

## Search and filters

Filter by category, result, kind of actor, date range and free text (part of the action, the affected id, or the actor's recorded name). Results are newest first, 50 per page, with **Older** and **Newer** to move through them. The order is fixed (time, then event id): paging repeats no event, and newer events never shift the pages you are reading.

Free-text search is not indexed: on a large log (hundreds of thousands of events), choose a short date range first, such as the last day; the other filters are indexed. Every query has a time limit; if it is reached, Checkgate asks you to narrow the search.

## Export

**Export** downloads the events that match the current filters:

- **CSV**, for spreadsheets. Every cell is quoted. A cell that a spreadsheet would run as a formula (starting with `=`, `+`, `-`, `@`, a tab, a carriage return or a line feed, also after leading spaces, or with a fullwidth `＝ ＋ － ＠`) is prefixed with `'`, so it stays text.
- **JSON Lines** (`.ndjson`, one event per line), for SIEM and log pipelines.

An export covers at most **31 days** and **1,000,000 events**; export a longer period in parts. Events come oldest first. An export ends at least **one minute before now** on the database's clock, and never after the start of a Checkgate transaction that is still open, by at most 15 minutes (the response header `X-Checkgate-Export-To` says where it ended): an event carries the time its transaction started and appears only when it commits, so everything before that point has committed. For a continuous feed, start each export at the previous one's `X-Checkgate-Export-To`; nothing is skipped or repeated, provided every server connects to the database with the **same database role** and does not override `application_name` in `DATABASE_URL` (Checkgate then sees when each of its open transactions started). If your servers use different roles, overlap consecutive exports by a few minutes and drop events whose `id` you already have. Only Checkgate's own open transactions (same database role and `application_name`) hold the end back, and for at most **15 minutes**: an event written by a Checkgate transaction that stays open longer may be missed by the next export (the server logs a warning). Other sessions, such as an idle `psql`, do not hold exports back. If the window is empty, the export is refused (`422`); retry later.

The download is streamed in batches, so a large export uses little memory on the server. Neither CSV nor JSON Lines has a trailer or end marker: only a completed HTTP transfer (for example `curl` exit code 0) proves that an export is complete. If in doubt, compare the last event's time with `X-Checkgate-Export-To`. An export that is cut short ends with a broken transfer, not a short file: treat a download that did not complete (for example `curl` exit code 18, or a "connection closed" or "incomplete message" error) as incomplete, and export the same window again. An export is cut short when its client reads nothing for a minute, when it runs for more than 15 minutes, or when the access of the person or service account that started it ends while it runs: a revoked session or token, a disabled or deleted account, a lost project role or group membership (including one that expires), or a workspace administrator who is no longer one. This is checked again at least every 30 seconds (`SSE_SESSION_RECHECK_SECS`), and at once on every server when the change is announced (a revoked session or token, a disabled account, a removed member, a group change). Batches already handed to the connection (at most two, 1,000 events) may still arrive. At most two exports run at once per server, and one per person or service account. Searches are limited to eight at a time per server, so the audit log never takes the connections flag changes and SDK streams need.

Each export is itself an audit event (`audit.export`, with its filters). An export cut short records a second `audit.export` event: `denied` when the caller's access ended, `failure` otherwise, with the reason and the number of events sent. A refused search or export is recorded too (`audit.search` or `audit.export`, outcome `denied`).

To feed a SIEM, run the export on a schedule with a token (see the [API reference](/api-reference#audit-log)). A workspace administrator's read-only personal access token can export everything. A service account's token can export a project's events.

## Retention

By default events are **kept forever**, as before 0.3.0. To delete old events:

- **In the dashboard:** a workspace administrator chooses a period of 30 to 3650 days, or forever (**Audit log → How long events are kept**). A **longer** period applies at once. A **shorter** one is a request that another workspace administrator approves under **Approvals** (someone other than the requester, an administrator since at least a day before the request, after a recent sign-in); until then nothing changes. Only one shorter period waits at a time: asking for another, or changing the period directly, cancels it. Every step is audited.
- **With a single administrator** there is no one to approve a shorter period: the operator sets it instead (below). (If the operator also allows `CHECKGATE_ADMIN_BOOTSTRAP`, that administrator can add a second administrator, who may approve once they have been one for a day. Both steps are audited; remove the bootstrap variable once a second administrator exists.)
- **As the operator:** set `CHECKGATE_AUDIT_RETENTION_DAYS` (`0` keeps events forever, otherwise 1 to 3650 days). It overrides the dashboard, which then shows the period read-only. Set the same value on every server. Each server records its value in the database: while any running server has the variable set, the dashboard shows the period read-only on every server, and while the servers' values differ (including set on one, unset on another), no server deletes events, and the server logs say why. During a rolling change of the value, deletion pauses until every server runs the new one; a server that stopped without shutting down cleanly counts for up to a day. The check is best effort: a server counts once it has recorded its value at startup, so give every server the same value rather than relying on it.

About once an hour, one server deletes events older than the period, in small batches, while the others wait. A pass that deleted events records one `audit.retention.purge` event by Checkgate itself. Deleted events are gone for good; nothing is rewritten or summarized.

Deleting old events changes no access decision. Administrator tenure, revoked tokens and sessions, pending approvals and pending administrator grants are stored elsewhere. Each flag's history (Flag history) is not affected by audit retention.

**Backups.** Retention deletes events from the database only. If you must keep them longer than the period (a legal hold, an investigation), export them or keep database backups for that time, before the period ends.

## Limits of an ordinary database table

The audit log is an ordinary PostgreSQL table. The dashboard and the API cannot change or delete an event, but anyone with write access to the database can: the operator, a database administrator, or a compromised database account. The log is **not tamper-proof** (see [What server operators can do](/self-hosting#what-server-operators-can-do)). If you need evidence that cannot be altered afterwards, export it continuously to a system that the Checkgate operator cannot change (a SIEM or write-once storage).

The address of a request is the one resolved through `TRUSTED_PROXIES` (see [Self-hosting](/self-hosting)); behind an untrusted proxy it is the proxy's.

For what is recorded while the server is rolled back to 0.2.1, see [Upgrading to 0.3.0](/operations/upgrading-to-0-3-0#rolling-back-to-0-2-1).
