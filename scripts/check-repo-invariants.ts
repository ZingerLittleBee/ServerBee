import { readdir, readFile } from 'node:fs/promises'
import { join, relative, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const LEGACY_DOWN_MIGRATIONS = new Set([
  'm20260312_000001_init.rs',
  'm20260312_000002_oauth.rs',
  'm20260315_000004_network_probe.rs',
  'm20260317_000005_traffic_and_scheduled_tasks.rs'
])

const LEGACY_UNREGISTERED_UTOIPA_HANDLERS = new Set([
  'docker::container_action',
  'docker::get_containers',
  'docker::get_events',
  'docker::get_info',
  'docker::get_networks',
  'docker::get_stats',
  'docker::get_volumes',
  'network_probe::create_target',
  'network_probe::delete_target',
  'network_probe::get_overview',
  'network_probe::get_server_network_anomalies',
  'network_probe::get_server_network_records',
  'network_probe::get_server_network_summary',
  'network_probe::get_server_network_targets',
  'network_probe::get_setting',
  'network_probe::list_targets',
  'network_probe::update_setting',
  'network_probe::update_target',
  'server::set_server_network_targets',
  'server_tag::get_tags',
  'server_tag::put_tags'
])

const ALLOWLISTED_WEB_OVERFLOW_FILES = new Set([
  'apps/web/src/routes/_authed/servers/$serverId/docker/components/container-logs.tsx'
])

const ALLOWLISTED_UNSAFE_METRIC_CAST_FILES = new Set([
  'apps/web/src/components/dashboard/widgets/metric-card.test.tsx',
  'apps/web/src/hooks/use-metric-series.test.ts'
])

const ALLOWLISTED_IOS_SNAKE_STRATEGY_FILES = new Set(['apps/ios/ServerBee/Services/KeychainService.swift'])

const MIGRATION_FILE_RE = /^m.*\.rs$/
const DOWN_FN_RE = /async\s+fn\s+down\s*\([^)]*\)\s*->\s*Result<\(\),\s*DbErr>\s*\{/
const OPENAPI_PATH_REF_RE = /crate::router::api::(\w+::\w+)/g
const UTOIPA_HANDLER_RE =
  /#\[utoipa::path\(\s*(get|post|put|patch|delete)\b[\s\S]*?\)\]\s*(?:#\[[^\]]*\]\s*)*(?:pub(?:\([^)]*\))?\s+)?async\s+fn\s+(\w+)/g
const ROUTE_CALL_RE = /\.route\(\s*"[^"]+"\s*,/g
const ROUTE_METHOD_HANDLER_RE = /\b(get|post|put|patch|delete)\(\s*([a-z_][a-z0-9_]*)\s*\)/g
const RUST_CAP_BIT_RE = /pub\s+const\s+(CAP_[A-Z0-9_]+)\s*:\s*u32\s*=\s*1\s*<<\s*(\d+)\s*;/g
const RUST_CAP_DEFAULT_RE = /pub\s+const\s+CAP_DEFAULT\s*:\s*u32\s*=\s*([\s\S]*?);/
const CAP_TOKEN_RE = /CAP_[A-Z0-9_]+/g
const LINE_COMMENT_RE = /\/\/.*$/
const TS_CAP_CONST_RE = /export\s+const\s+(CAP_[A-Z0-9_]+)\s*=\s*(\d+)/g
const RAW_OVERFLOW_RE = /\boverflow-(?:y-)?auto\b/
const UNSAFE_METRIC_CAST_RE = /\}\s+as\s+(?:unknown\s+as\s+)?(?:ServerMetrics|LiveMetrics)\b/
const SWIFT_CODABLE_TYPE_RE = /(?:struct|class)\s+(\w+)[^{]*\b(?:Codable|Decodable|Encodable)\b[^{]*\{/g
const SWIFT_STORED_PROP_RE = /^\s*(?:public\s+|private\s+|internal\s+)?(?:let|var)\s+(\w+)\s*:/gm
const CAMEL_CASE_RE = /[a-z][A-Z]/
const SWIFT_SNAKE_STRATEGY_RE = /\.(?:convertToSnakeCase|convertFromSnakeCase)\b/
const FORMAT_SPECIFIER_RE = /%(?:\d+\$)?(?:lld|lf|ld|d|u|f|@|s|lu|llu)/g

function extractBraceBlock(source: string, openBraceIndex: number): string {
  let depth = 1
  let index = openBraceIndex + 1
  while (index < source.length && depth > 0) {
    const ch = source[index]
    if (ch === '{') {
      depth += 1
    } else if (ch === '}') {
      depth -= 1
    }
    index += 1
  }
  return source.slice(openBraceIndex + 1, Math.max(openBraceIndex + 1, index - 1))
}

function extractParenBlock(source: string, openParenIndex: number): string {
  let depth = 1
  let index = openParenIndex + 1
  while (index < source.length && depth > 0) {
    const ch = source[index]
    if (ch === '(') {
      depth += 1
    } else if (ch === ')') {
      depth -= 1
    }
    index += 1
  }
  return source.slice(openParenIndex + 1, Math.max(openParenIndex + 1, index - 1))
}

async function walkFiles(dir: string, predicate: (relPath: string) => boolean, root = dir): Promise<string[]> {
  let entries: Awaited<ReturnType<typeof readdir>>
  try {
    entries = await readdir(dir, { withFileTypes: true })
  } catch {
    return []
  }

  const results: string[] = []
  for (const entry of entries) {
    const fullPath = join(dir, entry.name)
    const relPath = relative(root, fullPath).replaceAll('\\', '/')
    if (entry.isDirectory()) {
      results.push(...(await walkFiles(fullPath, predicate, root)))
    } else if (entry.isFile() && predicate(relPath)) {
      results.push(fullPath)
    }
  }
  return results
}

function stripLineComments(source: string): string {
  return source
    .split('\n')
    .map((line) => line.replace(LINE_COMMENT_RE, ''))
    .join('\n')
}

export async function checkMigrations(repository: string): Promise<string[]> {
  const migrationDir = join(repository, 'crates/server/src/migration')
  let entries: string[]
  try {
    entries = (await readdir(migrationDir)).filter((name) => MIGRATION_FILE_RE.test(name)).sort()
  } catch {
    return []
  }

  const issues: string[] = []
  for (const file of entries) {
    if (LEGACY_DOWN_MIGRATIONS.has(file)) {
      continue
    }
    const source = await readFile(join(migrationDir, file), 'utf8')
    const match = DOWN_FN_RE.exec(source)
    if (!match) {
      continue
    }
    const openBraceIndex = match.index + match[0].length - 1
    const body = stripLineComments(extractBraceBlock(source, openBraceIndex)).replace(/\s+/g, '')
    if (body !== 'Ok(())') {
      issues.push(`crates/server/src/migration/${file}: migration down() must be a no-op returning Ok(())`)
    }
  }
  return issues
}

function collectMissingRouteAttributes(
  file: string,
  mod: string,
  source: string,
  localMethods: Map<string, string>,
  knownUtoipaMethods: Map<string, string>
): string[] {
  const issues: string[] = []
  for (const routeMatch of source.matchAll(ROUTE_CALL_RE)) {
    const openParenIndex = routeMatch.index + routeMatch[0].indexOf('(')
    const routeArgs = extractParenBlock(source, openParenIndex)
    for (const methodMatch of routeArgs.matchAll(ROUTE_METHOD_HANDLER_RE)) {
      const routeMethod = methodMatch[1]
      const handler = methodMatch[2]
      const utoipaMethod = localMethods.get(handler) ?? knownUtoipaMethods.get(handler)
      if (!utoipaMethod) {
        issues.push(
          `crates/server/src/router/api/${file}: routed handler ${mod}::${handler} is missing #[utoipa::path]`
        )
      } else if (utoipaMethod !== routeMethod) {
        issues.push(
          `crates/server/src/router/api/${file}: routed handler ${mod}::${handler} uses ${routeMethod}() but #[utoipa::path] declares ${utoipaMethod}`
        )
      }
    }
  }
  return issues
}

export async function checkOpenApiCoverage(repository: string): Promise<string[]> {
  const apiDir = join(repository, 'crates/server/src/router/api')
  const openapiPath = join(repository, 'crates/server/src/openapi.rs')

  let openapiSource: string
  let apiFiles: string[]
  try {
    openapiSource = await readFile(openapiPath, 'utf8')
    apiFiles = (await readdir(apiDir)).filter((name) => name.endsWith('.rs') && name !== 'mod.rs').sort()
  } catch {
    return []
  }

  const registered = new Set([...openapiSource.matchAll(OPENAPI_PATH_REF_RE)].map((match) => match[1]))
  const fileSources = new Map<string, string>()
  const moduleUtoipaMethods = new Map<string, Map<string, string>>()
  const allUtoipaMethods = new Map<string, string>()

  for (const file of apiFiles) {
    const mod = file.slice(0, -3)
    const source = await readFile(join(apiDir, file), 'utf8')
    fileSources.set(file, source)
    const utoipaMethods = new Map<string, string>()
    for (const match of source.matchAll(UTOIPA_HANDLER_RE)) {
      utoipaMethods.set(match[2], match[1])
      allUtoipaMethods.set(match[2], match[1])
    }
    moduleUtoipaMethods.set(mod, utoipaMethods)
  }

  const issues: string[] = []
  for (const file of apiFiles) {
    const mod = file.slice(0, -3)
    const source = fileSources.get(file) ?? ''
    const utoipaMethods = moduleUtoipaMethods.get(mod) ?? new Map<string, string>()

    for (const handler of utoipaMethods.keys()) {
      const fqName = `${mod}::${handler}`
      if (!(registered.has(fqName) || LEGACY_UNREGISTERED_UTOIPA_HANDLERS.has(fqName))) {
        issues.push(
          `crates/server/src/router/api/${file}: #[utoipa::path] handler ${fqName} is missing from openapi.rs`
        )
      }
    }

    issues.push(...collectMissingRouteAttributes(file, mod, source, utoipaMethods, allUtoipaMethods))
  }

  return issues
}

export async function checkCapabilityBitsSync(repository: string): Promise<string[]> {
  const constantsPath = join(repository, 'crates/common/src/constants.rs')
  const generatedPath = join(repository, 'apps/web/src/lib/capability-bits.generated.ts')

  let constantsSource: string
  let generatedSource: string
  try {
    constantsSource = await readFile(constantsPath, 'utf8')
    generatedSource = await readFile(generatedPath, 'utf8')
  } catch {
    return []
  }

  const rustBits = new Map<string, number>()
  for (const match of constantsSource.matchAll(RUST_CAP_BIT_RE)) {
    rustBits.set(match[1], 2 ** Number(match[2]))
  }

  const defaultMatch = RUST_CAP_DEFAULT_RE.exec(constantsSource)
  if (defaultMatch) {
    const uniqueDefaults = new Set([...defaultMatch[1].matchAll(CAP_TOKEN_RE)].map((token) => token[0]))
    let computedDefault = 0
    for (const name of uniqueDefaults) {
      computedDefault += rustBits.get(name) ?? 0
    }
    rustBits.set('CAP_DEFAULT', computedDefault)
  }

  const tsBits = new Map<string, number>()
  for (const match of generatedSource.matchAll(TS_CAP_CONST_RE)) {
    tsBits.set(match[1], Number(match[2]))
  }

  const issues: string[] = []
  for (const [name, value] of rustBits) {
    const tsValue = tsBits.get(name)
    if (tsValue !== value) {
      issues.push(
        `apps/web/src/lib/capability-bits.generated.ts: ${name} is ${tsValue ?? 'missing'}, expected ${value} (run bun --filter @serverbee/web generate:capabilities)`
      )
    }
  }
  for (const name of tsBits.keys()) {
    if (!rustBits.has(name)) {
      issues.push(
        `apps/web/src/lib/capability-bits.generated.ts: stale capability constant ${name} not in crates/common/src/constants.rs`
      )
    }
  }

  return issues
}

export async function checkWebScrollArea(repository: string): Promise<string[]> {
  const webSrc = join(repository, 'apps/web/src')
  const files = await walkFiles(webSrc, (rel) => rel.endsWith('.tsx') && !rel.endsWith('.test.tsx'), repository)
  const issues: string[] = []

  for (const fullPath of files) {
    const relPath = relative(repository, fullPath).replaceAll('\\', '/')
    if (
      relPath.startsWith('apps/web/src/components/ui/') ||
      relPath.startsWith('apps/web/src/components/data-table/') ||
      ALLOWLISTED_WEB_OVERFLOW_FILES.has(relPath)
    ) {
      continue
    }
    const source = await readFile(fullPath, 'utf8')
    if (RAW_OVERFLOW_RE.test(source)) {
      issues.push(`${relPath}: use ScrollArea instead of raw overflow-y-auto/overflow-auto`)
    }
  }

  return issues
}

export async function checkUnsafeMetricCasts(repository: string): Promise<string[]> {
  const webSrc = join(repository, 'apps/web/src')
  const files = await walkFiles(webSrc, (rel) => rel.endsWith('.ts') || rel.endsWith('.tsx'), repository)
  const issues: string[] = []

  for (const fullPath of files) {
    const relPath = relative(repository, fullPath).replaceAll('\\', '/')
    if (ALLOWLISTED_UNSAFE_METRIC_CAST_FILES.has(relPath)) {
      continue
    }
    const source = await readFile(fullPath, 'utf8')
    if (UNSAFE_METRIC_CAST_RE.test(source)) {
      issues.push(`${relPath}: construct complete ServerMetrics/LiveMetrics fixtures instead of unsafe object casts`)
    }
  }

  return issues
}

export async function checkIosJsonConventions(repository: string): Promise<string[]> {
  const iosRoot = join(repository, 'apps/ios/ServerBee')
  const modelsDir = join(iosRoot, 'Models')
  const issues: string[] = []

  const modelFiles = await walkFiles(modelsDir, (rel) => rel.endsWith('.swift'), repository)
  for (const fullPath of modelFiles) {
    const relPath = relative(repository, fullPath).replaceAll('\\', '/')
    const source = await readFile(fullPath, 'utf8')
    for (const match of source.matchAll(SWIFT_CODABLE_TYPE_RE)) {
      const typeName = match[1]
      const openBraceIndex = match.index + match[0].length - 1
      const body = extractBraceBlock(source, openBraceIndex)
      if (body.includes('enum CodingKeys')) {
        continue
      }
      const camelProps = [...body.matchAll(SWIFT_STORED_PROP_RE)]
        .map((propMatch) => propMatch[1])
        .filter((prop) => CAMEL_CASE_RE.test(prop))
      if (camelProps.length > 0) {
        issues.push(
          `${relPath}: Codable type ${typeName} has camelCase properties (${camelProps.join(', ')}) without explicit enum CodingKeys`
        )
      }
    }
  }

  const allSwiftFiles = await walkFiles(iosRoot, (rel) => rel.endsWith('.swift'), repository)
  for (const fullPath of allSwiftFiles) {
    const relPath = relative(repository, fullPath).replaceAll('\\', '/')
    if (ALLOWLISTED_IOS_SNAKE_STRATEGY_FILES.has(relPath)) {
      continue
    }
    const source = await readFile(fullPath, 'utf8')
    for (const line of source.split('\n')) {
      const code = line.replace(LINE_COMMENT_RE, '')
      if (SWIFT_SNAKE_STRATEGY_RE.test(code)) {
        issues.push(`${relPath}: do not use .convertToSnakeCase or .convertFromSnakeCase; declare explicit CodingKeys`)
        break
      }
    }
  }

  return issues
}

interface XcstringsCatalog {
  strings?: Record<
    string,
    {
      localizations?: Record<
        string,
        {
          stringUnit?: {
            value?: string
          }
        }
      >
    }
  >
}

export async function checkIosXcstringsSpecifiers(repository: string): Promise<string[]> {
  const catalogPath = join(repository, 'apps/ios/ServerBee/Localizable.xcstrings')
  let raw: string
  try {
    raw = await readFile(catalogPath, 'utf8')
  } catch {
    return []
  }

  const catalog = JSON.parse(raw) as XcstringsCatalog
  const issues: string[] = []
  for (const [key, entry] of Object.entries(catalog.strings ?? {})) {
    const zh = entry.localizations?.['zh-Hans']?.stringUnit?.value
    if (zh === undefined) {
      continue
    }
    const expected = [...key.matchAll(FORMAT_SPECIFIER_RE)].map((match) => match[0]).sort()
    const actual = [...zh.matchAll(FORMAT_SPECIFIER_RE)].map((match) => match[0]).sort()
    if (expected.join(',') !== actual.join(',')) {
      issues.push(
        `apps/ios/ServerBee/Localizable.xcstrings: format specifier mismatch for "${key}" (expected [${expected.join(', ')}], got [${actual.join(', ')}])`
      )
    }
  }

  return issues
}

export async function checkRepoInvariants(repository: string): Promise<string[]> {
  const root = resolve(repository)
  const results = await Promise.all([
    checkMigrations(root),
    checkOpenApiCoverage(root),
    checkCapabilityBitsSync(root),
    checkWebScrollArea(root),
    checkUnsafeMetricCasts(root),
    checkIosJsonConventions(root),
    checkIosXcstringsSpecifiers(root)
  ])
  return [...new Set(results.flat())].sort()
}

if (import.meta.main) {
  const repository = fileURLToPath(new URL('..', import.meta.url))
  const issues = await checkRepoInvariants(repository)
  if (issues.length > 0) {
    for (const issue of issues) {
      console.error(issue)
    }
    process.exitCode = 1
  } else {
    console.log('Repository invariants are valid.')
  }
}
