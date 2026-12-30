import i18next, { type BackendModule } from 'i18next'
import LanguageDetector from 'i18next-browser-languagedetector'
import { initReactI18next } from 'react-i18next'

import enCommon from '@/locales/en/common.json'
import enDashboard from '@/locales/en/dashboard.json'
import enDocker from '@/locales/en/docker.json'
import enFile from '@/locales/en/file.json'
import enFirewall from '@/locales/en/firewall.json'
import enIpQuality from '@/locales/en/ip-quality.json'
import enLogin from '@/locales/en/login.json'
import enNetwork from '@/locales/en/network.json'
import enOnboarding from '@/locales/en/onboarding.json'
import enSecurity from '@/locales/en/security.json'
import enServers from '@/locales/en/servers.json'
import enServiceMonitors from '@/locales/en/service-monitors.json'
import enSettings from '@/locales/en/settings.json'
import enStatus from '@/locales/en/status.json'
import enTailscale from '@/locales/en/tailscale.json'
import enTerminal from '@/locales/en/terminal.json'

// i18next resource keys are bare language codes; `<html lang>` wants a BCP-47
// tag so screen readers pick the right voice and the browser the right
// hyphenation/font rules.
const HTML_LANG_TAGS: Record<string, string> = {
  en: 'en',
  zh: 'zh-CN'
}

type LocaleBundleMap = Record<string, Record<string, unknown>>

let zhBundlePromise: Promise<LocaleBundleMap> | null = null

function loadLocaleBundle(language: string): Promise<LocaleBundleMap | null> {
  const base = language.split('-')[0]
  if (base === 'zh') {
    zhBundlePromise ??= import('./locales-zh')
      .then((m) => m.zhResources as LocaleBundleMap)
      .catch((error: unknown) => {
        zhBundlePromise = null
        throw error
      })
    return zhBundlePromise
  }
  return Promise.resolve(null)
}

const lazyLocaleBackend: BackendModule = {
  type: 'backend',
  init() {
    // No external backend options needed.
  },
  read(language, namespace, callback) {
    loadLocaleBundle(language)
      .then((bundle) => {
        if (!bundle) {
          callback(null, null)
          return
        }
        // Populate all namespaces from the single locale chunk so subsequent
        // synchronous `i18next.t('ns:key')` calls and `await changeLanguage()`
        // resolve with every namespace immediately available.
        for (const [ns, data] of Object.entries(bundle)) {
          if (ns !== namespace && !i18next.hasResourceBundle(language, ns)) {
            i18next.addResourceBundle(language, ns, data, true, true)
          }
        }
        callback(null, bundle[namespace] ?? {})
      })
      .catch((error: unknown) => {
        callback(error instanceof Error ? error : new Error(String(error)), false)
      })
  }
}

function syncDocumentLang() {
  const language = i18next.resolvedLanguage ?? i18next.language
  if (language) {
    document.documentElement.lang = HTML_LANG_TAGS[language] ?? language
  }
}

i18next.on('languageChanged', syncDocumentLang)

i18next
  .use(lazyLocaleBackend)
  .use(LanguageDetector)
  .use(initReactI18next)
  .init({
    resources: {
      en: {
        common: enCommon,
        dashboard: enDashboard,
        docker: enDocker,
        file: enFile,
        firewall: enFirewall,
        'ip-quality': enIpQuality,
        login: enLogin,
        network: enNetwork,
        onboarding: enOnboarding,
        security: enSecurity,
        servers: enServers,
        'service-monitors': enServiceMonitors,
        settings: enSettings,
        status: enStatus,
        tailscale: enTailscale,
        terminal: enTerminal
      }
    },
    partialBundledLanguages: true,
    supportedLngs: ['en', 'zh'],
    load: 'languageOnly',
    fallbackLng: 'en',
    defaultNS: 'common',
    detection: {
      order: ['localStorage', 'navigator']
    },
    interpolation: {
      escapeValue: false
    },
    react: {
      useSuspense: false,
      bindI18n: 'languageChanged loaded',
      bindI18nStore: 'added'
    },
    showSupportNotice: false
  })

syncDocumentLang()
