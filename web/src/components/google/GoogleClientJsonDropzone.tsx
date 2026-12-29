import { useRef, useState, type ChangeEvent, type DragEvent } from 'react';
import { useIntl } from 'react-intl';
import {
  Upload,
  CheckCircle2,
  AlertTriangle,
  ExternalLink,
  FileJson,
  ClipboardPaste,
  ShieldCheck,
  Loader2,
  Copy,
} from 'lucide-react';
import { Badge, Button, Card, CardContent, Textarea } from '@/components/mds';
import { openExternalUrl } from '@/lib/external-link';
import {
  googleOnboardingApi,
  validateGoogleClientSecretJson,
  type ClientJsonSafeSummary,
  type ClientJsonValidationErrorCode,
} from '@/lib/google-onboarding';

export interface ImportedGoogleClientResult {
  clientId: string;
  secretMasked: string;
  projectId: string | null;
  missingRedirectUris: string[];
  importedViaBackend: boolean;
  /**
   * Transient credentials only populated when talking to a pre-WP1 gateway that
   * does not expose `google.client.import_json`. Callers must hold this only in
   * a ref and clear it immediately after `mcp.oauth.start`.
   */
  ephemeralCredentials?: {
    clientId: string;
    clientSecret: string;
  };
}

export interface GoogleClientJsonDropzoneProps {
  expectedRedirectUris: readonly string[];
  clientsConsoleUrl: string;
  /**
   * Whether WP1 permits `installed` (Desktop) client JSON (strictly Personal
   * edition pure loopback mode with no public_url, M-7). Defaults to `false`
   * (fail-closed).
   */
  allowInstalled?: boolean;
  onImported: (result: ImportedGoogleClientResult) => void;
  onSwitchToServiceAccount?: () => void;
}

const VALIDATION_ERROR_KEYS: Record<ClientJsonValidationErrorCode, string> = {
  empty_input: 'google.onboarding.json.err.empty',
  file_too_large: 'google.onboarding.json.err.tooLarge',
  control_characters: 'google.onboarding.json.err.controlChars',
  invalid_json: 'google.onboarding.json.err.invalidJson',
  service_account_json: 'google.onboarding.json.err.serviceAccount',
  unsupported_structure: 'google.onboarding.json.err.unsupportedStructure',
  installed_not_supported_for_web: 'google.onboarding.json.err.installedNotSupported',
  invalid_client_id: 'google.onboarding.json.err.invalidClientId',
  missing_client_secret: 'google.onboarding.json.err.missingSecret',
  untrusted_endpoint: 'google.onboarding.json.err.untrustedEndpoint',
};

function isRpcMethodMissing(err: unknown): boolean {
  if (!err || typeof err !== 'object') return false;
  const record = err as { code?: unknown; message?: unknown };
  const code = typeof record.code === 'string' ? record.code.toLowerCase() : '';
  const msg = typeof record.message === 'string' ? record.message.toLowerCase() : '';
  return (
    code === 'method_not_found'
    || code === 'unknown_method'
    || code === 'not_found'
    || msg.includes('method not found')
    || msg.includes('unknown method')
  );
}

/**
 * Zero-Exposure drag-and-drop / file-picker / paste importer for Google OAuth
 * `client_secret_*.json`.
 *
 * Plaintext `client_secret` values are validated in memory, submitted directly
 * to the gateway, and immediately discarded — never rendered to DOM, never
 * logged to console, and never written to browser storage.
 */
export function GoogleClientJsonDropzone({
  expectedRedirectUris,
  clientsConsoleUrl,
  allowInstalled = false,
  onImported,
  onSwitchToServiceAccount,
}: GoogleClientJsonDropzoneProps) {
  const intl = useIntl();
  const t = (id: string, values?: Record<string, string | number>) => intl.formatMessage({ id }, values);
  const fileInputRef = useRef<HTMLInputElement | null>(null);
  const [dragging, setDragging] = useState(false);
  const [pasteOpen, setPasteOpen] = useState(false);
  const [pasteValue, setPasteValue] = useState('');
  const [busy, setBusy] = useState(false);
  const [errorCode, setErrorCode] = useState<ClientJsonValidationErrorCode | null>(null);
  const [submitError, setSubmitError] = useState('');
  const [summary, setSummary] = useState<ClientJsonSafeSummary | null>(null);
  const [copiedMissing, setCopiedMissing] = useState(false);

  const processRawText = async (rawText: string) => {
    setErrorCode(null);
    setSubmitError('');
    setCopiedMissing(false);

    const validated = validateGoogleClientSecretJson(rawText, expectedRedirectUris, {
      allowInstalled,
    });
    if (!validated.ok) {
      setSummary(null);
      setErrorCode(validated.code);
      return;
    }

    setBusy(true);
    try {
      const response = await googleOnboardingApi.importClientJson(
        validated.submitPayload.rawJson,
        { allowInstalled },
      );
      const clientId = response.client_id || validated.summary.clientId;
      const secretMasked = response.client_secret_masked || validated.summary.secretMasked;
      const missingRedirectUris =
        response.missing_recommended_uris ?? validated.summary.missingRedirectUris;
      const projectId = response.project_id ?? validated.summary.projectId;
      const clientType = response.client_type || validated.summary.clientType;

      setSummary({
        ...validated.summary,
        clientType,
        clientId,
        secretMasked,
        projectId,
        missingRedirectUris,
      });
      setPasteValue('');
      setPasteOpen(false);
      onImported({
        clientId,
        secretMasked,
        projectId,
        missingRedirectUris,
        importedViaBackend: true,
      });
    } catch (err) {
      if (isRpcMethodMissing(err)) {
        // Pre-WP1 gateway fallback: hand validated credentials transiently in-memory
        // to the Stage-2 Connect card so authorization still completes safely.
        setSummary(validated.summary);
        setPasteValue('');
        setPasteOpen(false);
        onImported({
          clientId: validated.summary.clientId,
          secretMasked: validated.summary.secretMasked,
          projectId: validated.summary.projectId,
          missingRedirectUris: validated.summary.missingRedirectUris,
          importedViaBackend: false,
          ephemeralCredentials: {
            clientId: validated.submitPayload.clientId,
            clientSecret: validated.submitPayload.clientSecret,
          },
        });
      } else {
        setSummary(null);
        // Never echo raw error payload that could mirror user-supplied secret text.
        setSubmitError(t('google.onboarding.json.err.importFailed'));
      }
    } finally {
      setBusy(false);
      if (fileInputRef.current) {
        fileInputRef.current.value = '';
      }
    }
  };

  const handleFile = async (file: File | undefined) => {
    if (!file) return;
    if (file.size > 64 * 1024) {
      setSummary(null);
      setErrorCode('file_too_large');
      if (fileInputRef.current) fileInputRef.current.value = '';
      return;
    }
    const text = await file.text();
    await processRawText(text);
  };

  const onFileChange = (event: ChangeEvent<HTMLInputElement>) => {
    const file = event.target.files?.[0];
    void handleFile(file);
  };

  const onDrop = (event: DragEvent<HTMLDivElement>) => {
    event.preventDefault();
    setDragging(false);
    const file = event.dataTransfer.files?.[0];
    void handleFile(file);
  };

  const onPasteSubmit = () => {
    const current = pasteValue;
    setPasteValue('');
    void processRawText(current);
  };

  const copyMissingUris = () => {
    if (!summary?.missingRedirectUris.length) return;
    void navigator.clipboard
      .writeText(summary.missingRedirectUris.join('\n'))
      .then(() => setCopiedMissing(true))
      .catch(() => setSubmitError(t('google.wizard.copyFailed')));
  };

  return (
    <Card className="border-surface-border">
      <CardContent className="space-y-3 py-4">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="flex items-center gap-2">
            <FileJson className="size-4 text-brand" />
            <h3 className="text-sm font-medium text-foreground">
              {t('google.onboarding.json.title')}
            </h3>
          </div>
          <Badge variant="secondary" className="gap-1 text-[11px]">
            <ShieldCheck className="size-3" />
            {t('google.onboarding.json.zeroExposureBadge')}
          </Badge>
        </div>

        <p className="text-xs text-muted-foreground">
          {t('google.onboarding.json.hint')}
        </p>

        <div
          data-testid="google-json-dropzone"
          role="region"
          aria-label={t('google.onboarding.json.dropzoneLabel')}
          onDragOver={(event) => {
            event.preventDefault();
            setDragging(true);
          }}
          onDragLeave={() => setDragging(false)}
          onDrop={onDrop}
          className={`flex flex-col items-center justify-center gap-2 rounded-xl border-2 border-dashed px-4 py-6 text-center transition-colors ${
            dragging
              ? 'border-brand bg-brand/5'
              : 'border-surface-border bg-muted/20 hover:border-brand/50'
          }`}
        >
          {busy ? (
            <Loader2 className="size-6 animate-spin text-brand" />
          ) : (
            <Upload className="size-6 text-muted-foreground" />
          )}
          <p className="text-sm font-medium text-foreground">
            {t('google.onboarding.json.dropPrompt')}
          </p>
          <p className="text-xs text-muted-foreground">
            {t('google.onboarding.json.fileHint')}
          </p>
          <input
            ref={fileInputRef}
            type="file"
            accept=".json,application/json"
            aria-label={t('google.onboarding.json.fileInputLabel')}
            className="sr-only"
            disabled={busy}
            onChange={onFileChange}
          />
          <div className="mt-1 flex flex-wrap justify-center gap-2">
            <Button
              type="button"
              size="sm"
              variant="brand"
              disabled={busy}
              onClick={() => fileInputRef.current?.click()}
            >
              {t('google.onboarding.json.chooseFile')}
            </Button>
            <Button
              type="button"
              size="sm"
              variant="outline"
              disabled={busy}
              onClick={() => setPasteOpen((open) => !open)}
            >
              <ClipboardPaste className="size-3.5" />
              {t('google.onboarding.json.pasteToggle')}
            </Button>
          </div>
        </div>

        {pasteOpen && (
          <div className="space-y-2 rounded-lg border border-surface-border bg-muted/20 p-3">
            <label htmlFor="google-client-json-paste" className="block text-xs font-medium text-foreground">
              {t('google.onboarding.json.pasteLabel')}
            </label>
            <Textarea
              id="google-client-json-paste"
              rows={4}
              value={pasteValue}
              disabled={busy}
              autoComplete="off"
              spellCheck={false}
              placeholder='{"web":{"client_id":"...apps.googleusercontent.com",...}}'
              onChange={(event) => setPasteValue(event.target.value)}
            />
            <div className="flex flex-wrap items-center justify-between gap-2">
              <p className="text-[11px] text-muted-foreground">
                {t('google.onboarding.json.pastePrivacyNote')}
              </p>
              <Button
                type="button"
                size="sm"
                variant="brand"
                disabled={busy || !pasteValue.trim()}
                onClick={onPasteSubmit}
              >
                {t('google.onboarding.json.validateAndImport')}
              </Button>
            </div>
          </div>
        )}

        {errorCode && (
          <div
            role="alert"
            data-testid="google-json-error"
            className="space-y-2 rounded-lg border border-destructive/30 bg-destructive/10 p-3 text-xs text-destructive"
          >
            <div className="flex items-start gap-2">
              <AlertTriangle className="mt-0.5 size-4 shrink-0" />
              <p>{t(VALIDATION_ERROR_KEYS[errorCode])}</p>
            </div>
            {errorCode === 'installed_not_supported_for_web' && (
              <Button
                type="button"
                size="sm"
                variant="outline"
                onClick={() => void openExternalUrl(clientsConsoleUrl)}
              >
                <ExternalLink className="size-3.5" />
                {t('google.onboarding.json.openClientsToFix')}
              </Button>
            )}
            {errorCode === 'service_account_json' && onSwitchToServiceAccount && (
              <Button
                type="button"
                size="sm"
                variant="outline"
                onClick={onSwitchToServiceAccount}
              >
                {t('google.onboarding.json.switchToDelegation')}
              </Button>
            )}
          </div>
        )}

        {submitError && (
          <p role="alert" className="rounded-lg border border-destructive/30 bg-destructive/10 p-3 text-xs text-destructive">
            {submitError}
          </p>
        )}

        {summary && (
          <div
            data-testid="google-json-summary"
            role="status"
            className="space-y-2 rounded-lg border border-success/40 bg-success/10 p-3 text-xs"
          >
            <div className="flex items-center gap-2 font-medium text-success">
              <CheckCircle2 className="size-4 shrink-0" />
              <span>{t('google.onboarding.json.importedTitle')}</span>
            </div>
            <dl className="grid gap-1.5 text-foreground">
              <div className="flex flex-wrap gap-x-2">
                <dt className="text-muted-foreground">{t('google.field.clientId')}</dt>
                <dd className="break-all font-mono">{summary.clientId}</dd>
              </div>
              <div className="flex flex-wrap gap-x-2">
                <dt className="text-muted-foreground">{t('google.onboarding.json.clientTypeLabel')}</dt>
                <dd>
                  {summary.clientType === 'installed'
                    ? t('google.onboarding.json.clientTypeInstalled')
                    : t('google.onboarding.json.clientTypeWeb')}
                </dd>
              </div>
              <div className="flex flex-wrap gap-x-2">
                <dt className="text-muted-foreground">{t('google.field.clientSecret')}</dt>
                <dd className="font-mono">
                  {t('google.saved.secretStored', { mask: summary.secretMasked })}
                </dd>
              </div>
              {summary.projectId && (
                <div className="flex flex-wrap gap-x-2">
                  <dt className="text-muted-foreground">{t('google.onboarding.project.label')}</dt>
                  <dd className="font-mono">{summary.projectId}</dd>
                </div>
              )}
            </dl>
            <p className="text-muted-foreground">
              {t('google.onboarding.json.nextConnectHint')}
            </p>
            {summary.missingRedirectUris.length > 0 && (
              <div className="space-y-2 rounded-md border border-warning/40 bg-warning/10 p-2.5 text-warning">
                <p className="font-medium">{t('google.onboarding.json.missingRedirectsTitle')}</p>
                <ul className="space-y-1 font-mono text-[11px] text-foreground">
                  {summary.missingRedirectUris.map((uri) => (
                    <li key={uri} className="break-all">{uri}</li>
                  ))}
                </ul>
                <div className="flex flex-wrap gap-2">
                  <Button type="button" size="sm" variant="outline" onClick={copyMissingUris}>
                    <Copy className="size-3.5" />
                    {copiedMissing ? t('google.onboarding.copied') : t('google.onboarding.copyMissingUris')}
                  </Button>
                  <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    onClick={() => void openExternalUrl(clientsConsoleUrl)}
                  >
                    <ExternalLink className="size-3.5" />
                    {t('google.onboarding.json.openClientsToFix')}
                  </Button>
                </div>
              </div>
            )}
          </div>
        )}
      </CardContent>
    </Card>
  );
}
