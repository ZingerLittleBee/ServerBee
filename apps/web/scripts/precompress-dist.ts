/**
 * Pre-compresses compressible static assets in `apps/web/dist` into `.br`
 * (Brotli quality 11) and `.gz` (gzip level 9) siblings so `serverbee-server`
 * can embed and serve pre-compressed bytes directly without per-request CPU
 * compression overhead.
 *
 * Already-compressed formats (`.woff2`, `.png`, `.jpg`, `.webp`, `.br`, `.gz`,
 * etc.) and `dist/builtin-widgets` (embedded separately via `BuiltinAssets`)
 * are skipped. A compressed sibling is only kept when strictly smaller than
 * the uncompressed asset.
 */
import { readdir, readFile, writeFile } from 'node:fs/promises'
import { availableParallelism } from 'node:os'
import { extname, join, resolve } from 'node:path'
import { promisify } from 'node:util'
import { brotliCompress, constants, gzip } from 'node:zlib'

const brotliCompressAsync = promisify(brotliCompress)
const gzipAsync = promisify(gzip)

const COMPRESSIBLE_EXTENSIONS = new Set([
  '.js',
  '.mjs',
  '.css',
  '.html',
  '.svg',
  '.json',
  '.txt',
  '.xml',
  '.wasm',
  '.ico',
  '.webmanifest'
])

const BINARY_COMPRESSIBLE_EXTENSIONS = new Set(['.wasm', '.ico'])
const SKIP_DIRS = new Set(['builtin-widgets'])
const BROTLI_QUALITY = 11
const GZIP_LEVEL = 9

async function collectCompressibleFiles(dir: string): Promise<string[]> {
  let entries: Awaited<ReturnType<typeof readdir>>
  try {
    entries = await readdir(dir, { withFileTypes: true })
  } catch {
    return []
  }

  const files: string[] = []
  for (const entry of entries) {
    const fullPath = join(dir, entry.name)
    if (entry.isDirectory()) {
      if (SKIP_DIRS.has(entry.name)) {
        continue
      }
      files.push(...(await collectCompressibleFiles(fullPath)))
    } else if (entry.isFile()) {
      const ext = extname(entry.name).toLowerCase()
      if (COMPRESSIBLE_EXTENSIONS.has(ext)) {
        files.push(fullPath)
      }
    }
  }
  return files
}

export interface PrecompressSummary {
  brWritten: number
  filesScanned: number
  gzWritten: number
  totalBrBytes: number
  totalGzBytes: number
  totalRawBytes: number
}

export async function precompressDist(distDir: string): Promise<PrecompressSummary> {
  const files = await collectCompressibleFiles(distDir)
  const summary: PrecompressSummary = {
    filesScanned: files.length,
    brWritten: 0,
    gzWritten: 0,
    totalRawBytes: 0,
    totalBrBytes: 0,
    totalGzBytes: 0
  }

  if (files.length === 0) {
    return summary
  }

  let nextIndex = 0
  const workerCount = Math.max(1, Math.min(availableParallelism(), 8, files.length))

  const workers = Array.from({ length: workerCount }, async () => {
    while (nextIndex < files.length) {
      const index = nextIndex
      nextIndex += 1
      const filePath = files[index]
      if (!filePath) {
        break
      }

      const raw = await readFile(filePath)
      if (raw.length === 0) {
        continue
      }

      const ext = extname(filePath).toLowerCase()
      const brotliMode = BINARY_COMPRESSIBLE_EXTENSIONS.has(ext)
        ? constants.BROTLI_MODE_GENERIC
        : constants.BROTLI_MODE_TEXT

      const [br, gz] = await Promise.all([
        brotliCompressAsync(raw, {
          params: {
            [constants.BROTLI_PARAM_QUALITY]: BROTLI_QUALITY,
            [constants.BROTLI_PARAM_MODE]: brotliMode,
            [constants.BROTLI_PARAM_SIZE_HINT]: raw.length
          }
        }),
        gzipAsync(raw, { level: GZIP_LEVEL })
      ])

      summary.totalRawBytes += raw.length
      if (br.length < raw.length) {
        await writeFile(`${filePath}.br`, br)
        summary.brWritten += 1
        summary.totalBrBytes += br.length
      } else {
        summary.totalBrBytes += raw.length
      }

      if (gz.length < raw.length) {
        await writeFile(`${filePath}.gz`, gz)
        summary.gzWritten += 1
        summary.totalGzBytes += gz.length
      } else {
        summary.totalGzBytes += raw.length
      }
    }
  })

  await Promise.all(workers)
  return summary
}

if (import.meta.main) {
  const distDir = resolve(import.meta.dirname, '..', 'dist')
  const start = performance.now()
  const summary = await precompressDist(distDir)
  const elapsedMs = Math.round(performance.now() - start)
  const rawKb = (summary.totalRawBytes / 1024).toFixed(1)
  const brKb = (summary.totalBrBytes / 1024).toFixed(1)
  const gzKb = (summary.totalGzBytes / 1024).toFixed(1)
  console.log(
    `Pre-compressed ${summary.filesScanned} assets in ${elapsedMs}ms (raw=${rawKb}KB, br=${brKb}KB [${summary.brWritten}], gz=${gzKb}KB [${summary.gzWritten}])`
  )
}
