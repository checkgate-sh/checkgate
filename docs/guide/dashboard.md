---
title: "Checkgate Dashboard"
description: "Explore the Checkgate dashboard: flags, change requests, environments, access control, single sign-on, service accounts and the workspace audit log."
---

# Dashboard

These screenshots show the v0.3.0 dashboard with example data: the fictional Vantage Robotics
workspace, with Juan Dela Cruz as its administrator and `example.com` addresses.

## Navigation

The sidebar groups the pages:

| Section | Pages |
|---|---|
| **Overview** | Flag counts, rollout status and upcoming scheduled changes for the selected environment |
| **Release** | Flags, Segments, Experiments, Change requests, Scheduled changes, Flag history |
| **Insights** | Exposure, Impressions, Playground, SDK health |
| **Project settings** | Environments (with Compare environments), Members, SDK keys, General |
| **Integrations** | Webhooks, Chat alerts |
| **Access** | Users, Groups, Roles, Service accounts, Single sign-on, Approvals |
| **Workspace** | Projects, Audit log, Workspace settings |

The project and environment selectors are in the top bar. Open **My account** from your name at
the bottom of the sidebar. Each person sees only the pages they may use: Integrations and Access
are for workspace administrators, and Project settings pages need the matching project
permission. The server checks every request either way (see
[Roles and permissions](./roles-and-permissions)).

## Overview

![Overview page of the v0.3.0 dashboard with example data: counts of flags, flags turned on, flags with targeting rules and scheduled changes for the Production environment, a list of recent flags and one upcoming scheduled change](../../assets/screenshots/01-dashboard.png)

## Flags

**Release → Flags** lists the flags of the selected environment with their tags, rollout, rules
and on/off state. Search by key or description, and show archived flags when you need them.

![Flags page of the v0.3.0 dashboard with example data: six flags in the protected Production environment, with tags, rollout percentages, rule counts and on/off switches](../../assets/screenshots/02-feature-flags.png)

## Flag editor

Editing a flag opens a panel beside the list: description, rollout percentage, targeting rules
and the rest of the flag's settings. The key and type cannot change after the flag is created.

![Edit flag panel of the v0.3.0 dashboard with example data, open for new_checkout_flow: basic information, the on switch, a 35% rollout and the start of the targeting rules](../../assets/screenshots/03-flag-editor.png)

## Change requests

In an environment that requires approval, a flag change waits under **Release → Change
requests** until someone other than the requester approves or rejects it.

![Change requests page of the v0.3.0 dashboard with example data: three pending requests in Production, each with Reject and Approve buttons](../../assets/screenshots/04-change-requests.png)

## Environments

**Project settings → Environments** keeps Production, Staging, UAT and Development separate.
Mark an environment **protected** or **needs approval**, choose the default, or delete it.

![Environments page of the v0.3.0 dashboard with example data: Staging, UAT, Development as the default, and Production marked protected and needing approval](../../assets/screenshots/07-environments.png)

## Compare environments

**Compare environments** shows which flags differ between two environments and copies a flag's
configuration across, before you promote a change.

![Compare environments page of the v0.3.0 dashboard with example data: three flags that differ between Production and Staging, each with a Copy to Staging button](../../assets/screenshots/05-environment-diff.png)

## My account

**My account** shows where you are signed in (end one session, or **Sign out everywhere**), lets
you change your password and link single sign-on, and holds your **personal access tokens**. A
token acts as you; automation should use a [service account](./service-accounts) instead.

![My account page of the v0.3.0 dashboard with example data: the password form, the signed-in browser with Sign out everywhere, and one read-only personal access token](../../assets/screenshots/06-settings-tokens.png)

## Roles

**Access → Roles** lists the built-in Viewer, Editor and Project admin roles and your custom
roles, each with its permissions and how many assignments it has. Duplicate a built-in role to
start a custom one. See [Roles and permissions](./roles-and-permissions).

![Roles page of the v0.3.0 dashboard with example data: the three built-in roles with their permissions and a custom Release manager role](../../assets/screenshots/10-roles.png)

## Service accounts

**Access → Service accounts** holds the identities for CI/CD, Terraform, the Kubernetes operator
and other automation, with their project roles and expiring tokens. See
[Service accounts](./service-accounts).

![Service accounts page of the v0.3.0 dashboard with example data: github-actions, terraform and typegen, each active with one project and one live token](../../assets/screenshots/11-service-accounts.png)

## Single sign-on

**Access → Single sign-on** adds an OpenID Connect provider in four steps: choose the provider
type, enter the issuer and client details, run a test sign-in, then decide whether everyone must
use single sign-on. See [Single sign-on](/sso/).

![Single sign-on page of the v0.3.0 dashboard with example data: the four setup steps, no identity provider yet, and the Require single sign-on section set to optional](../../assets/screenshots/12-single-sign-on.png)

## Audit log

**Workspace → Audit log** records who did what in the workspace. Set how long events are kept,
filter by category, result, actor and date, and export the matching events as CSV or JSON
Lines. See [Audit log](./audit-log).

![Audit log page of the v0.3.0 dashboard with example data: the retention setting set to forever, search and filters, the export format, and the newest events](../../assets/screenshots/09-audit-log.png)

## Evaluation playground <Since v="0.2.0" />

**Insights → Playground** shows what an SDK would answer for a user you describe, and why: the
reason, the rule that matched, the rollout bucket, the weighted variant and each prerequisite. It
is read-only and records nothing. See [Evaluation playground](./playground).

## SDK health

**Insights → SDK health** lists the SDK streams connected to the server instance that answered,
per environment, with each stream's last delivered revision and whether every connected SDK has
caught up with the newest change. See [SDK diagnostics](/operations/sdk-diagnostics).

## Collapsible sidebar

Collapse the sidebar to give tables and flag configuration more space. On a first visit, the
Insights, Project settings and Integrations sections start closed; open them from their
headings.

![Flags page of the v0.3.0 dashboard with example data and the sidebar collapsed to icons](../../assets/screenshots/08-sidebar-collapsed.png)
