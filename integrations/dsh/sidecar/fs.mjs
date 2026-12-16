// Only the native agent's mounted world resolves paths and reads content.
import { applyHunks } from '@deepseek-ai/dsh-fs-patch'
import { FsError } from '@deepseek-ai/dsh-fs'
import { resolve as absolute, relative, isAbsolute, sep } from 'node:path'
import { homedir } from 'node:os'
import { randomUUID } from 'node:crypto'
import { pathToFileURL } from 'node:url'

export function installFilesystem(ctx, current, request, creates = false, replaces = false, writes = false, deletes = false, moves = false, dispatchWatch) {
  const io = message => new FsError(message, 'FS_IO_ERROR')
  const targets = new WeakMap()
  async function invoke(method, params, signal, owner) {
    const control = signal ? AbortSignal.any([signal, owner.signal]) : owner.signal
    try {
      control.throwIfAborted()
      const result = await request(method, {session:owner.session,shadowEpoch:owner.epoch,
        parentCall:owner.parentCall,...(owner.watchListener ? {watchListener:true} : {}),...params}, control)
      control.throwIfAborted()
      if (result.error) throw new FsError(result.error,result.code)
      return result
    } catch (error) {
      if (control.aborted) throw new FsError('Filesystem request cancelled', 'FS_ABORTED')
      if (error instanceof FsError) throw error
      throw io(String(error.message ?? error))
    }
  }
  function owner() {
    const live = current()
    if (!live) throw io('Filesystem requires a live AtomCode operation')
    return live
  }
  function key(target) {
    const binding = targets.get(target)
    const live = owner()
    if (!binding || binding.epoch !== live.epoch || binding.session !== live.session) throw io('Obsolete filesystem target')
    return target.targetKey
  }
  async function read(target, read, signal) {
    const targetKey = key(target)
    const result = await invoke('fs/read',{targetKey,path:target.displayPath,read},signal,owner())
    if (typeof result.base64 !== 'string') throw io('Missing native byte result')
    return Uint8Array.from(Buffer.from(result.base64,'base64'))
  }
  function count(value) {
    if (!Number.isSafeInteger(value) || value < 0) throw io('Expected a non-negative byte count')
    return value
  }
  // read_file result policies inspect the complete content. Deliver only the
  // approved snapshot, even when a replacement spans a decoder boundary.
  async function* textChunks(target, signal, opened) {
    function check() {
      if (signal?.aborted || opened.signal.aborted) throw new FsError('Filesystem request cancelled','FS_ABORTED')
      const live = owner()
      if (live.epoch !== opened.epoch || live.session !== opened.session || live.operation !== opened.operation)
        throw io('Obsolete filesystem operation')
    }
    check()
    const bytes = await read(target,{kind:'whole',limit:64 * 1024 * 1024},signal)
    check()
    if (bytes.subarray(0,8192).includes(0)) throw new FsError('File is not UTF-8 text','FS_NOT_TEXT')
    const decoder = new TextDecoder('utf-8',{fatal:true})
    const chunkSize = 64 * 1024
    for (let start = 0; start < bytes.length; start += chunkSize) {
      check()
      const end = Math.min(start + chunkSize,bytes.length)
      let text
      try { text = decoder.decode(bytes.subarray(start,end),{stream:end < bytes.length}) }
      catch { throw new FsError('File is not UTF-8 text','FS_NOT_TEXT') }
      if (text) yield text
    }
  }
  function targetFor(resolved,live) {
    const target = Object.freeze({targetKey:resolved.targetKey,displayPath:resolved.displayPath})
    targets.set(target,{epoch:live.epoch,session:live.session})
    return target
  }
  function displayPath(path,cwd) {
    if (!path.trim()) throw new FsError('Expected a non-empty path','FS_NOT_FOUND')
    if (cwd !== undefined && !isAbsolute(cwd)) throw io('Expected an absolute working directory')
    if (path === '~' || path.startsWith('~/') || path.startsWith('~' + sep)) path = homedir() + path.slice(1)
    if (cwd && !isAbsolute(path)) path = cwd + sep + path
    // POSIX resolves a parent component after following the preceding symlink.
    return isAbsolute(path) && (process.platform === 'win32' || !path.split(sep).includes('..')) ? absolute(path) : path
  }
  async function stat(target,signal) {
    const bytes = await read(target,{kind:'stat'},signal)
    return JSON.parse(new TextDecoder().decode(bytes)) ?? undefined
  }
  function checkWritePolicy(policy) {
    if (policy !== undefined)
      throw new FsError('Explicit DSH sandbox policy is unsupported for native writes','FS_SANDBOX_DENIED')
  }
  async function editedContent(target,expected,signal,transform) {
    const path = target.displayPath
    const info = await stat(target,signal)
    const stale = () => new FsError('File changed since it was observed: ' + path,'FS_STALE_VERSION')
    if (!info) throw stale()
    if (info.type !== 'file') throw new FsError('Expected a regular file: ' + path,'FS_NOT_REGULAR_FILE')
    if (expected !== undefined && expected.version !== info.version) throw stale()
    const bytes = await read(target,{kind:'whole',limit:64 * 1024 * 1024},signal)
    if ((await stat(target,signal))?.version !== info.version) throw stale()
    if (bytes.includes(0)) throw new FsError('File contains binary data: ' + path,'FS_NOT_TEXT')
    let raw
    try { raw = new TextDecoder('utf-8',{fatal:true}).decode(bytes) }
    catch { throw new FsError('File is not UTF-8: ' + path,'FS_NOT_TEXT') }
    const before = raw.replaceAll('\r\n','\n')
    const after = transform(before)
    const sample = raw.slice(0,4096)
    const crlf = sample.split('\r\n').length - 1
    const allNewlines = sample.split('\n').length - 1
    const content = 2 * crlf > allNewlines ? after.replaceAll('\r\n','\n').replaceAll('\n','\r\n') : after
    return {content,version:info.version,before}
  }
  async function transformText(target,expected,signal,policy,transform) {
    checkWritePolicy(policy)
    if (!replaces) throw io('Host does not support versioned text edits')
    const edit = await editedContent(target,expected,signal,transform)
    const receipt = await invoke('fs/replace',{targetKey:key(target),path:target.displayPath,...edit},signal,owner())
    return {version:receipt.version,before:receipt.before,after:receipt.after}
  }
  async function diffBasis(target,version,signal) {
    const limit = 10 * 1024 * 1024
    try {
      const info = await stat(target,signal)
      if (info?.type === 'file' && (version === undefined || info.version === version) && info.size < limit) {
        const bytes = await read(target,{kind:'whole',limit:limit-1},signal)
        if (!bytes.includes(0) && (await stat(target,signal))?.version === info.version) {
          const before = new TextDecoder('utf-8',{fatal:true}).decode(bytes).replaceAll('\r\n','\n')
          return {basisVersion:info.version,before}
        }
      }
    } catch (error) {
      // A denied/unavailable diff basis is optional. Cancellation remains terminal.
      if (error.code === 'FS_ABORTED' || signal?.aborted) throw error
    }
    return {before:null}
  }
  function patch(before,hunks) {
    const result = applyHunks(before,hunks)
    if (!result.ok) throw new FsError('Unmatched patch hunk at line ' + result.failure.hunkLineNumber +
      ' (' + result.failure.stage + ')','FS_PATCH_MISMATCH')
    return result.after
  }
  ctx.provide('fs', {
    async watch(target, changed, signal) {
      signal.throwIfAborted()
      if (!dispatchWatch) throw io("AtomCode filesystem does not support watch")
      const opened = owner()
      const watchId = randomUUID()
      const params = {watchId, targetKey:key(target), path:target.displayPath}
      const stop = new AbortController()
      const lifetime = AbortSignal.any([opened.lifetime, stop.signal])
      const listener = {...opened, signal:lifetime, parentCall:undefined}
      let closing
      function close() {
        stop.abort()
        if (opened.lifetime.aborted) return Promise.resolve()
        return closing ??= request('fs/watchClose',{
          session:opened.session, shadowEpoch:opened.epoch, watchId,
        }, opened.lifetime)
      }
      const notify = error => dispatchWatch(opened, () => {
        if (!lifetime.aborted) return changed(error)
      }, lifetime)
      async function listen() {
        while (!lifetime.aborted) {
          try {
            await invoke('fs/watchNext',{watchId},undefined,listener)
          } catch (error) {
            if (!lifetime.aborted) await notify(error)
            break
          }
          if (!lifetime.aborted) await notify()
        }
      }
      try {
        await invoke('fs/watchOpen',params,signal,opened)
      } catch (error) {
        if (!opened.lifetime.aborted) await close().catch(() => {})
        throw error
      }
      void listen().catch(error => console.error('DSH filesystem watch callback failed:', error))
        .finally(async () => { if (!opened.lifetime.aborted) await close().catch(() => {}) })
      return close
    },
    async resolve(path, {cwd,signal} = {}) {
      const live = owner()
      const resolved = await invoke('fs/resolve',{path:displayPath(path,cwd)},signal,live)
      return targetFor(resolved,live)
    },
    processPath: key,
    processPathFromHostPath() { return undefined },
    fileUrl(target) { return pathToFileURL(key(target)).href },
    contains(parent,child) {
      const rel = relative(key(parent),key(child))
      return !isAbsolute(rel) && rel !== '..' && !rel.startsWith('..' + sep)
    },
    stat,
    editText(target,edit,expected,signal,policy) {
      return transformText(target,expected,signal,policy,before => {
        const needle = edit.oldString.replaceAll('\r\n','\n')
        const first = before.indexOf(needle)
        if (!needle || first < 0) throw new FsError('Search text was not found','FS_EDIT_NOT_FOUND')
        if (!edit.replaceAll && before.indexOf(needle,first + needle.length) >= 0) throw new FsError('Search text matched multiple times','FS_AMBIGUOUS_EDIT')
        const replacement = edit.newString.replaceAll('\r\n','\n')
        return before.replaceAll(needle,() => replacement)
      })
    },
    patchText(target,hunks,expected,signal,policy) {
      return transformText(target,expected,signal,policy,before => patch(before,hunks))
    },
    async moveFile(source,destination,options,signal,policy) {
      checkWritePolicy(policy)
      if (!moves) throw io('Host does not support file moves')
      const targetKey = key(source)
      const destinationKey = key(destination)
      if (targetKey === destinationKey) throw new FsError('Cannot move a file to itself','FS_SAME_TARGET')
      const {expectedSource,expectedDestination,hunks} = options
      const {content,before,version} = await editedContent(source,expectedSource,signal,
        text => hunks === undefined ? text : patch(text,hunks))
      const limit = 10 * 1024 * 1024
      const basis = expectedDestination?.kind !== 'createIfAbsent' && Buffer.byteLength(content) < limit
        ? await diffBasis(destination,expectedDestination?.version,signal) : {before:null}
      return invoke('fs/move',{
        targetKey,path:source.displayPath, destinationKey,destinationPath:destination.displayPath,
        sourceVersion:version,expectedDestination,content,
        sourceBefore:Buffer.byteLength(before) < limit ? before : null,...basis,
      },signal,owner())
    },
    async deleteFile(target,expected,signal,policy) {
      checkWritePolicy(policy)
      if (!deletes) throw io('Host does not support file deletion')
      if (expected !== undefined && typeof expected?.version !== 'string') throw io('Expected a deletion version')
      const targetKey = key(target)
      const version = expected?.version
      const basis = await diffBasis(target,version,signal)
      return invoke('fs/delete',{targetKey,path:target.displayPath,version,...basis},signal,owner())
    },
    async writeText(target,content,expected,signal,sandboxPolicy) {
      checkWritePolicy(sandboxPolicy)
      if (typeof content !== 'string') throw io('Expected text content')
      const params = {targetKey:key(target),path:target.displayPath,content}
      if (expected?.kind === 'createIfAbsent' && creates)
        return invoke('fs/create',params,signal,owner())
      const publish = expected === undefined && writes
      if (!publish && (expected?.kind !== 'replaceIfVersion' || !replaces || typeof expected.version !== 'string'))
        throw io('Unsupported write intent for this AtomCode host')
      const version = expected?.version
      const {basisVersion,before} = Buffer.byteLength(content) < 10 * 1024 * 1024
        ? await diffBasis(target,version,signal) : {before:null}
      if (publish) return invoke('fs/write',{...params,basisVersion,before},signal,owner())
      return invoke('fs/replace',{...params,version,before},signal,owner())
    },
    async lstat(path,{cwd} = {},signal) {
      if (signal?.aborted) throw new FsError('Filesystem request cancelled','FS_ABORTED')
      const result = await invoke('fs/read',{path:displayPath(path,cwd),read:{kind:'lstat'}},signal,owner())
      return JSON.parse(Buffer.from(result.base64,'base64').toString('utf8')) ?? undefined
    },
    async listDir(target,signal) {
      const live = owner()
      const parent = key(target)
      const directory = await stat(target,signal)
      if (!directory) throw new FsError('Directory does not exist','FS_NOT_FOUND')
      if (directory.type !== 'directory') throw new FsError('Expected a directory','FS_NOT_DIRECTORY')
      const bytes = await read(target,{kind:'listNames'},signal)
      const names = JSON.parse(new TextDecoder().decode(bytes))
      const entries = []
      for (const name of names.sort((a,b) => a.localeCompare(b))) {
        const resolved = await invoke('fs/resolve',{path:absolute(parent,name)},signal,live)
        const child = targetFor({...resolved,displayPath:absolute(target.displayPath,name)},live)
        const info = await stat(child,signal)
        entries.push({name,type:info?.type ?? 'other',target:child,
          ...(info ? {version:info.version} : {}), ...(info?.type === 'file' ? {size:info.size} : {})})
      }
      return entries
    },
    async streamText(target,signal) {
      key(target)
      return textChunks(target,signal,owner())
    },
    async readText(target,signal) {
      const bytes = await read(target,{kind:'whole',limit:64 * 1024 * 1024},signal)
      if (!bytes.subarray(0,8192).includes(0)) {
        try { return new TextDecoder('utf-8',{fatal:true}).decode(bytes) } catch {}
      }
      throw new FsError('File is not UTF-8 text', 'FS_NOT_TEXT')
    },
    readBytes(target,signal,limit) { return read(target,{kind:'whole',limit:count(limit)},signal) },
    readByteRange(target,{offset,length},signal) { return read(target,{kind:'range',offset:count(offset),length:count(length)},signal) },
  })
}
