// Include every changed English guide, even when no known bridge surface is named.
import { execFileSync } from 'node:child_process'

const [repo, base, candidate] = process.argv.slice(2)
const git = (...args) => execFileSync('git',['-C',repo,...args],{encoding:'utf8'})
const from = git('rev-parse','--verify',base+'^{commit}').trim()
const to = git('rev-parse','--verify',candidate+'^{commit}').trim()
const surfaces = {
  tools: /\b(?:ctx\.tools|tools\/|tool\/|ToolExecution|ToolResult|tool-executor)\b/i,
  prompts: /systemPrompt|system-prompt|agent\/pre-step/i,
  sessions: /ctx\.agents|ctx\.sessions|agent\/|session\/|AgentFactory|AgentLoop|whenIdle/i,
  commands: /ctx\.commands|command\//i,
  filesystem: /ctx\.fs\b|fs\/|writeText|patchText|editText|FileSystem/i,
  shell: /ctx\.shell\b|shell\//i,
  storage: /ctx\.storage|domain storage/i,
  approval: /userApproval|userQuestions|approval\/|user-approval|user-questions/i,
  browser: /ui-slots|ui-renderer|ctx\.slots|client module|browser module/i,
  loader: /Cordis|engines\.dsh|bundle patch|ctx\.loader/i,
  workingDirectory: /working-directory|workingDirectory/i,
}
const changes = git('diff','--no-renames','--name-status','-z',from,to,'--',
  ':(glob)docs/upgrade-guide/**/guide.md').split('\0')
const guides = []
for (let i=0; i+1 < changes.length; i+=2) {
  const [status,path] = changes.slice(i,i+2)
  const previous = status === 'A' ? '' : git('show',from+':'+path)
  const current = status === 'D' ? '' : git('show',to+':'+path)
  const source = current || previous
  const description = source.match(/^description:\s*(.+)$/m)?.[1]?.trim() ?? ''
  const matches = Object.entries(surfaces).filter(([,pattern]) => pattern.test(previous+'\n'+current))
  guides.push({path,status,description,possibleSurfaces:matches.map(([surface]) => surface)})
}
console.log(JSON.stringify({from,to,guides},null,2))
