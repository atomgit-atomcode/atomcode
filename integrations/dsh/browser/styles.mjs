// Bind CSS declaration URLs to the same package revision as DOM media.
import {tokenize,tokenTypes as T} from 'css-tree/tokenizer'
import {string,url} from 'css-tree/utils'
import {verifyStyleIntegrity} from './integrity.mjs'
import {relativeResource,mediaBlob} from './resources.mjs'

function candidates(value,base) {
  if (!value.toLowerCase().includes('url(')) return []
  const found = []
  let quoted
  function add(start,end,address) {
    const path = relativeResource(address,base)
    if (path) found.push({start,end,path})
  }
  tokenize(value,(type,start,end) => {
    const token = value.slice(start,end)
    if (type === T.Url) add(start,end,url.decode(token))
    if (type === T.WhiteSpace || type === T.Comment) return
    if (type === T.Function && token.toLowerCase() === 'url(') quoted = {start}
    else if (quoted && type === T.String) quoted.address = string.decode(token)
    else {
      if (quoted?.address && type === T.RightParenthesis) add(quoted.start,end,quoted.address)
      quoted = undefined
    }
  })
  return found
}

export function installPluginStyles() {
  const owners = new Map()
  const linked = new Map()
  const bases = new WeakMap()
  function syncLink(link) {
    const href = link.getAttribute('href')
    const path = link.isConnected && link.relList.contains('stylesheet') && !link.relList.contains('alternate') &&
      (!link.type || link.type.toLowerCase() === 'text/css') && relativeResource(href)
    let entry = linked.get(link)
    if (entry && (!path || path.href !== entry.path.href || link.integrity !== entry.integrity)) {
      entry.controller.abort()
      entry.style.remove()
      linked.delete(link)
      entry = undefined
    }
    if (!path) return
    if (!entry) {
      entry = {path,integrity:link.integrity,style:document.createElement('style'),controller:new AbortController()}
      bases.set(entry.style,path)
      linked.set(link,entry)
      void loadLink(link,entry)
    }
    const media = link.disabled ? 'not all' : link.media
    if (entry.style.media !== media) entry.style.media = media
    if (link.nextSibling !== entry.style) link.after(entry.style)
  }
  async function loadLink(link,entry) {
    const {controller,path,style} = entry
    try {
      const response = await fetch(path.pathname+path.search,{signal:controller.signal})
      if (!response.ok || response.headers.get('content-type')?.split(';')[0].trim().toLowerCase() !== 'text/css') {
        await response.body?.cancel()
        throw Error('Plugin stylesheet unavailable')
      }
      const blob = await mediaBlob(response,32*1024*1024)
      await verifyStyleIntegrity(blob,entry.integrity)
      const css = await blob.text()
      if (controller.signal.aborted || !link.isConnected || link.integrity !== entry.integrity || relativeResource(link.getAttribute('href'))?.href !== path.href) return
      style.textContent = css
      inspect(style)
      link.dispatchEvent(new Event('load'))
    } catch {
      if (controller.signal.aborted || !link.isConnected) return
      link.dispatchEvent(new Event('error'))
    }
  }
  document.addEventListener('error',event => {
    if (event.isTrusted && linked.has(event.target)) event.stopImmediatePropagation()
  },true)
  function release(entry) {
    entry.controller.abort()
    if (entry.rendered && entry.style.getPropertyValue(entry.name) === entry.rendered)
      entry.style.setProperty(entry.name,entry.original,entry.priority)
    for (const blob of entry.blobs) URL.revokeObjectURL(blob)
  }
  async function load(entry,urls) {
    const {original,style,name,controller,priority} = entry
    let value = '', offset = 0, remaining = 32*1024*1024
    try {
      for (const {start,end,path} of urls) {
        const response = await fetch(path.pathname+path.search,{signal:controller.signal})
        if (!response.ok) { await response.body?.cancel(); continue }
        const bytes = await mediaBlob(response,remaining)
        if (controller.signal.aborted || style.getPropertyValue(name) !== original) return
        remaining -= bytes.size
        const blob = URL.createObjectURL(bytes)
        entry.blobs.push(blob)
        value += original.slice(offset,start) + 'url('+JSON.stringify(blob+path.hash)+')'
        offset = end
      }
      if (!entry.blobs.length || controller.signal.aborted || style.getPropertyValue(name) !== original) return
      style.setProperty(name,value+original.slice(offset),priority)
      entry.rendered = style.getPropertyValue(name)
    } catch { /* Leave the original CSS fallback in effect. */ }
    finally {
      if (!entry.rendered) for (const blob of entry.blobs.splice(0)) URL.revokeObjectURL(blob)
    }
  }
  function inspect(owner) {
    const prior = owners.get(owner) ?? new Set()
    const next = new Set()
    function declarations(style) {
      for (const name of style) {
        const original = style.getPropertyValue(name)
        const existing = [...prior].find(e => e.style === style && e.name === name)
        if (existing && (original === existing.original || original === existing.rendered)) {
          next.add(existing)
          continue
        }
        const urls = candidates(original,bases.get(owner))
        if (!urls.length) continue
        const entry = {style,name,original,priority:style.getPropertyPriority(name),controller:new AbortController(),blobs:[]}
        next.add(entry)
        void load(entry,urls)
      }
    }
    function rules(list) {
      for (const rule of list ?? []) {
        if (rule.style) declarations(rule.style)
        if (rule.cssRules) rules(rule.cssRules)
      }
    }
    if (owner.isConnected) {
      if (owner.tagName === 'STYLE') rules(owner.sheet?.cssRules)
      if (owner.hasAttribute('style')) declarations(owner.style)
    }
    for (const entry of prior) if (!next.has(entry)) release(entry)
    if (next.size) owners.set(owner,next)
    else owners.delete(owner)
  }
  // CSS-in-JS engines can populate an empty <style> through CSSOM. Such edits
  // do not produce DOM mutation records. Batch synchronous rule insertions.
  const changed = new Set()
  function schedule(owner) {
    if (owner?.tagName !== 'STYLE') return
    if (!changed.size) queueMicrotask(() => {
      const batch = [...changed]
      changed.clear()
      batch.forEach(inspect)
    })
    changed.add(owner)
  }
  for (const prototype of [CSSStyleSheet.prototype,globalThis.CSSGroupingRule?.prototype]) {
    for (const method of ['insertRule','deleteRule']) {
      const original = prototype?.[method]
      if (!original) continue
      prototype[method] = function(...args) {
        const result = original.apply(this,args)
        schedule((this.parentStyleSheet ?? this).ownerNode)
        return result
      }
    }
  }
  const selector = 'link,style,[style]'
  new MutationObserver(records => {
    const dirty = new Set()
    for (const record of records) {
      const node = record.target
      if (record.type === 'attributes' || node.tagName === 'STYLE') dirty.add(node)
      if (node.parentElement?.tagName === 'STYLE') dirty.add(node.parentElement)
      for (const added of record.addedNodes) if (added.nodeType === Node.ELEMENT_NODE) {
        if (added.matches(selector)) dirty.add(added)
        added.querySelectorAll(selector).forEach(el => dirty.add(el))
      }
    }
    for (const node of owners.keys()) if (!node.isConnected) dirty.add(node)
    for (const link of linked.keys()) if (!link.isConnected || link.nextSibling !== linked.get(link).style) dirty.add(link)
    for (const node of dirty) {
      if (node.tagName === 'LINK') syncLink(node)
      inspect(node)
    }
  }).observe(document,{subtree:true,childList:true,characterData:true,attributes:true,attributeFilter:['style','href','rel','type','integrity','media','disabled']})
  document.querySelectorAll(selector).forEach(node => { if (node.tagName === 'LINK') syncLink(node); inspect(node) })
}
