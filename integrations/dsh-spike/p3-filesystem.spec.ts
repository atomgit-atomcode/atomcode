import {basename, join, resolve} from 'node:path'
import {Context} from '@deepseek-ai/cordis'
import {expect,it,vi} from 'vitest'
import {findProjectRoot, loadBaselineInstructionSet} from '../../packages/context/agent-instructions/src/files.ts'
import * as Present from '@deepseek-ai/dsh-tool-present'
import {shadowFactory} from './sidecar/shadow.mjs'
import * as FilesystemTools from '@deepseek-ai/dsh-tool-fs'
import * as Editor from '@deepseek-ai/dsh-tool-str-replace-editor'
import ToolRuntime from '@deepseek-ai/dsh-tools'
import SystemPrompt from '@deepseek-ai/dsh-system-prompt'
import SessionProjectionRegistry from '@deepseek-ai/dsh-session-projection'
import * as NativeRegistry from '@deepseek-ai/dsh-tool-registry-native'
import { ShadowSessionData } from './sidecar/session-data.mjs'
import {executeToolFixture} from '@deepseek-ai/dsh-tool-testkit'
import {installFilesystem} from './sidecar/fs.mjs'

// Use native absolute paths for the original tools and for host RPC assertions.
const project = resolve('/project')
const note = resolve('/note')

it('keeps targets with their session generation and decodes text like dsh-fs-local',async () => {
  const ctx = new Context()
  const signal = new AbortController().signal
  let live = {session:'lead',epoch:'one',signal}
  let bytes = Buffer.from([0xef,0xbb,0xbf,0xe4,0xb8,0xad,0x0d,0x0a])
  const host = vi.fn(async (method,params) => {
    if (method === 'fs/resolve') return {displayPath:params.path,targetKey:params.path}
    expect(method).toBe('fs/read')
    return {base64:bytes.toString('base64')}
  })
  try {
    installFilesystem(ctx,() => live,host)
    const target = await ctx.fs.resolve('file',{cwd:project})
    expect(await ctx.fs.readText(target)).toBe('中\r\n')
    for (const binary of [[0xff],[0x61,0]]) {
      bytes = Buffer.from(binary)
      await expect(ctx.fs.readText(target)).rejects.toHaveProperty('code','FS_NOT_TEXT')
    }
    const count = host.mock.calls.length
    await expect(ctx.fs.readBytes(target,AbortSignal.abort(),8)).rejects.toHaveProperty('code','FS_ABORTED')
    live = {...live,session:'member'}
    await expect(ctx.fs.readBytes(target,signal,8)).rejects.toHaveProperty('code','FS_IO_ERROR')
    live = {...live,session:'lead',epoch:'two'}
    await expect(ctx.fs.readBytes(target,signal,8)).rejects.toHaveProperty('code','FS_IO_ERROR')
    expect(host.mock.calls).toHaveLength(count)
  } finally { await ctx.fiber.dispose() }
})

it('lets the original agent-instructions root search distinguish missing markers from denied metadata',async () => {
  const ctx = new Context()
  const signal = new AbortController().signal
  const probed: string[] = []
  let deny = false
  const host = async (method,params) => {
    if (method === 'fs/resolve') return {displayPath:params.path,targetKey:params.path}
    expect(params.read).toEqual({kind:'stat'})
    probed.push(params.path)
    if (deny) return {error:'denied',code:'FS_PERMISSION_DENIED'}
    const info = params.path === join(project,'.git') ? {type:'directory',size:64,version:'dir-v1'} : null
    return {base64:Buffer.from(JSON.stringify(info)).toString('base64')}
  }
  try {
    installFilesystem(ctx,() => ({session:'lead',epoch:'one',signal}),host)
    expect(await findProjectRoot(join(project,'src'),['.git'],ctx.fs,signal)).toBe(project)
    expect(probed).toEqual([join(project,'src','.git'),join(project,'.git')])
    deny = true
    await expect(findProjectRoot(join(project,'src'),['.git'],ctx.fs,signal)).rejects.toHaveProperty('code','FS_PERMISSION_DENIED')
  } finally { await ctx.fiber.dispose() }
})

it('streams approved UTF-8 across decoder boundaries and closes on cancellation or operation change',async () => {
  const ctx = new Context()
  const signal = new AbortController().signal
  let operation = {}
  let bytes = Buffer.from('a'.repeat(65535) + '字尾')
  let deny = false
  const host = vi.fn(async (method,params) => {
    if (method === 'fs/resolve') return {displayPath:params.path,targetKey:params.path}
    expect(params.read.kind).toBe('whole')
    return deny ? {error:'withheld',code:'FS_PERMISSION_DENIED'} : {base64:bytes.toString('base64')}
  })
  try {
    installFilesystem(ctx,() => ({session:'lead',epoch:'one',operation,signal}),host)
    const file = await ctx.fs.resolve(resolve('/file'))
    const open = async (stop?: AbortSignal) => (await ctx.fs.streamText(file,stop))[Symbol.asyncIterator]()
    const unused = await open()
    await unused.return?.()
    expect(host).toHaveBeenCalledTimes(1)
    const iter = await open()
    expect((await iter.next()).value).toBe('a'.repeat(65535))
    expect((await iter.next()).value).toBe('字尾')
    expect((await iter.next()).done).toBe(true)
    const stop = new AbortController()
    const stopped = await open(stop.signal)
    await stopped.next()
    stop.abort()
    await expect(stopped.next()).rejects.toHaveProperty('code','FS_ABORTED')
    const retired = await open()
    await retired.next()
    operation = {}
    await expect(retired.next()).rejects.toThrow('Obsolete filesystem operation')
    deny = true
    await expect((await open()).next()).rejects.toHaveProperty('code','FS_PERMISSION_DENIED')
    deny = false
    bytes = Buffer.from([0xe5,0xad])
    await expect((await open()).next()).rejects.toHaveProperty('code','FS_NOT_TEXT')
  } finally { await ctx.fiber.dispose() }
})

it('loads original agent-instructions baseline content using the bridged stat and text iterator',async () => {
  const ctx = new Context()
  const signal = new AbortController().signal
  const path = join(project,'AGENTS.md')
  const content = 'Review the 字 fixture before editing.'
  const reads: string[] = []
  const host = async (method, params) => {
    if (method === 'fs/resolve') return {displayPath:params.path,targetKey:params.path}
    if (params.read.kind === 'stat') {
      const info = params.path === path ? {type:'file',size:Buffer.byteLength(content),version:'v1'} : null
      return {base64:Buffer.from(JSON.stringify(info)).toString('base64')}
    }
    expect(params.path).toBe(path)
    reads.push(params.path)
    return {base64:Buffer.from(content).toString('base64')}
  }
  try {
    installFilesystem(ctx,() => ({session:'lead',epoch:'one',signal}),host)
    const set = await loadBaselineInstructionSet({cwd:project,projectRoot:project,dshHome:resolve('/dsh'),agentsHome:resolve('/agents'),
      instructionFileCandidates:['AGENTS.md'],localInstructionFileCandidates:[],maxBytes:4096,signal},ctx.fs)
    expect(set?.included).toMatchObject([{absolutePath:path,content,version:'v1'}])
    expect(reads).toEqual([path])
  } finally { await ctx.fiber.dispose() }
})

it('cancels a directory listing between children without returning partial metadata', async () => {
  const ctx = new Context()
  const stop = new AbortController()
  const observed: string[] = []
  const encode = value => ({base64:Buffer.from(JSON.stringify(value)).toString('base64')})
  try {
    installFilesystem(ctx,() => ({session:'lead',epoch:'one',signal:stop.signal}),async (method,params) => {
      if (method === 'fs/resolve') return {displayPath:params.path,targetKey:params.path}
      if (params.read.kind === 'listNames') return encode(['later','first'])
      if (params.path === project) return encode({type:'directory',size:0,version:'dir'})
      observed.push(params.path)
      stop.abort()
      return encode({type:'file',size:42,version:'1'})
    })
    const target = await ctx.fs.resolve(project)
    await expect(ctx.fs.listDir(target,stop.signal)).rejects.toHaveProperty('code','FS_ABORTED')
    expect(observed).toEqual([join(project,'first')])
  } finally { await ctx.fiber.dispose() }
})

it('lets the original str_replace_editor traverse two directory levels through bridged targets', async () => {
  const ctx = new Context()
  const signal = new AbortController().signal
  const dirs = new Map([[project,['src','.private']],[join(project,'src'),['index.ts']]])
  try {
    installFilesystem(ctx,() => ({session:'lead',epoch:'one',signal}),async (method,params) => {
      if (method === 'fs/resolve') return {displayPath:params.path,targetKey:params.path}
      const value = params.read.kind === 'listNames' ? dirs.get(params.path) :
        {type:dirs.has(params.path) ? 'directory' : 'file',size:4,version:'v1'}
      return {base64:Buffer.from(JSON.stringify(value)).toString('base64')}
    })
    await ctx.plugin(ShadowSessionData)
    await ctx.plugin(SessionProjectionRegistry)
    await ctx.plugin(SystemPrompt)
    await ctx.plugin(ToolRuntime)
    await ctx.plugin(NativeRegistry)
    await ctx.plugin(Editor,{})
    const result = await executeToolFixture(ctx,{signal,callId:'directory-view',name:'str_replace_editor',
      arguments:{command:'view',path:project}})
    expect(result.content).toHaveLength(1)
    expect(result.content[0].text).toContain(`d\t${join(project,'src')}\nf\t${join(project,'src','index.ts')}`)
    expect(result.content[0].text).not.toContain('.private')
  } finally { await ctx.fiber.dispose() }
})

it('lets original present reject a link and journal only the regular file',async () => {
  const ctx = new Context()
  const signal = new AbortController().signal
  const saved = []
  const host = async (method,p) => {
    if (method === 'fact/open') return {seed:[{type:'turn/start',data:{turn:1},time:0}],resume:true,shadowEpoch:'one',workingDirectory:project}
    if (method === 'fact/commit') { saved.push(p.event); return p.shadowSeq }
    if (method === 'workingDirectory/ensure') return project
    if (method === 'fs/resolve') return {targetKey:p.path,displayPath:p.path}
    if (method === 'fs/read') {
      const kind = basename(p.path) === 'alias' ? 'symlink' : 'file'
      if (kind === 'symlink') expect(p.read.kind).toBe('lstat')
      return {base64:Buffer.from(JSON.stringify({type:kind,version:'one',size:5})).toString('base64')}
    }
    throw Error('Unexpected request '+method)
  }
  try {
    await ctx.plugin(SystemPrompt)
    await ctx.plugin(ToolRuntime)
    await ctx.plugin(NativeRegistry)
    const factory = await shadowFactory(ctx,'lead',host,false,false,false,project,true)
    await ctx.plugin(Present,{maxFiles:2})
    await factory.attach('lead')
    const call = path => factory.run({callId:path},() => executeToolFixture(ctx,{
      signal,callId:path,name:'present',agent:factory.agentFor('lead'),arguments:{files:[{path}]},
    }))
    const link = await call('alias')
    expect(link.isError).toBe(true)
    expect(link.content[0].text).toContain('not a regular file')
    const file = await call('report')
    expect(file.content[0].text).toBe(`Presented ${join(project,'report')}`)
    expect(saved.filter(e => e.type === 'deliverables/presented').map(e => e.data.files)).toEqual([[{path:join(project,'report')}]])
  } finally { await ctx.fiber.dispose() }
})

it('runs original str_replace_editor create through the negotiated host operation',async () => {
  const ctx = new Context()
  const signal = new AbortController().signal
  const creates = []
  try {
    installFilesystem(ctx,() => ({session:'lead',epoch:'one',signal}),async (method,p) => {
      if (method === 'fs/resolve') return {displayPath:p.path,targetKey:p.path}
      if (method === 'fs/read') return {base64:Buffer.from('null').toString('base64')}
      expect(method).toBe('fs/create')
      expect(p.targetKey).toBe(join(project,'note'))
      expect(p.content).toBe('Hello')
      creates.push(p)
      if (creates.length > 1) return {error:'occupied',code:'FS_NOT_OBSERVED'}
      return {operation:'create',version:'one',before:null,after:p.content}
    },true)
    await ctx.plugin(ShadowSessionData)
    await ctx.plugin(SessionProjectionRegistry)
    await ctx.plugin(SystemPrompt)
    await ctx.plugin(ToolRuntime)
    await ctx.plugin(NativeRegistry)
    await ctx.plugin(Editor,{})
    const run = id => executeToolFixture(ctx,{signal,callId:id,name:'str_replace_editor',
      arguments:{command:'create',path:join(project,'note'),file_text:'Hello'}})
    const first = await run('new')
    expect(first.isError).not.toBe(true)
    expect(first.content[0].text).toContain(join(project,'note'))
    const second = await run('collision')
    expect(second.isError).toBe(true)
    expect(second.content[0].text).toContain('already exists')
    expect(creates).toHaveLength(2)
  } finally { await ctx.fiber.dispose() }
})

it('runs the original editor replacement with its observed version and normalized diff basis',async () => {
  const ctx = new Context()
  const signal = new AbortController().signal
  let stored = 'first\r\nsecond'
  let version = 'initial'
  try {
    installFilesystem(ctx,() => ({session:'lead',epoch:'one',signal}),async (method,p) => {
      if (method === 'fs/resolve') return {displayPath:p.path,targetKey:p.path}
      if (method === 'fs/replace') {
        expect(p.version).toBe(version)
        expect(p.before).toBe(stored.replaceAll('\r\n','\n'))
        stored = p.content
        version = version === 'initial' ? 'updated' : 'inserted'
        return {operation:'update',version,before:p.before,after:stored.replaceAll('\r\n','\n')}
      }
      expect(method).toBe('fs/read')
      const value = p.read.kind === 'stat' ? JSON.stringify({type:'file',size:Buffer.byteLength(stored),version}) : stored
      return {base64:Buffer.from(value).toString('base64')}
    },true,true)
    await ctx.plugin(ShadowSessionData)
    await ctx.plugin(SessionProjectionRegistry)
    await ctx.plugin(SystemPrompt)
    await ctx.plugin(ToolRuntime)
    await ctx.plugin(NativeRegistry)
    await ctx.plugin(Editor,{})
    const result = await executeToolFixture(ctx,{signal,callId:'edit',name:'str_replace_editor',
      arguments:{command:'str_replace',path:join(project,'note'),old_str:'second',new_str:'changed'}})
    expect(result.isError).not.toBe(true)
    expect(result.content[0].text).toContain('edited successfully')
    expect(stored).toBe('first\r\nchanged')
    expect(version).toBe('updated')
    const inserted = await executeToolFixture(ctx,{signal,callId:'insert',name:'str_replace_editor',
      arguments:{command:'insert',path:join(project,'note'),insert_line:1,new_str:'middle'}})
    expect(inserted.isError).not.toBe(true)
    expect(stored).toBe('first\r\nmiddle\nchanged')
    expect(version).toBe('inserted')
  } finally { await ctx.fiber.dispose() }
})

it('rejects an explicit DSH sandbox policy before sending any write or diff request',async () => {
  const ctx = new Context()
  const signal = new AbortController().signal
  const methods = []
  try {
    installFilesystem(ctx,() => ({session:'lead',epoch:'one',signal}),async (method,p) => {
      methods.push(method)
      return {displayPath:p.path,targetKey:p.path}
    },true,true)
    const target = await ctx.fs.resolve(join(project,'note'))
    for (const intent of [{kind:'createIfAbsent'},{kind:'replaceIfVersion',version:'one'}]) {
      await expect(ctx.fs.writeText(target,'data',intent,signal,{mode:'read-only',workspaceRoot:project}))
        .rejects.toMatchObject({code:'FS_SANDBOX_DENIED'})
    }
    expect(methods).toEqual(['fs/resolve'])
  } finally { await ctx.fiber.dispose() }
})

it('edits and patches one observed version with native result policies and DSH line endings',async () => {
  const ctx = new Context()
  const signal = new AbortController().signal
  let bytes = Buffer.from('x\r\nx\r\nend\r\n')
  let revision = 0
  let deny = false
  let denyRead = false
  let changeDuringRead = false
  let writes = 0
  try {
    installFilesystem(ctx,() => ({session:'lead',epoch:'one',signal}),async (method,p) => {
      if (method === 'fs/resolve') return {displayPath:p.path,targetKey:p.path}
      if (method === 'fs/replace') {
        writes++
        expect(p.version).toBe(String(revision))
        if (deny) return {error:'write result withheld',code:'FS_PERMISSION_DENIED'}
        bytes = Buffer.from(p.content)
        return {version:String(++revision),before:p.before,after:p.content.replaceAll('\r\n','\n')}
      }
      if (p.read.kind === 'whole') {
        if (denyRead) return {error:'read result withheld',code:'FS_PERMISSION_DENIED'}
        if (changeDuringRead) revision++
      }
      const result = p.read.kind === 'stat' ? Buffer.from(JSON.stringify({type:'file',version:String(revision)})) : bytes
      return {base64:result.toString('base64')}
    },true,true)
    const target = await ctx.fs.resolve(note)
    const edit = (oldString,replaceAll=false,expected=undefined) =>
      ctx.fs.editText(target,{oldString,newString:'$&',replaceAll},expected,signal)
    const patch = line => ctx.fs.patchText(target,[{lineNumber:1,isEndOfFile:true,oldLines:[line],newLines:['ok']}],undefined,signal)
    await expect(edit('x')).rejects.toHaveProperty('code','FS_AMBIGUOUS_EDIT')
    await expect(edit('absent')).rejects.toHaveProperty('code','FS_EDIT_NOT_FOUND')
    await expect(edit('absent',false,{version:'stale'})).rejects.toHaveProperty('code','FS_STALE_VERSION')
    await expect(patch('absent')).rejects.toHaveProperty('code','FS_PATCH_MISMATCH')
    expect(writes).toBe(0)
    expect(await edit('x',true)).toEqual({version:'1',before:'x\nx\nend\n',after:'$&\n$&\nend\n'})
    expect(await patch('end')).toEqual({version:'2',before:'$&\n$&\nend\n',after:'$&\n$&\nok\n'})
    expect(bytes.toString()).toBe('$&\r\n$&\r\nok\r\n')
    ctx.provide('workingDirectory',{defaultDirectory:project})
    await ctx.plugin(ShadowSessionData)
    await ctx.plugin(SessionProjectionRegistry)
    await ctx.plugin(SystemPrompt)
    await ctx.plugin(ToolRuntime)
    await ctx.plugin(NativeRegistry)
    await ctx.plugin(FilesystemTools,{read:false,write:false,readImage:false,edit:true,applyPatch:true})
    const call = (name,args) => executeToolFixture(ctx,{name,callId:name,signal,arguments:args})
    const literal = await call('edit',{file_path:note,old_string:'ok',new_string:'updated'})
    expect(literal.isError,literal.content[0]?.text).not.toBe(true)
    const patched = await call('apply_patch',{input:`*** Begin Patch\n*** Update File: ${note}\n@@\n-updated\n+ok\n*** End Patch`})
    expect(patched.isError,patched.content[0]?.text).not.toBe(true)
    expect(bytes.toString()).toBe('$&\r\n$&\r\nok\r\n')
    deny = true
    await expect(edit('ok')).rejects.toHaveProperty('code','FS_PERMISSION_DENIED')
    denyRead = true
    await expect(patch('ok')).rejects.toHaveProperty('code','FS_PERMISSION_DENIED')
    denyRead = false
    changeDuringRead = true
    await expect(edit('absent')).rejects.toHaveProperty('code','FS_STALE_VERSION')
    changeDuringRead = false
    bytes = Buffer.from([0x61,0])
    await expect(edit('a')).rejects.toHaveProperty('code','FS_NOT_TEXT')
    expect(writes).toBe(5)
  } finally { await ctx.fiber.dispose() }
})

it('runs the original write tool without an observation and returns create and overwrite receipts',async () => {
  const ctx = new Context()
  const signal = new AbortController().signal
  let stored
  let writes = 0
  try {
    installFilesystem(ctx,() => ({session:'lead',epoch:'one',signal}),async (method,p) => {
      if (method === 'fs/resolve') return {displayPath:p.path,targetKey:p.path}
      if (method === 'fs/read') {
        const value = p.read.kind === 'stat' ? JSON.stringify(stored === undefined ? null :
          {type:'file',size:Buffer.byteLength(stored),version:String(writes)}) : stored
        return {base64:Buffer.from(value).toString('base64')}
      }
      expect(method).toBe('fs/write')
      expect(p.version).toBeUndefined()
      const creating = stored === undefined
      expect(p.before).toBe(creating ? null : stored.replaceAll('\r\n','\n'))
      expect(p.basisVersion).toBe(creating ? undefined : String(writes))
      stored = p.content
      return {operation:creating ? 'create' : 'update',version:String(++writes),
        before:p.before,after:stored.replaceAll('\r\n','\n')}
    },false,false,true)
    ctx.provide('workingDirectory',{defaultDirectory:project})
    await ctx.plugin(ShadowSessionData)
    await ctx.plugin(SessionProjectionRegistry)
    await ctx.plugin(SystemPrompt)
    await ctx.plugin(ToolRuntime)
    await ctx.plugin(NativeRegistry)
    await ctx.plugin(FilesystemTools,{read:false,readImage:false,edit:false,write:true})
    for (const content of ['first\r\n','second']) {
      const result = await executeToolFixture(ctx,{name:'write',callId:'write-'+writes,signal,
        arguments:{file_path:note,content}})
      expect(result.isError,result.content[0]?.text).not.toBe(true)
      expect(stored).toBe(content)
    }
    expect(writes).toBe(2)
  } finally { await ctx.fiber.dispose() }
})

it('closes a ready watch once and discards invalidations still waiting for a listener scope',async () => {
  const ctx = new Context()
  const lifetime = new AbortController()
  const opening = new AbortController()
  const changed = vi.fn()
  const triggered = Promise.withResolvers<void>()
  const dispatching = Promise.withResolvers<void>()
  const resume = Promise.withResolvers<void>()
  const delivered = Promise.withResolvers<void>()
  const request = vi.fn(async (method,params) => {
    if (method === 'fs/resolve') return {displayPath:params.path,targetKey:params.path}
    if (method === 'fs/watchNext') await triggered.promise
    return {}
  })
  const dispatch = async (_, run) => {
    dispatching.resolve()
    await resume.promise
    await run()
    delivered.resolve()
  }
  try {
    installFilesystem(ctx,() => ({session:'lead',epoch:'one',signal:lifetime.signal,lifetime:lifetime.signal}),request,
      false,false,false,false,false,dispatch)
    const target = await ctx.fs.resolve('watched',{cwd:project})
    const close = await ctx.fs.watch(target,changed,opening.signal)
    opening.abort()
    triggered.resolve()
    await dispatching.promise
    await Promise.all([close(),close()])
    resume.resolve()
    await delivered.promise
    expect(changed).not.toHaveBeenCalled()
    expect(request.mock.calls.map(([method]) => method)).toEqual(['fs/resolve','fs/watchOpen','fs/watchNext','fs/watchClose'])
    const ids = request.mock.calls.slice(1).map(([,params]) => params.watchId)
    expect(new Set(ids).size).toBe(1)
  } finally { lifetime.abort(); await ctx.fiber.dispose() }
})

it('delivers ready, a versioned change and close to the original WorkspaceChangeFeed',async () => {
  const {WorkspaceChangeFeed} = await import('../../packages/api/workspace-files/src/changes.ts')
  const ctx = new Context()
  const lifetime = new AbortController()
  const update = Promise.withResolvers<void>()
  let exists = false
  let closed = 0
  const request = async (method,params,signal) => {
    if (method === 'fs/resolve') return {displayPath:params.path,targetKey:params.path}
    if (method === 'fs/read') {
      expect(params.read.kind).toBe('stat')
      return {base64:Buffer.from(JSON.stringify(exists ? {type:'file',version:'v1',size:1} : null)).toString('base64')}
    }
    if (method === 'fs/watchNext') {
      if (!exists) await update.promise
      else await new Promise(resolve => signal.addEventListener('abort',resolve,{once:true}))
    }
    if (method === 'fs/watchClose') closed++
    return {}
  }
  try {
    installFilesystem(ctx,() => ({session:'lead',epoch:'one',signal:lifetime.signal,lifetime:lifetime.signal}),request,
      false,false,false,false,false,(_,run) => run())
    const feed = new WorkspaceChangeFeed(ctx).follow(project,'absent',lifetime.signal)[Symbol.asyncIterator]()
    expect((await feed.next()).value).toEqual({kind:'ready'})
    exists = true
    update.resolve()
    expect((await feed.next()).value).toEqual({kind:'change',change:{absolutePath:join(project,'absent'),version:'v1'}})
    await feed.return?.()
    expect(closed).toBe(1)
  } finally { lifetime.abort(); await ctx.fiber.dispose() }
})
