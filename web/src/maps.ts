import L from 'leaflet'

/** A colour of the styles (of the theme), for what is drawn without them. */
export function cssColor(name: string, fallback: string) {
  const v = getComputedStyle(document.documentElement).getPropertyValue(name).trim()
  return v || fallback
}

// The base maps, the same for every map of transmitters: the plain one by
// default (the topographic one is busy), the topographic and a dark one to
// choose (the plain one with its colours turned, as map.magicdab.org has it: no
// other source of tiles); the choice kept.
const OSM_ATTR = '© <a href="https://www.openstreetmap.org/copyright">OpenStreetMap</a> contributors'
export function baseMaps(m: L.Map, t: (k: string) => string): Record<string, L.TileLayer> {
  const osm = (dark: boolean) =>
    L.tileLayer('https://tile.openstreetmap.org/{z}/{x}/{y}.png', {
      maxZoom: 18,
      // OSM blocks tiles sent without a Referer; set on each tile so that a proxy's
      // Referrer-Policy (e.g. same-origin from nginx) cannot strip it
      referrerPolicy: 'strict-origin-when-cross-origin',
      attribution: OSM_ATTR,
      ...(dark ? { className: 'tiles-dark' } : {}),
    })
  const layers: Record<string, L.TileLayer> = {
    topo: L.tileLayer('https://{s}.tile.opentopomap.org/{z}/{x}/{y}.png', {
      maxZoom: 17,
      attribution: `${OSM_ATTR}, SRTM | © <a href="https://opentopomap.org">OpenTopoMap</a> (CC-BY-SA)`,
    }),
    plain: osm(false),
    dark: osm(true),
  }
  let chosen = 'plain'
  try {
    chosen = localStorage.getItem('magicdab-tii-map') || 'plain'
  } catch {
    // (no stored choice)
  }
  ;(layers[chosen] ?? layers.plain).addTo(m)
  m.on('baselayerchange', (e: L.LayersControlEvent) => {
    const key = Object.keys(layers).find((k) => layers[k] === e.layer)
    try {
      if (key) localStorage.setItem('magicdab-tii-map', key)
    } catch {
      // (not kept)
    }
  })
  return { [t('tii_map_topo')]: layers.topo, [t('tii_map_plain')]: layers.plain, [t('tii_map_dark')]: layers.dark }
}

/** The colour of a transmitter by how long ago it was heard (s): the last hour, the last day, before. */
export function ageColor(age: number) {
  if (age <= 3600) return cssColor('--sig-good', '#22b37a')
  if (age <= 86400) return cssColor('--sig-mid', '#f5a524')
  return '#7d8ba3'
}
