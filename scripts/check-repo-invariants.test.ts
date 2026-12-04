import { describe, expect, it } from 'bun:test'
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { checkRepoInvariants } from './check-repo-invariants'

const REPOSITORY = fileURLToPath(new URL('..', import.meta.url))

async function withTempRepo(files: Record<string, string>, run: (root: string) => Promise<void>): Promise<void> {
  const root = await mkdtemp(join(tmpdir(), 'serverbee-invariants-'))
  try {
    for (const [path, content] of Object.entries(files)) {
      const absolute = join(root, path)
      await mkdir(dirname(absolute), { recursive: true })
      await writeFile(absolute, content, 'utf8')
    }
    await run(root)
  } finally {
    await rm(root, { force: true, recursive: true })
  }
}

describe('checkRepoInvariants', () => {
  it('passes for the current repository', async () => {
    expect(await checkRepoInvariants(REPOSITORY)).toEqual([])
  })

  it('rejects non-noop down() in new migrations', async () => {
    await withTempRepo(
      {
        'crates/server/src/migration/m20261201_000099_test.rs': `
          impl MigrationTrait for Migration {
            async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
              manager.drop_table(Table::drop().table(Foo::Table).to_owned()).await
            }
          }
        `
      },
      async (root) => {
        const issues = await checkRepoInvariants(root)
        expect(issues).toEqual([
          'crates/server/src/migration/m20261201_000099_test.rs: migration down() must be a no-op returning Ok(())'
        ])
      }
    )
  })

  it('rejects unregistered utoipa handlers, unannotated routes, and HTTP method mismatches', async () => {
    await withTempRepo(
      {
        'crates/server/src/openapi.rs':
          'paths(crate::router::api::demo::ok_handler, crate::router::api::demo::mismatched_handler)',
        'crates/server/src/router/api/demo.rs': `
          pub fn router() -> Router {
            Router::new()
              .route("/ok", get(ok_handler))
              .route("/mismatch", post(mismatched_handler))
              .route("/missing-reg", post(unregistered_handler))
              .route("/missing-attr", delete(unannotated_handler))
          }
          #[utoipa::path(get, path = "/api/ok")]
          pub async fn ok_handler() {}
          #[utoipa::path(get, path = "/api/mismatch")]
          pub async fn mismatched_handler() {}
          #[utoipa::path(post, path = "/api/missing-reg")]
          pub async fn unregistered_handler() {}
          pub async fn unannotated_handler() {}
        `
      },
      async (root) => {
        const issues = await checkRepoInvariants(root)
        expect(issues).toEqual([
          'crates/server/src/router/api/demo.rs: #[utoipa::path] handler demo::unregistered_handler is missing from openapi.rs',
          'crates/server/src/router/api/demo.rs: routed handler demo::mismatched_handler uses post() but #[utoipa::path] declares get',
          'crates/server/src/router/api/demo.rs: routed handler demo::unannotated_handler is missing #[utoipa::path]'
        ])
      }
    )
  })

  it('rejects unsafe partial ServerMetrics and LiveMetrics object casts in web sources', async () => {
    await withTempRepo(
      {
        'apps/web/src/lib/sample.test.ts': 'const s = { id: "1" } as ServerMetrics\nexport { s }'
      },
      async (root) => {
        const issues = await checkRepoInvariants(root)
        expect(issues).toEqual([
          'apps/web/src/lib/sample.test.ts: construct complete ServerMetrics/LiveMetrics fixtures instead of unsafe object casts'
        ])
      }
    )
  })

  it('rejects capability bit drift between Rust and web generated metadata', async () => {
    await withTempRepo(
      {
        'crates/common/src/constants.rs': `
          pub const CAP_TERMINAL: u32 = 1 << 0;
          pub const CAP_UPGRADE: u32 = 1 << 2;
          pub const CAP_DEFAULT: u32 = CAP_UPGRADE;
        `,
        'apps/web/src/lib/capability-bits.generated.ts': `
          export const CAP_TERMINAL = 1
          export const CAP_DEFAULT = 0
        `
      },
      async (root) => {
        const issues = await checkRepoInvariants(root)
        expect(issues).toEqual([
          'apps/web/src/lib/capability-bits.generated.ts: CAP_DEFAULT is 0, expected 4 (run bun --filter @serverbee/web generate:capabilities)',
          'apps/web/src/lib/capability-bits.generated.ts: CAP_UPGRADE is missing, expected 4 (run bun --filter @serverbee/web generate:capabilities)'
        ])
      }
    )
  })

  it('rejects raw overflow-y-auto in web feature views', async () => {
    await withTempRepo(
      {
        'apps/web/src/components/demo/panel.tsx': 'export const Panel = () => <div className="overflow-y-auto" />'
      },
      async (root) => {
        const issues = await checkRepoInvariants(root)
        expect(issues).toEqual([
          'apps/web/src/components/demo/panel.tsx: use ScrollArea instead of raw overflow-y-auto/overflow-auto'
        ])
      }
    )
  })

  it('rejects iOS Codable camelCase properties without CodingKeys and snakeCase strategies', async () => {
    await withTempRepo(
      {
        'apps/ios/ServerBee/Models/Sample.swift': `
          struct Sample: Codable {
            let cpuUsage: Double
          }
        `,
        'apps/ios/ServerBee/Services/BadCoder.swift': `
          let decoder = JSONDecoder()
          decoder.keyDecodingStrategy = .convertFromSnakeCase
        `
      },
      async (root) => {
        const issues = await checkRepoInvariants(root)
        expect(issues).toEqual([
          'apps/ios/ServerBee/Models/Sample.swift: Codable type Sample has camelCase properties (cpuUsage) without explicit enum CodingKeys',
          'apps/ios/ServerBee/Services/BadCoder.swift: do not use .convertToSnakeCase or .convertFromSnakeCase; declare explicit CodingKeys'
        ])
      }
    )
  })

  it('rejects mismatched format specifiers in Localizable.xcstrings', async () => {
    await withTempRepo(
      {
        'apps/ios/ServerBee/Localizable.xcstrings': JSON.stringify({
          strings: {
            '%lld online': {
              localizations: {
                'zh-Hans': {
                  stringUnit: {
                    value: '%@ 个在线'
                  }
                }
              }
            }
          }
        })
      },
      async (root) => {
        const issues = await checkRepoInvariants(root)
        expect(issues).toEqual([
          'apps/ios/ServerBee/Localizable.xcstrings: format specifier mismatch for "%lld online" (expected [%lld], got [%@])'
        ])
      }
    )
  })
})
