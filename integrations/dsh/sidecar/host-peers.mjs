// Runtime imports made by a profile plugin happen after Vite has bundled the
// host. Use the host's actual exports for missing platform peers.
import {registerHooks} from 'node:module'
import {realpathSync} from 'node:fs'
import {join,sep} from 'node:path'
import {pathToFileURL} from 'node:url'
import * as cordis from '@deepseek-ai/cordis'
import * as commands from '@deepseek-ai/dsh-commands'
import * as credentials from '@deepseek-ai/dsh-credentials'
import * as homePaths from '@deepseek-ai/dsh-home-paths'
import * as llm from '@deepseek-ai/dsh-llm'
import * as systemPrompt from '@deepseek-ai/dsh-system-prompt'
import * as tools from '@deepseek-ai/dsh-tools'

export const hostPeers = Object.freeze({
  '@deepseek-ai/cordis':cordis,
  '@deepseek-ai/dsh-commands':commands,
  '@deepseek-ai/dsh-credentials':credentials,
  '@deepseek-ai/dsh-home-paths':homePaths,
  '@deepseek-ai/dsh-llm':llm,
  '@deepseek-ai/dsh-system-prompt':systemPrompt,
  '@deepseek-ai/dsh-tools':tools,
})

// The entry re-exports hostPeers so class and symbol identity is shared with
// the services mounted in this process. No second copy of Cordis is loaded.
export function installHostPeers(profileDir,entryUrl) {
  const directory = pathToFileURL(join(realpathSync(profileDir),'node_modules')+sep).href
  const urls = new Map()
  return registerHooks({
    resolve(name,context,next) {
      if (!context.parentURL?.startsWith(directory) || !Object.hasOwn(hostPeers,name)) return next(name,context)
      try { return next(name,context) }
      catch (error) {
        const missingPackage = error.code === 'ERR_MODULE_NOT_FOUND' && error.message.startsWith("Cannot find package '"+name+"'")
        const missingModule = error.code === 'MODULE_NOT_FOUND' && error.message.startsWith("Cannot find module '"+name+"'")
        if (!missingPackage && !missingModule) throw error
        let url = urls.get(name)
        if (!url) {
          const source = ['import {hostPeers} from '+JSON.stringify(entryUrl),
            ...Object.keys(hostPeers[name]).map((key,index) =>
              'const v'+index+'=hostPeers['+JSON.stringify(name)+']['+JSON.stringify(key)+']; export {v'+index+' as '+JSON.stringify(key)+'}'),
          ].join('\n')
          url = 'data:text/javascript,'+encodeURIComponent(source)
          urls.set(name,url)
        }
        return {url,shortCircuit:true}
      }
    },
  })
}
