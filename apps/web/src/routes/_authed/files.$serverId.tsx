import { createFileRoute } from '@tanstack/react-router'
import { FilesPage } from './files-page'

export const Route = createFileRoute('/_authed/files/$serverId')({
  component: FilesPage,
  validateSearch: (search: Record<string, unknown>) => ({
    path: (typeof search.path === 'string' && search.path) || '/'
  })
})
