class ApiError extends Error {
  status: number
  code?: string

  constructor(message: string, status: number, code?: string) {
    super(message)
    this.name = 'ApiError'
    this.status = status
    this.code = code
  }
}

async function request<T>(
  method: string,
  path: string,
  body?: unknown,
  requestOptions?: { signal?: AbortSignal }
): Promise<T> {
  const options: RequestInit = {
    method,
    credentials: 'include',
    headers: {
      'Content-Type': 'application/json'
    }
  }

  if (body !== undefined) {
    options.body = JSON.stringify(body)
  }

  if (requestOptions?.signal) {
    options.signal = requestOptions.signal
  }

  const response = await fetch(path, options)

  if (!response.ok) {
    const text = await response.text().catch(() => response.statusText)
    let code: string | undefined
    let message = text
    try {
      const parsed = JSON.parse(text)
      code = parsed?.error?.code
      // Surface the human-readable message from the `{ error: { code, message } }`
      // envelope instead of the raw JSON body, so error UIs render a clean string.
      if (typeof parsed?.error?.message === 'string' && parsed.error.message.length > 0) {
        message = parsed.error.message
      }
    } catch {
      // body is not JSON; leave code undefined and use the raw text as the message
    }
    if (code === 'MUST_CHANGE_PASSWORD' && window.location.pathname !== '/onboarding') {
      window.location.assign('/onboarding')
    }
    throw new ApiError(message, response.status, code)
  }

  if (response.status === 204) {
    return undefined as T
  }

  const json = await response.json()
  if (json && typeof json === 'object' && 'data' in json) {
    return json.data as T
  }
  return json as T
}

export const api = {
  get: <T>(path: string, options?: { signal?: AbortSignal }) => request<T>('GET', path, undefined, options),
  post: <T>(path: string, body?: unknown) => request<T>('POST', path, body),
  put: <T>(path: string, body?: unknown) => request<T>('PUT', path, body),
  delete: <T>(path: string) => request<T>('DELETE', path)
}

export { ApiError }
