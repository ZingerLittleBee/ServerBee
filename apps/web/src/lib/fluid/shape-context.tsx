type ShapeVariant = 'pill' | 'rounded'

interface ShapeClasses {
  bg: string
  // Numeric counterparts of `bg` / `mergedBg`, in px. Needed where individual
  // corners are animated (e.g. the selected-background merge/split animation),
  // which requires per-corner numeric border-radii rather than a class.
  bgRadius: number
  button: string
  container: string
  focusRing: string
  input: string
  item: string
  mergedBg: string
  mergedRadius: number
}

const shapeMap: Record<ShapeVariant, ShapeClasses> = {
  pill: {
    item: 'rounded-[20px]',
    bg: 'rounded-[20px]',
    // +2px over `item` because the focus ring sits 2px outside the element
    // (top/left -2, width/height +4); this keeps the corners concentric so a
    // pill element gets a pill ring (matches the rounded-mode 8px→10px bump).
    focusRing: 'rounded-[22px]',
    mergedBg: 'rounded-2xl',
    container: 'rounded-3xl',
    button: 'rounded-[20px]',
    input: 'rounded-[20px]',
    bgRadius: 20,
    mergedRadius: 16
  },
  rounded: {
    item: 'rounded-lg',
    bg: 'rounded-lg',
    focusRing: 'rounded-[10px]',
    mergedBg: 'rounded-lg',
    container: 'rounded-xl',
    button: 'rounded-lg',
    input: 'rounded-lg',
    bgRadius: 8,
    mergedRadius: 8
  }
}

function useShape(): ShapeClasses {
  return shapeMap.pill
}

export { useShape, shapeMap }
export type { ShapeVariant, ShapeClasses }
