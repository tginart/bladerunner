/**
 * Purpose: Separate the visible model from the routing rule in a saved selection.
 * Input: The agent's allowed model IDs, source catalog and ordered pools.
 * Output: Display rows and a selection for the existing gateway switch operation.
 */
import { useQuery } from '@tanstack/react-query'

import { hermesApi } from '@/api/client'
import { displayModelName } from '@/lib/model-status-label'

export type Owner = { connectionId?: string; profile?: string }
type Pools = Record<string, string[]>
type Rule = 'fixed' | 'local-auto' | 'local-or-codex'
export type EffortOptions = { default: string; levels: string[]; agentDefault?: string }
export type Routes = {
  default: string
  local: string[]
  reasoning: Record<string, EffortOptions>
  override: { model: string; effort: string } | null
  agent: string
  last: string | null
  models: Record<string, string>
  disconnected: Record<string, string | null>
  modes: Pools
}

export const GROUPS = ['Local models', 'Codex', 'Other providers']

export const RULES = {
  fixed: 'Fixed',
  'local-auto': 'Local only',
  'local-or-codex': 'Codex fallback'
}

export function useModelRoutes(owner: Owner, chat?: string | null) {
  return useQuery({
    queryKey: ['bladerunner-routes', owner.connectionId, owner.profile, chat],
    queryFn: () => hermesApi<Routes>({
      ...owner,
      path: '/api/bladerunner/routes?chat=' + encodeURIComponent(chat ?? '')
    }),
    staleTime: 0,
    retry: false
  })
}

/** Resolve old pool-only defaults without an availability probe on each chat open. */
export function useModelSelection(id: string, owner: Owner) {
  const { data } = useQuery({
    queryKey: ['bladerunner-pools', owner.connectionId, owner.profile],
    queryFn: () => hermesApi<Pick<Routes, 'modes' | 'default'>>({
      ...owner, path: '/api/bladerunner/routes?probe=false'
    }),
    enabled: /^(bladerunner\/)?(local-auto|local-or-codex|bladerunner-default)$/.test(id),
    staleTime: 0
  })
  return selection(resolveModel(id, data?.default), data?.modes)
}

export function resolveModel(id: string, fallback = '') {
  return id.replace(/^bladerunner\//, '') === 'bladerunner-default' ? fallback : id
}

export function selection(id: string, modes: Pools = {}) {
  const value = id.replace(/^bladerunner\//, '')
  const [prefix, ...rest] = value.split('@')
  const rule: Rule = prefix === 'local-auto' || prefix === 'local-or-codex' ? prefix : 'fixed'
  const model = rule === 'fixed' ? value : rest.join('@') || modes[rule]?.find(key => !isCodex(key)) || ''
  return { model, rule }
}

export function agentName(name: string): string {
  return name.charAt(0).toUpperCase() + name.slice(1)
}

export function modelName(id: string): string {
  if (!id) return 'Choose model'
  return displayModelName(id).replace(/^(GPT-[0-9.]+)-([a-z])/, (_, version, initial) =>
    version + ' ' + initial.toUpperCase())
}

/** Keep a rule only when the chosen model can be its first local target. */
export function saveChoice(model: string, rule: Rule, modes: Pools): string {
  if (rule === 'fixed' || isCodex(model) || !modes[rule]?.includes(model)) return model
  return modes[rule][0] === model ? rule : rule + '@' + model
}

export function effortLabel(level: string): string {
  return level[0].toUpperCase() + level.slice(1)
}

/**
 * Purpose: Merge the model names from the source with the host's usable choices.
 * Input: The gateway picker IDs and the health snapshot for the same profile.
 * Output: Local, Codex and other provider rows. A catalog entry alone cannot enable a row.
 */
export function modelRows(routes: Routes, { showEffort = true } = {}) {
  const keys = [...Object.keys(routes.models), ...Object.keys(routes.disconnected)]
  const agent = agentName(routes.agent)
  const rows = keys.filter(id => selection(id).rule === 'fixed' && !(id in routes.modes)).map(id => {
    const cloud = isCodex(id)
    const state = routes.models[id]
    const wire = routes.disconnected?.[id]
    const label = modelName(wire && /^[a-z0-9._-]+$/i.test(wire) ? wire : id)
    const status = !state ? 'Not connected to ' + agent
      : state.startsWith('Signed in') ? 'Signed in' : state
    const local = routes.local.includes(id)
    const host = !cloud && state && id.includes('/') ? hostName(id) : ''
    const options = routes.reasoning[id]
    const effort = showEffort && options && (options.agentDefault
      ? 'Agent reasoning · ' + effortLabel(options.agentDefault)
      : 'Default reasoning · ' + effortLabel(options.default))
    return {
      id, label, connected: Boolean(state), group: cloud ? 'Codex' : local ? 'Local models' : 'Other providers',
      description: [host, status, effort].filter(Boolean).join(' · '),
      disabled: !state || state === 'Sign in required'
    }
  })
  return rows.sort((a, b) => GROUPS.indexOf(a.group) - GROUPS.indexOf(b.group))
}

/**
 * Purpose: Describe each rule with the targets of the active agent.
 * Input: The preferred model and the approved pools in profile order.
 * Output: The fixed choice and each configured rule with its availability.
 */
export function ruleRows(model: string, routes: Routes) {
  const rows: { id: Rule; disabled: boolean; detail: string }[] = [
    { id: 'fixed', disabled: !model, detail: 'Use only ' + modelName(model) + '.' }
  ]
  const local = routes.modes['local-auto']
  if (local) {
    const others = local.filter(id => id !== model).map(modelName)
    rows.push({
      id: 'local-auto',
      disabled: !local.includes(model),
      detail: !local.includes(model) ? 'Select an eligible local model first.'
        : others.length ? 'Try ' + modelName(model) + ' first, then ' + others.join(' → ') + '.'
        : 'Only ' + modelName(model) + ' is configured. Stop if it is offline.'
    })
  }
  const mixed = routes.modes['local-or-codex'] ?? []
  const codex = mixed.find(isCodex)
  if (codex) {
    const signedIn = routes.models[codex]?.startsWith('Signed in')
    const eligible = mixed.includes(model) && !isCodex(model)
    rows.push({
      id: 'local-or-codex',
      disabled: !eligible || !signedIn,
      detail: !signedIn ? 'Sign in to let OpenAI handle this chat if local models are offline.'
        : !eligible ? 'Select an eligible local model first.'
        : 'If local models are offline, send the chat to OpenAI via ' + modelName(codex) + '.'
    })
  }
  return rows
}

function isCodex(id: string): boolean {
  return id.startsWith('openai-codex/')
}

function hostName(id: string): string {
  const prefix = id.split('/')[0]
  if (prefix === 'studio') return 'Mac Studio'
  if (prefix === 'local') return 'Agent host'
  return displayModelName(prefix).replace(/\bAip\b/g, 'AIP')
}
