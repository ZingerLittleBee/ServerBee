import { Children, cloneElement, Fragment, isValidElement, type ReactElement, type ReactNode } from 'react'

/** Walk chart children, flattening React fragments (studio often groups layers in `<>...</>`). */
export function forEachChartChild(children: ReactNode, callback: (child: ReactElement, index: number) => void) {
  let index = 0
  const visit = (nodes: ReactNode) => {
    Children.forEach(nodes, (child) => {
      if (!isValidElement(child)) {
        return
      }
      if (child.type === Fragment) {
        visit((child.props as { children?: ReactNode }).children)
        return
      }
      callback(child, index)
      index += 1
    })
  }
  visit(children)
}

const CLIP_EXCLUDED_COMPONENT_NAMES = new Set([
  'Background',
  'Grid',
  'XAxis',
  'YAxis',
  'BarXAxis',
  'BarYAxis',
  'LiveXAxis',
  'LiveYAxis'
])

const UNDERLAY_COMPONENT_NAMES = new Set(['ReferenceArea', 'BarColumnTrack'])

/** Renders above grid/axes but below series; excluded from grow-clip reveal. */
export function isUnderlayComponent(child: ReactElement): boolean {
  const childType = child.type as { displayName?: string; name?: string }
  const componentName = typeof child.type === 'function' ? childType.displayName || childType.name || '' : ''
  return UNDERLAY_COMPONENT_NAMES.has(componentName)
}

/** Grid and axes stay visible during series clip reveal (e.g. loading → ready). */
export function isClipExcludedComponent(child: ReactElement): boolean {
  const childType = child.type as { displayName?: string; name?: string }
  const componentName = typeof child.type === 'function' ? childType.displayName || childType.name || '' : ''
  return CLIP_EXCLUDED_COMPONENT_NAMES.has(componentName)
}

/** SVG layer lists from chart shells need stable keys when rendered as arrays. */
export function renderKeyedChartLayers(children: ReactElement[]) {
  return children.map((child, index) => cloneElement(child, { key: child.key ?? `chart-layer-${index}` }))
}
