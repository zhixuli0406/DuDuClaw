# Company tools

> New in v1.88.0 · [繁體中文](zh-TW/82-company-tools.md) · [日本語](ja-JP/82-company-tools.md)

Company tools is one list of every tool your AI employees can use: the built-in integrations (Google, GitHub, Odoo) and any third-party tool you add. An administrator enables a tool once for the company, assigns it to the AI employees who need it, and decides whose account it signs in with. Members whose tools need their own account connect it themselves.

The page replaces the old **Integrations** page and the app marketplace.

## Where to find it

Open **Manage → Company tools**. Only administrators can open the page. It has these tabs:

| Tab | What it holds |
|---|---|
| Tools | Built-in integrations, added tools and tools you can add |
| Google | Google settings (formerly under Integrations) |
| Odoo | Odoo settings |
| Keys | API keys for outside apps that connect to DuDuClaw's own tools |
| Identity | Identity resolution: who sent a message (Enterprise only) |

Old bookmarks still work. `/manage/integrations` (including its `?tab=` links), `/mcp`, `/mcp-keys` and `/odoo` open the matching tab here, and `/marketplace` opens the **Available tools** section.

## What the Tools tab shows

**Built-in integrations** lists Google, GitHub and Odoo with a link to each one's settings.

**Added tools** lists the tools your company has added. Items that need attention come first. Each row shows:

| Column | Meaning |
|---|---|
| Tool | Name. Tools that existed before the upgrade carry **Registered during upgrade**. |
| Type | **Local** (runs on this computer) or **Remote** (a service on the internet) |
| Status | **Enabled**, **Disabled**, **Settings changed** or **Unsupported platform** |
| Account access | **Each member**, **Company account** or **No sign-in** |
| AI employees | How many AI employees the tool is assigned to |
| Members connected | For **Each member** tools, how many members have connected their account |
| Last tool list | When the list of the tool's functions was last fetched |

**Available tools** is where you add new ones: from the recommended list, the **Public tool registry**, or **Import from URL**. The **Add a tool** button at the top of the page jumps here.

## Adding a tool and assigning it

1. Pick a tool under **Available tools** and select **Add**.
2. Fill in its settings. A local tool needs its launch settings and any keys; a remote tool needs its address and an account access choice.
3. Enable it.
4. Choose the AI employees who may use it (**Assign AI employees**).
5. DuDuClaw fetches the tool's list of functions in the background. Each assigned employee's **Tool permissions** table gains a group for the new tool.

A newly added tool asks for approval every time it is used, even when its provider says a function only reads data. You can relax this function by function in each AI employee's tool permissions (see below). Tools that were already installed before v1.88.0 keep their old behavior.

A tool that cannot run on this computer's operating system shows **Unsupported platform**. It stays visible, but you cannot enable it or assign it to anyone new.

## Tool details

Select a tool's name to open its details:

- **Enable this tool**: turning it off stops every AI employee from using it, starting with the next call.
- **Account access**: for remote tools (Enterprise only, see the next section).
- **Assigned AI employees**: add employees or select **Unassign**.
- **Tool list**: how many functions the tool has and when they were last fetched. Choose an assigned employee and select **Fetch tool list** to refresh it. Functions the provider labels as read-only carry **Provider claims read-only**; this label alone does not skip approval.
- **Remove tool**: removes the tool from every AI employee and revokes every member's connection. You need to tick **I understand and confirm removal** first.

### Settings changed

DuDuClaw remembers the exact launch settings that were approved for each AI employee. If someone changes a tool's command or arguments outside this page, the tool shows **Settings changed** and the affected employees cannot use it until an administrator reviews it. Select **Review current settings**, check the employee's settings (**Open employee settings**), then tick **I have reviewed and approve the current tool settings** and select **Confirm current settings**. If you do not recognize the change, do not confirm it.

## Whose account a remote tool uses

This choice exists only in the Enterprise edition and only for remote tools that need a sign-in.

| Account access | What happens |
|---|---|
| **Each member** | The AI employee uses the account of the person it is working for in this conversation. If that person has not connected their account and allowed this employee, the call fails with a message that points them to **My connections → Tool accounts**. It never falls back to a shared account. |
| **Company account** | Everyone shares one account that an administrator signs in with. Anyone who talks to an assigned AI employee can use that account's permissions, including people who would not otherwise have them. |
| **No sign-in** | The tool needs no account. |

New remote tools default to **Each member**. To switch a tool to **Company account**, read the risk note, tick **I understand that everyone will use this account's permissions**, then select **Save and sign in**. Remote tools that existed before the upgrade were registered as **Company account** so nothing stopped working; you can switch them one by one.

Local tools run on this computer and always use the company's settings. They cannot use separate member accounts.

**Limits of "Each member" tools:**

- They work only in conversations a person starts. Scheduled tasks, heartbeats, automation rules and other background work cannot use anyone's account.
- Website visitors and other public chat visitors never use a member's account.
- They are refused in native Linux protected mode.
- A member must both connect and allow the specific AI employee. An administrator assigning the tool is not enough.

## For members: connecting your own account

Enterprise edition. Open **My connections**. The **Tool accounts** section appears when at least one **Each member** tool is assigned to an AI employee you can chat with.

1. Select **Connect**, then finish signing in in the authorization window.
2. If the window does not return to DuDuClaw on its own, copy the full address from its address bar, paste it into **Address after signing in** and select **Finish connecting**.
3. Under **Which AI employees may use this account**, tick the confirmation sentence and allow the employees you want. Only employees that have this tool and that you can chat with are listed.

The status shows **Not connected**, **Connected** or **Sign in again**. When a sign-in expires, AI employees cannot use your account until you select **Sign in again**.

**Disconnect** revokes the authorization and deletes the saved sign-in details. If the tool's service did not confirm the revocation, DuDuClaw tells you so; you can then remove the access in that service's own account settings. To use the tool again, connect and allow the employees again.

Only you can connect your account. Administrators cannot do it for you, and member API keys cannot start or finish a connection.

## Third-party tools in the permission table

Open an AI employee's edit page, then **Tools & permissions → Tool permissions**. Each assigned tool appears as a group named **Third-party tools · {tool}**, with **Can use** and **Needs approval** for every function.

- Before the function list has been fetched, the group shows one row, **Tool list not fetched yet**, with **Fetch tool list** and **Block entire server**.
- A locked group or row explains why: **Not enabled by company**, **Company tool registry unavailable**, or **Tool configuration changed; administrator confirmation required** (each with **Go to company tools**), or **Locked by an action rule** / **Locked by a wildcard rule** (edit those in the employee's advanced settings).
- The table never saves a change that would loosen a stricter rule already in place. When a change would, the row stays locked.
- Only administrators see third-party groups. Other viewers see **Only administrators can view third-party tools**.

The built-in Google and GitHub groups now show **Not enabled by company** and are locked while the company integration is turned off.

## Personal edition

The same page appears under **Manage**, headed **Tools**. There are no **Account access** or **Members connected** columns and no **Identity** tab. Remote tools that need a sign-in use your own account: sign in once and all your AI employees share it. **My connections** is not part of the Personal edition.

## If the tool list is missing or cannot be read

A red banner says **The tool list is missing**, **The tool list cannot be read** or **The tool list could not be created**. Until it is fixed, every third-party tool is paused. Built-in integrations (Google, GitHub, Odoo) keep working.

Restore the list from a backup, or select **Rebuild list**. Rebuilding can re-enable tools, and earlier disabled states and assignments may not come back, so check your backup and current settings first and tick the confirmation.

## What changes when you upgrade from v1.87

- Third-party tools already installed are registered automatically, marked **Registered during upgrade**, and keep working as before.
- A tool written straight into an employee's settings without being enabled on this page does not start.
- Tools added from v1.88.0 on ask for approval on every use until you change that in the permission table.
- Local tools that had no working folder now run from their AI employee's own folder. A tool whose folder points into another employee's area or DuDuClaw's internal shared folders is paused until an administrator checks it.

## For administrators: settings and technical notes

These keys live in `config.toml` and are edited in **Settings → Advanced → Advanced config editor**. The page itself does not change them.

| Key | Values | Default | When unreadable or invalid |
|---|---|---|---|
| `[company_tools] new_server_default` | `"ask"` or `"allow"` | `"ask"` | `"ask"` |
| `[company_tools] default_remote_auth` | `"member"` or `"company"` | `"member"` | `"member"` |

- `new_server_default` only affects tools added after the change; it is never applied to existing tools. `"allow"` brings back the pre-v1.88 behavior for new tools (no approval by default). Choose it only if you accept that a new tool's functions run without review.
- `default_remote_auth` applies to newly added remote tools in the Enterprise edition. The Personal edition always uses the company (owner) account.
- `[company_tools] registry_initialized` is written by DuDuClaw after the upgrade migration. It is not a user setting, and the advanced config editor refuses changes to it.
- When the registry cannot be read, DuDuClaw leaves every third-party tool out of the AI employee's tool setup instead of starting it. Built-in tools are unaffected.
- Member sign-ins are stored encrypted. A call receives only a short-lived access token, fetched again before each request, so a disconnect takes effect on the next call.
- AI employees allowed to run shell commands run as the same operating-system user as DuDuClaw. For tools that use member accounts, prefer not to give those employees shell access.
- MCP Events subscriptions are refused for **Each member** tools, because a background subscription has no person to act for.
- Settings reference: [Dashboard settings map](../guides/dashboard-settings.md).
