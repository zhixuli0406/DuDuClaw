import { SkillTrustSection } from '@/components/skills/SkillTrustSection';
import { useCallback, useEffect, useRef, useState } from 'react';
import { useIntl } from 'react-intl';
import { useNavigate } from 'react-router';
import {
  api,
  type ExpertPack,
  type ExpertCatalogEntry,
  type ExpertImportReport,
  type ExpertInstallResult,
  type ExpertReimport,
} from '@/lib/api';
import { useAuthStore } from '@/stores/auth-store';
import { toast } from '@/lib/toast';
import {
  CollectionPageHeader,
  CollectionPageState,
  ErrorState,
  useErrorMessage,
  Card,
  CardContent,
  Button,
  Badge,
  Dialog,
  DialogContent,
  DialogHeader,
  DialogTitle,
  DialogDescription,
  DialogFooter,
  Spinner,
} from '@/components/mds';
import {
  Package,
  Upload,
  Trash2,
  Users,
  Puzzle,
  BookOpen,
  ShieldCheck,
  ArrowRight,
  Download,
  Check,
  Sparkles,
  Building2,
  User,
  Info,
} from 'lucide-react';
import { GenerateExpertDialog } from '@/components/experts/GenerateExpertDialog';
import { AttachUnderSelect } from '@/components/experts/AttachUnderSelect';
import { ImportReportDialog } from '@/components/experts/ImportReportDialog';
import type { ImportFailure } from '@/components/experts/ImportErrorPanel';
import { UploadError, uploadErrorKey } from '@/components/experts/upload-errors';
import { AutonomyNote } from '@/components/AutonomyNote';

/** Upload types the importer accepts: a zip (any supported layout), or a
 *  single-file agent definition (subagent / instructions `.md`, Dify `.yml`). */
const UPLOAD_EXTENSIONS = ['.zip', '.md', '.yml', '.yaml'] as const;

/** WP-ORG — catalog section order (mirrors `duduclaw_core::org::CATALOG_CATEGORIES`). */
const CATEGORY_ORDER = ['health', 'professional', 'retail', 'lifestyle', 'education', 'other'] as const;

/**
 * ExpertsPage — AI team management (admin-only, mirrors the `experts.*`
 * RPCs). Two ways in: upload a custom .zip bundling a ready-made AI team
 * (staffers, skills, and knowledge pages) — `POST /api/experts/upload`
 * stages it server-side, `experts.install` runs the full security-scanned
 * pipeline — or summon a built-in industry team from the catalog below
 * (`experts.catalog` / `experts.install_builtin`, WP P2-a "召喚卡片": each
 * card shows the real roster, which positions stay human, and a few concrete
 * tasks it handles — never fabricated, all sourced from `team.toml`). Packs
 * that ship hooks land with hooks DISABLED pending approval (fail-closed);
 * once decided in the inbox/approval center, the "套用" button applies the
 * decision via `experts.hooks_apply`.
 */
export function ExpertsPage() {
  const intl = useIntl();
  const navigate = useNavigate();
  const t = useCallback((id: string, values?: Record<string, string | number>) => intl.formatMessage({ id }, values), [intl]);
  const errorText = useErrorMessage();
  const [packs, setPacks] = useState<ExpertPack[] | null>(null);
  // Was a bare boolean feeding an error state that showed only the page
  // title — no explanation, no retry (P05 Blocker, phase-4 audit).
  const [loadError, setLoadError] = useState<unknown>(null);
  const [installing, setInstalling] = useState(false);
  const [uploadPct, setUploadPct] = useState<number | null>(null);
  const [removeTarget, setRemoveTarget] = useState<ExpertPack | null>(null);
  const [removing, setRemoving] = useState(false);
  const [applyingHooks, setApplyingHooks] = useState<string | null>(null);
  const [applyingSkills, setApplyingSkills] = useState<string | null>(null);
  // Upload → plan (dry run) → confirm → result, all in one report dialog.
  // `reimport` is the operator's choice when the upload was imported before.
  const [importFlow, setImportFlow] = useState<{
    phase: 'plan' | 'done';
    path: string;
    report: ExpertImportReport | null;
    failure?: ImportFailure | null;
    reimport?: ExpertReimport | null;
  } | null>(null);
  // The gateway refuses every experts.* call for non-admins; the page says
  // so up front instead of failing on the first click.
  const role = useAuthStore((s) => s.user?.role);
  const isAdmin = role === 'admin';
  const [importBusy, setImportBusy] = useState(false);
  const fileInputRef = useRef<HTMLInputElement | null>(null);
  const [catalog, setCatalog] = useState<{
    deployed: boolean;
    present_but_locked: boolean;
    packs: ExpertCatalogEntry[];
  } | null>(null);
  const [installingBuiltin, setInstallingBuiltin] = useState<string | null>(null);
  const [generateOpen, setGenerateOpen] = useState(false);
  // WP-ORG — pending catalog install: pick the org placement, then confirm.
  const [installTarget, setInstallTarget] = useState<ExpertCatalogEntry | null>(null);
  const [attachUnder, setAttachUnder] = useState('');

  const load = useCallback(async () => {
    try {
      const res = await api.experts.list();
      setPacks(res.packs ?? []);
      setLoadError(null);
    } catch (e) {
      setLoadError(e);
    }
    // Catalog is best-effort — a failure never blocks the installed list.
    try {
      const cat = await api.experts.catalog();
      setCatalog({
        deployed: cat.deployed,
        present_but_locked: cat.present_but_locked,
        packs: cat.packs ?? [],
      });
    } catch {
      setCatalog(null);
    }
  }, [intl]);

  useEffect(() => {
    if (isAdmin) load();
  }, [load, isAdmin]);

  const handleInstallBuiltin = async () => {
    if (!installTarget) return;
    const entry = installTarget;
    setInstallingBuiltin(entry.slug);
    try {
      const res = await api.experts.installBuiltin(
        entry.kind === 'expert' ? { slug: entry.slug } : { industry: entry.industry },
        attachUnder || undefined,
      );
      setImportFlow({ phase: 'done', path: '', report: res.report ?? null,
        failure: res.success ? null : failureOf(res) });
      if (res.success) toast.success(t('experts.install.success'));
      setInstallTarget(null);
      await load();
    } catch (e) {
      toast.error(intl.formatMessage({ id: 'experts.install.failed' }, { message: errorText(e) }));
    } finally {
      setInstallingBuiltin(null);
    }
  };

  /** Upload the .zip with progress (XHR — fetch has no upload progress). */
  const uploadZip = (file: File): Promise<string> =>
    new Promise((resolve, reject) => {
      const jwt = useAuthStore.getState().jwt;
      const xhr = new XMLHttpRequest();
      xhr.open('POST', '/api/experts/upload');
      if (jwt) xhr.setRequestHeader('Authorization', `Bearer ${jwt}`);
      xhr.upload.onprogress = (ev) => {
        if (ev.lengthComputable) setUploadPct(Math.round((ev.loaded / ev.total) * 100));
      };
      xhr.onload = () => {
        try {
          const body = JSON.parse(xhr.responseText || '{}');
          if (xhr.status >= 200 && xhr.status < 300 && typeof body.path === 'string') {
            resolve(body.path);
          } else {
            reject(new UploadError(typeof body.code === 'string' ? body.code : '', xhr.status));
          }
        } catch {
          reject(new UploadError('', xhr.status));
        }
      };
      xhr.onerror = () => reject(new UploadError('upload.network', 0));
      const form = new FormData();
      form.append('file', file, file.name);
      xhr.send(form);
    });

  const handleFilePicked = async (file: File | null) => {
    if (!file) return;
    const lower = file.name.toLowerCase();
    if (!UPLOAD_EXTENSIONS.some((ext) => lower.endsWith(ext))) {
      toast.error(t('experts.upload.unsupported'));
      return;
    }
    if (file.size > 50 * 1024 * 1024) {
      toast.error(t('experts.upload.tooLarge'));
      return;
    }
    setInstalling(true);
    setUploadPct(0);
    let path: string;
    try {
      path = await uploadZip(file);
    } catch (e) {
      toast.error(t(uploadErrorKey(e)));
      setInstalling(false);
      setUploadPct(null);
      if (fileInputRef.current) fileInputRef.current.value = '';
      return;
    }
    try {
      setUploadPct(null); // upload done — now the scan / plan phase
      await runPlan(path, null);
    } catch (e) {
      toast.error(intl.formatMessage({ id: 'experts.install.failed' }, { message: errorText(e) }));
    } finally {
      setInstalling(false);
      setUploadPct(null);
      if (fileInputRef.current) fileInputRef.current.value = '';
    }
  };

  /** Dry run first: show where every file goes before anything is written.
   *  A refused plan still comes with its report and its failure code. */
  const runPlan = async (path: string, reimport: ExpertReimport | null) => {
    const plan = await api.experts.install(path, undefined, true, reimport ?? undefined);
    setImportFlow(
      plan.success
        ? { phase: 'plan', path, report: plan.report ?? null, reimport }
        : { phase: 'done', path, report: plan.report ?? null, failure: failureOf(plan), reimport },
    );
  };

  const handleReimport = async (choice: ExpertReimport) => {
    if (!importFlow) return;
    setImportBusy(true);
    try {
      await runPlan(importFlow.path, choice);
    } catch (e) {
      toast.error(intl.formatMessage({ id: 'experts.install.failed' }, { message: errorText(e) }));
    } finally {
      setImportBusy(false);
    }
  };

  const handleConfirmImport = async (opts?: { acceptEdits?: boolean }) => {
    if (!importFlow) return;
    setImportBusy(true);
    const reimport =
      importFlow.reimport?.mode === 'replace'
        ? { ...importFlow.reimport, acceptEdits: Boolean(opts?.acceptEdits) }
        : importFlow.reimport ?? undefined;
    try {
      const res = await api.experts.install(importFlow.path, undefined, false, reimport, importFlow.report?.details?.profile_confirmation);
      setImportFlow({
        phase: 'done',
        path: importFlow.path,
        report: res.report ?? null,
        failure: res.success ? null : failureOf(res),
        reimport: importFlow.reimport ?? null,
      });
      if (res.success) {
        toast.success(t('experts.install.success'));
      } else {
        toast.error(t('experts.report.failedTitle'));
      }
      await load();
    } catch (e) {
      toast.error(intl.formatMessage({ id: 'experts.install.failed' }, { message: errorText(e) }));
      setImportFlow(null);
    } finally {
      setImportBusy(false);
    }
  };

  const handleApplySkills = async (slug: string) => {
    setApplyingSkills(slug);
    try {
      const res = await api.experts.skillsApply(slug);
      if (res.status === 'enabled') {
        toast.success(intl.formatMessage({ id: 'experts.skills.applied' }, { count: res.count ?? 0 }));
      } else if (res.status === 'pending_approval') {
        toast.info(t('experts.hooks.stillPending'));
      } else {
        toast.info(t('experts.skills.keptDisabled'));
      }
      await load();
    } catch (e) {
      toast.error(intl.formatMessage({ id: 'toast.error.saveFailed' }, { message: errorText(e) }));
    } finally {
      setApplyingSkills(null);
    }
  };

  const handleRemove = async () => {
    if (!removeTarget) return;
    setRemoving(true);
    try {
      await api.experts.remove(removeTarget.slug);
      toast.success(t('experts.remove.success'));
      setRemoveTarget(null);
      await load();
    } catch (e) {
      toast.error(intl.formatMessage({ id: 'toast.error.saveFailed' }, { message: errorText(e) }));
    } finally {
      setRemoving(false);
    }
  };

  const handleApplyHooks = async (slug: string) => {
    setApplyingHooks(slug);
    try {
      const res = await api.experts.hooksApply(slug);
      if (res.status === 'enabled') {
        toast.success(t('experts.hooks.applied'));
      } else if (res.status === 'pending_approval') {
        toast.info(t('experts.hooks.stillPending'));
      } else {
        // denied / expired / disabled — fail-closed, stays off.
        toast.info(t('experts.hooks.keptDisabled'));
      }
      await load();
    } catch (e) {
      toast.error(intl.formatMessage({ id: 'toast.error.saveFailed' }, { message: errorText(e) }));
    } finally {
      setApplyingHooks(null);
    }
  };

  const hooksBadge = (p: ExpertPack) => {
    switch (p.hooks_status) {
      case 'enabled':
        return <Badge variant="secondary"><ShieldCheck />{t('experts.hooks.enabled')}</Badge>;
      case 'pending_approval':
        return <Badge variant="destructive">{t('experts.hooks.pending')}</Badge>;
      case 'disabled':
        return <Badge variant="ghost">{t('experts.hooks.disabled')}</Badge>;
      default:
        return null;
    }
  };

  const uploadAction = (
    <Button variant="brand" size="sm" disabled={installing} onClick={() => fileInputRef.current?.click()}>
      {installing ? (
        <>
          <Spinner className="size-3.5" />
          {uploadPct !== null
            ? intl.formatMessage({ id: 'experts.uploading' }, { pct: uploadPct })
            : t('experts.installing')}
        </>
      ) : (
        <>
          <Upload />
          {t('experts.upload')}
        </>
      )}
    </Button>
  );

  const headerActions = (
    <div className="flex items-center gap-2">
      <Button variant="outline" size="sm" onClick={() => setGenerateOpen(true)}>
        <Sparkles />
        {t('experts.generate.open')}
      </Button>
      {uploadAction}
    </div>
  );

  const builtinSection = (
    <section className="mt-8 space-y-3">
      <div>
        <h2 className="flex items-center gap-2 text-sm font-medium">
          <Building2 className="size-4 text-muted-foreground" />
          {t('experts.builtin.title')}
        </h2>
        <p className="mt-0.5 text-xs text-muted-foreground">{t('experts.builtin.desc')}</p>
      </div>
      {catalog === null || !catalog.deployed || catalog.present_but_locked ? (
        <div className="rounded-xl border border-dashed border-surface-border px-4 py-6 text-center">
          <p className="text-sm text-muted-foreground">
            {catalog?.present_but_locked
              ? t('experts.builtin.locked')
              : t('experts.builtin.notDeployed')}
          </p>
        </div>
      ) : (
        CATEGORY_ORDER.map((category) => {
          const entries = catalog.packs.filter(
            (p) => (CATEGORY_ORDER.includes((p.category ?? '') as (typeof CATEGORY_ORDER)[number]) ? p.category : 'other') === category,
          );
          if (entries.length === 0) return null;
          return (
            <div key={category} className="space-y-2">
              <h3 className="text-xs font-medium uppercase tracking-wide text-muted-foreground">
                {t(`experts.category.${category}`)}
              </h3>
              <div className="grid grid-cols-1 gap-4 md:grid-cols-2 xl:grid-cols-3">
                {entries.map((entry) => (
                  <BuiltinCatalogCard
                    key={entry.slug}
                    entry={entry}
                    installing={installingBuiltin === entry.slug}
                    installDisabled={installingBuiltin !== null}
                    onInstall={() => { setAttachUnder(''); setInstallTarget(entry); }}
                  />
                ))}
              </div>
            </div>
          );
        })
      )}
    </section>
  );

  if (!isAdmin) {
    return (
      <div className="flex h-full flex-col">
        <CollectionPageHeader icon={Package} title={t('experts.title')} description={t('experts.subtitle')} />
        <div className="flex-1 overflow-y-auto p-5">
          <div role="note" className="mx-auto max-w-xl space-y-2 rounded-xl border border-surface-border px-5 py-6 text-center">
            <ShieldCheck className="mx-auto size-6 text-muted-foreground" aria-hidden="true" />
            <h2 className="text-sm font-medium">{t('experts.adminOnly.title')}</h2>
            <p className="text-sm text-muted-foreground">{t('experts.adminOnly.desc')}</p>
          </div>
        </div>
      </div>
    );
  }

  return (
    <div className="flex h-full flex-col">
      <input
        ref={fileInputRef}
        type="file"
        accept={UPLOAD_EXTENSIONS.join(',')}
        className="hidden"
        onChange={(e) => handleFilePicked(e.target.files?.[0] ?? null)}
      />
      <CollectionPageHeader
        icon={Package}
        title={t('experts.title')}
        count={packs?.length}
        description={t('experts.subtitle')}
        action={headerActions}
      />

      <div className="flex-1 overflow-y-auto p-5">
        {packs === null && loadError != null ? (
          <ErrorState icon={Package} error={loadError} onRetry={() => void load()} />
        ) : packs === null ? (
          <CollectionPageState state="loading" title={t('experts.title')} />
        ) : packs.length === 0 ? (
          <>
            <CollectionPageState
              state="empty"
              icon={Package}
              title={t('experts.empty.title')}
              description={t('experts.empty.desc')}
              action={uploadAction}
            />
            {builtinSection}
          </>
        ) : (
          <>
          <div className="grid grid-cols-1 gap-4 md:grid-cols-2 xl:grid-cols-3">
            {packs.map((p) => (
              <Card key={p.slug} className="gap-3">
                <CardContent className="space-y-3">
                  <div className="flex items-start justify-between gap-2">
                    <div className="min-w-0">
                      <div className="flex items-center gap-2">
                        <h3 className="truncate text-sm font-medium">{p.display_name}</h3>
                        <span className="shrink-0 font-mono text-xs text-muted-foreground">v{p.version || '0.0.0'}</span>
                      </div>
                      {p.description && (
                        <p className="mt-1 line-clamp-2 text-xs text-muted-foreground">{p.description}</p>
                      )}
                    </div>
                    {hooksBadge(p)}
                  </div>

                  <div className="flex flex-wrap items-center gap-3 text-xs text-muted-foreground">
                    <span className="inline-flex items-center gap-1">
                      <Users className="size-3.5" />
                      {intl.formatMessage({ id: 'experts.card.agents' }, { count: p.agents.length })}
                    </span>
                    <span className="inline-flex items-center gap-1">
                      <Puzzle className="size-3.5" />
                      {intl.formatMessage({ id: 'experts.card.skills' }, { count: p.skills_count })}
                    </span>
                    <span className="inline-flex items-center gap-1">
                      <BookOpen className="size-3.5" />
                      {intl.formatMessage({ id: 'experts.card.wiki' }, { count: p.wiki_count })}
                    </span>
                  </div>

                  {p.hooks_status === 'pending_approval' && (
                    <div className="space-y-2 rounded-lg border border-warning/30 bg-warning/10 px-3 py-2 text-xs">
                      <p>{t('experts.hooks.pendingHint')}</p>
                      <AutonomyNote id="expertsApply" />
                      <div className="flex items-center gap-2">
                        <Button variant="outline" size="sm" onClick={() => navigate('/inbox')}>
                          {t('experts.hooks.goApprove')}
                          <ArrowRight />
                        </Button>
                        <Button
                          variant="secondary"
                          size="sm"
                          disabled={applyingHooks === p.slug}
                          onClick={() => handleApplyHooks(p.slug)}
                        >
                          {applyingHooks === p.slug && <Spinner className="size-3.5" />}
                          {t('experts.hooks.apply')}
                        </Button>
                      </div>
                    </div>
                  )}

                  {p.skills_status === 'pending_approval' && (
                    <div className="space-y-2 rounded-lg border border-warning/30 bg-warning/10 px-3 py-2 text-xs">
                      <p>{intl.formatMessage({ id: 'experts.skills.pendingHint' }, { count: p.skills_disabled ?? 0 })}</p>
                      <div className="flex items-center gap-2">
                        <Button variant="outline" size="sm" onClick={() => navigate('/inbox')}>
                          {t('experts.hooks.goApprove')}
                          <ArrowRight />
                        </Button>
                        <Button
                          variant="secondary"
                          size="sm"
                          disabled={applyingSkills === p.slug}
                          onClick={() => handleApplySkills(p.slug)}
                        >
                          {applyingSkills === p.slug && <Spinner className="size-3.5" />}
                          {t('experts.hooks.apply')}
                        </Button>
                      </div>
                    </div>
                  )}

                  <div className="flex items-center justify-end">
                    <Button variant="ghost" size="sm" onClick={() => setRemoveTarget(p)}>
                      <Trash2 />
                      {t('experts.remove')}
                    </Button>
                  </div>
                </CardContent>
              </Card>
            ))}
          </div>
          {builtinSection}
          </>
        )}
        <SkillTrustSection />
      </div>

      <ImportReportDialog
        open={importFlow !== null}
        phase={importFlow?.phase ?? 'plan'}
        report={importFlow?.report ?? null}
        failure={importFlow?.failure ?? null}
        reimport={importFlow?.reimport ?? null}
        busy={importBusy}
        onConfirm={handleConfirmImport}
        onReimport={handleReimport}
        onClose={() => setImportFlow(null)}
      />

      <GenerateExpertDialog
        open={generateOpen}
        onOpenChange={setGenerateOpen}
        onInstalled={() => { load(); }}
      />

      <Dialog
        open={installTarget !== null}
        onOpenChange={(open) => { if (!open && installingBuiltin === null) setInstallTarget(null); }}
      >
        <DialogContent>
          <DialogHeader>
            <DialogTitle>
              {intl.formatMessage({ id: 'experts.attach.title' }, { name: installTarget?.label ?? '' })}
            </DialogTitle>
            <DialogDescription>
              {intl.formatMessage(
                { id: 'experts.attach.desc' },
                { count: installTarget?.agents_count ?? 0 },
              )}
            </DialogDescription>
          </DialogHeader>
          <AttachUnderSelect
            value={attachUnder}
            onChange={setAttachUnder}
            disabled={installingBuiltin !== null}
          />
          <DialogFooter>
            <Button
              variant="outline"
              size="sm"
              onClick={() => setInstallTarget(null)}
              disabled={installingBuiltin !== null}
            >
              {t('common.cancel')}
            </Button>
            <Button
              variant="brand"
              size="sm"
              onClick={handleInstallBuiltin}
              disabled={installingBuiltin !== null}
            >
              {installingBuiltin !== null && <Spinner className="size-3.5" />}
              {t('experts.builtin.install')}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      <Dialog open={removeTarget !== null} onOpenChange={(open) => { if (!open) setRemoveTarget(null); }}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>{t('experts.remove.confirmTitle')}</DialogTitle>
            <DialogDescription>
              {intl.formatMessage(
                { id: 'experts.remove.confirmDesc' },
                { name: removeTarget?.display_name ?? '', count: removeTarget?.agents.length ?? 0 },
              )}
            </DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <Button variant="outline" size="sm" onClick={() => setRemoveTarget(null)} disabled={removing}>
              {t('common.cancel')}
            </Button>
            <Button variant="destructive" size="sm" onClick={handleRemove} disabled={removing}>
              {removing && <Spinner className="size-3.5" />}
              {t('experts.remove')}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </div>
  );
}

/**
 * BuiltinCatalogCard — one "召喚卡片" (WP P2-a). Shows what the design doc
 * calls the honest picture of a team: who is actually on it (`members`),
 * which positions stay human (`humans`/`excluded` — a deliberate
 * differentiator from an "AI replaces everything" pitch), and a few concrete
 * tasks it handles (`examples`, author-written or derived from real worker
 * summaries — never invented client-side). Once installed, the entry point
 * links straight to the created lead agent instead of leaving a dead badge.
 */
function BuiltinCatalogCard({
  entry,
  installing,
  installDisabled,
  onInstall,
}: {
  entry: ExpertCatalogEntry;
  installing: boolean;
  installDisabled: boolean;
  onInstall: () => void;
}) {
  const intl = useIntl();
  const navigate = useNavigate();
  const t = (id: string, values?: Record<string, string | number>) => intl.formatMessage({ id }, values);
  const members = entry.members ?? [];
  const humans = entry.humans ?? [];
  const excluded = entry.excluded ?? [];
  const examples = entry.examples ?? [];

  return (
    <Card className="gap-3">
      <CardContent className="space-y-3">
        <div className="min-w-0">
          <div className="flex items-center gap-2">
            <h3 className="truncate text-sm font-medium">{entry.label}</h3>
            {entry.kind === 'expert' && <Badge variant="ghost">{t('experts.kind.expert')}</Badge>}
          </div>
          {entry.description && (
            <p className="mt-1 line-clamp-2 text-xs text-muted-foreground">{entry.description}</p>
          )}
        </div>

        {(entry.departments?.length ?? 0) > 0 && (
          <div className="flex flex-wrap items-center gap-1">
            {entry.departments!.map((d) => (
              <Badge key={d} variant="ghost">{d}</Badge>
            ))}
          </div>
        )}

        {members.length > 0 && (
          <div className="space-y-1.5 rounded-lg bg-muted/40 p-2.5">
            <p className="text-[11px] font-medium uppercase tracking-wide text-muted-foreground">
              {intl.formatMessage({ id: 'experts.card.members.title' }, { count: members.length })}
            </p>
            <ul className="space-y-1">
              {members.map((m) => (
                <li key={m.name} className="flex items-start gap-1.5 text-xs">
                  <User className="mt-0.5 size-3 shrink-0 text-muted-foreground" aria-hidden="true" />
                  <span className="min-w-0 truncate">
                    <span className="font-medium text-foreground">{m.display_name || m.name}</span>
                    {m.summary && <span className="text-muted-foreground"> — {m.summary}</span>}
                  </span>
                </li>
              ))}
            </ul>
          </div>
        )}

        {(humans.length > 0 || excluded.length > 0) && (
          <div className="space-y-1 rounded-lg border border-dashed border-surface-border p-2.5 text-xs text-muted-foreground">
            {humans.length > 0 && (
              <p className="flex items-start gap-1.5">
                <User className="mt-0.5 size-3 shrink-0" aria-hidden="true" />
                {intl.formatMessage(
                  { id: 'experts.card.humans' },
                  { titles: intl.formatList(humans.map((h) => h.title), { type: 'unit' }) },
                )}
              </p>
            )}
            {excluded.length > 0 && (
              <p className="flex items-start gap-1.5">
                <Info className="mt-0.5 size-3 shrink-0" aria-hidden="true" />
                {intl.formatMessage(
                  { id: 'experts.card.excluded' },
                  {
                    items: intl.formatList(
                      excluded.map((x) => intl.formatMessage({ id: 'experts.card.excludedItem' }, { kit: x.kit, reason: x.reason })),
                      { type: 'unit' },
                    ),
                  },
                )}
              </p>
            )}
          </div>
        )}

        {examples.length > 0 && (
          <div className="space-y-1">
            <p className="text-[11px] font-medium uppercase tracking-wide text-muted-foreground">
              {t('experts.card.examples.title')}
            </p>
            <ul className="space-y-1 text-xs text-muted-foreground">
              {examples.map((ex, i) => (
                <li key={i} className="flex gap-1.5">
                  <span aria-hidden="true" className="shrink-0">▸</span>
                  <span>{ex}</span>
                </li>
              ))}
            </ul>
          </div>
        )}

        <div className="flex items-center justify-between gap-2">
          <span className="inline-flex items-center gap-1 text-xs text-muted-foreground">
            <Users className="size-3.5" />
            {intl.formatMessage({ id: 'experts.card.agents' }, { count: entry.agents_count })}
          </span>
          {entry.installed ? (
            <div className="flex items-center gap-2">
              <Badge variant="secondary">
                <Check />
                {t('experts.builtin.installed')}
              </Badge>
              {entry.lead_agent_name && (
                <Button
                  variant="ghost"
                  size="sm"
                  onClick={() => navigate(`/agents/${encodeURIComponent(entry.lead_agent_name!)}`)}
                >
                  {t('experts.builtin.viewTeam')}
                  <ArrowRight />
                </Button>
              )}
            </div>
          ) : (
            <Button variant="outline" size="sm" disabled={installDisabled} onClick={onInstall}>
              {installing ? (
                <>
                  <Spinner className="size-3.5" />
                  {t('experts.installing')}
                </>
              ) : (
                <>
                  <Download />
                  {entry.kind === 'expert' ? t('experts.builtin.summonExpert') : t('experts.builtin.summonTeam')}
                </>
              )}
            </Button>
          )}
        </div>
      </CardContent>
    </Card>
  );
}

/** The coded failure of an `experts.install` result. */
function failureOf(res: ExpertInstallResult): ImportFailure {
  return {
    code: res.error_code ?? res.report?.error?.code ?? 'import.unknown',
    params: res.error_params ?? res.report?.error?.params ?? null,
    text: res.error,
  };
}
