import { onArrival, reduced, sleep } from './stage'

type Mode = 'baremetal' | 'knock' | 'ssh'

const KNOCK_CMD = 'install.sh agent --tailscale'

export function mountTailscale(): void {
  const stage = document.querySelector<HTMLElement>('tailscale-stage')
  if (!stage) {
    return
  }

  const tablist = stage.querySelector<HTMLElement>('[role="tablist"]')
  const tabs = [...stage.querySelectorAll<HTMLButtonElement>('[data-ts-tab]')]
  const panels = [...stage.querySelectorAll<HTMLElement>('[data-ts-panel]')]
  const replayBtn = stage.querySelector<HTMLButtonElement>('[data-ts-replay]')

  const cmdEl = stage.querySelector<HTMLElement>('[data-ts-cmd]')
  const knockSteps = [...stage.querySelectorAll<HTMLElement>('[data-ts-step]')]
  const sasBox = stage.querySelector<HTMLElement>('[data-ts-sas]')
  const inboxCard = stage.querySelector<HTMLElement>('[data-ts-inbox]')
  const inboxBadge = stage.querySelector<HTMLElement>('[data-ts-inbox-badge]')
  const knockPipe = stage.querySelector<HTMLElement>('[data-ts-knock-pipe]')
  const knockPipeText = stage.querySelector<HTMLElement>('[data-ts-knock-pipe-text]')
  const knockStatus = stage.querySelector<HTMLElement>('[data-ts-knock-status]')
  const approveBtn = stage.querySelector<HTMLButtonElement>('[data-ts-approve]')
  const approveLabel = stage.querySelector<HTMLElement>('[data-ts-approve-label]')
  const cpuEl = stage.querySelector<HTMLElement>('[data-ts-cpu]')
  const memEl = stage.querySelector<HTMLElement>('[data-ts-mem]')
  const rttEl = stage.querySelector<HTMLElement>('[data-ts-rtt]')

  const deployBtn = stage.querySelector<HTMLButtonElement>('[data-ts-deploy]')
  const deployLabel = stage.querySelector<HTMLElement>('[data-ts-deploy-label]')
  const sshStatus = stage.querySelector<HTMLElement>('[data-ts-ssh-status]')
  const sshPipe = stage.querySelector<HTMLElement>('[data-ts-ssh-pipe]')
  const sshPipeText = stage.querySelector<HTMLElement>('[data-ts-ssh-pipe-text]')
  const sshLines = [...stage.querySelectorAll<HTMLElement>('[data-ts-ssh-line]')]

  const bmBtn = stage.querySelector<HTMLButtonElement>('[data-ts-bm-run]')
  const bmLabel = stage.querySelector<HTMLElement>('[data-ts-bm-label]')
  const bmSteps = [...stage.querySelectorAll<HTMLElement>('[data-ts-bm-step]')]
  const iosCard = stage.querySelector<HTMLElement>('[data-ts-ios-card]')
  const iosStatus = stage.querySelector<HTMLElement>('[data-ts-ios-status]')

  let activeMode: Mode = 'knock'
  let runToken = 0
  let metricsTimer: number | undefined
  let knockApproved = false

  const stopMetrics = (): void => {
    if (metricsTimer !== undefined) {
      window.clearInterval(metricsTimer)
      metricsTimer = undefined
    }
  }

  const startMetrics = (): void => {
    stopMetrics()
    if (reduced) {
      return
    }
    const cpuSamples = ['14%', '17%', '12%', '19%', '15%']
    const memSamples = ['42%', '42%', '43%', '42%', '41%']
    const rttSamples = ['1.8 ms', '1.6 ms', '2.1 ms', '1.7 ms', '1.9 ms']
    let tick = 0
    metricsTimer = window.setInterval(() => {
      tick = (tick + 1) % cpuSamples.length
      if (cpuEl) {
        cpuEl.textContent = cpuSamples[tick]
      }
      if (memEl) {
        memEl.textContent = memSamples[tick]
      }
      if (rttEl) {
        rttEl.textContent = rttSamples[tick]
      }
    }, 1800)
  }

  const pill = document.createElement('span')
  pill.className = 'tab-pill'
  pill.setAttribute('aria-hidden', 'true')

  const placePill = (): void => {
    const selected = tabs.find((tab) => tab.getAttribute('aria-selected') === 'true')
    if (!(selected && tablist)) {
      return
    }
    const inset = pill.offsetLeft
    const left = selected.offsetLeft - inset
    pill.style.setProperty('--left', `${left}px`)
    pill.style.setProperty('--right', `${pill.offsetWidth - left - selected.offsetWidth}px`)
  }

  const resetKnock = (): void => {
    stopMetrics()
    knockApproved = false
    stage.dataset.phase = 'idle'
    if (cmdEl) {
      cmdEl.textContent = reduced ? KNOCK_CMD : '\u00A0'
    }
    if (cpuEl) {
      cpuEl.textContent = '—'
    }
    if (memEl) {
      memEl.textContent = '—'
    }
    if (rttEl) {
      rttEl.textContent = '—'
    }
    for (const step of knockSteps) {
      step.toggleAttribute('data-on', reduced)
      step.removeAttribute('data-done')
    }
    sasBox?.toggleAttribute('data-on', reduced)
    inboxCard?.toggleAttribute('data-arrived', reduced)
    inboxCard?.removeAttribute('data-online')
    if (inboxBadge) {
      inboxBadge.textContent = inboxBadge.dataset.pending ?? ''
      inboxBadge.classList.remove('ts-badge-ok')
      inboxBadge.classList.add('ts-badge-warn')
    }
    if (knockPipeText && knockPipe) {
      knockPipeText.textContent = knockPipe.dataset.whois ?? ''
    }
    if (knockStatus) {
      knockStatus.textContent = knockStatus.dataset.pending ?? ''
    }
    if (approveBtn && approveLabel) {
      approveBtn.disabled = false
      approveBtn.removeAttribute('data-complete')
      approveLabel.textContent = approveBtn.dataset.idle ?? ''
    }
  }

  const applyKnockApproved = (): void => {
    knockApproved = true
    stage.dataset.phase = 'online'
    for (const step of knockSteps) {
      step.setAttribute('data-on', '')
      step.setAttribute('data-done', '')
    }
    sasBox?.setAttribute('data-on', '')
    inboxCard?.setAttribute('data-arrived', '')
    inboxCard?.setAttribute('data-online', '')
    if (inboxBadge) {
      inboxBadge.textContent = inboxBadge.dataset.online ?? ''
      inboxBadge.classList.remove('ts-badge-warn')
      inboxBadge.classList.add('ts-badge-ok')
    }
    if (knockPipeText && knockPipe) {
      knockPipeText.textContent = knockPipe.dataset.approved ?? ''
    }
    if (knockStatus) {
      knockStatus.textContent = knockStatus.dataset.approved ?? ''
    }
    if (approveBtn && approveLabel) {
      approveBtn.disabled = true
      approveBtn.setAttribute('data-complete', '')
      approveLabel.textContent = approveBtn.dataset.done ?? ''
    }
    if (cpuEl) {
      cpuEl.textContent = cpuEl.dataset.live ?? '14%'
    }
    if (memEl) {
      memEl.textContent = memEl.dataset.live ?? '42%'
    }
    if (rttEl) {
      rttEl.textContent = rttEl.dataset.live ?? '1.8 ms'
    }
    startMetrics()
  }

  const playKnock = async (token: number, autoApprove: boolean): Promise<void> => {
    resetKnock()
    if (reduced) {
      return
    }
    stage.dataset.phase = 'active'
    if (knockPipeText && knockPipe) {
      knockPipeText.textContent = knockPipe.dataset.knocking ?? ''
    }
    if (cmdEl) {
      for (let i = 1; i <= KNOCK_CMD.length; i += 1) {
        if (token !== runToken) {
          return
        }
        cmdEl.textContent = KNOCK_CMD.slice(0, i)
        await sleep(22)
      }
    }
    await sleep(220)
    for (const step of knockSteps) {
      if (token !== runToken) {
        return
      }
      step.setAttribute('data-on', '')
      await sleep(340)
      step.setAttribute('data-done', '')
    }
    if (token !== runToken) {
      return
    }
    sasBox?.setAttribute('data-on', '')
    if (knockPipeText && knockPipe) {
      knockPipeText.textContent = knockPipe.dataset.whois ?? ''
    }
    await sleep(260)
    if (token !== runToken) {
      return
    }
    inboxCard?.setAttribute('data-arrived', '')
    stage.dataset.phase = 'ready'
    if (autoApprove) {
      await sleep(2200)
      if (token !== runToken || knockApproved) {
        return
      }
      applyKnockApproved()
    }
  }

  const resetSsh = (): void => {
    stopMetrics()
    stage.dataset.phase = 'idle'
    for (const line of sshLines) {
      line.toggleAttribute('data-on', reduced)
    }
    if (sshPipeText && sshPipe) {
      sshPipeText.textContent = sshPipe.dataset.hostkey ?? ''
    }
    if (sshStatus) {
      sshStatus.textContent = sshStatus.dataset.idle ?? ''
    }
    if (deployBtn && deployLabel) {
      deployBtn.disabled = false
      deployBtn.removeAttribute('data-complete')
      deployLabel.textContent = deployBtn.dataset.idle ?? ''
    }
  }

  const playSsh = async (token: number): Promise<void> => {
    resetSsh()
    if (reduced) {
      stage.dataset.phase = 'online'
      if (sshStatus) {
        sshStatus.textContent = sshStatus.dataset.done ?? ''
      }
      if (sshPipeText && sshPipe) {
        sshPipeText.textContent = sshPipe.dataset.online ?? ''
      }
      if (deployBtn && deployLabel) {
        deployBtn.setAttribute('data-complete', '')
        deployLabel.textContent = deployBtn.dataset.done ?? ''
      }
      return
    }
    stage.dataset.phase = 'active'
    if (deployBtn && deployLabel) {
      deployBtn.disabled = true
      deployLabel.textContent = deployBtn.dataset.busy ?? ''
    }
    if (sshStatus) {
      sshStatus.textContent = sshStatus.dataset.deploying ?? ''
    }
    for (const [index, line] of sshLines.entries()) {
      if (token !== runToken) {
        return
      }
      if (index === 1 && sshPipeText && sshPipe) {
        sshPipeText.textContent = sshPipe.dataset.install ?? ''
      }
      await sleep(index === 0 ? 280 : 520)
      if (token !== runToken) {
        return
      }
      line.setAttribute('data-on', '')
    }
    if (token !== runToken) {
      return
    }
    stage.dataset.phase = 'online'
    if (sshPipeText && sshPipe) {
      sshPipeText.textContent = sshPipe.dataset.online ?? ''
    }
    if (sshStatus) {
      sshStatus.textContent = sshStatus.dataset.done ?? ''
    }
    if (deployBtn && deployLabel) {
      deployBtn.disabled = false
      deployBtn.setAttribute('data-complete', '')
      deployLabel.textContent = deployBtn.dataset.done ?? ''
    }
  }

  const resetBaremetal = (): void => {
    stopMetrics()
    stage.dataset.phase = 'idle'
    for (const step of bmSteps) {
      step.toggleAttribute('data-on', reduced)
      step.toggleAttribute('data-done', reduced)
    }
    iosCard?.toggleAttribute('data-paired', reduced)
    if (iosStatus) {
      iosStatus.textContent = reduced ? (iosStatus.dataset.paired ?? '') : (iosStatus.dataset.waiting ?? '')
    }
    if (bmBtn && bmLabel) {
      bmBtn.disabled = false
      bmBtn.toggleAttribute('data-complete', reduced)
      bmLabel.textContent = reduced ? (bmBtn.dataset.done ?? '') : (bmBtn.dataset.idle ?? '')
    }
  }

  const playBaremetal = async (token: number): Promise<void> => {
    resetBaremetal()
    if (reduced) {
      stage.dataset.phase = 'online'
      return
    }
    stage.dataset.phase = 'active'
    if (bmBtn && bmLabel) {
      bmBtn.disabled = true
      bmLabel.textContent = bmBtn.dataset.busy ?? ''
    }
    for (const step of bmSteps) {
      if (token !== runToken) {
        return
      }
      step.setAttribute('data-on', '')
      await sleep(560)
      if (token !== runToken) {
        return
      }
      step.setAttribute('data-done', '')
    }
    if (token !== runToken) {
      return
    }
    stage.dataset.phase = 'online'
    iosCard?.setAttribute('data-paired', '')
    if (iosStatus) {
      iosStatus.textContent = iosStatus.dataset.paired ?? ''
    }
    if (bmBtn && bmLabel) {
      bmBtn.disabled = false
      bmBtn.setAttribute('data-complete', '')
      bmLabel.textContent = bmBtn.dataset.done ?? ''
    }
  }

  const runCurrentMode = (autoApprove: boolean): void => {
    runToken += 1
    const token = runToken
    if (activeMode === 'knock') {
      void playKnock(token, autoApprove)
    } else if (activeMode === 'ssh') {
      void playSsh(token)
    } else {
      void playBaremetal(token)
    }
  }

  const selectMode = (mode: Mode, focus: boolean): void => {
    if (mode === activeMode) {
      if (focus) {
        tabs.find((tab) => tab.dataset.tsTab === mode)?.focus()
      }
      return
    }
    runToken += 1
    const token = runToken
    activeMode = mode
    stage.dataset.mode = mode
    stage.dataset.switched = ''
    if (mode === 'knock') {
      resetKnock()
    } else if (mode === 'ssh') {
      resetSsh()
    } else {
      resetBaremetal()
    }
    for (const tab of tabs) {
      const selected = tab.dataset.tsTab === mode
      tab.setAttribute('aria-selected', String(selected))
      tab.tabIndex = selected ? 0 : -1
      if (selected && focus) {
        tab.focus()
      }
    }
    for (const panel of panels) {
      const isActive = panel.dataset.tsPanel === mode
      panel.toggleAttribute('data-active', isActive)
      panel.setAttribute('aria-hidden', String(!isActive))
      panel.inert = !isActive
    }
    placePill()
    if (mode === 'knock') {
      void playKnock(token, false)
    } else if (mode === 'ssh') {
      void playSsh(token)
    } else {
      void playBaremetal(token)
    }
  }

  const keys: Record<string, (index: number) => number> = {
    ArrowLeft: (index) => (index - 1 + tabs.length) % tabs.length,
    ArrowRight: (index) => (index + 1) % tabs.length,
    End: () => tabs.length - 1,
    Home: () => 0
  }

  for (const [index, tab] of tabs.entries()) {
    tab.addEventListener('click', () => {
      const mode = tab.dataset.tsTab as Mode | undefined
      if (mode) {
        selectMode(mode, false)
      }
    })
    tab.addEventListener('keydown', (event) => {
      const move = keys[event.key]
      if (!move) {
        return
      }
      event.preventDefault()
      const next = tabs[move(index)]
      const mode = next?.dataset.tsTab as Mode | undefined
      if (mode) {
        selectMode(mode, true)
      }
    })
  }

  approveBtn?.addEventListener('click', () => {
    runToken += 1
    applyKnockApproved()
  })

  deployBtn?.addEventListener('click', () => {
    runToken += 1
    void playSsh(runToken)
  })

  bmBtn?.addEventListener('click', () => {
    runToken += 1
    void playBaremetal(runToken)
  })

  replayBtn?.addEventListener('click', () => {
    runCurrentMode(false)
  })

  if (tablist) {
    tablist.prepend(pill)
    tablist.dataset.pill = ''
    placePill()
    addEventListener('resize', placePill)
    document.fonts.ready.then(placePill)
    requestAnimationFrame(() => requestAnimationFrame(() => pill.setAttribute('data-ready', '')))
  }

  resetKnock()
  if (!reduced) {
    onArrival(stage, 0.35, () => {
      runCurrentMode(true)
    })
  }
}
