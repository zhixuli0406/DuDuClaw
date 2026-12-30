import { readFileSync } from 'node:fs';
import path from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import { applyTheme } from '@/stores/theme-store';

const WEB_SRC_ROOT = path.resolve(__dirname, '../..');
const INDEX_CSS_PATH = path.join(WEB_SRC_ROOT, 'index.css');
const indexCss = readFileSync(INDEX_CSS_PATH, 'utf8');

type TokenMap = Record<string, string>;

/** Strip CSS block comments so regex checks only inspect active declarations. */
function stripCssComments(css: string): string {
  return css.replace(/\/\*[\s\S]*?\*\//g, '');
}

/** Extract custom property declarations inside a top-level selector block. */
function extractBlockTokens(css: string, selectorPattern: RegExp): TokenMap {
  const clean = stripCssComments(css);
  const match = selectorPattern.exec(clean);
  if (!match) {
    throw new Error(`Selector block not found for pattern: ${selectorPattern}`);
  }
  const tokens: TokenMap = {};
  const declRe = /(--[a-zA-Z0-9_-]+)\s*:\s*([^;]+);/g;
  let m: RegExpExecArray | null;
  while ((m = declRe.exec(match[1])) !== null) {
    tokens[m[1].trim()] = m[2].trim();
  }
  return tokens;
}

/** Resolve var(--other) chains against merged theme tokens. */
function resolveToken(name: string, tokens: TokenMap, depth = 0): string {
  if (depth > 8) {
    throw new Error(`Circular CSS variable reference on ${name}`);
  }
  const raw = tokens[name];
  if (!raw) {
    throw new Error(`Missing CSS token: ${name}`);
  }
  const varMatch = /^var\(\s*(--[a-zA-Z0-9_-]+)\s*\)$/.exec(raw);
  if (varMatch) {
    return resolveToken(varMatch[1], tokens, depth + 1);
  }
  return raw;
}

/** Parse a 6-digit hex color into linear sRGB relative luminance (WCAG 2.1). */
function relativeLuminance(hex: string): number {
  const normalized = hex.trim().replace(/^#/, '');
  if (!/^[0-9a-fA-F]{6}$/.test(normalized)) {
    throw new Error(`Expected 6-digit hex sRGB color, got: ${hex}`);
  }
  const channels = [0, 2, 4].map((offset) => {
    const srgb = parseInt(normalized.slice(offset, offset + 2), 16) / 255;
    return srgb <= 0.03928 ? srgb / 12.92 : ((srgb + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * channels[0] + 0.7152 * channels[1] + 0.0722 * channels[2];
}

/** Compute WCAG 2.1 contrast ratio between two hex sRGB colors. */
function contrastRatio(fgHex: string, bgHex: string): number {
  const l1 = relativeLuminance(fgHex);
  const l2 = relativeLuminance(bgHex);
  const lighter = Math.max(l1, l2);
  const darker = Math.min(l1, l2);
  return (lighter + 0.05) / (darker + 0.05);
}

/** Parse a rem or px CSS length into pixels (assuming standard 16px root). */
function parseLengthPx(value: string): number {
  const rem = /^([0-9.]+)rem$/.exec(value.trim());
  if (rem) return parseFloat(rem[1]) * 16;
  const px = /^([0-9.]+)px$/.exec(value.trim());
  if (px) return parseFloat(px[1]);
  throw new Error(`Unsupported font-size token value: ${value}`);
}

const lightTokens = extractBlockTokens(indexCss, /:root\s*\{([\s\S]*?)\n\}/);
const darkOverrides = extractBlockTokens(
  indexCss,
  /\.dark,\s*\n:root\[data-theme="dark"\]\s*\{([\s\S]*?)\n\}/,
);
const darkTokens: TokenMap = { ...lightTokens, ...darkOverrides };

interface ContrastCase {
  label: string;
  theme: 'light' | 'dark';
  fg: string;
  bg: string;
  minRatio: number;
}

/** All 25 passing WCAG 2.1 sRGB pairs from SPEC.md section 2.2 (pair #15 is tested
 *  separately as decorative-only #CC8B2D, making 26 total audited pairs). */
const WCAG_PASSING_PAIRS: readonly ContrastCase[] = [
  // Light theme (14 passing pairs)
  { label: 'light ink / page-canvas', theme: 'light', fg: '--ink', bg: '--page-canvas', minRatio: 4.5 },
  { label: 'light ink / surface', theme: 'light', fg: '--ink', bg: '--surface', minRatio: 4.5 },
  { label: 'light ink / surface-soft', theme: 'light', fg: '--ink', bg: '--surface-soft', minRatio: 4.5 },
  { label: 'light ink-muted / page-canvas', theme: 'light', fg: '--ink-muted', bg: '--page-canvas', minRatio: 4.5 },
  { label: 'light ink-muted / surface', theme: 'light', fg: '--ink-muted', bg: '--surface', minRatio: 4.5 },
  { label: 'light status-ask-ink / page-canvas', theme: 'light', fg: '--status-ask-ink', bg: '--page-canvas', minRatio: 4.5 },
  { label: 'light status-ask-ink / surface', theme: 'light', fg: '--status-ask-ink', bg: '--surface', minRatio: 4.5 },
  { label: 'light status-ask-ink / status-ask-bg', theme: 'light', fg: '--status-ask-ink', bg: '--status-ask-bg', minRatio: 4.5 },
  { label: 'light status-allow-ink / status-allow-bg', theme: 'light', fg: '--status-allow-ink', bg: '--status-allow-bg', minRatio: 4.5 },
  { label: 'light status-block-ink / status-block-bg', theme: 'light', fg: '--status-block-ink', bg: '--status-block-bg', minRatio: 4.5 },
  { label: 'light btn-primary-fg / btn-primary-bg', theme: 'light', fg: '--btn-primary-fg', bg: '--btn-primary-bg', minRatio: 4.5 },
  { label: 'light border-control / surface', theme: 'light', fg: '--border-control', bg: '--surface', minRatio: 3.0 },
  { label: 'light border-control / page-canvas', theme: 'light', fg: '--border-control', bg: '--page-canvas', minRatio: 3.0 },
  { label: 'light focus-ring / surface', theme: 'light', fg: '--focus-ring', bg: '--surface', minRatio: 3.0 },

  // Dark theme (11 passing pairs)
  { label: 'dark ink / page-canvas', theme: 'dark', fg: '--ink', bg: '--page-canvas', minRatio: 4.5 },
  { label: 'dark ink / surface', theme: 'dark', fg: '--ink', bg: '--surface', minRatio: 4.5 },
  { label: 'dark ink / surface-raised', theme: 'dark', fg: '--ink', bg: '--surface-raised', minRatio: 4.5 },
  { label: 'dark ink-muted / surface', theme: 'dark', fg: '--ink-muted', bg: '--surface', minRatio: 4.5 },
  { label: 'dark status-ask-ink / page-canvas', theme: 'dark', fg: '--status-ask-ink', bg: '--page-canvas', minRatio: 4.5 },
  { label: 'dark status-ask-ink / status-ask-bg', theme: 'dark', fg: '--status-ask-ink', bg: '--status-ask-bg', minRatio: 4.5 },
  { label: 'dark status-allow-ink / status-allow-bg', theme: 'dark', fg: '--status-allow-ink', bg: '--status-allow-bg', minRatio: 4.5 },
  { label: 'dark status-block-ink / status-block-bg', theme: 'dark', fg: '--status-block-ink', bg: '--status-block-bg', minRatio: 4.5 },
  { label: 'dark btn-primary-fg / btn-primary-bg', theme: 'dark', fg: '--btn-primary-fg', bg: '--btn-primary-bg', minRatio: 4.5 },
  { label: 'dark border-control / surface', theme: 'dark', fg: '--border-control', bg: '--surface', minRatio: 3.0 },
  { label: 'dark focus-ring / surface', theme: 'dark', fg: '--focus-ring', bg: '--surface', minRatio: 3.0 },
];

describe('Theme-DevSec-DuDuClaw design token contract', () => {
  it.each(WCAG_PASSING_PAIRS)(
    'meets WCAG 2.1 contrast floor for $label (>= $minRatio:1)',
    ({ theme, fg, bg, minRatio }) => {
      const tokens = theme === 'light' ? lightTokens : darkTokens;
      const fgHex = resolveToken(fg, tokens);
      const bgHex = resolveToken(bg, tokens);
      const ratio = contrastRatio(fgHex, bgHex);
      expect(ratio, `${fg} (${fgHex}) on ${bg} (${bgHex}) = ${ratio.toFixed(2)}:1`).toBeGreaterThanOrEqual(minRatio);
    },
  );

  it('keeps decorative amber #CC8B2D out of light-mode text and warning tokens (pair #15)', () => {
    const decorAmber = resolveToken('--dt-amber-decor', lightTokens).toUpperCase();
    const whiteSurface = resolveToken('--surface', lightTokens);
    expect(decorAmber).toBe('#CC8B2D');
    expect(contrastRatio(decorAmber, whiteSurface)).toBeLessThan(4.5);

    for (const textToken of ['--warning', '--status-ask-ink', '--ink', '--foreground', '--muted-foreground']) {
      const resolved = resolveToken(textToken, lightTokens).toUpperCase();
      expect(resolved).not.toBe('#CC8B2D');
      expect(contrastRatio(resolved, whiteSurface)).toBeGreaterThanOrEqual(4.5);
    }
  });

  it('maps MDS semantic warning, input, and ring tokens to WCAG-verified values in both themes', () => {
    expect(resolveToken('--warning', lightTokens).toUpperCase()).toBe('#8A5A10');
    expect(resolveToken('--warning', darkTokens).toUpperCase()).toBe('#E0A54F');
    expect(resolveToken('--input', lightTokens).toUpperCase()).toBe('#767E87');
    expect(resolveToken('--input', darkTokens).toUpperCase()).toBe('#6E8AA8');
    expect(resolveToken('--ring', lightTokens).toUpperCase()).toBe('#0C7580');
    expect(resolveToken('--ring', darkTokens).toUpperCase()).toBe('#5AC2CC');

    expect(contrastRatio(resolveToken('--warning', lightTokens), resolveToken('--surface', lightTokens))).toBeGreaterThanOrEqual(4.5);
    expect(contrastRatio(resolveToken('--warning', lightTokens), resolveToken('--page-canvas', lightTokens))).toBeGreaterThanOrEqual(4.5);
    expect(contrastRatio(resolveToken('--input', lightTokens), resolveToken('--surface', lightTokens))).toBeGreaterThanOrEqual(3.0);
    expect(contrastRatio(resolveToken('--input', darkTokens), resolveToken('--surface', darkTokens))).toBeGreaterThanOrEqual(3.0);
  });
});

describe('index.css hygiene, typography floor, and runtime compatibility', () => {
  it('removes universal wildcard transition rules outside prefers-reduced-motion (F-01)', () => {
    const clean = stripCssComments(indexCss);
    const withoutReducedMotion = clean.replace(
      /@media\s*\(\s*prefers-reduced-motion\s*:\s*reduce\s*\)\s*\{[\s\S]*?\n\}/g,
      '',
    );
    expect(withoutReducedMotion).not.toMatch(/\*\s*\{[^}]*transition/);
    expect(clean).toMatch(/@media\s*\(\s*prefers-reduced-motion\s*:\s*reduce\s*\)/);
    expect(clean).toMatch(/\.console-transition\s*\{/);
  });

  it('wraps global base element and :focus-visible rules inside @layer base so Tailwind v4 utilities win', () => {
    const clean = stripCssComments(indexCss);
    const layerBaseMatch = /@layer\s+base\s*\{/.exec(clean);
    expect(layerBaseMatch).not.toBeNull();
    const layerBaseStart = layerBaseMatch!.index;

    // Walk balanced braces to extract the exact @layer base { ... } block.
    const openBrace = clean.indexOf('{', layerBaseStart);
    expect(openBrace).toBeGreaterThan(-1);
    let depth = 0;
    let closeBrace = -1;
    for (let i = openBrace; i < clean.length; i++) {
      if (clean[i] === '{') depth++;
      else if (clean[i] === '}') {
        depth--;
        if (depth === 0) {
          closeBrace = i;
          break;
        }
      }
    }
    expect(closeBrace).toBeGreaterThan(openBrace);

    const layerBaseBody = clean.slice(openBrace + 1, closeBrace);
    const outsideLayerBase = clean.slice(0, layerBaseStart) + clean.slice(closeBrace + 1);

    // Base element rules and :focus-visible MUST live inside @layer base.
    expect(layerBaseBody).toMatch(/\bhtml\s*\{/);
    expect(layerBaseBody).toMatch(/\bbody\s*\{/);
    expect(layerBaseBody).toMatch(/\bh1,\s*h2,\s*h3\s*\{/);
    expect(layerBaseBody).toMatch(/:focus-visible\s*\{[^}]*outline:\s*2px solid var\(--focus-ring\)/);
    expect(layerBaseBody).toMatch(/::selection\s*\{/);

    // Zero unlayered global base element or :focus-visible selectors outside @layer base.
    expect(outsideLayerBase).not.toMatch(/:focus-visible\b/);
    expect(outsideLayerBase).not.toMatch(/(^|\n)\s*html\s*\{/);
    expect(outsideLayerBase).not.toMatch(/(^|\n)\s*body\s*\{/);
    expect(outsideLayerBase).not.toMatch(/(^|\n)\s*h1,\s*h2,\s*h3\s*\{/);
    expect(outsideLayerBase).not.toMatch(/(^|\n)\s*::selection\s*\{/);
  });

  it('contains zero legacy Calm Glass / Liquid Glass remnants and zero CJK comments', () => {
    expect(indexCss).not.toMatch(/Calm Glass|Liquid Glass|Soft Play|--app-bg|--glass-|--panel-|--inbox-approval/);
    expect(indexCss).not.toMatch(/[\u4e00-\u9fff]/);
  });

  it('declares console typography floor tokens (>= 14px body, >= 13px meta) and tabular-nums utilities', () => {
    expect(parseLengthPx(resolveToken('--fs-title', lightTokens))).toBeGreaterThanOrEqual(20);
    expect(parseLengthPx(resolveToken('--fs-sub', lightTokens))).toBeGreaterThanOrEqual(15);
    expect(parseLengthPx(resolveToken('--fs-body', lightTokens))).toBeGreaterThanOrEqual(14);
    expect(parseLengthPx(resolveToken('--fs-meta', lightTokens))).toBeGreaterThanOrEqual(13);

    const clean = stripCssComments(indexCss);
    expect(clean).toMatch(/\.tabular-num,\s*\n?\[data-numeric="true"\]\s*\{\s*font-variant-numeric:\s*tabular-nums;/);
    expect(clean).toContain('"Uncut Sans"');
  });

  it('preserves active runtime component classes and feature tokens without regressions', () => {
    const clean = stripCssComments(indexCss);
    const requiredClasses = [
      '.mascot-overlay-body',
      '.page-enter',
      '.glyph-replying',
      '.glyph-consolidate',
      '.glyph-approval-ring',
      '.animate-fade-up',
      '.animate-badge-pop',
      '.confetti-piece',
      '.dudu-hop',
      '.dudu-placard',
      '.character-eyes',
      '.animate-in',
      '.animate-out',
      '.nav-progress-sweep',
      '.mds-step-fade',
      '.mds-badge-pop',
      '.mds-check-draw',
    ];
    for (const selector of requiredClasses) {
      expect(clean, `missing active class ${selector}`).toContain(selector);
    }

    const requiredRuntimeTokens = [
      '--agent-1a',
      '--agent-10b',
      '--character-ink',
      '--character-bubble',
      '--status-agent-running',
      '--status-task-icon-done',
      '--status-task-done',
      '--status-error',
      '--xp',
      '--coin',
      '--shadow-pop',
      '--surface-border-strong',
    ];
    for (const token of requiredRuntimeTokens) {
      expect(lightTokens[token], `missing runtime token ${token}`).toBeDefined();
    }
  });
});

describe('Governance views typography floor and tabular-nums (F-03 / F-07)', () => {
  const governanceFiles = [
    'pages/agent-form/ToolPermissionMatrix.tsx',
    'components/inbox/ApprovalDetailPanel.tsx',
    'components/inbox/InboxRow.tsx',
    'components/inbox/AgentFileChangeFacts.tsx',
    'components/inbox/InstallDetailPanel.tsx',
    'pages/InboxPage.tsx',
    'components/task/GoalLoopPanel.tsx',
  ];

  it.each(governanceFiles)('has zero 10px/11px micro-text classes in %s', (relPath) => {
    const content = readFileSync(path.join(WEB_SRC_ROOT, relPath), 'utf8');
    expect(content).not.toMatch(/text-\[(?:10|11)px\]/);
  });

  it('applies tabular-nums to GoalSpend in GoalsPage.tsx', () => {
    const content = readFileSync(path.join(WEB_SRC_ROOT, 'pages/GoalsPage.tsx'), 'utf8');
    expect(content).toMatch(/function GoalSpend[\s\S]*?tabular-nums/);
  });
});

describe('Theme synchronization (.dark class and data-theme attribute)', () => {
  afterEach(() => {
    document.documentElement.classList.remove('dark');
    document.documentElement.removeAttribute('data-theme');
  });

  it('syncs both .dark class and data-theme attribute when switching themes', () => {
    applyTheme('dark');
    expect(document.documentElement.classList.contains('dark')).toBe(true);
    expect(document.documentElement.getAttribute('data-theme')).toBe('dark');

    applyTheme('light');
    expect(document.documentElement.classList.contains('dark')).toBe(false);
    expect(document.documentElement.getAttribute('data-theme')).toBe('light');
  });
});
