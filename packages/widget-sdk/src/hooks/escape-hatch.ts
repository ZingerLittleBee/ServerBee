import {
  type QueryKey,
  type UseMutationResult,
  type UseQueryResult,
  useMutation,
  useQuery,
  useQueryClient
} from '@tanstack/react-query'

export async function request<T>(method: string, path: string, body?: unknown): Promise<T> {
  const hasBody = body !== undefined
  const res = await fetch(path, {
    method,
    credentials: 'include',
    headers: hasBody ? { 'content-type': 'application/json' } : undefined,
    body: hasBody ? JSON.stringify(body) : undefined
  })
  if (!res.ok) {
    throw new Error(`${method} ${path}: ${res.status}`)
  }
  if (res.status === 204 || res.status === 205) {
    return undefined as T
  }
  const text = await res.text()
  if (text.trim().length === 0) {
    return undefined as T
  }
  const json: unknown = JSON.parse(text)
  return json && typeof json === 'object' && 'data' in json ? (json as { data: T }).data : (json as T)
}

export function useApiQuery<T>(
  path: string,
  opts?: {
    params?: Record<string, string | number | undefined>
    enabled?: boolean
  }
): UseQueryResult<T> {
  const params = opts?.params
  // Sort entries by key so the resulting URL — and therefore the React Query
  // cache key — is stable regardless of the order callers pass params in.
  const sortedEntries = params
    ? Object.entries(params)
        .filter(([, v]) => v !== undefined)
        .map(([k, v]) => [k, String(v)] as [string, string])
        .sort(([a], [b]) => a.localeCompare(b))
    : []
  const url = sortedEntries.length > 0 ? `${path}?${new URLSearchParams(sortedEntries).toString()}` : path
  return useQuery<T>({
    queryKey: ['widget-api', url],
    queryFn: () => request<T>('GET', url),
    enabled: opts?.enabled
  })
}

export function useApiMutation<TRes, TReq = void>(
  method: string,
  path: string,
  opts?: { invalidateQueryKeys?: readonly QueryKey[] }
): UseMutationResult<TRes, Error, TReq> {
  const queryClient = useQueryClient()
  return useMutation<TRes, Error, TReq>({
    mutationFn: (body) => request<TRes>(method, path, body),
    onSuccess: () => {
      for (const queryKey of opts?.invalidateQueryKeys ?? []) {
        queryClient.invalidateQueries({ queryKey }).catch(() => undefined)
      }
    }
  })
}
