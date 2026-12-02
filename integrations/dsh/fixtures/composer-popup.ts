// Built against the selected upstream checkout by the browser contract test.
import { PopupSelectController } from './popup.ts'
import { PopupSelectView } from './PopupSelectView.tsx'
import { en } from './locales.ts'

export const inject = ['slots', 'locale']
export function apply(ctx) {
  let opened = false
  const popup = new PopupSelectController({ consume: () => true, focusComposer: () => {} })
  ctx.effect(() => ctx.locale.register('command', {en}))
  ctx.slots.inject('conversation.input.overlay', () => ctx.slots.register({
    name: 'conversation.input.overlay', id: 'fixture-popup', label: () => 'Scoped choices', locale: 'command',
    inject(sessionId) {
      if (!opened) {
        opened = true
        popup.open('choose', {
          options: async () => [{id:'first',label:'First choice'}, {id:'next',label:'Next choice'}],
          onSelect(option, owner) { document.body.dataset.selected = owner + '/' + option.id },
        }, sessionId, {start:0,end:7,text:'/choose'})
      }
      return {popup}
    },
  }, PopupSelectView))
}
