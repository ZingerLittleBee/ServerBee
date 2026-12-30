import { createFileRoute } from '@tanstack/react-router'
import { TasksPage } from './tasks-page'

export const Route = createFileRoute('/_authed/settings/tasks')({
  component: TasksPage
})
