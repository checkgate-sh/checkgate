---
title: Roles and permissions
description: "How Checkgate decides who may do what: workspace administrators, the built-in project roles (Viewer, Editor, Project admin), custom roles, protected environments and the rules that stop privilege escalation."
---

# Roles and permissions <Since v="0.3.0" />

Every request is checked against a fixed list of **permissions**. A person gets permissions in a project through the **role** of their membership in that project, and through the roles of their [groups](/guide/groups-and-provisioning) there. They hold the union of all of them. Anything not granted is refused.

## Workspace roles

| Workspace role | What it gives |
|---|---|
| **Administrator** | Every permission in every project, plus the workspace settings: users, groups, roles, projects, single sign-on, webhooks and chat alerts. Only given by hand: never by a group or an identity provider claim. |
| **Member** | Nothing by itself. A member sees only the projects they belong to, with the permissions of their role there. Stored as `editor` or `viewer` for compatibility; both mean member. |

Change a workspace role on **Users** (or `PATCH /api/users/{id}`). This needs a dashboard session with a sign-in or a re-authentication in the last 15 minutes. Tokens can't change workspace roles. You can't change your own workspace role. The last active administrator can't be removed. While single sign-on is required, neither can the last emergency administrator.

**Two administrators for new administrators.** Making someone a workspace administrator, giving emergency access, and reactivating a disabled administrator need a second administrator. One administrator asks (on **Users**); the request waits under **Access → Approvals** until another administrator approves it, and the change applies then. The approver must not be the one who asked or the account itself, and must have been an administrator for at least a day before the request, so nobody can create a helper account to approve their own request. A workspace with a single administrator has nobody to approve: the server operator sets `CHECKGATE_ADMIN_BOOTSTRAP=allow` so that administrator can add the second one, then removes it. This works once: a workspace that has had two administrators cannot use it again, even with one left, unless the operator deliberately re-arms it (audited). See [Recovering administrator access](/sso/enforcement#recovering-administrator-access).

**Disabling someone stops what they left waiting.** When an administrator disables or deletes an account, its pending change requests are rejected and its scheduled changes cancelled (each recorded in the audit log), and nothing comes back if the account is reactivated. An administrator who is disabled, deleted or loses administrator rights also loses what they asked for as an administrator: their pending administrator and recovery requests are cancelled, and the sign-in invites they issued stop working. Removing administrator rights, disabling and removing emergency access stay single-administrator actions.

**Service accounts** hold project roles too, with limits of their own: see [Service accounts](/guide/service-accounts).

## Project permissions

| Permission | Allows |
|---|---|
| `project.read` | Viewing flags, segments, experiments, analytics, change requests, schedules, members, environments, SDK key prefixes, webhook and chat alert lists. **Every role includes it.** |
| `audit.read` | Viewing flag history and the project's events in the [audit log](/guide/audit-log). |
| `flag.write` | Creating, changing, deleting, archiving, promoting and scheduling flags in **unprotected** environments. |
| `flag.write_protected` | The same in **protected** environments, plus segment changes there. |
| `change.approve` | Approving or rejecting someone else's change request. |
| `segment.write` | Creating, changing and deleting segments. |
| `experiment.write` | Creating, changing and deleting experiments. |
| `analytics.ingest` | Sending impressions and events with a personal access token (SDK keys always can, for their environment). |
| `project.members.manage` | Adding, changing and removing project members. |
| `environment.manage` | Creating and deleting environments, setting the default, approval and protection. |
| `sdk_key.manage` | Creating and revoking SDK keys. |
| `project.manage` | Renaming and deleting the project. |

Webhooks and chat alerts are managed by **workspace administrators only**. They can send requests to internal addresses and store the responses, so they are not handed to project roles.

## Built-in project roles

| Role | Permissions |
|---|---|
| **Viewer** (`viewer`) | `project.read`, `audit.read` |
| **Editor** (`editor`) | Viewer, plus `flag.write`, `flag.write_protected`, `change.approve`, `segment.write`, `experiment.write`, `analytics.ingest` |
| **Project admin** (`admin`) | Editor, plus `project.members.manage`, `environment.manage`, `sdk_key.manage`, `project.manage` |

Built-in roles can't be changed. To start from one, **duplicate** it.

::: info Upgrading from 0.2.x
The upgrade changes existing project admins' roles. See [Upgrading to 0.3.0](/operations/upgrading-to-0-3-0#roles-and-administrators).
:::

## Custom roles

On **Access → Roles** (workspace administrators), create a role from any set of project permissions. For example:

- **Developer**: `flag.write`, `segment.write` (no protected environments, no approvals).
- **Release manager**: `flag.write_protected`, `change.approve`.

Notes:

- A role always includes `project.read`.
- Permissions are separate on purpose. `segment.write` changes segments, and so who the flags that use them serve, even without `flag.write` (in a protected environment it also needs `flag.write_protected`). `change.approve` applies the approved change, even without `flag.write`. Give these permissions accordingly.
- There can be at most 50 custom roles.
- A change to a role applies to everyone who has it at once, on every server instance, including to a change they are saving at that moment. Permissions are never cached.
- A role that is still assigned can't be deleted. The role list shows how many members have each role, and who they are.
- Role changes need a recent sign-in, like workspace roles.

Give a member a role on **Project settings → Members** (or `POST /api/projects/{id}/members` with `role` or `role_id`).

## Protected environments

Mark an environment **protected** when changing it should take more than ordinary flag rights. Production is the usual case.

- In a protected environment, changing, scheduling, archiving or promoting flags, and editing segments, needs `flag.write_protected`. Approving there needs it too.
- Deleting an environment deletes its flags, so it needs what changing them needs: `flag.write` (or `flag.write_protected` if protected), plus `change.approve` if changes there need approval. Deleting a project needs that for each of its environments.
- Protection and **require approval** are separate. An environment can have either, both or neither.
- Scheduled changes run with their author's permissions **when they run**. If the author lost the permission, or the environment became protected, the change waits and shows the error. Changes scheduled before 0.3.0 have no recorded author, so they wait in a protected environment.
- No environment is protected by the upgrade. Turn it on per environment.
- Turn protection on only once every Checkgate instance runs 0.3.0. An older instance does not enforce it during a rolling upgrade, and its scheduler runs due changes without checking protection or who scheduled them.

## Rules that prevent escalation

- **Grant ceiling.** You can give, change or take away only roles whose permissions you hold yourself in that project, to people and to groups. A member manager without `flag.write` can't hand out Editor.
- **No self-change.** Only a workspace administrator can change their own project membership, or the project role of a group they are in.
- **Loosening a control needs what it guards.** Turning approval off needs `change.approve`. Turning protection off, or changing approval in a protected environment, needs `flag.write_protected`.
- **Administration roles need a person.** Giving or taking away a role that can manage members, environments, SDK keys or the project needs a dashboard session with a sign-in in the last 15 minutes, not a token.
- **Tokens never exceed their owner.** A personal access token acts with its owner's current permissions, capped by its scope (`read_only`, `propose`, `read_write`).
- **Checked again at commit.** Membership, role and environment-policy changes re-read the caller's permissions inside their transaction. A concurrent demotion either waits or is seen.
- **Separation of duties.** Nobody approves their own change request: the requester is recognized by account id, not by email address.

Every role, membership, workspace role, environment and SDK key change, environment policy change, and project rename or delete is recorded in the workspace audit log, with the values before and after.

These rules apply to the dashboard and the API. People who can write to the database, publish to Redis or set the server's environment can bypass them: see [What server operators can do](/self-hosting#what-server-operators-can-do).
