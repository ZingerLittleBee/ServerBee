import i18next from 'i18next'

const MAX_FORMATTER_CACHE_ENTRIES = 64
const formatterCache = new Map<string, Intl.DateTimeFormat>()

const DEFAULT_DATE_TIME_FIELDS: Intl.DateTimeFormatOptions = {
  year: 'numeric',
  month: 'numeric',
  day: 'numeric',
  hour: 'numeric',
  minute: 'numeric',
  second: 'numeric'
}

const DEFAULT_DATE_ONLY_FIELDS: Intl.DateTimeFormatOptions = {
  year: 'numeric',
  month: 'numeric',
  day: 'numeric'
}

function hasAnyDateTimeComponent(opts: Intl.DateTimeFormatOptions): boolean {
  return (
    opts.dateStyle !== undefined ||
    opts.timeStyle !== undefined ||
    opts.weekday !== undefined ||
    opts.year !== undefined ||
    opts.month !== undefined ||
    opts.day !== undefined ||
    opts.dayPeriod !== undefined ||
    opts.hour !== undefined ||
    opts.minute !== undefined ||
    opts.second !== undefined ||
    opts.fractionalSecondDigits !== undefined
  )
}

function hasAnyDateComponent(opts: Intl.DateTimeFormatOptions): boolean {
  return (
    opts.dateStyle !== undefined ||
    opts.timeStyle !== undefined ||
    opts.weekday !== undefined ||
    opts.year !== undefined ||
    opts.month !== undefined ||
    opts.day !== undefined
  )
}

function buildOptionsKey(locale: string, opts: Intl.DateTimeFormatOptions): string {
  const keys = Object.keys(opts)
  if (keys.length === 0) {
    return `${locale}|`
  }
  keys.sort()
  let key = locale
  for (const k of keys) {
    const val = (opts as Record<string, unknown>)[k]
    if (val !== undefined) {
      key += `|${k}=${String(val)}`
    }
  }
  return key
}

function getDateTimeFormatter(locale: string, opts: Intl.DateTimeFormatOptions): Intl.DateTimeFormat {
  const key = buildOptionsKey(locale, opts)
  const cached = formatterCache.get(key)
  if (cached) {
    return cached
  }
  const formatter = new Intl.DateTimeFormat(locale, opts)
  if (formatterCache.size >= MAX_FORMATTER_CACHE_ENTRIES) {
    const oldestKey = formatterCache.keys().next().value
    if (oldestKey !== undefined) {
      formatterCache.delete(oldestKey)
    }
  }
  formatterCache.set(key, formatter)
  return formatter
}

/**
 * Map the active app language (from the i18n language switcher) to a BCP-47
 * locale for Intl / toLocale* date formatting. Without this, dates fall back to
 * the browser locale (or a hardcoded 'en-US'), so a user viewing the app in
 * Chinese with an en-US browser sees mismatched US-style dates. Reading the
 * i18next singleton keeps these plain helpers usable outside React while still
 * tracking the current language (components re-render on switch via useTranslation).
 */
export function activeLocale(): string {
  const lang = i18next.resolvedLanguage ?? i18next.language ?? 'en'
  return lang.startsWith('zh') ? 'zh-CN' : 'en-US'
}

export function formatDate(date: Date | string | number | undefined, opts: Intl.DateTimeFormatOptions = {}) {
  if (!date) {
    return ''
  }

  try {
    const resolvedOpts: Intl.DateTimeFormatOptions = {
      month: opts.month ?? 'long',
      day: opts.day ?? 'numeric',
      year: opts.year ?? 'numeric',
      ...opts
    }
    return getDateTimeFormatter(activeLocale(), resolvedOpts).format(new Date(date))
  } catch (_err) {
    return ''
  }
}

/** Date only, in the active locale. Drop-in for a bare `.toLocaleDateString()`. */
export function formatDateShort(
  date: Date | string | number | null | undefined,
  opts: Intl.DateTimeFormatOptions = {}
) {
  if (date == null) {
    return ''
  }

  try {
    const parsed = date instanceof Date ? date : new Date(date)
    if (Number.isNaN(parsed.getTime())) {
      return 'Invalid Date'
    }
    const resolvedOpts = hasAnyDateComponent(opts) ? opts : { ...DEFAULT_DATE_ONLY_FIELDS, ...opts }
    return getDateTimeFormatter(activeLocale(), resolvedOpts).format(parsed)
  } catch (_err) {
    return ''
  }
}

/** Date + time, in the active locale. Drop-in for a bare `.toLocaleString()`. */
export function formatDateTime(date: Date | string | number | null | undefined, opts: Intl.DateTimeFormatOptions = {}) {
  if (date == null) {
    return ''
  }

  try {
    const parsed = date instanceof Date ? date : new Date(date)
    if (Number.isNaN(parsed.getTime())) {
      return 'Invalid Date'
    }
    const resolvedOpts = hasAnyDateTimeComponent(opts) ? opts : { ...DEFAULT_DATE_TIME_FIELDS, ...opts }
    return getDateTimeFormatter(activeLocale(), resolvedOpts).format(parsed)
  } catch (_err) {
    return ''
  }
}
