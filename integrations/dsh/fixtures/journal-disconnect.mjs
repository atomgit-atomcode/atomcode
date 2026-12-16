import { existsSync, readFileSync, renameSync, writeFileSync } from 'node:fs'
// The test polls for the final name before parsing its contents.
function publish(path, bytes) {
  const temporary = new URL(path.href + '.' + process.pid + '.tmp')
  writeFileSync(temporary,bytes)
  renameSync(temporary,path)
}
import { createInterface } from 'node:readline'
const saved = new URL('./committed-request', import.meta.url)
const rejected = new URL('./stale-rejection', import.meta.url)
const sent = new URL('./lost-reply', import.meta.url)
const write = process.stdout.write.bind(process.stdout)
let opening, first
process.env.DSH_TEST_PAIR = '1'
createInterface({input:process.stdin}).on('line', line => {
  const response = JSON.parse(line)
  if (opening && response.id === opening && response.result && existsSync(sent)) {
    write(JSON.stringify({...JSON.parse(readFileSync(saved)),id:'late-old-fact'})+'\n')
  }
  if (response.id === 'duplicate-fact') {
    publish(new URL('./duplicate-ack',import.meta.url), JSON.stringify(response))
    if (existsSync(sent)) process.exit(23)
  }
  if (response.id === 'late-old-fact') publish(rejected,JSON.stringify(response))
})
process.stdout.write = (chunk, ...args) => {
  const reply = JSON.parse(chunk)
  if (reply.method === 'fact/open') opening = reply.id
  if (reply.method === 'fact/commit' && !existsSync(sent)) {
    if (reply.params.shadowSeq === 1) {
      first = chunk
      publish(saved, chunk)
      return true
    }
    write(chunk)
    write(first)
    return write(JSON.stringify({...JSON.parse(first),id:'duplicate-fact'})+'\n')
  }
  if (reply.result?.callId && reply.result?.result && !existsSync(sent)) {
    publish(sent, JSON.stringify(reply.result))
    if (existsSync(new URL('./duplicate-ack',import.meta.url))) process.exit(23)
    return true
  }
  if (reply.result?.callId && existsSync(new URL('./forge-watermark', import.meta.url))) {
    reply.result.factsThrough = Number.MAX_SAFE_INTEGER
    return write(JSON.stringify(reply)+'\n', ...args)
  }
  return write(chunk, ...args)
}
await import('./bundle.mjs')
