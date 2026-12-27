// @vitest-environment node
import { describe, expect, it } from 'vitest'
import enDashboard from '@/locales/en/dashboard.json'
import zhDashboard from '@/locales/zh/dashboard.json'
import { WIDGET_TYPES, type WidgetTypeDefinition } from './widget-types'

describe('WIDGET_TYPES invariants', () => {
  it('defines valid sizing bounds for every built-in widget', () => {
    for (const def of WIDGET_TYPES as readonly WidgetTypeDefinition[]) {
      expect(def.defaultW).toBeGreaterThanOrEqual(def.minW)
      expect(def.defaultH).toBeGreaterThanOrEqual(def.minH)
      if (def.maxW !== undefined) {
        expect(def.defaultW).toBeLessThanOrEqual(def.maxW)
      }
      if (def.maxH !== undefined) {
        expect(def.defaultH).toBeLessThanOrEqual(def.maxH)
      }

      if (def.sizing.kind === 'fixed') {
        expect(def.maxW).toBe(def.minW)
        expect(def.maxH).toBe(def.minH)
      }

      if (def.sizing.kind === 'aspect-square') {
        expect(def.sizing.tiers.length).toBeGreaterThan(0)
        expect(def.sizing.tiers[0]).toBe(def.minW)
        if (def.maxW !== undefined) {
          expect(def.sizing.tiers.at(-1)).toBe(def.maxW)
        }
        for (let i = 1; i < def.sizing.tiers.length; i += 1) {
          expect(def.sizing.tiers[i]).toBeGreaterThan(def.sizing.tiers[i - 1])
        }
      }
    }
  })

  it('has en and zh picker translations for every built-in widget type', () => {
    const enTypes = enDashboard.widgetPicker.types as Record<string, { description?: string; label?: string }>
    const zhTypes = zhDashboard.widgetPicker.types as Record<string, { description?: string; label?: string }>

    for (const def of WIDGET_TYPES) {
      expect(enTypes[def.id]?.label?.trim(), `missing en label for ${def.id}`).toBeTruthy()
      expect(enTypes[def.id]?.description?.trim(), `missing en description for ${def.id}`).toBeTruthy()
      expect(zhTypes[def.id]?.label?.trim(), `missing zh label for ${def.id}`).toBeTruthy()
      expect(zhTypes[def.id]?.description?.trim(), `missing zh description for ${def.id}`).toBeTruthy()
    }
  })
})
