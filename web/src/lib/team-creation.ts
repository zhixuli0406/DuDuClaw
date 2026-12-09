export interface TeamCreationStep {
  agent: string;
  status: 'created' | 'rolled_back' | 'cleanup_pending' | 'failed' | 'skipped';
  error_code?: string | null;
}

export interface TeamCreationResult {
  success: boolean;
  steps?: TeamCreationStep[];
}
