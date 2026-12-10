import { describe, expect, it } from 'vitest';

const sources = import.meta.glob('../**/*.{ts,tsx}', {
  eager: true, query: '?raw', import: 'default',
}) as Record<string, string>;

describe('company tools link migration', () => {
  it('keeps the old integration path only in its redirect declaration', () => {
    const legacyPath = ['', 'manage', 'integrations'].join('/');
    const occurrences = Object.entries(sources).flatMap(([file, source]) =>
      source.split('\n').filter(line => line.includes(legacyPath)).map(line => ({ file, line: line.trim() })),
    );
    expect(occurrences).toEqual([{
      file: '../App.tsx',
      line: `<Route path="${legacyPath}" element={<CompanyToolsRedirect />} />`,
    }]);
  });
});
