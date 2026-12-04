import { onArrival, reduced, sleep } from './stage'

type Mode = 'baremetal' | 'knock' | 'ssh'

const KNOCK_CMD = 'install.sh agent --tailscale'
const CPU_SAMPLES = ['14%', '17%', '12%', '19%', '15%']
const MEM_SAMPLES = ['42%', '42%', '43%', '42%', '41%']
const RTT_SAMPLES = ['1.8 ms', '1.6 ms', '2.1 ms', '1.7 ms', '1.9 ms']

function setText(el: HTMLElement | null, value: string | undefined): void {
  if (el) {
    el.textContent = value ?? ''
  }
}

function setActionButton(
  button: HTMLButtonElement | null,
  label: HTMLElement | null,
  text: string | undefined,
  disabled: boolean,
  complete: boolean
): void {
  if (button) {
    button.disabled = disabled
    button.toggleAttribute('data-complete', complete)
  }
  setText(label, text)
}

function toggleItems(items: HTMLElement[], on: boolean, done: boolean): void {
  for (const item of items) {
    item.toggleAttribute('data-on', on)
    item.toggleAttribute('data-done', done)
  }
}

async function typeCommand(el: HTMLElement | null, command: string, alive: () => boolean): Promise<boolean> {
  if (!el) {
    return true
  }
  for (let i = 1; i <= command.length; i += 1) {
    if (!alive()) {
      return false
    }
    el.textContent = command.slice(0, i)
    await sleep(22)
  }
  return alive()
}

async function advanceSteps(items: HTMLElement[], delayMs: number, alive: () => boolean): Promise<boolean> {
  for (const item of items) {
    if (!alive()) {
      return false
    }
    item.setAttribute('data-on', '')
    await sleep(delayMs)
    if (!alive()) {
      return false
    }
    item.setAttribute('data-done', '')
  }
  return alive()
}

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
    let tick = 0
    metricsTimer = window.setInterval(() => {
      tick = (tick + 1) % CPU_SAMPLES.length
      setText(cpuEl, CPU_SAMPLES[tick])
      setText(memEl, MEM_SAMPLES[tick])
      setText(rttEl, RTT_SAMPLES[tick])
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

  const setInboxBadge = (online: boolean): void => {
    if (!inboxBadge) {
      return
    }
    inboxBadge.textContent = online ? (inboxBadge.dataset.online ?? '') : (inboxBadge.dataset.pending ?? '')
    inboxBadge.classList.toggle('ts-badge-ok', online)
    inboxBadge.classList.toggle('ts-badge-warn', !online)
  }

  const resetKnock = (): void => {
    stopMetrics()
    knockApproved = false
    stage.dataset.phase = 'idle'
    setText(cmdEl, reduced ? KNOCK_CMD : '\u00A0')
    setText(cpuEl, '—')
    setText(memEl, '—')
    setText(rttEl, '—')
    toggleItems(knockSteps, reduced, false)
    sasBox?.toggleAttribute('data-on', reduced)
    inboxCard?.toggleAttribute('data-arrived', reduced)
    inboxCard?.removeAttribute('data-online')
    setInboxBadge(false)
    setText(knockPipeText, knockPipe?.dataset.whois)
    setText(knockStatus, knockStatus?.dataset.pending)
    setActionButton(approveBtn, approveLabel, approveBtn?.dataset.idle, false, false)
  }

  const applyKnockApproved = (): void => {
    knockApproved = true
    stage.dataset.phase = 'online'
    toggleItems(knockSteps, true, true)
    sasBox?.setAttribute('data-on', '')
    inboxCard?.setAttribute('data-arrived', '')
    inboxCard?.setAttribute('data-online', '')
    setInboxBadge(true)
    setText(knockPipeText, knockPipe?.dataset.approved)
    setText(knockStatus, knockStatus?.dataset.approved)
    setActionButton(approveBtn, approveLabel, approveBtn?.dataset.done, true, true)
    setText(cpuEl, cpuEl?.dataset.live ?? '14%')
    setText(memEl, memEl?.dataset.live ?? '42%')
    setText(rttEl, rttEl?.dataset.live ?? '1.8 ms')
    startMetrics()
  }

  const playKnock = async (token: number, autoApprove: boolean): Promise<void> => {
    const alive = (): boolean => token === runToken
    resetKnock()
    if (reduced) {
      return
    }
    stage.dataset.phase = 'active'
    setText(knockPipeText, knockPipe?.dataset.knocking)
    if (!(await typeCommand(cmdEl, KNOCK_CMD, alive))) {
      return
    }
    await sleep(220)
    if (!(await advanceSteps(knockSteps, 340, alive))) {
      return
    }
    sasBox?.setAttribute('data-on', '')
    setText(knockPipeText, knockPipe?.dataset.whois)
    await sleep(260)
    if (!alive()) {
      return
    }
    inboxCard?.setAttribute('data-arrived', '')
    stage.dataset.phase = 'ready'
    if (autoApprove) {
      await sleep(2200)
      if (alive() && !knockApproved) {
        applyKnockApproved()
      }
    }
  }

  const resetSsh = (): void => {
    stopMetrics()
    stage.dataset.phase = 'idle'
    for (const line of sshLines) {
      line.toggleAttribute('data-on', reduced)
    }
    setText(sshPipeText, sshPipe?.dataset.hostkey)
    setText(sshStatus, sshStatus?.dataset.idle)
    setActionButton(deployBtn, deployLabel, deployBtn?.dataset.idle, false, false)
  }

  const completeSsh = (): void => {
    stage.dataset.phase = 'online'
    setText(sshPipeText, sshPipe?.dataset.online)
    setText(sshStatus, sshStatus?.dataset.done)
    setActionButton(deployBtn, deployLabel, deployBtn?.dataset.done, false, true)
  }

  const playSsh = async (token: number): Promise<void> => {
    const alive = (): boolean => token === runToken
    resetSsh()
    if (reduced) {
      completeSsh()
      return
    }
    stage.dataset.phase = 'active'
    setActionButton(deployBtn, deployLabel, deployBtn?.dataset.busy, true, false)
    setText(sshStatus, sshStatus?.dataset.deploying)
    for (const [index, line] of sshLines.entries()) {
      if (!alive()) {
        return
      }
      if (index === 1) {
        setText(sshPipeText, sshPipe?.dataset.install)
      }
      await sleep(index === 0 ? 280 : 520)
      if (!alive()) {
        return
      }
      line.setAttribute('data-on', '')
    }
    if (alive()) {
      completeSsh()
    }
  }

  const resetBaremetal = (): void => {
    stopMetrics()
    stage.dataset.phase = 'idle'
    toggleItems(bmSteps, reduced, reduced)
    iosCard?.toggleAttribute('data-paired', reduced)
    setText(iosStatus, reduced ? iosStatus?.dataset.paired : iosStatus?.dataset.waiting)
    setActionButton(bmBtn, bmLabel, reduced ? bmBtn?.dataset.done : bmBtn?.dataset.idle, false, reduced)
  }

  const playBaremetal = async (token: number): Promise<void> => {
    const alive = (): boolean => token === runToken
    resetBaremetal()
    if (reduced) {
      stage.dataset.phase = 'online'
      return
    }
    stage.dataset.phase = 'active'
    setActionButton(bmBtn, bmLabel, bmBtn?.dataset.busy, true, false)
    if (!(await advanceSteps(bmSteps, 560, alive))) {
      return
    }
    stage.dataset.phase = 'online'
    iosCard?.setAttribute('data-paired', '')
    setText(iosStatus, iosStatus?.dataset.paired)
    setActionButton(bmBtn, bmLabel, bmBtn?.dataset.done, false, true)
  }

  const startMode = (mode: Mode, token: number, autoApprove: boolean): void => {
    if (mode === 'knock') {
      playKnock(token, autoApprove)
    } else if (mode === 'ssh') {
      playSsh(token)
    } else {
      playBaremetal(token)
    }
  }

  const resetMode = (mode: Mode): void => {
    if (mode === 'knock') {
      resetKnock()
    } else if (mode === 'ssh') {
      resetSsh()
    } else {
      resetBaremetal()
    }
  }

  const runCurrentMode = (autoApprove: boolean): void => {
    runToken += 1
    startMode(activeMode, runToken, autoApprove)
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
    resetMode(mode)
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
    startMode(mode, token, false)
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
    playSsh(runToken)
  })

  bmBtn?.addEventListener('click', () => {
    runToken += 1
    playBaremetal(runToken)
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
