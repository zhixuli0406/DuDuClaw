import { useCallback, useEffect, useState } from 'react';
import { useIntl } from 'react-intl';
import { Eye, EyeOff, Plus, Trash2 } from 'lucide-react';
import { api } from '@/lib/api';
import { isAdminRevokedError, subscribeAdminRevocation } from '@/lib/company-tools-admin-guard';
import { formatError } from '@/lib/toast';
import type { AgentLite } from '@/components/mcp/AgentSelect';
import {
  Button,
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Input,
  Textarea,
} from '@/components/mds';

const SERVER_NAME_RE = /^[A-Za-z0-9._-]{1,64}$/;

interface EnvRow {
  id: number;
  key: string;
  value: string;
  visible: boolean;
}

export function isValidCustomServerName(raw: string): boolean {
  const trimmed = raw.trim();
  if (!SERVER_NAME_RE.test(trimmed)) return false;
  if (trimmed === '.' || trimmed === '..') return false;
  const lower = trimmed.toLowerCase();
  if (lower === 'duduclaw' || lower === 'duduclaw-pro' || lower.startsWith('duduclaw-')) {
    return false;
  }
  return true;
}

export function AddCustomLocalDialog({
  agents,
  onClose,
  onCreated,
}: {
  agents: ReadonlyArray<AgentLite>;
  onClose: () => void;
  onCreated: (server: string) => Promise<void>;
}) {
  const intl = useIntl();
  const t = (key: string, values?: Record<string, string | number>) =>
    intl.formatMessage({ id: `companyTools.${key}` }, values);

  const [server, setServer] = useState('');
  const [displayName, setDisplayName] = useState('');
  const [command, setCommand] = useState('');
  const [argsText, setArgsText] = useState('');
  const [envRows, setEnvRows] = useState<EnvRow[]>([]);
  const [nextRowId, setNextRowId] = useState(1);
  const [selectedAgents, setSelectedAgents] = useState<string[]>([]);
  const [agentQuery, setAgentQuery] = useState('');
  const [riskConfirmed, setRiskConfirmed] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [revoked, setRevoked] = useState(false);
  const [assignedCount, setAssignedCount] = useState(0);

  const clearSensitiveState = useCallback(() => {
    setEnvRows([]);
    setSelectedAgents([]);
    setRiskConfirmed(false);
    setRevoked(true);
  }, []);

  useEffect(() => subscribeAdminRevocation(clearSensitiveState), [clearSensitiveState]);

  const trimmedServer = server.trim();
  const trimmedCommand = command.trim();
  const parsedArgs = argsText
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter((line) => line.length > 0);

  const serverNameInvalid = trimmedServer.length > 0 && !isValidCustomServerName(trimmedServer);
  const filteredAgents = agents.filter((agent) =>
    `${agent.display_name} ${agent.name}`.toLocaleLowerCase().includes(agentQuery.toLocaleLowerCase()),
  );

  const addEnvRow = () => {
    setEnvRows((prev) => [...prev, { id: nextRowId, key: '', value: '', visible: false }]);
    setNextRowId((id) => id + 1);
  };

  const updateEnvRow = (id: number, patch: Partial<EnvRow>) => {
    setEnvRows((prev) => prev.map((row) => (row.id === id ? { ...row, ...patch } : row)));
  };

  const removeEnvRow = (id: number) => {
    setEnvRows((prev) => prev.filter((row) => row.id !== id));
  };

  const toggleAgent = (agentName: string) => {
    setSelectedAgents((prev) =>
      prev.includes(agentName) ? prev.filter((id) => id !== agentName) : [...prev, agentName],
    );
  };

  const canSubmit = Boolean(
    !revoked
    && !busy
    && isValidCustomServerName(trimmedServer)
    && trimmedCommand.length > 0
    && riskConfirmed,
  );

  const submit = async () => {
    if (!canSubmit) return;
    setBusy(true);
    setError(null);
    setAssignedCount(0);
    const envPayload: Record<string, string> = {};
    for (const row of envRows) {
      const k = row.key.trim();
      if (k) envPayload[k] = row.value;
    }

    try {
      await api.companyTools.enable({
        server: trimmedServer,
        ...(displayName.trim() ? { display_name: displayName.trim() } : {}),
        kind: 'stdio',
        definition: {
          command: trimmedCommand,
          args: parsedArgs,
          env: envPayload,
        },
      });
      // Immediately scrub plaintext secret inputs once transmitted.
      setEnvRows([]);

      let completed = 0;
      for (const agentId of selectedAgents) {
        await api.companyTools.assign(trimmedServer, agentId);
        completed += 1;
        setAssignedCount(completed);
      }

      await onCreated(trimmedServer);
    } catch (e) {
      if (isAdminRevokedError(e)) {
        clearSensitiveState();
      }
      setError(formatError(e));
    } finally {
      setBusy(false);
    }
  };

  const agentLabel = (id: string) => agents.find((a) => a.name === id)?.display_name || id;

  return (
    <Dialog open onOpenChange={(open) => { if (!open && !busy) onClose(); }}>
      <DialogContent className="max-h-[90dvh] overflow-y-auto sm:max-w-xl" showClose={false}>
        <DialogHeader>
          <DialogTitle>{t('customLocal.dialogTitle')}</DialogTitle>
          <DialogDescription>{t('customLocal.dialogDesc')}</DialogDescription>
        </DialogHeader>

        {revoked && (
          <div role="alert" className="rounded-lg border border-destructive/30 bg-destructive/5 p-3 text-sm text-destructive">
            {t('adminRevoked')}
          </div>
        )}

        {error && !revoked && (
          <div role="alert" className="rounded-lg border border-destructive/30 bg-destructive/5 p-3 text-sm text-destructive">
            {error}
          </div>
        )}

        {assignedCount > 0 && (
          <p role="status" className="text-xs text-muted-foreground">
            {t('assignedDone')} {assignedCount}
          </p>
        )}

        <div className="space-y-4">
          <div className="grid gap-3 sm:grid-cols-2">
            <div className="space-y-1.5">
              <label htmlFor="custom-mcp-server" className="text-xs font-medium text-foreground">
                {t('customLocal.serverLabel')}
              </label>
              <Input
                id="custom-mcp-server"
                value={server}
                disabled={busy || revoked}
                placeholder="erp_py"
                onChange={(e) => setServer(e.target.value)}
              />
              {serverNameInvalid && (
                <p className="text-xs text-destructive">{t('customLocal.serverInvalid')}</p>
              )}
            </div>

            <div className="space-y-1.5">
              <label htmlFor="custom-mcp-display-name" className="text-xs font-medium text-foreground">
                {t('customLocal.displayNameLabel')}
              </label>
              <Input
                id="custom-mcp-display-name"
                value={displayName}
                disabled={busy || revoked}
                placeholder={t('customLocal.displayNamePlaceholder')}
                onChange={(e) => setDisplayName(e.target.value)}
              />
            </div>
          </div>

          <div className="space-y-1.5">
            <label htmlFor="custom-mcp-command" className="text-xs font-medium text-foreground">
              {t('customLocal.commandLabel')}
            </label>
            <Input
              id="custom-mcp-command"
              value={command}
              disabled={busy || revoked}
              placeholder="python3"
              onChange={(e) => setCommand(e.target.value)}
            />
          </div>

          <div className="space-y-1.5">
            <label htmlFor="custom-mcp-args" className="text-xs font-medium text-foreground">
              {t('customLocal.argsLabel')}
            </label>
            <Textarea
              id="custom-mcp-args"
              value={argsText}
              disabled={busy || revoked}
              rows={3}
              spellCheck={false}
              placeholder={t('customLocal.argsPlaceholder')}
              onChange={(e) => setArgsText(e.target.value)}
            />
          </div>

          <div className="space-y-2">
            <div className="flex items-center justify-between gap-2">
              <span className="text-xs font-medium text-foreground">{t('customLocal.envLabel')}</span>
              <Button variant="outline" size="xs" disabled={busy || revoked} onClick={addEnvRow}>
                <Plus />
                {t('customLocal.addEnv')}
              </Button>
            </div>
            <p className="text-xs text-muted-foreground">{t('customLocal.envHint')}</p>
            {envRows.map((row) => (
              <div key={row.id} className="flex items-center gap-2">
                <Input
                  aria-label={t('customLocal.envKeyLabel')}
                  placeholder="API_KEY"
                  value={row.key}
                  disabled={busy || revoked}
                  onChange={(e) => updateEnvRow(row.id, { key: e.target.value })}
                  className="w-40 font-mono text-xs"
                />
                <Input
                  aria-label={t('customLocal.envValueLabel')}
                  type={row.visible ? 'text' : 'password'}
                  autoComplete="off"
                  placeholder={t('customLocal.envValuePlaceholder')}
                  value={row.value}
                  disabled={busy || revoked}
                  onChange={(e) => updateEnvRow(row.id, { value: e.target.value })}
                  className="flex-1 font-mono text-xs"
                />
                <Button
                  variant="ghost"
                  size="icon-sm"
                  type="button"
                  disabled={busy || revoked}
                  aria-label={t(row.visible ? 'customLocal.hideEnvValue' : 'customLocal.showEnvValue')}
                  onClick={() => updateEnvRow(row.id, { visible: !row.visible })}
                >
                  {row.visible ? <EyeOff className="size-4" /> : <Eye className="size-4" />}
                </Button>
                <Button
                  variant="ghost"
                  size="icon-sm"
                  type="button"
                  disabled={busy || revoked}
                  aria-label={t('customLocal.removeEnv')}
                  onClick={() => removeEnvRow(row.id)}
                >
                  <Trash2 className="size-4" />
                </Button>
              </div>
            ))}
          </div>

          <div className="space-y-2">
            <div className="flex items-center justify-between gap-2">
              <span className="text-xs font-medium text-foreground">{t('customLocal.assignAgentsLabel')}</span>
              <span className="text-xs text-muted-foreground">
                {t('unmanaged.selectedCount', { count: selectedAgents.length })}
              </span>
            </div>
            <Input
              type="search"
              aria-label={t('searchAgents')}
              placeholder={t('searchAgents')}
              value={agentQuery}
              disabled={busy || revoked}
              onChange={(e) => setAgentQuery(e.target.value)}
            />
            <div className="max-h-36 divide-y divide-surface-border overflow-y-auto rounded-lg border border-surface-border">
              {filteredAgents.map((agent) => (
                <label
                  key={agent.name}
                  className="flex min-h-10 cursor-pointer items-center gap-2.5 px-3 py-2 text-xs"
                >
                  <input
                    type="checkbox"
                    checked={selectedAgents.includes(agent.name)}
                    disabled={busy || revoked}
                    onChange={() => toggleAgent(agent.name)}
                  />
                  <span>{agent.display_name || agent.name}</span>
                </label>
              ))}
              {filteredAgents.length === 0 && (
                <p className="p-3 text-xs text-muted-foreground">{t('noAgents')}</p>
              )}
            </div>
          </div>

          <div className="space-y-2 rounded-xl border border-warning/40 bg-warning/5 p-3 text-xs">
            <p className="font-semibold text-foreground">{t('customLocal.riskTitle')}</p>
            <p>
              <span className="font-medium">{t('unmanaged.previewCommand')}: </span>
              <code className="break-all font-mono">
                {[trimmedCommand, ...parsedArgs].filter(Boolean).join(' ') || '—'}
              </code>
            </p>
            <p>
              <span className="font-medium">{t('unmanaged.previewTargets')}: </span>
              <span>
                {selectedAgents.length > 0
                  ? selectedAgents.map(agentLabel).join(', ')
                  : t('customLocal.noAgentsSelected')}
              </span>
            </p>
            <p className="text-muted-foreground">{t('customLocal.securityNotice')}</p>
            <label className="flex min-h-10 cursor-pointer items-start gap-2 font-medium text-foreground">
              <input
                type="checkbox"
                checked={riskConfirmed}
                disabled={busy || revoked}
                onChange={(e) => setRiskConfirmed(e.target.checked)}
              />
              <span>{t('customLocal.riskConfirm')}</span>
            </label>
          </div>
        </div>

        <DialogFooter>
          <Button variant="outline" disabled={busy} onClick={onClose}>
            {t('close')}
          </Button>
          <Button disabled={!canSubmit} onClick={() => void submit()}>
            {t(busy ? 'saving' : 'customLocal.submitButton')}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
