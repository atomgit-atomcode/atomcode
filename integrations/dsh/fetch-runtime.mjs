// Invoked by the Rust host in a fresh process on explicit first use.
// stdout carries only the uncompressed tar. Rust verifies its compiled-in pin.
import {gunzipSync} from 'node:zlib'

try {
  const [major,minor] = process.versions.node.split('.').map(Number)
  if (major < 24 || (major === 24 && minor < 9)) throw Error('DSH requires Node >=24.9')
  const response = await fetch(process.argv[1],{signal:AbortSignal.timeout(30000)})
  if (!response.ok) throw Error('Runtime download returned HTTP ' + response.status)
  const chunks = []
  let size = 0
  for await (const chunk of response.body) {
    size += chunk.length
    if (size > 8 * 1024 * 1024) throw Error('Runtime archive exceeds 8 MiB')
    chunks.push(chunk)
  }
  process.stdout.write(gunzipSync(Buffer.concat(chunks),{maxOutputLength:16 * 1024 * 1024}))
} catch (error) {
  console.error(error.message)
  process.exitCode = 1
}
