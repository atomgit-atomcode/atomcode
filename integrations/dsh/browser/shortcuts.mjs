import ShortcutsService from 'dsh-browser-shortcuts'

// The pinned Host delivers this timing through a synced plugin Config field;
// the isolated card document has no Host config channel, so it falls back to
// the upstream default (`undefined` => 500 ms).
const stopSequenceMs = {get: () => undefined, getSnapshot: () => undefined, subscribe: () => () => {}}

// The upstream adapter handles events originating inside this document. Export
// effective bindings for keyboard input owned by the surrounding conversation.
export class BrowserShortcuts extends ShortcutsService {
  constructor(ctx, config) {
    super(ctx, config ?? {stopSequenceMs})
  }
  commands = new Map()
  fixedObservers = new Set()
  observeFixedInput(listener) {
    const off = super.observeFixedInput(listener)
    this.fixedObservers.add(listener)
    this.publish?.()
    return () => {
      this.fixedObservers.delete(listener)
      off()
      this.publish?.()
    }
  }
  receiveFixed(input) {
    if (input.reset) {
      this.fixedInput({type:'reset'})
      return
    }
    const {id,code,modifiers,region} = input
    if (!this.bindings().some(row => row.observe && row.id === id && row.code === code &&
        row.modifiers.join() === modifiers?.join())) return
    this.fixedInput({type:'keydown',context:{region,modal:null,target:null},consume:()=>{},
      gesture:{code,control:modifiers.includes('control'),alt:modifiers.includes('alt'),
        shift:modifiers.includes('shift'),meta:modifiers.includes('meta'),repeat:false,composing:false,defaultPrevented:false}})
  }
  register(command) {
    const off = super.register(command)
    this.commands.set(command.id,command)
    this.publish?.()
    return () => {
      if (this.commands.get(command.id) === command) this.commands.delete(command.id)
      off()
      this.publish?.()
    }
  }
  bindings() {
    // Fixed actions reserve every participating key, including keys in pairs.
    // An application observer may receive its matched gesture from the host.
    const reserved = this.fixedCatalog.getSnapshot().flatMap(({id,bindings,group}) =>
      bindings.flatMap(({code,secondCode,modifiers}) => (secondCode ? [code,secondCode] : [code])
        .map(key => ({id,code:key,modifiers,regions:[],
          ...(group === 'application' && this.fixedObservers.size > 0 && {observe:true}),
          ...(id === 'response.stop' && {interval:this.stopSequenceMs})}))))
    return reserved.concat(this.catalog.getSnapshot().flatMap(({id,binding,issue,conflicts}) => {
      const command = this.commands.get(id)
      return command && binding && !binding.secondCode && !issue
        ? [{id,code:binding.code,modifiers:binding.modifiers,regions:conflicts.length ? [] : command.regions}] : []
    }))
  }
  invoke({id,code,modifiers,region}) {
    if (!this.bindings().some(row => row.id === id && row.code === code &&
        row.modifiers.join() === modifiers?.join() && row.regions.includes(region))) return
    const action = this.commands.get(id).resolve({source:'keyboard',region,modal:null,target:null})
    if (action.status === 'handled') action.run()
  }
}
