import { describe, it, expect } from 'vitest';
import { missingRequiredEnv, requiredEnvPayload, unmaskedEnv } from './RequiredEnvFields';

describe('required env helpers', () => {
  it('never echoes the masked status words back', () => {
    expect(unmaskedEnv({ A: 'set', B: 'not_set', C: 'reference', D: '/srv/data' })).toEqual({ D: '/srv/data' });
  });
  it('lists missing names and trims the payload', () => {
    expect(missingRequiredEnv(['K1', 'K2'], { K1: ' x ', K2: '  ' })).toEqual(['K2']);
    expect(requiredEnvPayload(['K1'], { K1: ' x ', OTHER: 'y' })).toEqual({ K1: 'x' });
  });
});

