// Published turn-tail contract. The synthetic window models only host-released UI data.
import {readFileSync} from 'node:fs'
import {join, resolve} from 'node:path'
import {createRequire} from 'node:module'
import {runInNewContext} from 'node:vm'
import {expect, it, onTestFinished} from 'vitest'
import {Context} from '@deepseek-ai/cordis'
import {createToolHost} from './sidecar/tools.mjs'
import {nativeHistory} from './sidecar/history.mjs'
import {ConversationNodeAssembler} from '@deepseek-ai/dsh-client-ui-conversation/client'
import {chatViewDefinition} from '../../packages/client/ui-chat/src/client/conversation-nodes/chat-snapshot-builder.ts'

const installed = process.env.DSH_INSTALLED_PROFILE
it.skipIf(!installed)('the original devkit tail follows reviewed metadata, call identity and turn boundaries on replay', async () => {
  const dir = join(installed!, 'node_modules/dsh-devkit-plugin')
  expect(JSON.parse(readFileSync(join(dir,'package.json'),'utf8')).version).toBe('0.3.0')
  const require = createRequire(resolve('packages/client/ui-chat/package.json'))
  const React = require('react')
  const {renderToStaticMarkup} = require('react-dom/server')
  let definition, Tail
  const loader = {load({factory}) {
    const plugin = factory(name => name === '@deepseek-ai/dsh-client-ui-primitives'
      ? {StateDot:() => null} : require(name))
    plugin.apply({
      effect:() => {}, // Styles don't participate in server rendering.
      uiConversation:{events:{register:d => { definition = d }}},
      slots:{inject:(_name,register) => register(),register:(seat,component) => {
        if (seat.name === 'conversation.chat.turnTail') Tail = component
      }},
    })
  }}
  runInNewContext(readFileSync(join(dir,'lib/client.js'),'utf8'),{window:{__ModuleLoader__:loader}})
  expect(definition.kind).toBe('devkit-checks')
  const assembler = new ConversationNodeAssembler({entries:() => [definition],fallbackEntry:() => undefined},{entries:() => [chatViewDefinition]})
  const ctx = new Context()
  onTestFinished(() => ctx.fiber.dispose())
  const dispatch = await createToolHost(ctx)
  const hostPlugin = await import(join(dir, 'lib/index.js'))
  hostPlugin.apply({
    tools:ctx.tools, commands:{register() {}},
    fs:{resolve:name => name, stat:() => ({}), readText:() => JSON.stringify({checks:{lint:{run:'lint'}}})},
    shell:{resolve:spec => spec, execute:() => ({result:() => ({
      exitCode:0, stdout:{text:'',truncated:false}, stderr:{text:'',truncated:false},
    })})},
  })
  const signal = new AbortController().signal
  const set = await dispatch('tools/resolve',{},signal)
  const {toolInstanceId} = set.tools.find(tool => tool.name === 'checks')
  const prepared = await dispatch('tool/prepare',{
    toolSetId:set.toolSetId, toolInstanceId, callId:'checks-A', arguments:{},
  },signal)
  const {result,presentationMeta:meta} = await dispatch('tool/dispatch',{...prepared,includePresentation:true},signal)
  expect(meta).toMatchObject({callId:'checks-A',ok:true,checks:[{name:'lint',status:'passed'}]})
  expect(result.content[0].text).toContain('1 of 1 passed')
  function project(turn:number, resultId:string, metadata?: typeof meta, isError = false) {
    const projectFact = nativeHistory('devkit-test')
    const facts = [
      {kind:'turn_start',turn},
      {kind:'assistant_message',turn,round:1,tool_calls:[{id:'checks-A',name:'checks',arguments:'{}'}]},
      {kind:'tool_result_logged',turn,round:1,call_id:resultId,is_error:isError,content:result.content[0].text,presentationMeta:metadata},
      {kind:'turn_end',turn,stop:'Stopped'},
    ]
    const events = facts.flatMap((native,i) => projectFact({seq:i+1,at:i,native}))
    const entries = events.map((event,i) => ({type:'event',event:{...event,seq:i+1}}))
    assembler.replaceWindow(entries,false)
    assembler.activateTarget('chat')
    assembler.flush()
    const timeline = assembler.snapshot('chat').timeline
    const location = timeline.turns.get(turn)
    return renderToStaticMarkup(React.createElement(Tail,{turn:location,seq:location.end.seq}))
  }
  expect(project(1,'checks-A',meta)).toContain('data-integration-card="checks-A"')
  expect(project(1,'checks-A',meta)).toContain('Project checks')
  expect(project(2,'checks-B',meta)).toBe('')
  expect(project(3,'checks-A')).toBe('')
  expect(project(4,'checks-A',meta,true)).toBe('')
})
