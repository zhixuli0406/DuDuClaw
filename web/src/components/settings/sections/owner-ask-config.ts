import { parseTomlSubset } from '@/lib/config-toml';

export interface OwnerAskSettings {
  enabled: boolean;
  default_wait_mins: number;
  min_wait_mins: number;
  max_wait_mins: number;
  timeout_action: 'default' | 'pause';
}
const defaults: OwnerAskSettings = { enabled: true, default_wait_mins: 30, min_wait_mins: 5, max_wait_mins: 1440, timeout_action: 'default' };

/** A deliberately narrow editor; unusual TOML remains editable in the raw editor. */
export function readOwnerAskSettings(raw: string): OwnerAskSettings {
  if (/'''|"""/.test(raw) || /^\s*(?:owner_ask|"owner_ask"|'owner_ask')\s*[.=]/m.test(raw)) throw new Error('Unsupported owner ask configuration');
  const normalized = raw.replace(/^\s*\[\s*'owner_ask'\s*\]\s*(#.*)?$/gm, '[owner_ask] $1');
  const value = parseTomlSubset(normalized).owner_ask ?? {};
  const result = { ...defaults };
  for (const key of ['default_wait_mins', 'min_wait_mins', 'max_wait_mins'] as const) {
    const number = value[key];
    result[key] = typeof number === 'number' && Number.isSafeInteger(number) && number > 0 ? number : defaults[key];
  }
  if (result.min_wait_mins > result.max_wait_mins) {
    result.min_wait_mins = 5; result.max_wait_mins = 1440;
  }
  result.enabled = typeof value.enabled === 'boolean' ? value.enabled : true;
  let inOwnerAsk = false;
  let hasTimeoutAction = false;
  for (const line of raw.split(/\r?\n/)) {
    if (/^\s*\[/.test(line)) inOwnerAsk = /^\s*\[\s*(?:owner_ask|"owner_ask"|'owner_ask')\s*\]\s*(?:#.*)?$/.test(line);
    else if (inOwnerAsk && /^\s*(?:timeout_action|"timeout_action"|'timeout_action')\s*=/.test(line)) hasTimeoutAction = true;
  }
  result.timeout_action = (!hasTimeoutAction && value.timeout_action === undefined) || value.timeout_action === 'default' ? 'default' : 'pause';
  return result;
}

/** Preserve all other tables, unknown keys and masks; the server commits under base_hash. */
export function writeOwnerAskSettings(raw: string, settings: OwnerAskSettings): string {
  readOwnerAskSettings(raw);
  const lines = raw.split(/\r?\n/);
  const header = /^\s*\[\s*(?:owner_ask|"owner_ask"|'owner_ask')\s*\]\s*(?:#.*)?$/;
  const starts = lines.flatMap((line, index) => header.test(line) ? [index] : []);
  if (starts.length > 1) throw new Error('Duplicate owner ask table');
  const start = starts[0];
  const end = start === undefined ? lines.length : lines.findIndex((line, index) => index > start && /^\s*\[/.test(line));
  const stop = end < 0 ? lines.length : end;
  const block = Object.entries(settings).map(([key, value]) => `${key} = ${JSON.stringify(value)}`);
  if (start === undefined) return `${raw.trimEnd()}\n\n[owner_ask]\n${block.join('\n')}\n`;
  const keys = new Set(Object.keys(settings));
  const retained = lines.slice(start + 1, stop).filter(line => {
    const match = /^\s*(?:([A-Za-z_]+)|"([A-Za-z_]+)"|'([A-Za-z_]+)')\s*=\s*(.*)$/.exec(line);
    if (!match || !keys.has(match[1] ?? match[2] ?? match[3])) return true;
    if (!/^(?:true|false|[+-]?[\d_]+|"[^"\\]*"|'[^']*')\s*(?:#.*)?$/.test(match[4])) throw new Error('Unsupported owner ask value');
    return false;
  });
  return [...lines.slice(0, start + 1), ...block, ...retained, ...lines.slice(stop)].join('\n');
}
