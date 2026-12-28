import { fireEvent, render, screen, waitFor } from '@testing-library/react'
import type { ReactNode } from 'react'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import type { FileEntry } from '@/hooks/use-file-api'
import { FilePreview } from './file-preview'

const mockRefetchStat = vi.fn()
const mockWriteMutate = vi.fn()
const mockToastError = vi.fn()
const mockToastSuccess = vi.fn()

vi.mock('react-i18next', () => ({
  useTranslation: () => ({
    t: (key: string) => key
  })
}))

vi.mock('sonner', () => ({
  toast: {
    error: (...args: unknown[]) => mockToastError(...args),
    success: (...args: unknown[]) => mockToastSuccess(...args)
  }
}))

vi.mock('@/hooks/use-file-api', () => ({
  useFileRead: () => ({
    data: 'initial content',
    error: null,
    isError: false,
    isLoading: false
  }),
  useFileStat: () => ({
    refetch: mockRefetchStat
  }),
  useFileWriteMutation: () => ({
    isPending: false,
    mutate: mockWriteMutate
  }),
  useStartDownloadMutation: () => ({
    isPending: false,
    mutate: vi.fn()
  })
}))

vi.mock('@/components/file/file-editor', () => ({
  FileEditor: ({
    content,
    editorRef,
    onSave
  }: {
    content: string
    editorRef: { current: { getValue: () => string } | null }
    onSave?: (val: string) => void
  }) => {
    editorRef.current = { getValue: () => `${content} edited` }
    return (
      <button data-testid="editor-save" onClick={() => onSave?.(`${content} edited`)} type="button">
        trigger save
      </button>
    )
  }
}))

vi.mock('@/components/ui/dialog', () => ({
  Dialog: ({ children, open }: { children?: ReactNode; open?: boolean }) =>
    open ? <div data-testid="conflict-dialog">{children}</div> : null,
  DialogContent: ({ children }: { children?: ReactNode }) => <div>{children}</div>,
  DialogFooter: ({ children }: { children?: ReactNode }) => <div>{children}</div>,
  DialogHeader: ({ children }: { children?: ReactNode }) => <div>{children}</div>,
  DialogTitle: ({ children }: { children?: ReactNode }) => <h2>{children}</h2>
}))

const sampleEntry: FileEntry = {
  file_type: 'File',
  group: 'root',
  modified: 1_700_000_000,
  name: 'config.yaml',
  owner: 'root',
  path: '/etc/config.yaml',
  permissions: '0644',
  size: 128
}

describe('FilePreview save conflict detection', () => {
  beforeEach(() => {
    vi.clearAllMocks()
  })

  it('aborts save and surfaces error when stat refetch fails with undefined data', async () => {
    mockRefetchStat.mockResolvedValue({
      data: undefined,
      error: new Error('Agent disconnected'),
      isError: true
    })

    render(<FilePreview entry={sampleEntry} serverId="srv-1" />)
    fireEvent.click(screen.getByTestId('editor-save'))

    await waitFor(() => {
      expect(mockToastError).toHaveBeenCalledWith('Agent disconnected')
    })
    expect(mockWriteMutate).not.toHaveBeenCalled()
    expect(screen.queryByTestId('conflict-dialog')).not.toBeInTheDocument()
  })

  it('aborts save when stat refetch fails even if stale cached stat matches loaded modified time', async () => {
    mockRefetchStat.mockResolvedValue({
      data: { ...sampleEntry, modified: sampleEntry.modified },
      error: new Error('Stat timeout'),
      isError: true
    })

    render(<FilePreview entry={sampleEntry} serverId="srv-1" />)
    fireEvent.click(screen.getByTestId('editor-save'))

    await waitFor(() => {
      expect(mockToastError).toHaveBeenCalledWith('Stat timeout')
    })
    expect(mockWriteMutate).not.toHaveBeenCalled()
  })

  it('saves immediately when stat refetch succeeds with unchanged modified timestamp', async () => {
    mockRefetchStat.mockResolvedValue({
      data: { ...sampleEntry, modified: sampleEntry.modified },
      error: null,
      isError: false
    })

    render(<FilePreview entry={sampleEntry} serverId="srv-1" />)
    fireEvent.click(screen.getByTestId('editor-save'))

    await waitFor(() => {
      expect(mockWriteMutate).toHaveBeenCalledWith(
        { content: 'initial content edited', path: '/etc/config.yaml' },
        expect.any(Object)
      )
    })
  })

  it('opens conflict dialog when remote modified timestamp changed and overwrites only on confirmation', async () => {
    mockRefetchStat.mockResolvedValue({
      data: { ...sampleEntry, modified: sampleEntry.modified + 60 },
      error: null,
      isError: false
    })

    render(<FilePreview entry={sampleEntry} serverId="srv-1" />)
    fireEvent.click(screen.getByTestId('editor-save'))

    await waitFor(() => {
      expect(screen.getByTestId('conflict-dialog')).toBeInTheDocument()
    })
    expect(mockWriteMutate).not.toHaveBeenCalled()

    fireEvent.click(screen.getByRole('button', { name: 'overwrite' }))
    expect(mockWriteMutate).toHaveBeenCalledWith(
      { content: 'initial content edited', path: '/etc/config.yaml' },
      expect.any(Object)
    )
  })
})
