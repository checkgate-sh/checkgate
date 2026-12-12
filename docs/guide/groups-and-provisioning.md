---
title: Groups and provisioning
description: "Give project roles to groups of people, fill groups from your identity provider's group or role claims at sign-in, create accounts just in time, and recover an administrator's sign-in with a second administrator's approval."
---

# Groups and provisioning <Since v="0.3.0" />

A **group** gives everyone in it a role in the projects you choose. People get into a group in two ways:

- **By hand.** A workspace administrator adds them on the **Groups** page.
- **At sign-in.** Your identity provider says they belong to a group or role that you mapped to the Checkgate group.

What a person may do in a project is everything their own role there allows **plus** everything the roles of their groups allow. Groups hold project roles only. No group, mapping or claim can make anyone a workspace administrator or give emergency access.

## Groups

**Workspace → Groups** lists every group with where its members come from. Workspace administrators create, rename and delete groups and add or remove people. A workspace can have up to 500 groups.

A group's role in a project is set on that project's **Members** page, under **Groups**. The same rules apply as for people:

- You can give or take away only roles whose permissions you have yourself in that project. Permissions you have through your own groups count.
- You can't change the role of a group you are in. Only a workspace administrator can.
- Giving or taking away a role that manages members, environments, SDK keys or the project needs a dashboard session with a recent sign-in, not a token. The same applies to adding or removing people in a group that holds such a role, and to deleting it.

**Who has access** on the Members page lists everyone with access to the project: their own role, their groups, and what they may do. For one person across all projects, open **Users** and choose **Projects and groups**.

Every change applies at the next request on every server. When someone leaves a group, or a group loses a role or is deleted, their open streams are checked again at once on every instance and closed if access ended.

```bash
# The same with the API (workspace administrator token or session)
curl -X POST https://checkgate.example.com/api/groups \
  -H "Authorization: Bearer $TOKEN" -H "Content-Type: application/json" \
  -d '{"name": "Release managers"}'
curl -X PUT https://checkgate.example.com/api/projects/$PROJECT/groups/$GROUP \
  -H "Authorization: Bearer $TOKEN" -H "Content-Type: application/json" \
  -d '{"role": "editor"}'
```

## Groups from your identity provider

Under **Settings → Single sign-on**, open a provider's **Groups and new accounts**. Map a value of the provider's **groups** or **roles** claim to a Checkgate group. Values must match exactly, including case.

| Provider | What to map | Notes |
|---|---|---|
| Kanidm | A value of the claim configured for the provider, for example a claim map value | Kanidm's `groups` also carries group UUIDs and `name@domain` names. |
| Keycloak | `groups` (full path, for example `/checkgate/release`) or `realm_access.roles` | Add a "Group Membership" mapper named `groups`. Keycloak may leave the claim out for someone in no group: if you map `groups`, such a person gets no group access from Keycloak, roles included. |
| Microsoft Entra ID | Group object IDs in `groups`, or app roles in `roles` | App roles are recommended. Above 200 groups Entra ID leaves the list out, and Checkgate gives no group access from it (see below). |
| Okta | Values of `groups` | Configure the groups claim on the authorization server. |
| Google Workspace | Nothing | Google does not send groups at sign-in. Add people to groups by hand. |
| Other OpenID Connect | The configured groups or roles claim | |

Kanidm and Keycloak are tested in Checkgate CI against the real providers. The Entra ID, Okta and Google Workspace presets have not yet been tested with real tenants.

**At every sign-in** through the provider, the person's memberships from it become exactly the mapped groups in that sign-in, and their other memberships from that provider are removed. Groups added by hand and their own project roles are never touched.

**Incomplete or unreadable claims give nothing.** If a claim a mapping uses is missing, isn't a list of names, or is incomplete, the person keeps **no** group access from that provider until a later sign-in sends a complete list. Incomplete means Entra ID's "too many groups" marker, or more than 200 values. Checkgate never grants from part of a list. Their sign-in still works. The provider page shows how many people are in each state.

**Group access from a provider expires.** It lasts 24 hours after each sign-in by default, and you can set 1 to 720 hours. Without a new sign-in it ends, for personal access tokens too: a token never extends it. This is how removals at the provider reach Checkgate. Someone removed from a group at the provider keeps that group's access until their next sign-in or until it expires, whichever comes first. Checkgate does not poll your provider, does not receive deprovisioning events, and is not a SCIM endpoint.

**Removing access right away.** A workspace administrator can remove a membership from the group page. They can also remove all of a person's group access from sign-in under **Users → Projects and groups**. Either way it comes back only through a sign-in that starts afterwards, if the provider still says so. A sign-in already in progress can't bring it back.

Changing mappings or provisioning settings needs a dashboard session with a recent sign-in. Deleting a mapping, turning the provider off, or changing its identity or claim settings ends the memberships it gave, at once.

Emergency administrators are never changed by sign-in.

## Accounts at first sign-in

By default only people who already have a Checkgate account can sign in. Under **New accounts at first sign-in** you can let a provider create accounts:

- **People in one of these groups or roles.** List the claim values that admit someone. A missing or incomplete claim admits nobody.
- **Everyone from your organization.** Only for Microsoft Entra ID with a tenant, or Google Workspace with allowed domains. These presets already refuse every other tenant or domain at sign-in.

A new account is a workspace member without a password and without project access, unless a mapped group gives some. It never becomes an administrator. It needs an email address the provider marks as verified in the ID token (`email_verified`). An address that is unverified, or that comes only from `/userinfo`, is refused.

With Microsoft Entra ID, *Everyone from your organization* also admits guest (B2B) accounts invited into your tenant, because their tokens carry your tenant ID. To exclude guests, admit by group or app role instead. Entra ID ID tokens usually carry no `email_verified` claim, so accounts at first sign-in may be refused there. Run a test sign-in to see what your tenant sends.

Checkgate never joins an existing account by email address. If an account with the same email already exists, the sign-in is refused: send that person a sign-in invite to link their identity. Two sign-ins of the same person at the same time create one account. A disabled account stays disabled and isn't recreated. The provider page lists recent accounts created and why others were refused.

## Recovering an administrator's sign-in

A sign-in invite (**Users → Single sign-on invite**) lets someone link a provider identity to an account and sign in. For a workspace administrator or an emergency administrator, the invite needs a **second administrator's approval**:

- The administrator who asks gets the single-use link at once, but it does not work yet.
- The request appears on **Users** for the other administrators.
- An administrator who is not the one who asked and not the account itself approves it. They must have been an administrator, unchanged, since at least a day before the request. Only then does the link work.
- The approver never sees the link, so neither administrator can use it alone.

An ordinary invite stops working if its account becomes an administrator before it is used. An identity that was linked through an ordinary invite is unlinked when the account becomes an administrator or gets emergency access, along with its sessions. The person links it again from **My account**, or through an approved recovery.

If there is no other administrator who could approve, the server operator can set `CHECKGATE_SSO_RECOVERY=admin-password` (see [Single sign-on enforcement](/sso/enforcement)). The administrator then signs in with their password and links their identity from **My account**. Every such sign-in is recorded in the audit log.

## Audit

Every group, membership, group role, mapping and provisioning change is recorded in the workspace audit log in the same transaction as the change. So is every account created at sign-in, every refusal with its reason, every sign-in that changed someone's groups or couldn't use the provider's claim, and every recovery request, approval and rejection.

## Rolling back to 0.2.1

0.2.1 reads direct project memberships only, so groups give nothing there. The rollback script (`scripts/rollback/v0.3.0-to-v0.2.1.sql`) moves every group's project role to `rollback_parked_group_grants` and deletes memberships from identity providers. It also parks pending scheduled changes whose author may change flags only through a group, because 0.2.1 would otherwise run them. If you start 0.3.0 again, groups and people added by hand are still there. Give the groups their project roles again from that table, and provider memberships return at the next sign-in. A grant someone lost while 0.2.1 ran is never brought back on its own.
