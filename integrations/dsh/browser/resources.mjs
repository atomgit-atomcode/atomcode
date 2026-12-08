// Declarative media in an opaque plugin document uses the same bound routes as fetch.
const attributes = {IMG:['src','srcset'], SOURCE:['srcset','src'], VIDEO:['src','poster'], AUDIO:['src']}
const selector = 'img,source,video,audio'

export function relativeResource(value, base = 'https://plugin.invalid/') {
  if (!value || /^[\s]*(?:[a-z][a-z\d+.-]*:|[/\\]{2}|#)/i.test(value)) return
  const url = new URL(value, base)
  if (url.origin === 'https://plugin.invalid') return url
}

// Scan URL tokens separately from descriptors. Commas in data URLs and in
// ordinary filenames belong to the URL; only trailing commas separate bare URLs.
function imageCandidates(raw) {
  const candidates = []
  const tokens = /[^,\t\n\f\r ](?:[^\t\n\f\r ]*)/g
  let token
  while ((token = tokens.exec(raw))) {
    const url = token[0].replace(/,+$/, '')
    candidates.push({start:token.index,end:token.index+url.length,path:relativeResource(url)})
    if (url.length === token[0].length) {
      let depth = 0
      while (tokens.lastIndex < raw.length) {
        const char = raw[tokens.lastIndex++]
        if (char === '(') depth++
        else if (char === ')' && depth) depth--
        else if (char === ',' && !depth) break
      }
    }
  }
  return candidates.filter(candidate => candidate.path)
}

export async function mediaBlob(response, limit) {
  const reader = response.body?.getReader()
  if (!reader) throw Error('Empty plugin media response')
  const chunks = []
  let size = 0
  try {
    for (;;) {
      const {value,done} = await reader.read()
      if (done) break
      size += value.byteLength
      if (size > limit) {
        await reader.cancel()
        throw Error('Plugin media exceeds 32 MiB')
      }
      chunks.push(value)
    }
  } finally {
    reader.releaseLock()
  }
  return new Blob(chunks,{type:response.headers.get('content-type') || ''})
}

export function installPluginResources() {
  const resources = new Map()
  function release(node, attr) {
    const entries = resources.get(node)
    const previous = entries?.get(attr)
    if (!previous) return
    previous.controller.abort()
    for (const url of previous.blobs) URL.revokeObjectURL(url)
    entries.delete(attr)
    if (!entries.size) resources.delete(node)
  }
  async function update(node, attr) {
    const raw = node.getAttribute(attr)
    const previous = resources.get(node)?.get(attr)
    if (previous && (raw === previous.raw || raw === previous.rendered)) return
    release(node,attr)
    if (!raw) return
    const parent = node.parentElement
    if (node.tagName === 'SOURCE' && !(attr === 'srcset' ? parent?.tagName === 'PICTURE' : parent instanceof HTMLMediaElement)) return
    const candidates = attr === 'srcset' ? imageCandidates(raw) :
      [{start:0,end:raw.length,path:relativeResource(raw)}].filter(candidate => candidate.path)
    if (!candidates.length) return
    const entry = {raw,controller:new AbortController(),blobs:[]}
    if (!resources.has(node)) resources.set(node,new Map())
    resources.get(node).set(attr,entry)
    try {
      let rendered = '', offset = 0, remaining = 32 * 1024 * 1024
      for (const {start,end,path} of candidates) {
        const response = await fetch(path.pathname + path.search,{signal:entry.controller.signal})
        if (!response.ok) {
          await response.body?.cancel()
          if (attr === 'srcset') continue
          throw Error('Plugin media unavailable')
        }
        const bytes = await mediaBlob(response,remaining)
        if (entry.controller.signal.aborted || node.getAttribute(attr) !== raw || !node.isConnected) return
        remaining -= bytes.size
        const blob = URL.createObjectURL(bytes)
        entry.blobs.push(blob)
        rendered += raw.slice(offset,start) + blob + path.hash
        offset = end
      }
      if (!entry.blobs.length) throw Error('Plugin media unavailable')
      entry.rendered = rendered + raw.slice(offset)
      node.setAttribute(attr,entry.rendered)
      if (node.tagName === 'SOURCE' && parent instanceof HTMLMediaElement && !parent.hasAttribute('src')) {
        // Browsers do not rerun media selection when an existing source URL changes.
        // Preserve playback if another candidate has already been selected.
        if (!parent.currentSrc || parent.error || parent.currentSrc === previous?.rendered ||
            !Array.from(parent.children).some(child => child.getAttribute('src') === parent.currentSrc)) parent.load()
      }
    } catch {
      if (!entry.controller.signal.aborted && node.getAttribute(attr) === raw) {
        for (const url of entry.blobs.splice(0)) URL.revokeObjectURL(url)
        entry.failed = true
        node.dispatchEvent(new Event('error'))
      }
    }
  }
  function inspect(node) {
    for (const attr of attributes[node.tagName] ?? []) void update(node,attr)
  }
  // The browser can report its CSP refusal of the original URL while the bound
  // request is pending. Deliver the outcome of the bound request to the component.
  document.addEventListener('error',event => {
    const image = event.target
    const nodes = image.parentElement?.tagName === 'PICTURE'
      ? [image,...image.parentElement.querySelectorAll('source')] : [image]
    if (nodes.some(node => [...(resources.get(node) ?? [])].some(([attr,entry]) =>
      !entry.failed && node.getAttribute(attr) === entry.raw))) event.stopImmediatePropagation()
  },true)
  new MutationObserver(records => {
    let detached = false
    for (const record of records) {
      if (record.type === 'attributes') inspect(record.target)
      for (const node of record.addedNodes) {
        if (node.nodeType !== Node.ELEMENT_NODE) continue
        inspect(node)
        node.querySelectorAll(selector).forEach(inspect)
      }
      detached ||= record.removedNodes.length > 0
    }
    if (detached) for (const [node,entries] of resources) {
      if (node.isConnected) continue
      for (const [attr,entry] of entries) {
        if (entry.rendered && node.getAttribute(attr) === entry.rendered) node.setAttribute(attr,entry.raw)
        release(node,attr)
      }
    }
  }).observe(document,{subtree:true,childList:true,attributes:true,attributeFilter:['src','srcset','poster']})
  document.querySelectorAll(selector).forEach(inspect)
}
