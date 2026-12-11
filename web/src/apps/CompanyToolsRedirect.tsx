import { Navigate, useLocation } from 'react-router';

/** Keep legacy bookmarks usable while preserving unrelated URL state. */
export function CompanyToolsRedirect({ tab, view }: { tab?: 'tools' | 'keys' | 'odoo'; view?: 'catalog' }) {
  const location = useLocation();
  const params = new URLSearchParams(location.search);
  const oldTab = params.get('tab');
  if (tab) {
    params.set('tab', tab);
  } else if (oldTab !== null) {
    switch (oldTab) {
      case 'google':
      case 'odoo':
      case 'keys':
      case 'identity':
        break;
      default:
        params.set('tab', 'tools');
    }
  }
  if (view) {
    params.set('view', view);
    // A stale tab must not hide the catalog requested by this alias.
    params.delete('tab');
  }
  const search = params.toString();
  return <Navigate to={{ pathname: '/manage/tools', search: search ? `?${search}` : '', hash: location.hash }} replace />;
}
