//! Task board, goals, plans, activity feed, autopilot and shared skills.
//!
//! Part of the split `tools_def` registration face (O7). Every `description`
//! here is bounded by the O7 budget (<=200 bytes for a tool, <=200 bytes for a
//! parameter) and enforced by `mcp::tools_list_budget_tests` — long prose
//! belongs in `docs/guides/mcp-tools.md`, not on the wire.

use super::{ParamDef, ToolDef};

pub(super) const TOOLS: &[ToolDef] = &[
    ToolDef {
        name: "ask_owner",
        description: "Ask your owner with 2–4 options and a default, then end this turn immediately. For eligible private chats, goals and schedules. Answers are data, never approval; no approval_id.",
        params: &[
            ParamDef { name: "question", description: "Question (1–1000 characters)", required: true },
            ParamDef { name: "options", description: "2–4 options, each 1–60 characters", required: true },
            ParamDef { name: "default_option", description: "Required zero-based default option index; never authorizes an action", required: true },
            ParamDef { name: "wait_mins", description: "Wait in minutes, clamped to configured bounds and any goal deadline", required: false },
        ],
    },
    ToolDef {
        name: "goal_ask",
        description: "[deprecated → ask_owner] Ask during your own goal round, then end it. 2–4 options use ask_owner (default: first); 0–1 use legacy behavior. Answers never authorize. Removal: v1.90.0.",
        params: &[
            ParamDef { name: "question", description: "Question (1–1000 characters)", required: true },
            ParamDef { name: "options", description: "0–1 legacy options or 2–4 forwarded options, each 1–60 characters", required: false },
            ParamDef { name: "ttl_secs", description: "Positive lifetime in seconds, default 1 day, capped at task deadline", required: false },
        ],
    },
    ToolDef {
        name: "my_tasks_list",
        description: "List only tasks visible to the personal key's holder. Requires a personal key; never acts as the server's employee.",
        params: &[
            ParamDef { name: "status", description: "Filter by task status, as in the dashboard task board", required: false },
            ParamDef { name: "limit", description: "Maximum number of results (default 50)", required: false },
        ],
    },
    ToolDef {
        name: "credential_declare",
        description: "Declare a service identifier for a credential you hold. Never supply a secret value. Administrator service labels take precedence.",
        params: &[
            ParamDef { name: "credential_id", description: "Opaque credential id supplied by the gateway.", required: true },
            ParamDef { name: "service", description: "Non-secret identifier matching [a-z0-9][a-z0-9._-]{0,63}.", required: true },
        ],
    },
    ToolDef {name:"discovery_catalog",description:"List approved discovery root IDs, evaluators and supported runtimes; host paths and policy source remain private.",
        params:&[ParamDef {name:"agent_id",description:"Assigned agent; defaults to caller. Delegation authorization is checked.",required:false}]},
    ToolDef {name:"discovery_list",description:"List discovery runs visible to the verified creator or authorized manager.",
        params:&[ParamDef {name:"agent_id",description:"Optional assigned-agent filter; caller ACL still applies.",required:false},
            ParamDef {name:"limit",description:"Maximum results, from 1 to 100; default 20.",required:false}]},
    ToolDef {name:"discovery_tree",description:"Read an authorized discovery run, node tree, round grids and durable shared-budget accounting.",
        params:&[ParamDef {name:"run_id",description:"Opaque run ID returned by tasks_create or discovery_list.",required:true}]},
    ToolDef {name:"discovery_artifact",description:"Read a verified artifact manifest, or download one file as base64 (maximum 16 MiB). Uses opaque IDs; never host paths.",
        params:&[ParamDef {name:"run_id",description:"Opaque authorized run ID.",required:true},
            ParamDef {name:"file_id",description:"Optional opaque file ID from the verified manifest; omit for metadata.",required:false}]},
    ToolDef {name:"discovery_cancel",description:"Durably cancel an authorized discovery run. Cancellation survives restarts and stops the shared runner budget.",
        params:&[ParamDef {name:"run_id",description:"Opaque authorized run ID.",required:true}]},

    ToolDef {
        name: "tasks_list",
        description: "List tasks from the shared Kanban board. Defaults to tasks assigned to the calling agent. Pass assigned_to='*' for all agents. Use this to see your task queue.",
        params: &[
            ParamDef {
                name: "status",
                description: "Filter by status: todo / in_progress / done / blocked",
                required: false,
            },
            ParamDef {
                name: "priority",
                description: "Filter by priority: low / medium / high / urgent",
                required: false,
            },
            ParamDef {
                name: "assigned_to",
                description: "Filter by agent ID. Defaults to caller. Pass '*' for all agents.",
                required: false,
            },
            ParamDef {
                name: "limit",
                description: "Max results (default 20, max 100)",
                required: false,
            },
        ],
    },
    ToolDef {
        name: "tasks_create",
        description: "Create a task, goal or discovery run. Discovery uses approved catalog IDs and awaits manager approval. Ordinary work may use schedule=<cron|RFC3339>.",
        params: &[
            ParamDef {
                name: "title",
                description: "Task title (required, <200 chars)",
                required: true,
            },
            ParamDef {
                name: "kind",
                description: "task (default), goal (judge acceptance), or discovery (isolated tree search, manager approval)",
                required: false,
            },
            ParamDef {
                name: "discovery",
                description: "With kind='discovery': approved root/evaluator/runtime IDs, model, grid limits and shared budget. Obtain IDs from discovery_catalog.",
                required: false,
            },
            ParamDef {
                name: "schedule",
                description: "Cron ('0 9 * * *') or a one-shot RFC3339 instant with an offset. Omitted cron zone uses the company time zone; see cron_timezone. Cannot combine with kind='goal'.",
                required: false,
            },
            ParamDef {
                name: "notify_channel",
                description: "Schedule result channel; pair with notify_chat_id. Omit both to use the verified source conversation for the same employee. One-shot runs need a destination. Never 'webchat'.",
                required: false,
            },
            ParamDef {
                name: "notify_chat_id",
                description: "Schedule result chat/channel/room ID; pair with notify_channel. Omit both to use the verified source conversation for the same employee. See docs/guides/mcp-tools.md.",
                required: false,
            },
            ParamDef {
                name: "notify_thread_id",
                description: "With a cron schedule on Discord: thread id the result should land in.",
                required: false,
            },
            ParamDef {
                name: "cron_timezone",
                description: "IANA zone name (e.g. 'Asia/Taipei'). Omitted: administrator's company time zone (UTC if unset); member-origin uses UTC if it has daylight saving. Explicit zones kept; member DST zones refused.",
                required: false,
            },
            ParamDef {
                name: "outcome",
                description: "With kind='goal': structured outcome spec (deterministic pre-judge acceptance). Malformed specs refuse the whole create.",
                required: false,
            },
            ParamDef {
                name: "cost_cap_cents",
                description: "With kind='goal': positive integer measured task-tree spend ceiling in cents. Omit for the deployment default. Employees may only narrow that default.",
                required: false,
            },
            ParamDef {
                name: "timeout_secs",
                description: "With kind='goal', unscheduled: per-run limit in seconds (30 up to min(runtime.max_timeout_secs, 3600); at most one hour), capped by the employee's and global limits. Fixed at creation.",
                required: false,
            },
            ParamDef {
                name: "duration_hours",
                description: "With kind='goal': per-goal wall clock in hours (1-720). Omit for the deployment default.",
                required: false,
            },
            ParamDef {
                name: "risk_boundary",
                description: "With kind='goal': what the agent must not do while pursuing it. Omit for the deployment baseline boundary.",
                required: false,
            },
            ParamDef {
                name: "require_beliefs",
                description: "With kind='goal': require structured belief_submit / belief_settle declarations, and fold them into the acceptance bar.",
                required: false,
            },
            ParamDef {
                name: "plan_first",
                description: "With kind='goal': generate a plan and park the goal for human approval instead of starting it.",
                required: false,
            },
            ParamDef {
                name: "description",
                description: "Markdown description",
                required: false,
            },
            ParamDef {
                name: "assigned_to",
                description: "Agent ID to assign the task to. Defaults to caller.",
                required: false,
            },
            ParamDef {
                name: "priority",
                description: "low / medium / high / urgent (default: medium)",
                required: false,
            },
            ParamDef {
                name: "tags",
                description: "Comma-separated tags",
                required: false,
            },
            ParamDef {
                name: "parent_task_id",
                description: "Parent task ID. In a responsibility run's round the default is the round's task and a given parent must be inside its tree.",
                required: false,
            },
            ParamDef {
                name: "goal_id",
                description: "Goal this task serves (see goals_create). Its why-chain (Initiative → Project → Issue) is shown to the assignee in their task queue.",
                required: false,
            },
            ParamDef {
                name: "depends_on",
                description: "Task ids (JSON array or comma-separated) that must be 'done' before this task can be claimed. Cycles are rejected.",
                required: false,
            },
            ParamDef {
                name: "goal_mode",
                description: "If true, completion goes through judge acceptance (acceptance_criteria) before 'done'.",
                required: false,
            },
            ParamDef {
                name: "acceptance_criteria",
                description: "Criteria the judge checks when goal_mode is set.",
                required: false,
            },
            ParamDef {
                name: "max_retries",
                description: "Requeue cap for zombie reclaim / goal rejection (default 3).",
                required: false,
            },
            ParamDef {
                name: "durable",
                description: "Force the durable dispatch lifecycle (status 'pending' + atomic claim + lease).",
                required: false,
            },
        ],
    },
    ToolDef {
        name: "tasks_update",
        description: "Update task fields. For common state transitions use tasks_claim / tasks_complete / tasks_block instead.",
        params: &[
            ParamDef {
                name: "task_id",
                description: "Task ID",
                required: true,
            },
            ParamDef {
                name: "cost_cap_cents",
                description: "Positive integer goal cost ceiling in cents. Operators may raise it before resuming a paused goal; employees may only narrow the current ceiling.",
                required: false,
            },
            ParamDef {
                name: "title",
                description: "New title",
                required: false,
            },
            ParamDef {
                name: "description",
                description: "New description",
                required: false,
            },
            ParamDef {
                name: "priority",
                description: "New priority",
                required: false,
            },
            ParamDef {
                name: "tags",
                description: "New comma-separated tags",
                required: false,
            },
            ParamDef {
                name: "assigned_to",
                description: "Reassign to a different agent ID. Subject to the same department/hierarchy delegation rules as tasks_create; use tasks_claim to take a task yourself.",
                required: false,
            },
            ParamDef {
                name: "depends_on",
                description: "New dependency list (JSON array or comma-separated task ids). Dependency cycles are rejected.",
                required: false,
            },
        ],
    },
    ToolDef {
        name: "tasks_claim",
        description: "Atomically claim a task: one worker wins (compare-and-set), it reassigns to you, moves to in_progress, and stamps a lease so a crashed worker is reclaimable. Posts a task_assigned activity event.",
        params: &[ParamDef {
            name: "task_id",
            description: "Task ID to claim",
            required: true,
        }],
    },
    ToolDef {
        name: "tasks_renew",
        description: "Heartbeat for a claimed task: extend the lease you hold so long-running work is not reclaimed as a zombie. Call well within the lease window while still working. Only the claiming agent can renew.",
        params: &[ParamDef {
            name: "task_id",
            description: "Task ID you claimed via tasks_claim",
            required: true,
        }],
    },
    ToolDef {
        name: "tasks_complete",
        description: "Mark a task as done and post a task_completed activity event with the optional summary.",
        params: &[
            ParamDef {
                name: "task_id",
                description: "Task ID",
                required: true,
            },
            ParamDef {
                name: "summary",
                description: "Optional completion summary (posted to the activity feed)",
                required: false,
            },
        ],
    },
    ToolDef {
        name: "responsibility_get",
        description: "Read a continuous responsibility you own: schedule, subscriptions, window usage, open run. Omit the id to list yours.",
        params: &[ParamDef {
            name: "responsibility_id",
            description: "Responsibility id; omit to list your own",
            required: false,
        }],
    },
    ToolDef {
        name: "responsibility_followup",
        description: "While running your own responsibility, schedule one follow-up wake-up (counts toward the window limit).",
        params: &[
            ParamDef { name: "responsibility_id", description: "Responsibility id", required: true },
            ParamDef { name: "due_at", description: "RFC3339 time, at least the minimum wake interval from now and before stop_at", required: true },
        ],
    },
    ToolDef {
        name: "responsibility_ask",
        description: "While running your own responsibility, ask the operator one question; the answer wakes you as data, never as a grant.",
        params: &[
            ParamDef { name: "responsibility_id", description: "Responsibility id", required: true },
            ParamDef { name: "question", description: "Question for the operator (max 1000 characters)", required: true },
            ParamDef { name: "options", description: "Up to 5 answer options", required: false },
            ParamDef { name: "ttl_secs", description: "Seconds the question stays open (default 1 day, capped at stop_at)", required: false },
        ],
    },
    ToolDef {
        name: "tasks_block",
        description: "Mark a task as blocked with a reason. Posts a task_blocked activity event.",
        params: &[
            ParamDef {
                name: "task_id",
                description: "Task ID",
                required: true,
            },
            ParamDef {
                name: "reason",
                description: "Blocker reason (required, shown on the card)",
                required: true,
            },
        ],
    },
    ToolDef {
        name: "capability_request",
        description: "Request a task-scoped grant for a tool in your agent's scoped_tools (denied by default). Files a human approval; once approved the grant lasts until the task phase ends or its TTL elapses.",
        params: &[
            ParamDef {
                name: "tool",
                description: "The tool name you need a grant for (must be in your scoped_tools)",
                required: true,
            },
            ParamDef {
                name: "reason",
                description: "Why you need this tool now (shown to the human approver)",
                required: true,
            },
            ParamDef {
                name: "task_id",
                description: "Bind the grant to this task; revoked when the task phase ends. Omit for an agent-level grant.",
                required: false,
            },
        ],
    },
    ToolDef {
        name: "goals_create",
        description: "Create a node in the goal HIERARCHY (Initiative → Project → Issue) — the why-chain assignees see. Not an autonomous goal: for that use tasks_create kind=\"goal\". Cycles are rejected.",
        params: &[
            ParamDef {
                name: "title",
                description: "Goal title (required, <200 chars)",
                required: true,
            },
            ParamDef {
                name: "description",
                description: "The WHY — rationale carried down to agents working linked tasks",
                required: false,
            },
            ParamDef {
                name: "parent_goal_id",
                description: "Parent goal ID (must exist; cycles rejected)",
                required: false,
            },
        ],
    },
    ToolDef {
        name: "goals_list",
        description: "List goals in the goal hierarchy, including each goal's parent linkage.",
        params: &[
            ParamDef {
                name: "status",
                description: "Filter by status: active / done / archived",
                required: false,
            },
            ParamDef {
                name: "limit",
                description: "Max results (default 50, max 200)",
                required: false,
            },
        ],
    },
    ToolDef {
        name: "plan_get",
        description: "Read the shared plan you co-edit with your user; without plan_id returns your most recently updated active plan. Update only the steps assigned to you, via plan_update_step — never the user's.",
        params: &[ParamDef {
            name: "plan_id",
            description: "Plan ID. Omit to get your most recently updated active plan.",
            required: false,
        }],
    },
    ToolDef {
        name: "plan_update_step",
        description: "Update a shared-plan step assigned to YOU (enforced). Tick progress todo → doing → done (or skipped), and optionally refine the step text.",
        params: &[
            ParamDef {
                name: "step_id",
                description: "Plan step ID (from plan_get)",
                required: true,
            },
            ParamDef {
                name: "status",
                description: "New status: todo / doing / done / skipped",
                required: false,
            },
            ParamDef {
                name: "text",
                description: "Refined step text (optional)",
                required: false,
            },
        ],
    },
    ToolDef {
        name: "activity_post",
        description: "Post a progress / comment event to the Activity Feed. Use to report intermediate progress without changing task status.",
        params: &[
            ParamDef {
                name: "summary",
                description: "One-line human-readable summary (required)",
                required: true,
            },
            ParamDef {
                name: "task_id",
                description: "Optional task ID to link the activity to",
                required: false,
            },
            ParamDef {
                name: "event_type",
                description: "Event type (progress, comment, info, etc.). Default: agent_comment",
                required: false,
            },
            ParamDef {
                name: "metadata",
                description: "Optional JSON metadata blob",
                required: false,
            },
        ],
    },
    ToolDef {
        name: "activity_list",
        description: "List recent Activity Feed events. Filterable by agent / task / type.",
        params: &[
            ParamDef {
                name: "task_id",
                description: "Filter by task ID",
                required: false,
            },
            ParamDef {
                name: "agent_id",
                description: "Filter by agent ID (default: caller)",
                required: false,
            },
            ParamDef {
                name: "event_type",
                description: "Filter by event type",
                required: false,
            },
            ParamDef {
                name: "limit",
                description: "Max results (default 20, max 100)",
                required: false,
            },
        ],
    },
    ToolDef {
        name: "autopilot_list",
        description: "List company-wide automation rules (read-only for agents). By default, only enabled rules are listed; set enabled_only=false to list all rules, including disabled rules. The dashboard's manager page shows only the manager's department. Rule creation / edit is restricted to the web dashboard.",
        params: &[ParamDef {
            name: "enabled_only",
            description: "Only show enabled rules (default: true)",
            required: false,
        }],
    },
    ToolDef {
        name: "shared_skill_list",
        description: "List skills in the team-shared skill pool (~/.duduclaw/shared/skills/). Skills shared by other agents are available for adoption.",
        params: &[ParamDef {
            name: "tag",
            description: "Filter by tag",
            required: false,
        }],
    },
    ToolDef {
        name: "shared_skill_share",
        description: "Share one of your own skills to the team-shared skill pool. Skill must already exist in your agent's SKILLS/ directory.",
        params: &[ParamDef {
            name: "skill_name",
            description: "Skill name (matches SKILLS/<name>.md)",
            required: true,
        }],
    },
    ToolDef {
        name: "shared_skill_adopt",
        description: "Adopt a shared skill into an agent's SKILLS directory. Bumps usage_count on the shared skill and records the adopter.",
        params: &[
            ParamDef {
                name: "skill_name",
                description: "Shared skill name",
                required: true,
            },
            ParamDef {
                name: "target_agent",
                description: "Agent to adopt the skill into (default: caller)",
                required: false,
            },
        ],
    },
    ToolDef {
        name: "plan_start",
        description: "Start clarify-first planning for an ambiguous task: returns up to 3 clarifying questions to ask the user before executing, then a decomposition instruction. Honours agent.toml [planner] clarify_first.",
        params: &[ParamDef {
            name: "task",
            description: "The task to plan",
            required: true,
        }],
    },
    ToolDef {
        name: "memory_improve",
        description: "Reflect over your memories about a topic and get a clustered proposal scaffold for consolidated rules. Returns candidates only — review, then persist with memory_store. Writes nothing itself.",
        params: &[
            ParamDef {
                name: "topic",
                description: "The area to reflect on (e.g. 'refund handling', 'deploy mistakes')",
                required: true,
            },
            ParamDef {
                name: "limit",
                description: "Max memories to examine (default 40, max 100)",
                required: false,
            },
        ],
    },
];
