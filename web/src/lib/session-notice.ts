/** Closed notice kinds; unknown server values never become translation keys. */
export function noticeLabelId(kind: string | null | undefined): string | undefined {
  switch (kind) {
    case 'scheduled_result': return 'chat.notice.scheduledResult';
    case 'reminder': return 'chat.notice.reminder';
    case 'proactive': return 'chat.notice.proactive';
    case 'employee_notice': return 'chat.notice.employeeNotice';
    case 'agent_message': return 'chat.notice.agentMessage';
    case 'continued_from': return 'chat.notice.continuedFrom';
    default: return undefined;
  }
}
