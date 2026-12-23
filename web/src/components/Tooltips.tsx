import { useEffect, useLayoutEffect, useRef, useState } from 'react'

/** Time the pointer rests on an element before its card comes. */
const DELAY = 350
/** Space kept to the edges of the window, and between the element and the card. */
const EDGE = 8
const GAP = 10
/** An element taller than this has its card at the pointer, not under it. */
const TALL = 200

interface Tip {
  text: string
  el: Element
  /** the pointer when the card came */
  x: number
  y: number
}

/** The element shows this text itself, and all of it (no "..." at the end). */
function repeats(el: Element, text: string) {
  const plain = (s: string) => s.replace(/\s+/g, ' ').trim().toLowerCase()
  if (!(el instanceof HTMLElement) || plain(el.innerText) !== plain(text)) return false
  return ![el, ...el.querySelectorAll('*')].some((e) => e.clientWidth && (e.scrollWidth > e.clientWidth || e.scrollHeight > e.clientHeight + 2))
}

/** Every `title` of the page in our own card (.tip-pop) instead of the
 *  browser's tooltip: the attribute is empty while the pointer is over its
 *  element, and put back after it. Not one that only repeats the text of its
 *  element. Mouse only, as the browser's. */
export default function Tooltips() {
  const [tip, setTip] = useState<Tip | null>(null)
  const card = useRef<HTMLDivElement>(null)

  useEffect(() => {
    let el: Element | null = null
    // (null: the page took it off the element)
    let text: string | null = null
    let timer = 0
    let shown = false
    let x = 0
    let y = 0

    const take = () => {
      text = el?.getAttribute('title') ?? null
      if (text) el?.setAttribute('title', '')
      changes.takeRecords()
    }
    // (a title that changes under the pointer: the card follows)
    const changes = new MutationObserver(() => {
      take()
      if (shown) setTip(el && text ? { text, el, x, y } : null)
    })

    const hide = () => {
      clearTimeout(timer)
      shown = false
      setTip(null)
    }
    const leave = () => {
      changes.disconnect()
      if (text) el?.setAttribute('title', text)
      el = null
      text = null
      hide()
    }
    const over = (e: PointerEvent) => {
      if (e.pointerType === 'touch') return
      x = e.clientX
      y = e.clientY
      const next = e.target instanceof Element ? e.target.closest('[title]') : null
      if (next === el) return
      const quick = shown
      leave()
      if (!next) return
      el = next
      changes.observe(next, { attributes: true, attributeFilter: ['title'] })
      take()
      if (!text) return
      timer = window.setTimeout(
        () => {
          if (!el?.isConnected || !text || repeats(el, text)) return
          shown = true
          setTip({ text, el, x, y })
        },
        quick ? 0 : DELAY,
      )
    }
    const move = (e: PointerEvent) => {
      if (shown) return
      x = e.clientX
      y = e.clientY
    }
    const out = (e: PointerEvent) => {
      if (!e.relatedTarget) leave()
    }
    // (not for a list that scrolls elsewhere)
    const scroll = (e: Event) => {
      if (el && e.target instanceof Node && e.target.contains(el)) hide()
    }

    document.addEventListener('pointerover', over)
    document.addEventListener('pointermove', move)
    document.addEventListener('pointerout', out)
    document.addEventListener('pointerdown', hide, true)
    document.addEventListener('keydown', hide, true)
    document.addEventListener('scroll', scroll, true)
    window.addEventListener('blur', leave)
    return () => {
      leave()
      document.removeEventListener('pointerover', over)
      document.removeEventListener('pointermove', move)
      document.removeEventListener('pointerout', out)
      document.removeEventListener('pointerdown', hide, true)
      document.removeEventListener('keydown', hide, true)
      document.removeEventListener('scroll', scroll, true)
      window.removeEventListener('blur', leave)
    }
  }, [])

  // under the element, inside of the window; over it where there is no room, or
  // where another card (.tip-anchor) comes under it
  useLayoutEffect(() => {
    const c = card.current
    if (!tip || !c) return
    const r = tip.el.getBoundingClientRect()
    const tall = r.height > TALL
    const top = (tall ? tip.y + GAP : r.bottom) + GAP
    const above = !!tip.el.closest('.tip-anchor') || top + c.offsetHeight + EDGE > window.innerHeight
    const left = Math.max(EDGE, Math.min(tip.x - 20, window.innerWidth - c.offsetWidth - EDGE))
    c.style.left = `${left}px`
    c.style.top = `${above ? Math.max(EDGE, (tall ? tip.y : r.top) - GAP - c.offsetHeight) : top}px`
    c.style.setProperty('--arrow', `${Math.max(10, Math.min(tip.x - left - 6, c.offsetWidth - 22))}px`)
    c.classList.toggle('above', above)
  }, [tip])

  if (!tip) return null
  return (
    <div className="tip-pop tip-text tip-title" ref={card} role="tooltip">
      {tip.text}
    </div>
  )
}
