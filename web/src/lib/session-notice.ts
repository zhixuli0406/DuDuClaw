/** Closed notice kinds; unknown server values never become translation keys. */
export function noticeLabelId(kind: string | null | undefined): string | undefined {
  switch (kind) {
    case 'owner_question': return 'ownerAsk.noticeQuestion';
    case 'owner_answer': return 'ownerAsk.noticeAnswer';
    case 'scheduled_result': return 'chat.notice.scheduledResult';
    case 'reminder': return 'chat.notice.reminder';
    case 'proactive': return 'chat.notice.proactive';
    case 'employee_notice': return 'chat.notice.employeeNotice';
    case 'agent_message': return 'chat.notice.agentMessage';
    case 'continued_from': return 'chat.notice.continuedFrom';
    default: return undefined;
  }
}

/** Extract the projected schedule name, retaining mask parts as masks. */
export function noticeNameParts<T extends { t: string; v?: string }>(kind: string | null | undefined, parts: readonly T[]): T[] {
  if (kind !== 'scheduled_result') return [];
  const name: T[] = [];
  for (const part of parts) {
    if (part.t === 'text' && typeof part.v === 'string') {
      const separator = part.v.indexOf('\n\n');
      if (separator >= 0) {
        if (separator > 0) name.push({ ...part, v: part.v.slice(0, separator) });
        return name;
      }
    }
    name.push(part);
  }
  return [];
}

export function noticeName(kind: string | null | undefined, content: string): string {
  return noticeNameParts(kind, [{ t: 'text', v: content }]).map(part => part.v).join('');
}
