import {
  Home,
  Inbox,
  MessageCircle,
  MessageCirclePlus,
  MessagesSquare,
  KanbanSquare,
  ListChecks,
  GitFork,
  CalendarClock,
  ChartGantt,
  BarChart3,
  Users,
  Users2,
  Network,
  Brain,
  Puzzle,
  LayoutGrid,
  Trophy,
  Radio,
  Plug,
  CreditCard,
  Cpu,
  HardDriveDownload,
  FlaskConical,
  Activity,
  Shield,
  KeyRound,
  Settings,
  FileText,
  Building2,
  Globe2,
  Import,
  Info,
  Store,
  ScrollText,
  Presentation,
  MonitorCog,
  FolderOpen,
  PawPrint,
  Package,
  Images,
  Mail,
  LogIn,
  Download,
  Crosshair,
  CalendarSync,
  Radar as RadarIcon,
  Layers,
  ShieldCheck,
  HardDrive,
  Bot,
  GitBranch,
  Database,
  Library,
  UsersRound,
  Eye,
  Share2,
} from 'lucide-react';
import type { UserRole } from '@/stores/auth-store';
import { filterVisible, type Gated } from '@/lib/nav-visibility';

export type NavItem = Gated & {
  to: string;
  icon: typeof Home;
  /** i18n message id for the item label. */
  label: string;
  /**
   * Label used on the personal edition when the enterprise wording does not
   * fit (company tools → tools). Absent means both editions share `label`.
   */
  personalLabel?: string;
  /**
   * i18n message id for a one-line description shown under the label in the
   * sidebar (and as a subtitle in the command palette). By convention this is
   * `${label}.desc`. Keeps the nav self-explanatory — no guessing from icons.
   */
  desc: string;
  /**
   * When set, the Sidebar renders a live count pill next to the item, sourced
   * from a store keyed by this name. `'inbox'` = the unified "needs me" count
   * (approvals + blocked + budget), tracked by `useApprovalsStore`.
   */
  badge?: 'inbox';
  /**
   * Breadcrumb label override. The sidebar row can be phrased as an action
   * ("新對話") while the page it lands on keeps its noun ("對話"). Defaults to
   * `label` when absent.
   */
  crumb?: string;
  /**
   * Side effect to run before navigating, for rows that are actions rather than
   * plain destinations. `'newConversation'` clears the chat view so 新對話 truly
   * starts a fresh thread — from the sidebar AND from ⌘K, not just one of them.
   * The previous conversation is preserved and stays resumable.
   */
  action?: 'newConversation';
  /**
   * CONVENTION (2026-08-14, user directive): every NEW feature page gets
   * `newIn: '<the release it ships in>'` when its nav item is added —
   * regardless of whether the row lands in the 一般 or 進階 layer. The
   * sidebar renders a 「新功能」 chip while the running version is at or
   * below that release's major.minor ([`isNewFeature`]) and drops it
   * automatically on the next minor — no manual cleanup pass needed, stale
   * `newIn` values are inert. Do NOT remove old `newIn` fields; they
   * self-expire.
   */
  newIn?: string;
};

/**
 * Whether a `newIn`-tagged nav item should still wear the 「新功能」 chip:
 * true while the running version's (major, minor) is ≤ the shipping
 * release's. An unknown running version keeps the chip (a spurious chip is
 * harmless; a missing one defeats the convention). Patch releases never
 * expire a chip — only the next minor does.
 *
 * N-1 (`DESIGN-agent-os-native-apps-2026-08.md` §3 C8): the implementation now
 * lives in `@/apps/registry` so the sidebar's per-page chips and the
 * launcher's per-app chips are driven by the same comparison — re-exported
 * here unchanged so every existing `import { isNewFeature } from './nav-model'`
 * (or `'@/components/layout/nav-model'`) keeps resolving exactly as before.
 */
export { isNewFeature } from '@/apps/registry';

export type NavGroup = {
  /** i18n message id for the group header. */
  label: string;
  items: NavItem[];
};

/**
 * Single source of truth for the "嘟嘟事務所" navigation, re-grouped for the
 * Multica app shell (WP0.4, spec §5.1). The Sidebar renders, top to bottom:
 *   1. `dailyItems` — flat, no group label (新對話 / 儀表板; 收件匣 moved to the
 *      footer bell on 2026-08-04, D17). On Personal, `personalPrimaryItems`
 *      follows immediately in the same flat block.
 *   2. the `工作` group (`navGroups[0]`) — collapsible GroupLabel.
 *   3. a LIVE 員工 zone — dynamic, sourced from the agents store, not static
 *      nav items (see AppSidebar). `staffEntry` is its "全部員工 →" link.
 *   4. the `公司` group (`navGroups[1]`) — collapsible.
 *   4b. the `組織` group (`navGroups[3]`, 1.76.0) — collapsible, people-side
 *      pages (我的團隊). Appended last in the array so the indices above keep
 *      their meaning; rendered right after 公司.
 *      (2-4b are Enterprise-only; Personal's equivalents are the flat row.)
 *   5. the `對話紀錄` zone — dynamic, sourced from `useConversationsStore`.
 *      Moved here from directly under 新對話 on 2026-08-04 (WP18-B): the
 *      annotated primary order 新對話 → 例行工作 → 技能庫 → 記憶 → AI 員工 →
 *      世界 must not be interrupted by a list of past conversation titles.
 *      Identical slot on both editions.
 *   6. the `設定` group (`navGroups[2]`) — collapsible: 管理 + 關於; then
 *      Personal's collapsed `進階` group.
 *
 * `navGroups` deliberately excludes the daily items so the flat daily row maps
 * 1:1 to its render block; the command palette and breadcrumb resolver fold
 * `dailyItems` back in (see `crumbsFor` + CommandPalette). `staffEntry` /
 * `manageEntry` are also referenced inside `navGroups` so ⌘K + breadcrumbs reach
 * them, and re-exported standalone for the live staff zone.
 *
 * Gating is per item (`minRole` / `enterprise` / `ownScope` / `operatorOnly`,
 * see `nav-visibility.ts`); a group hides entirely when the viewer can see none
 * of its items. Front-end gating is UX only — the gateway RPC layer is the real
 * gate (WP11, fail-closed).
 */

/**
 * ── 一般層 / 進階層：the ordering law for everything in this file ────────────
 * (WP-NAV, 2026-08-12; `12-ia-redesign-blueprint.md` §2 over the frequency ×
 * importance matrix in `10-ia-scatter-audit.md` §4.)
 *
 * The navigation has exactly TWO disclosure layers — the 2026-08 IA audit found
 * the four-layer status quo to be the root cause of "I can't find it":
 *
 *   一般層 (open by default) = 每日 rail + 工作 + 公司.
 *     Everything a person touches in an ordinary week lives here, in
 *     frequency order, phrased in plain words. Low-frequency rows are not
 *     removed from these groups — they sink to the tail, ahead of nothing.
 *
 *   進階層 (folded away) = 管理 → 進階設定 (`manageAdvancedNav`), plus the
 *     Personal edition's collapsed 進階 group (`personalAdvancedGroup`).
 *     Ordered 低頻・高重要 first (money, then access control), 低頻・低重要
 *     last (logs / reliability / models / migration), catch-all 設定 dead last.
 *
 * Two invariants outrank the matrix and must survive any future reshuffle:
 *   1. 2026-08-04 WP14 client order, both editions:
 *      新對話 → 例行工作 → 技能庫 → 記憶 → AI 員工 → 世界, 任務看板 demoted.
 *   2. 2026-08-04 WP14 money order inside the 進階層:
 *      帳務 → 授權 → 經銷 before every operational row; 設定 last.
 *
 * "Demoting a row into 進階 decides that 95% of users will live with its
 * default forever" — so a demotion is only honest when the default is right.
 */

/**
 * Flat, always-first daily items (rendered with no section header).
 *
 * 2026-07-30 client feedback: the 對話 row became 「新對話」— an action that
 * starts a fresh thread — and the conversations it produces are listed by the
 * 對話紀錄 group rendered right below (see `ConversationsZone`). Same route;
 * only the phrasing and the pre-navigation side effect changed.
 */
export const dailyItems: NavItem[] = [
  // 2026-08-04 client feedback (D17): 新對話 leads the rail. It is the one row
  // people reach for every single session, and it was previously buried under
  // 儀表板 / 收件匣.
  {
    to: '/chat',
    icon: MessageCirclePlus,
    label: 'nav.newChat',
    desc: 'nav.newChat.desc',
    crumb: 'nav.chat',
    action: 'newConversation',
    ownScope: true,
  },
  { to: '/', icon: Home, label: 'nav.home', desc: 'nav.home.desc', ownScope: true },
  // 主控台 (O-2, `DESIGN-agent-os-native-apps-2026-08.md` §6.2/§6.3) — the
  // conversational "operate the whole machine" surface. Lives in `dailyItems`
  // (not `personalPrimaryItems`) so both editions get it from this one
  // declaration — no separate Personal wiring to forget. On the appliance
  // image this is the default landing page (see `App.tsx`'s `HomeLanding`);
  // on every other install it's one click away, same as 新對話/首頁.
  { to: '/console', icon: Bot, label: 'nav.console', desc: 'nav.console.desc', minRole: 'admin', ownScope: true, newIn: '1.62.0' },
  // 收件匣 left the standing navigation on 2026-08-04 (D17). The page and its
  // route stay — the entry point is now the footer notification bell, which
  // lights up only when something actually needs a decision. See
  // `inboxEntry` below (kept so ⌘K, breadcrumbs and deep links still resolve).
];

/**
 * 收件匣 — route + label kept alive after it left the standing navigation
 * (2026-08-04, D17). The sidebar footer bell is the entry point; this entry is
 * what lets ⌘K, the breadcrumb resolver and existing deep links keep working.
 */
export const inboxEntry: NavItem = {
  to: '/inbox',
  icon: Inbox,
  label: 'nav.inbox',
  desc: 'nav.inbox.desc',
  badge: 'inbox',
};

/**
 * 對話紀錄 — the full conversation list (2026-08-04, D17). The sidebar zone
 * shows only the newest few and links here for everything else.
 */
export const conversationsEntry: NavItem = {
  to: '/conversations',
  icon: MessagesSquare,
  label: 'nav.conversations',
  desc: 'nav.conversations.desc',
  ownScope: true,
};

/**
 * The 員工 roster entry — the "全部員工 →" link under the LIVE staff zone, the
 * lead item of the 公司 group, and the target the command palette exposes for
 * jumping to the roster.
 */
export const staffEntry: NavItem = {
  to: '/agents',
  icon: Users,
  label: 'nav.agents',
  desc: 'nav.agents.desc',
  ownScope: true,
  // 2026-08-04 client decision (D11) OVERTURNS the 2026-07-29 Personal IA call
  // that hid this page: Joanna's users do go looking for "my AI employees", and
  // hiding the roster made the product feel like it had lost them. The page is
  // visible on every edition again — only the LIVE staff zone stays
  // enterprise-only (see AppSidebar), because a one-person office does not need
  // a standing roster widget.
};

/**
 * The single Zone D entry — first item of the 設定 group. Visible from `manager`
 * up; each sub-item re-gates itself inside the ManageShell. `employee` never
 * sees the 管理 entry.
 */
export const manageEntry: NavItem = {
  to: '/manage',
  icon: Building2,
  label: 'nav.manage',
  desc: 'nav.manage.desc',
  minRole: 'manager',
};

export const selfCreateEntry: NavItem = {
  to: '/me/self-create', icon: Bot, label: 'memberSelfCreate.title', desc: 'memberSelfCreate.description',
  enterprise: true, ownScope: true, requiresData: 'selfCreate', newIn: '1.87.0',
};

export const navGroups: NavGroup[] = [
  {
    // 工作 — the work itself.
    label: 'navGroup.work',
    items: [
      // 例行工作 leads the 工作 group (2026-08-04 WP14 client annotation): the
      // agreed priority order across BOTH editions is 新對話 → 例行工作 → 技能庫
      // → 記憶 → AI 員工 → 世界, and 任務看板 is explicitly demoted (folded into
      // 進階 on Personal; last row of this group on Enterprise, where no 進階
      // group exists). Nothing was removed — the board keeps its route, the Home
      // task-summary cards, the mobile action, and ⌘K. The shared visibility
      // policy now hides task destinations while preserving their definitions.
      // Department managers with schedules grants can also open routines.
      { to: '/routines', icon: CalendarClock, label: 'nav.routines', desc: 'nav.routines.desc', minRole: 'admin', orGrant: 'schedules' },
      // U4 co-edited plans — shared step lists between the user and an AI employee.
      { to: '/plans', icon: ListChecks, label: 'nav.plans', desc: 'nav.plans.desc', ownScope: true },
      // Goal-loop console (2026-08-14) — assign autonomous goals and intervene
      // at the human nodes (kickoff approvals, needs_human escalations).
      { to: '/goals', icon: Crosshair, label: 'nav.goals', desc: 'nav.goals.desc', ownScope: true, newIn: '1.58.0' },
      { to: '/my-tasks', icon: ListChecks, label: 'nav.myTasks', desc: 'nav.myTasks.desc', ownScope: true, newIn: '1.87.0' },
      // 持續任務 (P5, 2026-10-08) — standing responsibilities: an employee
      // keeps an eye on something on a schedule, within caps. Own scope: the
      // RPCs check the viewer's binding to each owner employee.
      { to: '/responsibilities', icon: CalendarSync, label: 'nav.responsibilities', desc: 'nav.responsibilities.desc', ownScope: true },
      // G12 run inspector — per-run transcripts (session turns + tool receipts).
      { to: '/runs', icon: ScrollText, label: 'nav.runs', desc: 'nav.runs.desc', ownScope: true },
      // G15 Live Canvas — agent-pushed HTML workspace, sandbox-rendered.
      { to: '/canvas', icon: Presentation, label: 'nav.canvas', desc: 'nav.canvas.desc', ownScope: true },
      // WP1.4 file panel — attachments an AI staff member received/produced.
      { to: '/files', icon: FolderOpen, label: 'nav.files', desc: 'nav.files.desc', ownScope: true },
      { to: '/meeting-transcripts', icon: FileText, label: 'nav.meetingTranscripts', desc: 'nav.meetingTranscripts.desc', ownScope: true, newIn: '1.79.3' },
      // 信箱 (Agent Mail, P2-d, 2026-08-15) — the non-real-time channel: mail
      // arrives here, and every outgoing reply waits for a human 確認. Sits
      // next to 檔案 because both are "material an AI employee received or
      // produced". Manager-gated to match `mail.*`, which is on the same tier
      // as the approval centre (real correspondence + a real-world send).
      { to: '/mail', icon: Mail, label: 'nav.mail', desc: 'nav.mail.desc', minRole: 'manager', newIn: '1.60.0' },
      // — oversight rows: read weekly, not daily (WP-NAV frequency order).
      // G11 Work Timeline — company-level Gantt of every AI staff member's runs.
      { to: '/timeline', icon: ChartGantt, label: 'nav.timeline', desc: 'nav.timeline.desc', minRole: 'manager' },
      { to: '/reports', icon: BarChart3, label: 'nav.reports', desc: 'nav.reports.desc', minRole: 'manager' },
      { to: '/employee-health', icon: Activity, label: 'nav.employeeHealth', desc: 'nav.employeeHealth.desc', minRole: 'manager', newIn: '1.80.0' },
      // LLM→LWM loop view (2026-08-14) — predict→act→observe→score per task,
      // with the query-time skill verdict. RPCs are manager-gated.
      { to: '/foresight', icon: RadarIcon, label: 'nav.foresight', desc: 'nav.foresight.desc', minRole: 'manager', newIn: '1.58.0' },
      // — occasional rows: 低頻, and the only place in the 一般層 where a
      // machine-shaped word (OS) still shows. WP-NAV (2026-08-12) sank them
      // below the oversight pair and put 分支決戰 first of the two: it is
      // 低頻・高重要 (an irreversible pick between branches, matrix §4) while
      // OS is a 低頻 fleet report. Neither leaves the group — Enterprise has no
      // 進階 group to fold them into, so "tail of 工作" IS the demotion.
      // Progressive disclosure: hidden until the first fork ever runs — a
      // dormant RFC-26 surface shouldn't occupy nav space with a dead page.
      { to: '/forks', icon: GitFork, label: 'nav.forks', desc: 'nav.forks.desc', minRole: 'manager', requiresData: 'forks' },
      // P4-3 — OS-native fleet report + settings (filesystem watch / frontmost
      // polling / footprint / proactive gate). All os.* RPCs are admin-gated
      // server-side (require_admin!); minRole mirrors that here.
      { to: '/os', icon: MonitorCog, label: 'nav.os', desc: 'nav.os.desc', minRole: 'admin' },
      // 職務組合（agent preset P1 dashboard card, WP-7I 2026-08-16）— read-only
      // fleet view of available presets + each AI staff member's binding and
      // overridden fields (design: `DESIGN-agent-presets-2026-08.md` §9 P1
      // item ⑦). Admin-gated like its `/os` neighbour: preset content
      // includes capability/security-relevant fields. Switching UI is P2,
      // not this wave — see the page's own doc comment.
      { to: '/presets', icon: Layers, label: 'nav.presets', desc: 'nav.presets.desc', minRole: 'admin', newIn: '1.61.0' },
      // 裝置（WP-C，appliance device management, 2026-08）— CPU/RAM/磁碟/溫度/
      // 網路快照、系統更新、備份、危險區（原廠重設／重新啟動／關機）。Admin-gated
      // like its `/os`/`/presets` neighbours, PLUS a progressive-disclosure probe:
      // the row only appears once `device.status` confirms this gateway IS the
      // appliance image (`requiresData: 'appliance'`, see `useIsAppliance`) —
      // every other install (the overwhelming majority) never sees a page that
      // would just show a `not_appliance` refusal. N-3 (2026-08,
      // `DESIGN-agent-os-native-apps-2026-08.md` §5): the page itself relocated
      // to `/app/system/device` — the 系統設定 app now owns it — so `to` points
      // there; the bare `/device` alias still works via a redirect (App.tsx).
      { to: '/app/system/device', icon: HardDrive, label: 'nav.device', desc: 'nav.device.desc', minRole: 'admin', requiresData: 'appliance', newIn: '1.62.0' },
      // 任務看板 — demoted to the tail of the group (2026-08-04 WP14). Enterprise
      // has no 進階 group to fold it into, so "least prominent slot" is the
      // closest equivalent to the Personal treatment.
      { to: '/tasks', icon: KanbanSquare, label: 'nav.tasks', desc: 'nav.tasks.desc', ownScope: true },
    ],
  },
  {
    // 公司 — staff, team, world, memory (incl. the knowledge base), skills,
    // widgets, growth.
    label: 'navGroup.company',
    items: [
      // Ordered 技能庫 → 記憶 → AI 員工 → 世界 to match the Personal primary rail
      // (2026-08-04 WP14): the two editions must not present the same six
      // surfaces in two different orders.
      { to: '/skills', icon: Puzzle, label: 'nav.skills', desc: 'nav.skills.desc' },
      { to: '/memory', icon: Brain, label: 'nav.memory', desc: 'nav.memory.desc', ownScope: true },
      // 文件知識庫 (document knowledge base, 1.76.0) — shared collections of
      // uploaded documents that AI employees answer from. Right after 記憶,
      // its closest neighbour. No `minRole`: every collection is filtered by
      // its own grants server-side, so a person with nothing shared simply
      // sees an empty list. The old `/knowledge` route still lands on the
      // wiki tab of 記憶 (App.tsx) — this page lives at `/knowledge-base`.
      { to: '/knowledge-base', icon: Library, label: 'nav.knowledgeBase', desc: 'nav.knowledgeBase.desc', newIn: '1.76.0' },
      staffEntry,
      { to: '/templates', icon: Library, label: 'nav.templates', desc: 'nav.templates.desc', minRole: 'admin', newIn: '1.80.0' },
      { to: '/world', icon: Globe2, label: 'nav.world', desc: 'nav.world.desc', ownScope: true },
      // 成長 lifted above the occasional rows (WP-NAV, 2026-08-12): the matrix
      // (10-ia-scatter-audit.md §4) grades it 高頻・低重要 — people open it
      // often even though nothing depends on it — so it belongs with the daily
      // surfaces rather than buried under three 低頻 rows. It stays BELOW the
      // client-annotated four (技能庫 → 記憶 → AI 員工 → 世界), which nothing
      // may push down.
      { to: '/growth', icon: Trophy, label: 'nav.growth', desc: 'nav.growth.desc', ownScope: true },
      // — 低頻 tail of 公司, in importance order.
      // Enterprise discloses the combined chart with two people or three AI;
      // Personal keeps its existing AI-only chart and three-AI threshold.
      { to: '/org', icon: Users2, label: 'nav.team', desc: 'nav.team.desc', minRole: 'manager', requiresData: 'org', newIn: '1.87.0' },
      // AI 團隊（原「專家包」，P2-a-nav 2026-08-15）— install/manage bundled AI
      // teams. Previously `minRole: 'admin'` kept 22 ready-made industry
      // teams invisible to every non-admin viewer (design doc walkthrough 5,
      // `DESIGN-dashboard-ux-workbuddy-2026-08.md` §1 走查5) — dropped so it
      // sits in the 一般層 like its 公司-group peers (`/skills`, `/memory`,
      // `/widgets`, …). The install action's own permission gate
      // (`experts.install_builtin` etc.) is untouched: seeing the card is not
      // the same as being allowed to install it.
      { to: '/experts', icon: Package, label: 'nav.experts', desc: 'nav.experts.desc' },
      // 靈感畫廊 (P2-b, curated MVP, 2026-08-15) — "做過的好案例" showcase, one
      // click into a prefilled 交辦 panel. Sits right after 「AI 團隊」: the two
      // are a pair (install a team → see what it can do), and both are the
      // 低頻 tail of this group.
      { to: '/gallery', icon: Images, label: 'nav.gallery', desc: 'nav.gallery.desc', minRole: 'admin', newIn: '1.60.0' },
      // Widget 工坊 — custom dashboard cards (AI-built / HTML / shared).
      { to: '/widgets', icon: LayoutGrid, label: 'nav.widgets', desc: 'nav.widgets.desc' },
      // 桌寵工作室 — photo → interactive desktop pet. Desktop app only
      // (2026-07-29): hidden in a plain browser instead of showing a stub page.
      { to: '/pet-studio', icon: PawPrint, label: 'nav.petStudio', desc: 'nav.petStudio.desc', desktopOnly: true },
    ],
  },
  {
    // 設定 — management shell entry + brand/about page.
    label: 'navGroup.settings',
    items: [
      { to: '/me/account', icon: KeyRound, label: 'nav.account', desc: 'nav.account.desc', ownScope: true, newIn: '1.78.0' },
      // RM-064: own read-only status credentials. Both editions (the Personal
      // owner connects their own Odoo card too); the admin switch gates use.
      { to: '/me/external-access', icon: Share2, label: 'nav.externalAccess', desc: 'nav.externalAccess.desc', ownScope: true, newIn: '1.81.0' },
      // 我的記憶 (RM-039, 1.81.0) — what AI employees remember about the viewer,
      // with delete. Lives in the 設定 group, which Personal also renders
      // (`navGroupsForEdition` → `navGroups[2]`), so both editions get it from
      // this one declaration; the employee sidebar reaches it via the account menu.
      { to: '/me/memory', icon: Brain, label: 'nav.myMemory', desc: 'nav.myMemory.desc', ownScope: true, newIn: '1.81.0' },
      { to: '/my/history-views', icon: Eye, label: 'nav.myHistoryViews', desc: 'nav.myHistoryViews.desc', ownScope: true, enterprise: true, newIn: '1.76.0' },
      manageEntry,
      { to: '/app/system/migration', icon: Shield, label: 'migrationConfirm.title', desc: 'migrationConfirm.description', minRole: 'admin', newIn: '1.80.0' },
      // 受保護模式 (v1.81 F5) — protected employees, connector accounts, the
      // Google tenant source and their records. Enterprise only (protected
      // mode does not exist on Personal, whose 設定 group is this same list),
      // and only once `system.status` reports protected-mode readiness.
      { to: '/app/system/protected', icon: ShieldCheck, label: 'protectedMode.title', desc: 'protectedMode.navDesc', minRole: 'admin', enterprise: true, requiresData: 'protected', newIn: '1.81.0' },
      { to: '/app/system/settings/company', icon: Building2, label: 'companyInfo.title', desc: 'companyInfo.description', minRole: 'admin', newIn: '1.80.0' },
      { to: '/app/system/settings/advanced', icon: Settings, label: 'advancedSettings.title', desc: 'advancedSettings.description', minRole: 'admin', newIn: '1.80.0' },
      // 關於 — brand info + fixed upstream-vendor block. Open to every user.
      { to: '/about', icon: Info, label: 'nav.about', desc: 'nav.about.desc' },
    ],
  },
  {
    // 組織 (1.76.0) — the human side of the company: who reports to whom.
    // 我的團隊 lists the people below the viewer and the AI employees the
    // viewer can call or hand work to through them (`users.my_team`).
    // Enterprise-only and manager+, both mirrored server-side (the `users`
    // family gate and `require_manager!`); the Personal edition never sees
    // this group (`navGroupsForEdition` leaves it out, and the item carries
    // `enterprise: true` for every other consumer).
    label: 'navGroup.org',
    items: [
      { to: '/me/connections', icon: Plug, label: 'myConnections.title', desc: 'myConnections.navDesc', enterprise: true, newIn: '1.76.0' },
      { to: '/team', icon: UsersRound, label: 'nav.myTeam', desc: 'nav.myTeam.desc', minRole: 'manager', enterprise: true, newIn: '1.76.0' },
      { to: '/team/conversations', icon: MessagesSquare, label: 'nav.teamHistory', desc: 'nav.teamHistory.desc', minRole: 'manager', enterprise: true, newIn: '1.76.0' },
    ],
  },
  { label: 'navGroup.my', items: [selfCreateEntry] },
];

// ── Personal edition IA (2026-07-29 client feedback) ────────────────────────
//
// Personal gets a deliberately minimal sidebar: the daily row plus a handful
// of primary surfaces, with every power-user page folded into a collapsed
// 「進階」 group at the bottom (below 設定, which also starts collapsed).
// Hidden entirely on Personal: AI 員工 LIVE staff zone (see
// `personalHidden` gates above / in `manageNav`). 授權 is shown on every
// edition since 2026-10-21 — it is the upgrade path itself. 公司 org chart is no longer
// unconditionally hidden (D6) — it lives in 進階 and progressively discloses
// itself once the roster is ≥3 (`requiresData: 'org'`). 桌寵工作室 is
// desktop-app-only everywhere (`desktopOnly`). Enterprise keeps the original
// three-group layout untouched.
//
// Items are looked up by route so both layouts share the same NavItem objects
// (labels, icons, and role gates can never drift between editions).

const itemByPath = new Map<string, NavItem>(
  [...dailyItems, staffEntry, ...navGroups.flatMap((g) => g.items)].map((i) => [i.to, i]),
);

function pickItems(paths: string[]): NavItem[] {
  return paths.flatMap((p) => {
    const item = itemByPath.get(p);
    if (!item && import.meta.env.DEV) {
      throw new Error(`personal nav references unknown route: ${p}`);
    }
    return item ? [item] : [];
  });
}

/** Employee navigation is presentation only; route and RPC gates stay unchanged. */
export function isEmployeeSidebar(role: UserRole | undefined, isPersonal: boolean): boolean {
  return role === 'employee' && !isPersonal;
}

export const EMPLOYEE_NEW_IN = ['1.80.0', '1.87.0'];

/** Employee destinations; only newly available pages carry the release badge. */
export function employeeNavItems(employeeTasks = false, taskEntries = false, selfCreateAvailable = false): NavItem[] {
  const items = [
    ...pickItems(['/']),
    inboxEntry,
    ...pickItems(['/my-tasks']),
    selfCreateEntry,
    { to: '/routines', icon: CalendarClock, label: 'nav.automations', desc: 'nav.automations.desc', ownScope: true, newIn: '1.80.0' },
    ...pickItems(['/skills', '/memory', '/world']),
    // RM-215 keeps the current org release badge in the employee sidebar too.
    { to: '/org', icon: Users2, label: 'nav.team', desc: 'nav.team.desc', ownScope: true, enterprise: true, newIn: '1.87.0' },
    ...((employeeTasks || taskEntries) ? pickItems(['/tasks', '/goals', '/responsibilities', '/foresight']) : []),
  ];
  return filterVisible(items, 'employee', false, { taskEntries, selfCreateAvailable }).map((item) => {
    if (item.newIn && EMPLOYEE_NEW_IN.includes(item.newIn)) return item;
    const { newIn: _newIn, ...existingPage } = item;
    return existingPage;
  });
}

/**
 * Personal 主區 — rendered flat right after the daily row (no group label).
 *
 * 2026-07-30: the knowledge base merged into 記憶, so `/memory` takes the slot
 * `/knowledge` used to hold here (and leaves 進階).
 */
export const personalPrimaryItems: NavItem[] = pickItems([
  // 2026-08-04 WP14 client annotation fixes this order outright:
  //   1 新對話 · 2 例行工作 · 3 技能庫 · 4 記憶 · 5 AI 員工 · 6 世界
  // 新對話 lives in `dailyItems` (rendered above this row), so rows 2-6 are
  // exactly what follows. 桌寵工作室 stays at the tail — it is desktop-only and
  // was not part of the annotated list.
  '/routines',
  // 2026-08-14 user directive: the two new loop consoles live on the primary
  // rail, not folded into 進階 — assigning/monitoring goals is daily work.
  '/goals',
  '/my-tasks',
  '/responsibilities',
  '/foresight',
  '/skills',
  '/memory',
  // 文件知識庫 (1.76.0) — same slot as the Enterprise 公司 group: right after
  // 記憶. Registered here too because the Personal rail is its own list.
  '/knowledge-base',
  // AI 員工 back on the primary rail for Personal too (2026-08-04, D11).
  '/agents',
  '/world',
  // AI 團隊（原「專家包」，P2-a-nav 2026-08-15）— promoted out of 進階 (see
  // `personalAdvancedGroup` below, where the same route is now REMOVED —
  // leaving it in both places would render the row twice). 22 ready-made
  // industry teams were previously undiscoverable on Personal: admin-gated
  // AND buried at the bottom of a collapsed group (design doc walkthrough 5).
  '/templates',
  '/experts',
  // 靈感畫廊 (P2-b, curated MVP, 2026-08-15) — right after 「AI 團隊」 on Personal
  // too, same pairing rationale as the Enterprise 公司 group above.
  '/gallery',
  '/pet-studio',
]);

/**
 * Personal 進階 — collapsed-by-default group at the very bottom, and the
 * Personal edition's half of the 進階層.
 *
 * Order (WP-NAV, 2026-08-12) mirrors the Enterprise 工作 → 公司 reading order
 * exactly, so the same surfaces never appear in two different sequences across
 * editions: the work cluster first (任務看板 leading it per WP14), then the
 * company cluster (成長 → 組織架構 → Widget 工坊). Within the work
 * cluster the same frequency slope applies — daily surfaces, oversight pair,
 * then the two occasional rows (分支決戰 → OS).
 *
 * AI 團隊（原「專家包」）left this group for `personalPrimaryItems`
 * (P2-a-nav, 2026-08-15) — 22 ready-made industry teams should not sit
 * behind a collapsed 進階 section.
 */
export const personalAdvancedGroup: NavGroup = {
  label: 'navGroup.advanced',
  items: pickItems([
    // 任務看板 folded in here on 2026-08-04 (WP14): still one click away, no
    // longer competing with the six surfaces people actually open daily.
    '/tasks',
    '/plans',
    '/runs',
    '/canvas',
    '/files',
    '/meeting-transcripts',
    // 信箱 (Agent Mail, P2-d) — same slot as the Enterprise 工作 group (right
    // after 檔案). It follows the `/timeline` + `/reports` precedent rather
    // than the primary rail: manager-gated surfaces live in 進階 on Personal,
    // and the 2026-08-04 client-annotated primary order (例行工作 → 技能庫 →
    // 記憶 → AI 員工 → 世界) is fixed and must not be reshuffled.
    '/mail',
    '/timeline',
    '/reports',
    '/employee-health',
    '/forks',
    '/os',
    // 職務組合（WP-7I 2026-08-16）— same slot as its Enterprise `/os` neighbour.
    '/presets',
    // 裝置（WP-C 2026-08）— same slot as its Enterprise `/presets` neighbour;
    // `requiresData: 'appliance'` keeps it invisible on every non-appliance
    // Personal install too (the common case). N-3: `to` moved to
    // `/app/system/device` (see the Enterprise entry's own comment) — this
    // lookup key has to match it, `pickItems` resolves by `to`, not by icon.
    '/app/system/device',
    // Company cluster. 成長 leads it (高頻・低重要, matrix §4) — same slot it
    // holds in the Enterprise 公司 group. D6: the org chart is folded here
    // rather than on the primary rail; it is a progressive-disclosure surface
    // (`requiresData: 'org'`), not a daily one.
    // `/experts` (AI 團隊) moved OUT of this group to `personalPrimaryItems`
    // (P2-a-nav 2026-08-15) — do not add it back here, it would render twice.
    '/growth',
    '/org',
    '/widgets',
  ]),
};

/**
 * The collapsible group list for the current edition — used by the sidebar
 * and the command palette so both agree on grouping. Personal: 設定 then 進階
 * (primary items live in the flat row via `primaryItemsForEdition`).
 */
export function navGroupsForEdition(isPersonal: boolean): NavGroup[] {
  return isPersonal ? [navGroups[2], personalAdvancedGroup] : navGroups;
}

/** The flat, label-less top rows for the current edition. */
export function primaryItemsForEdition(isPersonal: boolean): NavItem[] {
  return isPersonal ? [...dailyItems, ...personalPrimaryItems] : dailyItems;
}

/** Visible i18n id for a nav row. Personal edition may use a shorter label. */
export function navItemLabel(item: Pick<NavItem, 'label' | 'personalLabel'>, isPersonal: boolean): string {
  return isPersonal && item.personalLabel ? item.personalLabel : item.label;
}

/**
 * Zone D subnav tree, rendered by ManageShell (§6.1). Collapses the former
 * 17-item navigation wall into one shell with a left subnav. Each entry keeps
 * its own role/enterprise gate — the shell hides items the viewer can't see.
 */
export const manageNav: NavItem[] = [
  { to: '/manage/channels', icon: Radio, label: 'manage.channels', desc: 'manage.channels.desc', minRole: 'admin' },
  { to: '/manage/tools', icon: Plug, label: 'manage.tools', personalLabel: 'companyTools.personalTitle', desc: 'manage.tools.desc', minRole: 'admin', newIn: '1.88.0' },
  // 帳戶與登入 — lifted out of the billing page's second tab (2026-08-04, D16 /
  // D18). One-click CLI sign-in was the single most-asked-for thing nobody
  // could find; it now has its own top-level management entry. N-3 (2026-08,
  // `DESIGN-agent-os-native-apps-2026-08.md` §5): the page relocated out of
  // `/manage/*` entirely, into the 系統設定 app — `to` follows it there. This
  // row still renders inside ManageShell's own rail (it stays listed here so
  // the row's position/grouping in that rail is unchanged, per §3 C8's "視覺
  // 結構不變" — only its destination moved), and clicking it now navigates the
  // viewer out of `/manage/*` to the new canonical page.
  { to: '/app/system/accounts', icon: LogIn, label: 'manage.accounts', desc: 'manage.accounts.desc', minRole: 'admin' },
  // 系統更新 — lifted out of the settings page's tab rail (2026-08-04, D18).
  // N-3: relocated to the 系統設定 app, same rationale as 帳戶與登入 above.
  { to: '/app/system/updates', icon: Download, label: 'manage.updates', desc: 'manage.updates.desc', minRole: 'admin' },
  { to: '/setup', icon: ListChecks, label: 'setup.title', desc: 'setup.description', minRole: 'admin', enterprise: true, newIn: '1.79.0' },
  // 進階設定 — everything else, folded one level down. Nothing was removed;
  // `manageAdvancedNav` below is the full former list minus the four surfaces
  // promoted above.
  { to: '/manage/advanced', icon: Settings, label: 'manage.advanced', desc: 'manage.advanced.desc', minRole: 'manager' },
];

/**
 * The management surfaces folded under 進階設定 (2026-08-04, D18). These keep
 * their original routes — bookmarks, ⌘K and deep links are unaffected — they
 * simply no longer occupy a top-level rail slot. The `ManageShell` reveals them
 * as a sub-list whenever the viewer is inside this subtree.
 *
 * This list IS the 進階層 (see the layering note at the top of this file), so
 * WP-NAV (2026-08-12) sorted it 低頻・高重要 → 低頻・低重要 per
 * `12-ia-redesign-blueprint.md` §2 and the matrix in `10-ia-scatter-audit.md`
 * §4, in four runs:
 *
 *   1. 錢 — 帳務 → 授權 → 經銷. Order invariant (2026-08-04 WP14 client
 *      annotation): "這個要花多少錢" may never sit below an operational row,
 *      and 設定 stays LAST. 經銷 is 低頻・低重要 on the matrix but the client
 *      pinned it to the money run; the annotation wins.
 *   2. 存取與安全 — 安全 → 治理 → 成員 → 部門. All 低頻・高重要: one switch
 *      here changes who may do what, so they lead the operational rows.
 *   3. 維運 — 日誌 → 可靠性 → 模型用量 → 資料搬家, the blueprint's own
 *      低頻・低重要 sequence. 可靠性 and 模型用量 stay ADJACENT on purpose:
 *      the fallback rate is observed on one page and caused by a threshold
 *      edited on the other (10-ia-scatter-audit.md §2-14), so splitting them
 *      is what made that pair hard to use.
 *   4. 設定 — the catch-all, dead last.
 *
 * 帳戶與登入 (`/manage/accounts`) is NOT in this list even though it is
 * 低頻・高重要: D16/D18 promoted it to the five-row rail above. Nothing to
 * re-sort — it is already ahead of everything here.
 *
 * 可靠性 carries `personalHidden` — an SRE-style fleet report that a one-person
 * office never opens, and which made the advanced list read as a wall of
 * jargon. The route stays URL-reachable and every other edition keeps it.
 *
 * 安全 / 日誌 dropped their `personalHidden` gate (D9,
 * 09-edition-split-features.md §4): a single operator still needs an
 * emergency brake and a way to see what happened, so both are visible here —
 * same "folded under 進階設定" treatment as everything else in this list, not
 * hidden. `SecurityPage` itself splits its content by edition (kill switch +
 * audit log stay, in a page-internal collapsed section; the RBAC / credential
 * proxy / mount guard cards — organisation-scale views with no single-owner
 * counterpart — stay hidden there).
 */
export const manageAdvancedNav: NavItem[] = [
  // ── 1. 錢（客戶排序鐵律：帳務 → 授權 → 經銷，其餘一律排在後面）
  { to: '/manage/billing', icon: CreditCard, label: 'manage.billing', desc: 'manage.billing.desc', minRole: 'manager' },
  // 授權 is visible on every edition (2026-10-21). It was hidden on Personal
  // (2026-07-29 client feedback), which made upgrading impossible: the edition
  // is derived from the license tier, so a Personal user had to activate an
  // Enterprise key on a page the Personal sidebar never offered. N-3 (2026-08,
  // `DESIGN-agent-os-native-apps-2026-08.md` §5): relocated out of
  // `/manage/*` into the 系統設定 app; `/manage/license` now redirects here.
  { to: '/app/system/license', icon: KeyRound, label: 'manage.license', desc: 'manage.license.desc', minRole: 'manager' },
  // 經銷商管理 signs real, machine-fingerprint-bound OEM licences — an
  // Enterprise-only capability that a Personal instance has no counterpart for.
  // It was the one such surface missing its gate (10-ia-scatter-audit D8), so a
  // Personal instance could see the licence-issuing console. Bug fix, not a
  // policy change.
  { to: '/manage/distributors', icon: Store, label: 'manage.distributors', desc: 'manage.distributors.desc', minRole: 'admin', enterprise: true },
  // ── 2. 存取與安全（低頻・高重要：改一格就改變「誰可以做什麼」）
  // D9: no longer `personalHidden` — `SecurityPage` itself hides the
  // organisation-scale content on Personal (see the block comment above).
  // N-3: relocated out of `/manage/*` into the 系統設定 app.
  { to: '/app/system/security', icon: Shield, label: 'manage.security', desc: 'manage.security.desc', minRole: 'admin' },
  // 安全審計（secaudit dashboard, DESIGN-code-security-audit-2026-08 §3.1）—
  // reviews reports written by `duduclaw secaudit --save`. Sits right after
  // 安全: same 存取與安全 cluster, but manager+ (not admin-only) — reviewing
  // a finding is closer to `analytics.*`'s bar than the credential-rotation
  // surfaces above it.
  { to: '/manage/secaudit', icon: ShieldCheck, label: 'manage.secaudit', desc: 'manage.secaudit.desc', minRole: 'manager', newIn: '1.62.0' },
  // Causal Curation / Decision Lab / CCR Dashboard (2026-09) — three
  // admin-only evidence/audit surfaces that previously had NO sidebar entry
  // at all, only a card on `/app/system`'s own launcher page (code review
  // finding: a page with no nav-model row cannot carry a `newIn` badge
  // anywhere). Grouped with 安全／安全審計 above: all three are read-mostly
  // inspection tools over evidence the system already collected, not
  // day-to-day operational surfaces.
  { to: '/app/system/causal', icon: GitBranch, label: 'causalCuration.title', desc: 'causalCuration.desc', minRole: 'admin', newIn: '1.66.0' },
  // `requiresFeature: 'decision'` (2026-09-29 audit X1): `config.toml
  // [decision] enabled = false` already 404s the whole `/api/decision/*`
  // surface, so this row disappears with it instead of pointing at a page that
  // could only fail. Fail-open — an older gateway that reports no
  // `decision_enabled` keeps the row (see `nav-visibility.ts`).
  { to: '/app/system/decision-lab', icon: FlaskConical, label: 'decisionLab.title', desc: 'decisionLab.cardDescription', minRole: 'admin', newIn: '1.66.0', requiresFeature: 'decision' },
  { to: '/app/system/ccr', icon: Database, label: 'ccrDashboard.title', desc: 'ccrDashboard.cardDescription', minRole: 'admin', newIn: '1.66.0' },
  // G2 (2026-09 feature audit): was `/manage/governance` (Governance +
  // Wiki trust tabs). The Governance Layer had no enforcer — the crate
  // behind it was removed in b0639b96 — so the row now points straight at
  // the tab that was real. `/manage/governance` redirects here.
  { to: '/manage/wiki-trust', icon: Shield, label: 'wikiTrust.title', desc: 'wikiTrust.navDesc', minRole: 'admin', enterprise: true },
  { to: '/manage/users', icon: Users, label: 'manage.users', desc: 'manage.users.desc', minRole: 'admin', enterprise: true },
  // Departments are an org grouping — an Enterprise concept. Personal is a
  // single-owner form factor with no departments, so this page (and the
  // department dropdowns that draw from it — agent-create dialog, skill-install
  // scope) are hidden in the Personal edition.
  { to: '/manage/departments', icon: Network, label: 'manage.departments', desc: 'manage.departments.desc', minRole: 'admin', enterprise: true },
  { to: '/manage/model-tiers', icon: Cpu, label: 'manage.modelTiers', desc: 'manage.modelTiers.desc', minRole: 'admin', enterprise: true, newIn: '1.88.0' },
  // ── 3. 維運（低頻・低重要：日誌 → 可靠性 → 模型用量 → 資料搬家）
  // D9: no longer `personalHidden` — a single operator needs to see what
  // happened too; it stays folded under 進階設定 same as every other row here.
  { to: '/manage/logs', icon: FileText, label: 'manage.logs', desc: 'manage.logs.desc', minRole: 'admin' },
  { to: '/manage/reliability', icon: Activity, label: 'manage.reliability', desc: 'manage.reliability.desc', minRole: 'admin', personalHidden: true },
  { to: '/manage/inference', icon: Cpu, label: 'manage.inference', desc: 'manage.inference.desc', minRole: 'admin' },
  // 本地模型市集 — intent + hardware-fit HF picker with one-click install
  // (design: DESIGN-local-model-marketplace-2026-08-13).
  { to: '/manage/local-models', icon: HardDriveDownload, label: 'manage.localModels', desc: 'manage.localModels.desc', minRole: 'admin' },
  // 微調與後訓練 (WP-E, TODO-ai-runtimes-2026-09 decision 4C) — sits right
  // after 本地模型 because that is where its output lands: a finished LoRA or
  // GGUF is imported into the same models directory the row above lists.
  // Admin-only: building a dataset reads every stored conversation, task
  // result and approval decision on this machine.
  { to: '/manage/finetune', icon: FlaskConical, label: 'manage.finetune', desc: 'manage.finetune.desc', minRole: 'admin' },
  // 資料搬家 is a one-shot wizard — the least-often-opened row that still is
  // not the catch-all settings page.
  { to: '/manage/migrate', icon: Import, label: 'manage.migrate', desc: 'manage.migrate.desc', minRole: 'manager' },
  // ── 4. 設定 last（2026-08-04 鐵律）
  // N-3: relocated out of `/manage/*` into the 系統設定 app (path renamed
  // `system` → `settings` at the new location to avoid colliding with the
  // app's own id — same page, same tabs incl. `?tab=delegation`).
  { to: '/app/system/settings', icon: Settings, label: 'manage.system', desc: 'manage.system.desc', minRole: 'admin' },
];

/** Every management destination — the five rail entries plus what 進階設定 holds. */
export const allManageNav: NavItem[] = [...manageNav, ...manageAdvancedNav];

/**
 * Resolve the breadcrumb trail for a pathname (dashboard-redesign §8, paperclip
 * P6). Returns i18n message ids + optional link targets; the header translates
 * them. The ManageShell subtree gets a two-level trail (管理 / X); every other
 * page gets its single nav label. Daily / staff / manage items are folded back
 * in here since they live outside `navGroups`.
 */
export function crumbsFor(pathname: string, isPersonal = false): Array<{ labelId: string; to?: string }> {
  if (pathname === '/setup') return [{ labelId: manageEntry.label, to: '/manage' }, { labelId: 'setup.title' }];
  if (pathname.startsWith('/manage')) {
    const item = allManageNav.find((i) => pathname.startsWith(i.to));
    const advanced = manageAdvancedNav.some((i) => i.to === item?.to);
    return [
      { labelId: manageEntry.label, to: '/manage' },
      // Folded surfaces read as 管理 / 進階設定 / X so the trail matches the rail.
      ...(advanced ? [{ labelId: 'manage.advanced', to: '/manage/advanced' }] : []),
      ...(item ? [{ labelId: navItemLabel(item, isPersonal) }] : []),
    ];
  }
  // N-3 (§5 WP N-3): the six 系統設定 pages left `/manage/*` for `/app/system/
  // *` — five of them are still NavItem entries in `allManageNav` (their `to`
  // just points here now), `device` lives in `navGroups` instead (it was
  // never a 管理 row). Check both so every migrated page still gets a trail
  // instead of silently falling through to the empty-array default below.
  if (pathname === '/app/system' || pathname.startsWith('/app/system/')) {
    const item = [...allManageNav, ...navGroups.flatMap((g) => g.items)]
      .filter((entry) => pathname === entry.to || pathname.startsWith(`${entry.to}/`))
      .sort((a, b) => b.to.length - a.to.length)[0];
    return [
      { labelId: 'app.system.name', to: '/app/system' },
      ...(item ? [{ labelId: isPersonal && item.personalLabel ? item.personalLabel : item.crumb ?? item.label }] : []),
    ];
  }
  // Legacy top-level aliases that still render a 管理 page in place (`/users`,
  // `/billing`, `/logs`, … — see App.tsx) get that page's trail, so the tab
  // title is not just the product name.
  const managed = `/manage${pathname}`;
  if (allManageNav.some((i) => i.to === managed)) {
    return crumbsFor(managed, isPersonal);
  }
  const flat: NavItem[] = [...dailyItems, inboxEntry, conversationsEntry, staffEntry];
  for (const item of flat) {
    if (item.to === pathname || (item.to !== '/' && pathname.startsWith(item.to))) {
      return [{ labelId: isPersonal && item.personalLabel ? item.personalLabel : item.crumb ?? item.label }];
    }
  }
  for (const group of navGroups) {
    const item = group.items
      .filter((i) => i.to === pathname || (i.to !== '/' && pathname.startsWith(`${i.to}/`)))
      .sort((a, b) => b.to.length - a.to.length)[0];
    if (item) return [{ labelId: isPersonal && item.personalLabel ? item.personalLabel : item.crumb ?? item.label }];
  }
  return [];
}

/**
 * Mobile quick-access routes. MobileBottomNav injects the new-chat action;
 * task entry hiding replaces the board slot with the skills library.
 *
 * 2026-08-04 (D17): 收件匣 gave up its slot to 對話紀錄. Its count now shows as a
 * bell in the mobile top bar (`MainLayout`), which only appears when something
 * is pending — so no bottom-bar item carries a badge any more.
 */
export const mobileNavItems: NavItem[] = [
  { to: '/', icon: Home, label: 'nav.home', desc: 'nav.home.desc' },
  { to: '/chat', icon: MessageCircle, label: 'nav.chat', desc: 'nav.chat.desc' },
  // 2026-08-04 (D17): 收件匣 left the standing navigation; 對話紀錄 takes the
  // slot so the full conversation list is one tap away on a phone too. The
  // inbox is still reachable from the drawer's notification bell.
  { to: '/conversations', icon: MessagesSquare, label: 'nav.conversations', desc: 'nav.conversations.desc' },
  { to: '/skills', icon: Puzzle, label: 'nav.skills', desc: 'nav.skills.desc' },
];

/** Mobile retains the previous four slots outside the employee enterprise shell. */
export function mobileNavItemsForRole(
  role: UserRole | undefined,
  isPersonal: boolean,
  employeeTasks = false,
  taskEntries = false,
): NavItem[] {
  if (!isEmployeeSidebar(role, isPersonal)) {
    return taskEntries ? mobileNavItems.map((item) => item.to === '/skills'
      ? { to: '/tasks', icon: KanbanSquare, label: 'nav.tasks', desc: 'nav.tasks.desc' }
      : item) : mobileNavItems;
  }
  return [
    ...employeeNavItems(employeeTasks, taskEntries).filter((item) => ['/', '/inbox', '/skills', '/tasks'].includes(item.to)),
    conversationsEntry,
  ];
}

export type { UserRole };
