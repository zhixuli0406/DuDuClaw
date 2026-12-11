import { useState } from 'react';
import { useIntl } from 'react-intl';
import { Button, Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/mds';
import type { ConversationCarry } from '@/lib/api';
import { useConversationsStore } from '@/stores/conversations-store';

export function ContinueConversationDialog({ open, onOpenChange }: { open: boolean; onOpenChange: (open: boolean) => void }) {
  const intl = useIntl();
  const [carry, setCarry] = useState<ConversationCarry>('summary');
  const [failedCarry, setFailedCarry] = useState<ConversationCarry | null>(null);
  const continuing = useConversationsStore(s => s.continuing);
  const continueOnWeb = useConversationsStore(s => s.continueOnWeb);
  const msg = (key: string) => intl.formatMessage({ id: `continueDialog.${key}` });
  const start = async (choice: ConversationCarry) => {
    setFailedCarry(null);
    if (await continueOnWeb(choice)) onOpenChange(false);
    else setFailedCarry(choice);
  };
  const changeOpen = (next: boolean) => {
    if (!next) useConversationsStore.getState().cancelContinue();
    onOpenChange(next);
  };
  return <Dialog open={open} onOpenChange={changeOpen}>
    <DialogContent showClose={false} aria-busy={continuing}>
      <DialogHeader><DialogTitle>{msg('title')}</DialogTitle><DialogDescription>{msg('description')}</DialogDescription></DialogHeader>
      <fieldset disabled={continuing} className="space-y-3">
        <legend className="mb-2 text-sm font-medium">{msg('carry')}</legend>
        {(['summary', 'transcript'] as const).map(choice => <label key={choice} className="flex cursor-pointer items-start gap-3 rounded-lg border border-surface-border p-3 has-checked:bg-surface-selected">
          <input type="radio" name="conversation-carry" value={choice} checked={carry === choice} onChange={() => { setCarry(choice); setFailedCarry(null); }} className="mt-1 accent-primary" />
          <span><span className="block text-sm font-medium">{msg(choice)}</span><span className="mt-1 block text-sm text-muted-foreground">{msg(`${choice}Description`)}</span></span>
        </label>)}
      </fieldset>
      {failedCarry && <p role="alert" className="text-sm text-destructive">{failedCarry === 'summary' ? msg('summaryFailed') : intl.formatMessage({ id: 'ownHistory.continueError' })}</p>}
      {continuing && <p role="status" className="text-sm text-muted-foreground">{msg(carry === 'summary' ? 'summarizing' : 'starting')}</p>}
      <DialogFooter>
        <Button variant="outline" onClick={() => changeOpen(false)}>{intl.formatMessage({ id: 'common.cancel' })}</Button>
        {failedCarry === 'summary' ? <Button disabled={continuing} onClick={() => { setCarry('transcript'); void start('transcript'); }}>{msg('useTranscript')}</Button>
          : <Button disabled={continuing} onClick={() => void start(carry)}>{msg('start')}</Button>}
      </DialogFooter>
    </DialogContent>
  </Dialog>;
}
