# Skill Lifecycle Engine

On the **AI Teams** page (`/experts`), use **Company skill sources**: adding a source requires risk confirmation, password and authenticator code; removal can optionally disable its skills. **Approval lifetime** accepts 1–30 days.

> Six stages from raw conversation to refined, reusable skill.

New employees share the four office skills (`docx`, `pdf`, `pptx`, `xlsx`) from `<home>/skills/`; creation no longer copies bundled skills into personal `SKILLS/`. The first onboarding or gateway start installs missing office defaults once. The migration marker prevents reinstalling deliberately removed defaults. Existing company and personal files are preserved. `connect-google` keeps its independent company-wide backfill.

Programming skills (`code-review`, `git-workflow`, `refactor`, `test-writer`) are optional. In **Skills → Marketplace**, search for the required skill (or install from its source URL), review its source and security scan, then select the company-wide, department or employee scope. Marketplace availability depends on the configured sources. Explicit skills included in an imported team/industry pack remain part of that reviewed installation; template recommendations do not automatically install them.

For existing personal copies, compare every file's content hash, including scripts and attachments, with the company copy before removing anything. Use the employee's **Remove** action to archive a confirmed duplicate, and **Restore** to recover it. A personal skill overrides a same-named department or company skill; removing that override exposes the shared version again. Doctor provides this cleanup guidance only; it does not detect duplicates or delete them automatically.

Installed files do not each reserve an activation slot. Same-named layers are merged once (employee > department > company). `[evolution] max_active_skills` limits lifecycle activation (default 5), while `skill_token_budget` limits progressive skill context (default 2500 tokens).

`[evolution] skill_budget_unlimited` defaults to `false`, including when absent from an existing file. Administrators can enable **Unlimited skill content** in the employee's Skills settings. When enabled, every selected Layer 2 (full content) and Layer 1 (summary) skill is included regardless of `skill_token_budget`; layer selection stays unchanged. When disabled, `skill_token_budget` defaults to 2500 tokens and 0 excludes Layer 1/2 content; the Layer 0 names list remains uncapped. Selected skills that do not fit are listed in one “Skills omitted for length” footer (up to 10 names, then “and N more”). The legacy full-content path uses `max(10_000, skill_token_budget * 4)` bytes, preserving the previous 10 KB minimum, or no cap when unlimited is enabled; its truncation footer points to the employee settings. Unlimited content raises token cost and response time and can cause replies to fail when the model's context limit is exceeded.

---

## The Metaphor: An Apprentice Becoming a Master

A martial arts student learns through stages:

1. **Activation** — The master opens the training hall. The student shows up.
2. **Compression** — A technique is written three ways: its name, a one-line reminder, the full form. You recall the shortest version that still works.
3. **Extraction** — After each sparring match, the student reviews what worked and what didn't.
4. **Distillation** — Years of practice are compressed into a handful of principles that can be taught to others.
5. **Diagnosis** — The master watches a *failure* and names its cause: was that a stance problem, or did you simply never learn this counter?
6. **Gap Analysis** — "You're strong in defense but weak in counters. Let's work on that."

DuDuClaw's skill lifecycle mirrors this progression — turning raw conversational experience into structured, reusable, shareable skills.

---

## How It Works

### Stage 1: Activation

When an agent starts, the skill loader reads its `SKILLS/` directory and activates installed skills:

```
Agent startup
     |
     v
Scan SKILLS/ directory
     |
     v
For each skill file:
  - Parse skill definition
  - Validate format and dependencies
  - Register with SkillRegistry
     |
     v
Skills are now available for the agent's runtime
```

Skills are structured markdown files with metadata:

```markdown
---
name: customer-complaint-handler
version: 1.2.0
triggers: [complaint, refund, dissatisfied]
---

## When to Use
When a customer expresses dissatisfaction...

## Response Pattern
1. Acknowledge the issue
2. Apologize sincerely
3. Offer concrete resolution
...
```

### Stage 2: Compression (three-layer progressive loading)

Compression is about *injection cost*, not deduplication. Every skill is stored
three ways, and the prompt builder injects the cheapest layer that still does
the job:

```
skill file (SKILLS/complaint-handling.md)
     |
     v
Layer 0 — the name tag           ~5 tokens
Layer 1 — a 1-2 line summary     ~30 tokens
Layer 2 — the full markdown      ~200+ tokens
     |
     v
Relevance decides which layer reaches the prompt
```

A skill the turn probably doesn't need costs 5 tokens to keep visible instead of
200. That is what keeps a well-skilled agent from paying for its whole library
on every turn.

### Stage 3: Extraction

After successful conversations, the system can automatically extract patterns that could become new skills:

```
Conversation completed successfully
     |
     v
Analyze conversation pattern:
  - Was this a novel approach?
  - Did the user express satisfaction?
  - Is this pattern repeatable?
     |
  +--+--+
  |     |
 Yes    No → No skill extracted
  |
  v
Generate candidate skill:
  - Identify the trigger conditions
  - Extract the response pattern
  - Define the success criteria
     |
     v
Run through the security scanner + vetting gate before it is written
```

This is how agents learn from experience — successful strategies are automatically captured and formalized.

> **Removed in 2026-09: "Stage 4 — Reconstruction."** Earlier versions of this
> page described a stage that reverse-engineered a messy skill's intent and
> rebuilt it from principles. The module that was supposed to do it
> (`skill_lifecycle/reconstruction.rs`) never had a caller — not even a test —
> so nothing ever reconstructed anything. The code was deleted rather than left
> as a promise. If a skill goes bad today, the honest answer is: retire it and
> let extraction produce a new one. Two sibling modules went with it for the
> same reason (`recommender.rs`, `dependency_resolver.rs` — both zero call
> sites), which is why the skill list has no "recommended for you" surface and
> skills have no declared dependencies between each other.

### Stage 4: Distillation

Distillation compresses a skill to its essential rules — the minimum viable knowledge needed to apply it effectively:

```
Full skill (500 lines, detailed examples)
     |
     v
Identify essential rules:
  - Core principles (5-10 rules)
  - Critical constraints
  - Key decision points
     |
     v
Distilled skill (50 lines, pure principles)
```

Distilled skills are faster to load, consume less context window, and are easier to share across agents.

### Stage 5: Diagnosis

The diagnostician does not grade skills. It reads a **prediction error** and
names its cause — zero LLM cost, pure rules over the `PredictionError` signal:

```
PredictionError (Significant / Critical)
     |
     v
Classify the cause:
  - StyleMismatch      — tone/length didn't match the user
  - DomainGap          — the agent lacks knowledge on this topic
  - PrecisionIssue     — answer wasn't accurate enough
  - ExpectationMismatch— user wanted different behaviour
  - Unknown            — cannot tell
     |
     v
DomainGap with no matching installed skill
     |
     v
emit a SkillGap { suggested_name, suggested_description, evidence }
```

Only a `DomainGap` that no installed skill covers becomes a `SkillGap`. That
record is what Stage 6 accumulates.

### Stage 6: Gap Analysis

The final stage looks at the agent's overall skill portfolio and identifies what's missing:

```
Analyze conversation history
     |
     v
Identify patterns where the agent struggled:
  - Topics with low satisfaction scores
  - Queries that required fallback to cloud API
  - Conversations that were abandoned
     |
     v
Gap report:
  "Agent handles complaints well (has an installed skill)
   but struggles with technical product questions.
   Recommendation: Extract skill from the 5 successful
   technical conversations last week."
```

Gap analysis closes the loop — it feeds back into Stage 3 (Extraction) by pointing out where new skills are needed. A repeated gap in the same domain is what triggers skill synthesis.

---

## The Skill Marketplace

Beyond self-generated skills, agents can discover and install skills from the community:

### GitHub Live Indexing

The marketplace uses GitHub's Search API to find skill repositories in real-time:

```
Search query: "customer-support skill duduclaw"
     |
     v
GitHub Search API
     |
     v
Results (cached 24 hours):
  1. zhixuli0406/skill-customer-support (★ 45)
  2. community/duduclaw-skills-pack (★ 120)
     |
     v
Weighted ranking:
  - Stars
  - Recent activity
  - Skill format validity
  - Security scan results
```

### Security Scanning

Before installation, every skill goes through the Rust-native **Skill security scanner** (`skill_lifecycle::security_scanner`):

```
Candidate skill from marketplace
     |
     v
Security scan:
  - Prompt injection patterns?
  - Attempts to modify system files?
  - References to external URLs?
  - Obfuscated content?
     |
  +--+--+
  |     |
Clean   Flagged
  |     |
  v     v
Install  Warning + manual review required
```

### Choosing where to search

There are three places a skill can come from — GitHub, the curated skill hubs, and this deployment's own learned skill bank — and one tool searches all of them. `skill_search` takes a `source` parameter:

| `source` | Searches | Use when |
|---|---|---|
| `all` (default) | Hubs **and** the learned skill bank, de-duplicated by skill name | You don't already know where the skill lives. **This is the rule: leave `source` alone unless you do.** |
| `github` | The GitHub hub only | You expect the skill in a public GitHub repo |
| `hub` | The curated registries (anthropic-skills / clawhub / lobehub / skills-sh) | You want vetted, ranked results only |
| `bank` | The learned skill bank | You are looking for something this deployment taught itself |

The learned skill bank is currently an empty in-memory stub, so `source="bank"` reports an empty store rather than quietly returning hub results. `skill_bank_search` was a deprecated alias for `source="bank"` and was removed in v1.69.0; call `skill_search` with `source="bank"` instead — see [deprecations](../guides/deprecations.md).

### MCP Tools

The marketplace is accessible through MCP:

| Tool | Purpose |
|------|---------|
| `skill_search` | Search every skill source (hubs + learned bank) with weighted ranking; `source` narrows it |
| `skill_list` | List the skills an agent loads (company-wide, department and own); skills switched off for that agent are not listed. Defaults to the calling agent (v1.76.0; it used to default to the main agent and skip the department layer) |

---

## The Skill Library page (v1.76.0)

The dashboard's **Skills** page has four tabs: Market, Team Skills, My Skills and Leaderboard. The open tab is part of the address (`/skills?tab=shared`, `?tab=mySkills`, `?tab=leaderboard`), so a link or a reload lands on the same tab.

**Scope.** My Skills labels each row as Company-wide, Department or Personal. The all-staff view lists each company-wide skill once, alongside the department and personal skills of employees you may view. Select an employee, or open Skills on their settings page, to see their complete composed list: personal skills override same-named department skills, which override company-wide skills. Disabled skills remain listed with their switch off. Employee rows, company-wide holder details and scanned employee paths are filtered by your current access; unreadable permissions refuse the request. The aggregate `skills.list {}` response puts company-wide rows in `global_skills`, not in each employee’s `agents[].skills`; clients must combine both fields.

**Order.** Lists are sorted in the browser with the page language's collation rules: case does not matter, `step-2` comes before `step-10`, and Chinese names follow the language's usual order instead of byte order. Pick an order with the sort menu: by name, recently used, most used or recently added. The choice is remembered per browser. Rows that tie keep a fixed order. The gateway also returns employees in name order, so nothing reshuffles after a restart.

**Search.** The search box on Team Skills and My Skills matches the name, the description, the tags and (on My Skills) the employee's name. Every word you type has to match somewhere.

**Who uses a skill.** On My Skills, *Who uses it* in a row's menu lists every employee that has the skill, whether it is switched on for each, how many times the system activated it for that employee and when it last did. The count comes from `skill_activate` events, which are written when the evolution loop decides an employee needs a skill for a conversation. A skill's text is part of every prompt anyway; that is not counted. When the usage records cannot be read the page says so and shows 0.

**Switching a skill off for one employee.** A skill switched off for an employee is no longer put into that employee's prompts, no longer listed by `skill_list`, its office scripts cannot be run for that employee, automations cannot run it for that employee and it cannot be pinned into a workflow. Other employees are not affected. Company-wide and department skills can only be switched off per employee; a company-wide row in the all-employees view has *Switch off for every staffer*. The switches live in `<home>/skill_state/<agent_id>.json`, outside the employee's own folder, so the employee cannot turn its own switches back on. If that file exists but cannot be read, the employee loads **no** skills until it is repaired or deleted, and the page shows a red notice. Names are matched ignoring case. Switching only narrows what an employee loads; it does not hide the skill's files from an employee that can read its own folder, and it does not stop the skill being graduated or shared from that folder. If the switch was saved but the employees could not be reloaded, the request fails with "saved, but reloading failed, try again" instead of reporting success.

**Recovering skills archived by the former curator.** Automatic skill staleness, archiving and curator wiki reports have been removed. Skills remain loadable regardless of how long they have been unused. On Linux and macOS, the process holding the single-gateway lock automatically restores every recorded archived skill to Active when the gateway starts. Restoration does not follow symbolic links or overwrite existing skills. On other platforms, automatic restoration is unavailable and archived files are retained for manual recovery. If a restore is skipped because a skill with the same name already exists or the move fails, the archive is retained and the gateway log names the skill. For manual recovery, stop the gateway and move the file yourself: company-wide skills from `<home>/skills-archive/global/<file>` to `<home>/skills/`; employee skills from `<home>/skills-archive/agent-<agent_id>/<file>` to `<home>/agents/<agent_id>/SKILLS/`. This is separate from the employee-skill Remove/Restore buttons described below, which use `<home>/skill_archive/<agent_id>/` and are unaffected.

**Removing an employee's own skill.** *Remove* takes a skill out of the employee's own `SKILLS/` folder and keeps it under `<home>/skill_archive/<agent_id>/`. The employee's Skills settings list removed skills with a *Restore* button; restoring refuses to overwrite a skill that has the same files again. Both refuse to move files through a link: if the `SKILLS/` folder or any folder on the way is a symbolic link, nothing is moved. When a restore fails halfway, the files already moved go back into the archive.

**Who may do what.** Viewers of an employee see its skills, switches and removed skills. The employee's Owner or an admin changes them; permissions are read again from the account database on every call, and a request naming several employees is refused as a whole if one of them is out of reach (the permission check is all-or-nothing; the writes themselves are per employee, and each item's result is reported). Search on the Market tab and the Leaderboard also show an employee's own skills only to callers who may view that employee (behaviour change). Admins can select several rows and switch them off or on, or remove them, in one go. Sharing a skill to the team and adopting a team skill now also need Owner of that employee (behaviour change). Every change writes an audit event: `skill_switched_off`, `skill_switched_on`, `skill_removed`, `skill_restored`.

**Security verdicts** recorded at install time are kept per layer and owner. Two employees' skills with the same name no longer share one verdict. Verdicts recorded before this change carried only a name; they are not shown any more and the skill reads *Not scanned* until it is installed again.

The employee edit page's **Skills** tab has the same list for one employee, under *This staffer's skills*.

---

## Why This Matters

### Compound Learning

Each conversation teaches the agent something. The skill lifecycle captures that learning and formalizes it. Over time, the agent becomes genuinely more capable — not because its model improved, but because its skill library grew.

### Knowledge Transfer

Skills can be shared between agents. A skill extracted from the support agent can be installed on the sales agent. This is organizational knowledge management, automated.

### Quality Control

The diagnostician and gap analysis stages ensure skills don't just accumulate — they *improve*. Low-quality skills are flagged for reconstruction. Missing capabilities are identified proactively.

### Community

The marketplace means you don't start from zero. Someone else's battle-tested customer support skill can bootstrap your agent in minutes.

---

## Interaction with Other Systems

- **Evolution Engine**: Skills inform the prediction engine. A well-skilled agent has fewer prediction errors.
- **GVU Loop**: Skill extraction is often triggered after a successful GVU cycle — the improvement in personality reveals new patterns worth capturing.
- **Memory System**: Skills complement memory — memory remembers *what happened*, skills remember *what to do*.
- **CONTRACT.toml**: Skills must operate within contract boundaries; the security scanner + vetting gate run on the markdown that is actually written to disk.
- **Dashboard**: Skill marketplace, installed skills, and gap analysis reports are all visible in the web interface.

---

## The Takeaway

Skills are the bridge between raw experience and reliable capability. The 6-stage lifecycle turns a successful conversation into a reusable skill and a repeated failure into a named gap — extracted, scanned, and shareable. The agent doesn't just handle today's conversations — it gets better at handling tomorrow's.
