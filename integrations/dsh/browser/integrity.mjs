import {sha256,sha384,sha512} from '@noble/hashes/sha2.js'

const algorithms = {256:sha256,384:sha384,512:sha512}

// Check the original response bytes before decoding or rewriting any CSS.
export async function verifyStyleIntegrity(blob, metadata) {
  if (!metadata.trim()) return
  const byAlgorithm = new Map()
  for (const item of metadata.split(/[\t\n\f\r ]+/)) {
    const match = /^(sha256|sha384|sha512)-([A-Za-z0-9+/_-]+={0,2})(?:\?[^\s]*)?$/.exec(item)
    if (!match) continue
    const [,algorithm,encoded] = match
    if (!byAlgorithm.has(algorithm)) byAlgorithm.set(algorithm,new Set())
    byAlgorithm.get(algorithm).add(encoded.replace(/-/g,'+').replace(/_/g,'/').replace(/=+$/,''))
  }
  for (const bits of [512,384,256]) {
    const expected = byAlgorithm.get('sha'+bits)
    if (!expected) continue
    const bytes = await blob.arrayBuffer()
    const hash = crypto.subtle ? await crypto.subtle.digest('SHA-'+bits,bytes)
      : algorithms[bits](new Uint8Array(bytes))
    const actual = btoa(String.fromCharCode(...new Uint8Array(hash))).replace(/=+$/,'')
    if (expected.has(actual)) return
    break
  }
  throw Error('Plugin stylesheet integrity check failed')
}
